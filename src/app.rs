use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::mpsc;

use crate::action::Action;
use crate::bookmarks::BookmarkList;
use crate::components::bookmark_panel::BookmarkPanel;
use crate::components::dialog::Dialog;
use crate::components::drives_panel::DrivesPanel;
use crate::components::dual_pane::DualPane;
use crate::components::theme_editor::ThemeEditor;
use crate::config::{PaneSide, SessionConfig};
use crate::event::EventHandler;
use crate::task::TaskState;
use crate::theme::Theme;
use crate::tui;

mod types;
pub(crate) use types::PendingOp;
pub use types::*;

mod dispatch;
mod dispatch_bm;
mod dispatch_drives;
mod dispatch_fs;
mod dispatch_ssh;
mod dispatch_theme;
mod draw;
mod input;

pub struct BackgroundedSession {
    pub session: Arc<tokio::sync::Mutex<crate::ssh::session::SshSession>>,
    pub last_path: String,
}

struct FileProgress {
    cancel: tokio_util::sync::CancellationToken,
    verb: &'static str,
    done: u64,
    total: u64,
    current: Option<crate::action::CopyBytes>,
    new_files: Vec<PathBuf>,
}

pub struct App {
    jobs: Vec<tokio::task::JoinHandle<()>>,
    pub dual_pane: DualPane,
    pub input_mode: InputMode,
    pub dialog: Option<Dialog>,
    pub should_quit: bool,
    pub theme: Theme,
    pub theme_name: String,
    pub theme_editor: Option<ThemeEditor>,
    pub bookmark_panel: Option<BookmarkPanel>,
    pub drives_panel: Option<DrivesPanel>,
    inspection: Option<(u64, tokio::task::AbortHandle)>,
    pub bookmarks: BookmarkList,
    pub task: Option<TaskState>,
    action_tx: mpsc::UnboundedSender<Action>,
    action_rx: mpsc::UnboundedReceiver<Action>,
    task_tx: mpsc::Sender<Action>,
    task_rx: mpsc::Receiver<Action>,
    coalesce_progress: bool,
    notices: std::collections::VecDeque<Dialog>,
    file_operations: BTreeMap<u64, FileProgress>,
    /// Host currently being connected to (shown in status bar while async SSH connects).
    connection: Option<(u64, tokio_util::sync::CancellationToken)>,
    pub connecting_to: Option<String>,
    /// Live SSH sessions that have been backgrounded (user navigated back to local).
    /// Key: "user@host"
    pub ssh_sessions: HashMap<String, BackgroundedSession>,
    /// Path to open in external pager on next run() iteration (after TUI suspend).
    pub pending_view_file: Option<PathBuf>,
}

impl App {
    pub fn new(
        left_dir: PathBuf,
        right_dir: PathBuf,
        active: PaneSide,
        theme_name: String,
    ) -> Self {
        let (action_tx, action_rx) = mpsc::unbounded_channel();
        let (task_tx, task_rx) = mpsc::channel(64);
        let theme = Theme::by_name(&theme_name);
        let bookmarks = BookmarkList::load();
        let startup_dialog = if bookmarks.load_failed() {
            let path = BookmarkList::file_path().unwrap_or_else(|| "unknown location".to_string());
            Some(Dialog::error(format!(
                "Could not read bookmarks file:\n  {}\n\nBookmarks will not be saved this session.\nFix or delete the file to restore normal operation.",
                path
            )))
        } else {
            None
        };
        Self {
            dual_pane: DualPane::with_scans(
                left_dir,
                right_dir,
                active,
                tokio::runtime::Handle::try_current()
                    .ok()
                    .map(|_| crate::fs::scan::Scans::new(action_tx.clone())),
            ),
            input_mode: InputMode::Normal,
            dialog: startup_dialog,
            should_quit: false,
            theme,
            theme_name,
            theme_editor: None,
            bookmark_panel: None,
            drives_panel: None,
            inspection: None,
            bookmarks,
            task: None,
            action_tx,
            action_rx,
            task_tx,
            task_rx,
            coalesce_progress: true,
            notices: Default::default(),
            jobs: Vec::new(),
            file_operations: BTreeMap::new(),
            connection: None,
            connecting_to: None,
            ssh_sessions: HashMap::new(),
            pending_view_file: None,
        }
    }

    pub async fn run(&mut self) -> color_eyre::Result<()> {
        let (mut terminal, _restore) = tui::init()?;
        let mut events = EventHandler::new(std::time::Duration::from_millis(250));

        let mut batch = Vec::with_capacity(32);
        let mut actions = Vec::with_capacity(32);
        terminal.draw(|frame| self.draw(frame))?;
        loop {
            tokio::select! {
                event = events.next() => {
                    let Some(event) = event else {
                        return Err(std::io::Error::other("Terminal input disconnected").into());
                    };
                    batch.push(self.map_event(event));
                }
                _ = self.task_rx.recv_many(&mut batch,32) => {}
                _ = self.action_rx.recv_many(&mut actions,32) => {std::mem::swap(&mut batch,&mut actions);}
            }
            let mut dirty = false;
            for action in batch.drain(..) {
                if matches!(action, Action::Tick | Action::Noop) {
                    continue;
                }
                dirty |= !matches!(action, Action::TaskLine(_))
                    || matches!(self.input_mode, InputMode::TaskOutput);
                self.dispatch(action);
            }

            if let Some(path) = self.pending_view_file.take() {
                dirty = true;
                events.stop(); // Give the external pager exclusive access to keyboard input.
                if let Err(e) = tui::suspend() {
                    self.dialog = Some(crate::components::dialog::Dialog::error(format!(
                        "Failed to suspend TUI: {}",
                        e
                    )));
                } else {
                    let view_result = crate::fs::open::open_in_viewer(&path);
                    if let Err(e) = tui::resume() {
                        log::warn!("failed to resume TUI after pager: {}", e);
                    }
                    terminal.clear().ok();
                    if let Err(msg) = view_result {
                        self.dialog = Some(crate::components::dialog::Dialog::error(msg));
                    }
                }
                events = EventHandler::new(std::time::Duration::from_millis(250));
            }

            if self.should_quit {
                events.stop();
                break;
            }
            if dirty {
                terminal.draw(|frame| self.draw(frame))?;
            }
        }

        Ok(())
    }

    fn save_session(&self) {
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."));
        let left = {
            let d = self.dual_pane.left_dir();
            if d.exists() { d } else { home.clone() }
        };
        let right = {
            let d = self.dual_pane.right_dir();
            if d.exists() { d } else { home }
        };
        // Preserve last_ssh from existing config so it survives session saves.
        let last_ssh = SessionConfig::load().last_ssh;
        let config = SessionConfig {
            left_dir: left,
            right_dir: right,
            active_pane: self.dual_pane.active,
            theme_name: self.theme_name.clone(),
            last_ssh,
        };
        config.save();
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::dispatch_ssh::parse_ssh_command;
    use super::*;

    fn make_app() -> App {
        let dir = std::env::current_dir().unwrap();
        let (action_tx, action_rx) = mpsc::unbounded_channel();
        let (task_tx, task_rx) = mpsc::channel(64);
        App {
            dual_pane: DualPane::new(dir.clone(), dir, PaneSide::Left),
            input_mode: InputMode::Normal,
            dialog: None,
            should_quit: false,
            theme: Theme::by_name("default"),
            theme_name: "default".to_string(),
            theme_editor: None,
            bookmark_panel: None,
            drives_panel: None,
            inspection: None,
            bookmarks: BookmarkList::default(),
            task: None,
            action_tx,
            action_rx,
            task_tx,
            task_rx,
            // Raw stream assertions below cover individual worker messages.
            coalesce_progress: false,
            notices: Default::default(),
            jobs: Vec::new(),
            file_operations: BTreeMap::new(),
            connection: None,
            connecting_to: None,
            ssh_sessions: HashMap::new(),
            pending_view_file: None,
        }
    }

    #[test]
    fn rename_keeps_its_source_across_background_refreshes() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["bravo", "charlie"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        let mut app = make_app();
        app.dual_pane = DualPane::new(dir.path().into(), dir.path().into(), PaneSide::Left);
        app.dispatch(Action::MoveDown);
        app.dispatch(Action::Rename);
        app.dispatch(Action::InputChar('2'));
        std::fs::write(dir.path().join("alpha"), "alpha").unwrap();
        app.dispatch(Action::TaskComplete(0));
        app.dispatch(Action::InputConfirm);
        assert_eq!(std::fs::read(dir.path().join("bravo2")).unwrap(), b"bravo");
        assert_eq!(std::fs::read(dir.path().join("alpha")).unwrap(), b"alpha");

        app.dispatch(Action::Rename);
        app.dispatch(Action::InputChar('3'));
        app.dispatch(Action::SwitchPane);
        app.dispatch(Action::InputConfirm);
        assert!(app.dialog.is_some());
        assert!(!dir.path().join("alpha3").exists());
    }

    #[test]
    fn filtered_operations_exclude_hidden_selections_and_show_names() {
        let dir = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        for name in ["bravo", "charlie"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        let mut app = make_app();
        app.dual_pane = DualPane::new(dir.path().into(), dest.path().into(), PaneSide::Left);
        app.dispatch(Action::MoveDown);
        app.dispatch(Action::ToggleSelect);
        app.dispatch(Action::StartFilter);
        app.dispatch(Action::FilterInput('c'));
        app.dispatch(Action::FilterConfirm);
        app.dispatch(Action::MoveDown);
        app.dispatch(Action::DeleteSelected);
        assert!(
            app.dialog
                .as_ref()
                .and_then(|d| d.operation.as_ref())
                .is_none()
        );
        app.dispatch(Action::DismissDialog);
        app.dispatch(Action::SelectAll);
        for action in [
            Action::CopySelected,
            Action::MoveSelected,
            Action::DeleteSelected,
        ] {
            app.dispatch(action);
            assert_eq!(app.get_operation_sources(), [dir.path().join("charlie")]);
            let crate::components::dialog::DialogKind::Confirm { message, .. } =
                &app.dialog.as_ref().unwrap().kind
            else {
                panic!("expected confirmation")
            };
            assert!(message.contains("charlie") && message.contains("1 hidden"));
            app.dispatch(Action::DismissDialog);
        }
        app.dispatch(Action::StartFilter);
        assert_eq!(app.dual_pane.active_explorer().unwrap().filtered.len(), 2);
        assert_eq!(app.get_operation_sources().len(), 2);
    }

    #[test]
    fn worker_notices_wait_for_the_original_decision() {
        use crate::components::dialog::DialogKind;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keep");
        std::fs::write(&path, "keep").unwrap();
        let mut app = make_app();
        app.dual_pane = DualPane::new(dir.path().into(), dir.path().into(), PaneSide::Left);
        app.dispatch(Action::MoveDown);
        app.dispatch(Action::DeleteSelected);
        app.dispatch(Action::OperationComplete(9, "finished".into()));
        app.dispatch(Action::Error("later".into()));
        assert!(
            matches!(&app.dialog.as_ref().unwrap().operation, Some(PendingOp::Delete(paths)) if paths == std::slice::from_ref(&path))
        );
        app.dispatch(Action::DismissDialog);
        assert!(matches!(&app.dialog.as_ref().unwrap().kind, DialogKind::Info(s) if s=="finished"));
        app.dispatch(Action::DismissDialog);
        assert!(matches!(&app.dialog.as_ref().unwrap().kind, DialogKind::Error(s) if s=="later"));
        assert!(path.exists());
    }

    #[test]
    fn bookmark_panel_cannot_swallow_connection_failure() {
        let mut app = make_app();
        app.connecting_to = Some("host".into());
        app.dispatch(Action::OpenBookmarks);
        app.dispatch(Action::SshConnectionFailed("offline".into()));
        assert!(app.connecting_to.is_none());
        assert!(app.dialog.is_some());
        assert!(app.bookmark_panel.is_some());
    }

    #[tokio::test]
    async fn dismissed_discovery_cannot_reopen_a_panel() {
        let mut app = make_app();
        app.dual_pane.scans = Some(crate::fs::scan::Scans::new(app.action_tx.clone()));
        app.inspect("Test", Vec::new, Action::DrivesReady);
        let late = app.action_rx.recv().await.unwrap();
        app.dispatch(Action::DismissDialog);
        app.dispatch(late);
        assert!(app.drives_panel.is_none() && app.dialog.is_none());
    }

    #[tokio::test]
    async fn cancelled_preflight_never_revives_the_overwrite_question() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file"), "keep").unwrap();
        let mut app = make_app();
        app.dual_pane = DualPane::new(dir.path().into(), dir.path().into(), PaneSide::Left);
        app.dual_pane.scans = Some(crate::fs::scan::Scans::new(app.action_tx.clone()));
        app.dispatch(Action::MoveDown);
        app.dispatch(Action::MoveSelected);
        let late = app.action_rx.recv().await.unwrap();
        app.dispatch(Action::DismissDialog);
        app.dispatch(late);
        assert!(app.dialog.is_none());
        assert_eq!(std::fs::read(dir.path().join("file")).unwrap(), b"keep");
    }

    #[test]
    fn quitting_requests_a_safe_stop_and_waits_for_tasks() {
        let mut app = make_app();
        app.task = Some(TaskState::new("busy"));
        app.dispatch(Action::Quit);
        assert!(!app.should_quit && app.dialog.is_some());
        app.dispatch(Action::DismissDialog);
        let events = app.start_file_operation("Moving", 2, vec![]);
        app.dispatch(Action::Quit);
        assert!(!events.cancel.is_cancelled());
        app.dispatch(Action::ConfirmDialog);
        assert!(events.cancel.is_cancelled());
        assert!(!app.should_quit);
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn status_line(app: &mut App) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..80).map(|x| buffer[(x, 22)].symbol()).collect()
    }

    #[tokio::test]
    async fn status_bar_tracks_concurrent_batches_and_clears_after_success_or_error() {
        let mut app = make_app();
        let work = tempfile::tempdir().unwrap();
        let src = work.path().join("source");
        std::fs::write(&src, "contents").unwrap();
        let pairs = (0..12)
            .map(|i| (src.clone(), work.path().join(format!("out{i}"))))
            .collect();
        app.execute_op(PendingOp::Copy {
            pairs,
            conflicts: Default::default(),
        });
        app.execute_op(PendingOp::Delete(vec![work.path().join("missing")]));
        assert!(status_line(&mut app).contains("Copying 0 of 12 (+1 more)"));
        let mut saw_three = false;
        while !app.file_operations.is_empty() {
            let event = app.action_rx.recv().await.unwrap();
            let third = matches!(event, Action::OperationProgress { done: 3, .. });
            app.dispatch(event);
            if third {
                assert!(status_line(&mut app).contains("Copying 3 of 12"));
                saw_three = true;
            }
        }
        assert!(saw_three);
        assert!(!status_line(&mut app).contains("Copying "));

        app.execute_op(PendingOp::Move {
            conflicts: Default::default(),
            pairs: vec![(src.clone(), work.path().join("moved"))],
        });
        assert!(status_line(&mut app).contains("Moving 0 of 1"));
        while !app.file_operations.is_empty() {
            let event = app.action_rx.recv().await.unwrap();
            app.dispatch(event);
        }
        app.execute_op(PendingOp::Delete(vec![src])); // already moved
        assert!(status_line(&mut app).contains("Deleting 0 of 1"));
        let error = app.action_rx.recv().await.unwrap();
        assert!(matches!(error, Action::OperationError(..)));
        app.dispatch(error);
        assert!(!status_line(&mut app).contains("Deleting"));
    }

    #[tokio::test]
    async fn f5_shows_current_file_bytes_without_counting_the_directory_twice() {
        let source = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        let folder = source.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let data = (0..16 * 1024 * 1024 + 37)
            .map(|i| (i % 251) as u8)
            .collect::<Vec<_>>();
        for name in ["first.bin", "second.bin"] {
            std::fs::write(folder.join(name), &data).unwrap();
        }
        let mut app = make_app();
        app.dual_pane = DualPane::new(source.path().into(), dest.path().into(), PaneSide::Left);
        app.dual_pane.active_explorer_mut().unwrap().cursor = 1;
        app.dispatch(Action::CopySelected);
        app.dispatch(Action::ConfirmDialog);

        let mut completed_files = 0;
        let mut last = None;
        let mut current_name = None;
        let mut saw_partial = false;
        while !app.file_operations.is_empty() {
            let event = app.action_rx.recv().await.unwrap();
            app.dispatch(event.clone());
            match event {
                Action::CopyFileProgress {
                    current: Some(file),
                    ..
                } => {
                    assert_eq!(file.total, data.len() as u64);
                    if let Some(prev) = last {
                        assert!(prev < file.copied && file.copied <= file.total);
                        assert_eq!(current_name.as_ref(), Some(&file.name));
                    } else {
                        assert_eq!(file.copied, 0);
                        current_name = Some(file.name.clone());
                    }
                    let status = status_line(&mut app);
                    assert!(
                        status.contains(&format!(
                            "Copying 0 of 1 | {} / {}  {}",
                            crate::util::format_size(file.copied),
                            crate::util::format_size(file.total),
                            file.name
                        )),
                        "{status}"
                    );
                    saw_partial |= file.copied > 0 && file.copied < file.total;
                    last = Some(file.copied);
                }
                Action::CopyFileProgress { current: None, .. } => {
                    assert_eq!(last.take(), Some(data.len() as u64));
                    assert!(!status_line(&mut app).contains(".bin"));
                    completed_files += 1;
                }
                Action::OperationProgress { done, total, .. } => {
                    assert_eq!((done, total), (1, 1));
                    assert_eq!(completed_files, 2);
                    assert!(status_line(&mut app).contains("Copying 1 of 1"));
                }
                Action::OperationError(_, msg) => panic!("{msg}"),
                _ => {}
            }
        }
        assert!(
            saw_partial,
            "expected an update before the end of a large file"
        );
        assert_eq!(completed_files, 2);
        assert!(!status_line(&mut app).contains("Copying "));
        for name in ["first.bin", "second.bin"] {
            assert!(std::fs::read(dest.path().join("folder").join(name)).unwrap() == data);
        }
    }

    #[tokio::test]
    async fn f5_preserves_a_file_created_after_the_conflict_check() {
        let source = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        std::fs::write(source.path().join("report"), vec![42; 1024 * 1024]).unwrap();
        let mut app = make_app();
        app.dual_pane = DualPane::new(source.path().into(), dest.path().into(), PaneSide::Left);
        app.dual_pane.active_explorer_mut().unwrap().cursor = 1;
        app.dispatch(Action::CopySelected);
        assert!(
            app.dialog
                .as_ref()
                .and_then(|d| d.operation.as_ref())
                .is_some()
        );
        let target = dest.path().join("report");
        std::fs::write(&target, "arrived later").unwrap();
        app.dispatch(Action::ConfirmDialog);
        loop {
            let event = app.action_rx.recv().await.unwrap();
            let failed = matches!(event, Action::OperationError(..));
            assert!(!matches!(event, Action::OperationComplete(..)));
            app.dispatch(event);
            if failed {
                break;
            }
        }
        assert_eq!(std::fs::read_to_string(target).unwrap(), "arrived later");
        assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 1);
        assert!(!status_line(&mut app).contains("Copying "));
    }

    #[test]
    fn destructive_dialogs_only_accept_their_displayed_choices() {
        let mut app = make_app();
        app.dialog = Some(Dialog::confirm("Delete", "Delete these files?"));
        assert!(matches!(app.map_key(key(KeyCode::Char('r'))), Action::Noop));
        app.dialog = Some(Dialog::conflict("Copy", "Target exists"));
        assert!(matches!(app.map_key(key(KeyCode::Enter)), Action::Noop));
        assert!(matches!(
            app.map_key(key(KeyCode::Char('o'))),
            Action::ConflictOverwrite
        ));
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[tokio::test]
    #[ignore = "requires the isolated OpenSSH fixture"]
    async fn upload_refreshes_inactive_remote_pane_without_changing_focus() {
        use crate::components::{dual_pane::PaneContent, remote_explorer::RemoteExplorer};
        let fixture = PathBuf::from(std::env::var_os("CPT_SSH_FIXTURE").unwrap());
        assert_eq!(std::env::home_dir().unwrap(), fixture.join("home"));
        let user = std::env::var("CPT_SSH_USER").unwrap();
        let session = crate::ssh::SshSession::connect("127.0.0.1", 22222, &user, None)
            .await
            .unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::write(source.path().join("pane-upload"), b"upload").unwrap();
        let target = tempfile::tempdir_in(fixture.join("remote")).unwrap();
        let mut app = make_app();
        app.dual_pane = DualPane::new(source.path().into(), target.path().into(), PaneSide::Left);
        app.dual_pane.right = PaneContent::Remote(RemoteExplorer::new(
            Arc::new(tokio::sync::Mutex::new(session)),
            target.path().to_str().unwrap().to_owned(),
            vec![],
            "server:".into(),
        ));
        let remote = app.dual_pane.inactive_remote().unwrap();
        let identity = remote.session.clone();
        remote.generation.set(5);
        app.dispatch(Action::RemoteListingFailed(
            identity.clone(),
            4,
            "late".into(),
        ));
        app.dispatch(Action::RemoteListing {
            id: 3,
            session: identity,
            path: "/stale".into(),
            refresh_only: false,
            entries: vec![],
        });
        assert!(app.dialog.is_none());
        assert_ne!(
            app.dual_pane.inactive_remote().unwrap().current_path,
            "/stale"
        );
        app.dual_pane.active_explorer_mut().unwrap().cursor = 1;
        app.dispatch(Action::CopySelected);
        assert!(matches!(
            app.dialog.as_ref().and_then(|d| d.operation.as_ref()),
            Some(PendingOp::RemoteUpload { .. })
        ));
        app.dispatch(Action::ConfirmDialog);
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            while !app
                .dual_pane
                .inactive_remote()
                .unwrap()
                .entries
                .iter()
                .any(|e| e.name == "pane-upload")
            {
                let action = app.action_rx.recv().await.unwrap();
                app.dispatch(action);
                assert_eq!(app.dual_pane.active, PaneSide::Left);
            }
        })
        .await
        .expect("upload never appeared in the inactive pane");
        assert_eq!(
            std::fs::read(target.path().join("pane-upload")).unwrap(),
            b"upload"
        );
    }

    // ── Normal mode key mapping ───────────────────────────────

    #[test]
    fn f3_maps_to_view_file() {
        let app = make_app();
        assert!(matches!(app.map_key(key(KeyCode::F(3))), Action::ViewFile));
    }

    #[test]
    fn f4_maps_to_create_new() {
        let app = make_app();
        assert!(matches!(app.map_key(key(KeyCode::F(4))), Action::CreateNew));
    }

    #[test]
    fn f7_maps_to_mkdir() {
        let app = make_app();
        assert!(matches!(app.map_key(key(KeyCode::F(7))), Action::MkDir));
    }

    #[test]
    fn q_no_longer_quits() {
        let app = make_app();
        // 'q' now starts command mode (falls through to StartCommand)
        let action = app.map_key(key(KeyCode::Char('q')));
        assert!(!matches!(action, Action::Quit));
    }

    #[test]
    fn ctrl_q_quits() {
        let app = make_app();
        assert!(matches!(app.map_key(ctrl('q')), Action::Quit));
    }

    // ── CreateTypeChoice mode ─────────────────────────────────

    #[test]
    fn create_type_choice_f_creates_file() {
        let mut app = make_app();
        app.input_mode = InputMode::CreateTypeChoice;
        assert!(matches!(
            app.map_key(key(KeyCode::Char('f'))),
            Action::CreateFile
        ));
    }

    #[test]
    fn create_type_choice_uppercase_f_creates_file() {
        let mut app = make_app();
        app.input_mode = InputMode::CreateTypeChoice;
        assert!(matches!(
            app.map_key(key(KeyCode::Char('F'))),
            Action::CreateFile
        ));
    }

    #[test]
    fn create_type_choice_d_creates_dir() {
        let mut app = make_app();
        app.input_mode = InputMode::CreateTypeChoice;
        assert!(matches!(
            app.map_key(key(KeyCode::Char('d'))),
            Action::MkDir
        ));
    }

    #[test]
    fn create_type_choice_uppercase_d_creates_dir() {
        let mut app = make_app();
        app.input_mode = InputMode::CreateTypeChoice;
        assert!(matches!(
            app.map_key(key(KeyCode::Char('D'))),
            Action::MkDir
        ));
    }

    #[test]
    fn create_type_choice_esc_cancels() {
        let mut app = make_app();
        app.input_mode = InputMode::CreateTypeChoice;
        assert!(matches!(
            app.map_key(key(KeyCode::Esc)),
            Action::InputCancel
        ));
    }

    #[test]
    fn create_type_choice_other_keys_noop() {
        let mut app = make_app();
        app.input_mode = InputMode::CreateTypeChoice;
        assert!(matches!(app.map_key(key(KeyCode::Enter)), Action::Noop));
        assert!(matches!(app.map_key(key(KeyCode::Char('x'))), Action::Noop));
    }

    // ── Dispatch: CreateNew sets CreateTypeChoice mode ────────

    #[test]
    fn dispatch_create_new_enters_choice_mode() {
        let mut app = make_app();
        app.dispatch(Action::CreateNew);
        assert!(matches!(app.input_mode, InputMode::CreateTypeChoice));
    }

    #[test]
    fn dispatch_input_cancel_from_choice_returns_normal() {
        let mut app = make_app();
        app.input_mode = InputMode::CreateTypeChoice;
        app.dispatch(Action::InputCancel);
        assert!(matches!(app.input_mode, InputMode::Normal));
    }

    // ── Bookmark panel ────────────────────────────────────────

    #[test]
    fn ctrl_b_maps_to_open_bookmarks() {
        let app = make_app();
        assert!(matches!(app.map_key(ctrl('b')), Action::OpenBookmarks));
    }

    #[test]
    fn open_bookmarks_shows_panel() {
        let mut app = make_app();
        app.dispatch(Action::OpenBookmarks);
        assert!(app.bookmark_panel.is_some());
    }

    #[test]
    fn bookmark_close_hides_panel() {
        let mut app = make_app();
        app.dispatch(Action::OpenBookmarks);
        app.dispatch(Action::BookmarkClose);
        assert!(app.bookmark_panel.is_none());
    }

    #[test]
    fn bookmark_panel_intercepts_up_down() {
        let mut app = make_app();
        // Add a couple of bookmarks so we can navigate.
        app.bookmarks.entries.push(crate::bookmarks::BookmarkEntry {
            name: "a".to_string(),
            path: std::path::PathBuf::from("."),
        });
        app.bookmarks.entries.push(crate::bookmarks::BookmarkEntry {
            name: "b".to_string(),
            path: std::path::PathBuf::from("."),
        });
        app.dispatch(Action::OpenBookmarks);
        let panel = app.bookmark_panel.as_ref().unwrap();
        assert_eq!(panel.cursor, 0);
        app.dispatch(Action::MoveDown);
        let panel = app.bookmark_panel.as_ref().unwrap();
        assert_eq!(panel.cursor, 1);
        app.dispatch(Action::MoveUp);
        let panel = app.bookmark_panel.as_ref().unwrap();
        assert_eq!(panel.cursor, 0);
    }

    #[test]
    fn bookmark_add_starts_naming_with_default_folder_name() {
        let mut app = make_app();
        app.dispatch(Action::OpenBookmarks);
        app.dispatch(Action::BookmarkAdd);
        let panel = app.bookmark_panel.as_ref().unwrap();
        // naming should be Some - default name is last segment of current dir
        assert!(panel.naming.is_some());
    }

    #[test]
    fn bookmark_naming_confirm_adds_entry() {
        let mut app = make_app();
        let initial_count = app.bookmarks.entries.len();
        app.dispatch(Action::OpenBookmarks);
        app.dispatch(Action::BookmarkAdd);
        // Confirm with the pre-filled default name.
        app.dispatch(Action::InputConfirm);
        assert!(app.bookmark_panel.as_ref().unwrap().naming.is_none());
        // An entry should have been added.
        assert!(app.bookmarks.entries.len() > initial_count);
    }

    #[test]
    fn bookmark_naming_cancel_discards_input() {
        let mut app = make_app();
        app.dispatch(Action::OpenBookmarks);
        app.dispatch(Action::BookmarkAdd);
        let initial_count = app.bookmarks.entries.len();
        app.dispatch(Action::InputChar('x'));
        app.dispatch(Action::InputCancel);
        assert!(app.bookmark_panel.as_ref().unwrap().naming.is_none());
        assert_eq!(app.bookmarks.entries.len(), initial_count);
    }

    #[test]
    fn bookmark_remove_deletes_entry() {
        let mut app = make_app();
        app.bookmarks.entries.push(crate::bookmarks::BookmarkEntry {
            name: "tmp".to_string(),
            path: std::path::PathBuf::from("."),
        });
        app.dispatch(Action::OpenBookmarks);
        let initial_count = app.bookmarks.entries.len();
        app.dispatch(Action::BookmarkRemove);
        assert_eq!(app.bookmarks.entries.len(), initial_count - 1);
    }

    #[test]
    fn bookmark_panel_key_esc_closes() {
        let mut app = make_app();
        app.dispatch(Action::OpenBookmarks);
        // Esc maps to BookmarkClose when panel is open
        let action = app.map_key(key(KeyCode::Esc));
        assert!(matches!(action, Action::BookmarkClose));
    }

    #[test]
    fn bookmark_panel_naming_key_enter_maps_to_confirm() {
        let mut app = make_app();
        app.dispatch(Action::OpenBookmarks);
        app.dispatch(Action::BookmarkAdd);
        // When naming is active, Enter maps to InputConfirm
        let action = app.map_key(key(KeyCode::Enter));
        assert!(matches!(action, Action::InputConfirm));
    }

    // ── UnpackChoice mode ─────────────────────────────────────

    #[test]
    fn unpack_choice_e_maps_to_unpack_archive() {
        let mut app = make_app();
        app.input_mode = InputMode::UnpackChoice {
            archive: PathBuf::from("/test/archive.zip"),
        };
        assert!(matches!(
            app.map_key(key(KeyCode::Char('e'))),
            Action::UnpackArchive
        ));
    }

    #[test]
    fn unpack_choice_enter_maps_to_unpack_archive() {
        let mut app = make_app();
        app.input_mode = InputMode::UnpackChoice {
            archive: PathBuf::from("/test/archive.zip"),
        };
        assert!(matches!(
            app.map_key(key(KeyCode::Enter)),
            Action::UnpackArchive
        ));
    }

    #[test]
    fn unpack_choice_f_maps_to_unpack_archive_to() {
        let mut app = make_app();
        app.input_mode = InputMode::UnpackChoice {
            archive: PathBuf::from("/test/archive.zip"),
        };
        assert!(matches!(
            app.map_key(key(KeyCode::Char('f'))),
            Action::UnpackArchiveTo { .. }
        ));
    }

    #[test]
    fn unpack_choice_c_maps_to_unpack_archive_to() {
        let mut app = make_app();
        app.input_mode = InputMode::UnpackChoice {
            archive: PathBuf::from("/test/archive.zip"),
        };
        assert!(matches!(
            app.map_key(key(KeyCode::Char('c'))),
            Action::UnpackArchiveTo { .. }
        ));
    }

    #[test]
    fn unpack_choice_esc_cancels() {
        let mut app = make_app();
        app.input_mode = InputMode::UnpackChoice {
            archive: PathBuf::from("/test/archive.zip"),
        };
        assert!(matches!(
            app.map_key(key(KeyCode::Esc)),
            Action::InputCancel
        ));
    }

    #[test]
    fn unpack_choice_other_keys_noop() {
        let mut app = make_app();
        app.input_mode = InputMode::UnpackChoice {
            archive: PathBuf::from("/test/archive.zip"),
        };
        assert!(matches!(app.map_key(key(KeyCode::Char('x'))), Action::Noop));
    }

    #[test]
    fn unpack_custom_path_input_char() {
        let mut app = make_app();
        app.input_mode = InputMode::UnpackCustomPath {
            archive: PathBuf::from("/test/archive.zip"),
            text: String::new(),
        };
        assert!(matches!(
            app.map_key(key(KeyCode::Char('a'))),
            Action::InputChar('a')
        ));
    }

    #[test]
    fn unpack_custom_path_enter_confirms() {
        let mut app = make_app();
        app.input_mode = InputMode::UnpackCustomPath {
            archive: PathBuf::from("/test/archive.zip"),
            text: String::new(),
        };
        assert!(matches!(
            app.map_key(key(KeyCode::Enter)),
            Action::InputConfirm
        ));
    }

    // ── parse_ssh_command ─────────────────────────────────────

    #[test]
    fn ssh_command_host_only() {
        let (user, host, path) = parse_ssh_command("ssh 198.51.100.1").unwrap();
        assert_eq!(host, "198.51.100.1");
        assert_eq!(path, "/");
        assert!(!user.is_empty());
    }

    #[test]
    fn ssh_command_user_at_host() {
        let (user, host, path) = parse_ssh_command("ssh alice@198.51.100.1").unwrap();
        assert_eq!(user, "alice");
        assert_eq!(host, "198.51.100.1");
        assert_eq!(path, "/");
    }

    #[test]
    fn ssh_command_user_at_host_with_path() {
        let (user, host, path) = parse_ssh_command("ssh alice@198.51.100.1:/home/alice").unwrap();
        assert_eq!(user, "alice");
        assert_eq!(host, "198.51.100.1");
        assert_eq!(path, "/home/alice");
    }

    #[test]
    fn ssh_command_host_with_path_no_user() {
        let (user, host, path) = parse_ssh_command("ssh 198.51.100.1:/srv").unwrap();
        assert_eq!(host, "198.51.100.1");
        assert_eq!(path, "/srv");
        assert!(!user.is_empty());
    }

    #[test]
    fn ssh_command_empty_path_after_colon_defaults_to_root() {
        let (_, _, path) = parse_ssh_command("ssh alice@host:").unwrap();
        assert_eq!(path, "/");
    }

    #[test]
    fn ssh_command_returns_none_for_non_ssh() {
        assert!(parse_ssh_command("cd /tmp").is_none());
        assert!(parse_ssh_command("ls -la").is_none());
        assert!(parse_ssh_command("ssh").is_none());
        assert!(parse_ssh_command("ssh ").is_none());
    }

    #[test]
    fn ctrl_o_maps_to_ssh_connect() {
        let app = make_app();
        assert!(matches!(app.map_key(ctrl('o')), Action::SshConnect));
    }

    #[test]
    fn dispatch_ssh_connect_opens_dialog() {
        let mut app = make_app();
        app.dispatch(Action::SshConnect);
        assert!(matches!(app.input_mode, InputMode::SshConnect(_)));
    }

    // ── Drives panel ──────────────────────────────────────────

    #[test]
    fn alt_f1_maps_to_open_drives_for_left() {
        let app = make_app();
        let action = app.map_key(KeyEvent::new(KeyCode::F(1), KeyModifiers::ALT));
        assert!(matches!(
            action,
            Action::OpenDrives {
                for_side: Some(PaneSide::Left)
            }
        ));
    }

    #[test]
    fn alt_f2_maps_to_open_drives_for_right() {
        let app = make_app();
        let action = app.map_key(KeyEvent::new(KeyCode::F(2), KeyModifiers::ALT));
        assert!(matches!(
            action,
            Action::OpenDrives {
                for_side: Some(PaneSide::Right)
            }
        ));
    }

    #[test]
    fn ctrl_backslash_maps_to_open_drives_active() {
        let app = make_app();
        let action = app.map_key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL));
        assert!(matches!(action, Action::OpenDrives { for_side: None }));
    }

    #[test]
    fn open_drives_focuses_requested_side_and_shows_panel() {
        let mut app = make_app();
        app.dual_pane.active = PaneSide::Left;
        app.dispatch(Action::OpenDrives {
            for_side: Some(PaneSide::Right),
        });
        assert!(app.drives_panel.is_some());
        assert_eq!(app.dual_pane.active, PaneSide::Right);
    }

    #[test]
    fn drive_close_hides_panel() {
        let mut app = make_app();
        app.dispatch(Action::OpenDrives { for_side: None });
        app.dispatch(Action::DriveClose);
        assert!(app.drives_panel.is_none());
    }

    #[test]
    fn drives_panel_intercepts_up_down() {
        let mut app = make_app();
        app.dispatch(Action::OpenDrives { for_side: None });
        // Inject a couple of fake drives so navigation has something to move over.
        let panel = app.drives_panel.as_mut().unwrap();
        panel.drives.push(crate::fs::drives::DriveEntry {
            label: "X".to_string(),
            path: std::path::PathBuf::from("/x"),
            kind: crate::fs::drives::DriveKind::Mount,
        });
        panel.drives.push(crate::fs::drives::DriveEntry {
            label: "Y".to_string(),
            path: std::path::PathBuf::from("/y"),
            kind: crate::fs::drives::DriveKind::Mount,
        });
        panel.cursor = 0;
        let start = panel.cursor;
        app.dispatch(Action::MoveDown);
        let panel = app.drives_panel.as_ref().unwrap();
        assert_eq!(panel.cursor, start + 1);
        app.dispatch(Action::MoveUp);
        let panel = app.drives_panel.as_ref().unwrap();
        assert_eq!(panel.cursor, start);
    }
}
