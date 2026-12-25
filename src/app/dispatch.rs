use std::path::PathBuf;

use crate::action::Action;
use crate::components::bookmark_panel::BookmarkPanel;
use crate::components::dialog::Dialog;
use crate::components::theme_editor::ThemeEditor;

use super::{App, ContextMenuItem, ContextMenuState, InputMode, PendingOp};

impl App {
    pub(super) fn inspect<T: Send + 'static>(
        &mut self,
        message: &str,
        work: impl FnOnce() -> T + Send + 'static,
        reply: impl FnOnce(u64, Result<T, String>) -> Action + Send + 'static,
    ) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        if let Some(scans) = &self.dual_pane.scans {
            let task = scans.submit(work, move |result| reply(id, result));
            self.inspection = Some((id, task));
            self.dialog = Some(Dialog::info(format!("{message}... Esc cancels")));
        } else {
            self.dispatch(reply(0, Ok(work())));
        }
    }

    pub(super) fn accept_inspection(&mut self, id: u64) -> bool {
        if id == 0 && self.dual_pane.scans.is_none() {
            return true;
        }
        if self
            .inspection
            .as_ref()
            .is_some_and(|(current, _)| *current == id)
        {
            self.inspection = None;
            self.dialog = None;
            return true;
        }
        false
    }

    pub(super) fn dispatch(&mut self, action: Action) {
        self.route(action);
        if self.dialog.is_none() {
            self.dialog = self.notices.pop_front();
        }
    }

    pub(super) fn notify(&mut self, dialog: Dialog) {
        if self.dialog.is_some() {
            self.notices.push_back(dialog);
        } else {
            self.dialog = Some(dialog);
        }
    }

    fn route(&mut self, action: Action) {
        // Task stream actions are processed regardless of any modal state so that
        // background output keeps flowing while theme editor or dialogs are open.
        if let Action::TransferReady(id, result) = action {
            if self.accept_inspection(id) {
                match result {
                    Ok(plan) => self.show_transfer(*plan),
                    Err(e) => self.notify(Dialog::error(e)),
                }
            }
            return;
        }
        if let Action::DrivesReady(id, result) = action {
            if self.accept_inspection(id) {
                match result {
                    Ok(drives) => {
                        self.drives_panel =
                            Some(crate::components::drives_panel::DrivesPanel::new(drives))
                    }
                    Err(e) => self.notify(Dialog::error(e)),
                }
            }
            return;
        }
        if let Action::LocalListing {
            side,
            id,
            dir,
            result,
        } = action
        {
            use crate::{components::dual_pane::PaneContent, config::PaneSide};
            let pane = match side {
                PaneSide::Left => &mut self.dual_pane.left,
                PaneSide::Right => &mut self.dual_pane.right,
            };
            if let PaneContent::Explorer(e) = pane
                && let Some(message) = e.receive(id, dir, result)
            {
                self.notify(Dialog::error(message));
            }
            return;
        }
        if let Action::ProgressReady(id, slot) = action {
            let update = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let (Some(value), Some(op)) = (update, self.file_operations.get_mut(&id)) {
                if let Some((done, total)) = value.counts {
                    op.done = done;
                    op.total = total;
                }
                if let Some(bytes) = value.bytes {
                    op.current = bytes;
                }
            }
            return;
        }
        if let Action::TaskLine(line) = action {
            if let Some(ref mut task) = self.task {
                task.push_line(line);
            }
            return;
        }
        if let Action::TaskComplete(code) = action {
            log::debug!("task complete: exit code {}", code);
            if let Some(ref mut task) = self.task {
                task.finish(code);
            }

            self.dual_pane.refresh_both();
            return;
        }
        if let Action::Extracted(paths) = action {
            self.route(Action::TaskComplete(0));
            self.dual_pane.mark_new_files(&paths);
            return;
        }
        if let Action::TaskError(ref msg) = action {
            log::debug!("task failed");
            if let Some(ref mut task) = self.task {
                task.push_line(format!("error: {}", msg));
                task.finish(-1);
            } else {
                self.notify(Dialog::error(msg));
            }
            return;
        }

        if let Action::SshReply { id, side, result } = action {
            if self
                .connection
                .as_ref()
                .is_none_or(|(current, _)| *current != id)
            {
                return;
            }
            self.cancel_connection();
            if matches!(
                *result,
                Action::SshPasswordRequired { .. } | Action::SshSessionExpired { .. }
            ) {
                if !matches!(
                    self.input_mode,
                    InputMode::Normal | InputMode::SshConnect(_)
                ) || self.dual_pane.active != side
                {
                    self.notify(Dialog::info(
                        "SSH needs authentication. Reconnect from the originating pane."
                            .to_string(),
                    ));
                    return;
                }
                self.dispatch_ssh(*result);
                if let InputMode::SshConnect(state) = &mut self.input_mode {
                    state.side = Some(side);
                }
            } else {
                self.dispatch_ssh(*result);
            }
            return;
        }
        if matches!(
            &action,
            Action::RemoteOpFinished { .. }
                | Action::SshConnected { .. }
                | Action::SshConnectionFailed(..)
                | Action::SshPasswordRequired { .. }
                | Action::SshSessionExpired { .. }
                | Action::RemoteViewReady { .. }
                | Action::RemoteListing { .. }
                | Action::RemoteListingFailed(..)
        ) {
            self.dispatch_ssh(action);
            return;
        }
        if matches!(
            &action,
            Action::OperationProgress { .. }
                | Action::CopyFileProgress { .. }
                | Action::OperationComplete(..)
                | Action::OperationError(..)
                | Action::DownloadFinished(_)
        ) {
            self.dispatch_fs(action);
            return;
        }
        if let Action::Error(msg) = action {
            self.notify(Dialog::error(msg));
            return;
        }
        if self.bookmark_panel.is_some() {
            let mut bp = self.bookmark_panel.take().unwrap();
            let (handled, keep) = self.dispatch_bookmark_panel(&mut bp, action.clone());
            if keep {
                self.bookmark_panel = Some(bp);
            }
            if handled {
                return;
            }
        }

        if self.drives_panel.is_some() {
            let mut dp = self.drives_panel.take().unwrap();
            let (handled, keep) = self.dispatch_drives_panel(&mut dp, action.clone());
            if keep {
                self.drives_panel = Some(dp);
            }
            if handled {
                return;
            }
        }

        if self.theme_editor.is_some() {
            let mut te = self.theme_editor.take().unwrap();
            let handled = self.dispatch_theme_editor(&mut te, action.clone());
            // Restore the editor unless it was closed (ThemeEditorClose sets self.theme_editor = None,
            // which is already None since we took it; we simply don't put it back).
            if !matches!(action, Action::ThemeEditorClose) {
                self.theme_editor = Some(te);
            }
            if handled {
                return;
            }
        }

        // Context menu navigation - must absorb Tick/Noop/Resize to stay open
        if self.dialog.is_none()
            && let InputMode::ContextMenu(ref mut state) = self.input_mode
        {
            match action {
                Action::Tick | Action::Noop | Action::Resize(_, _) => {
                    return;
                }
                Action::MoveUp => {
                    if state.cursor > 0 {
                        state.cursor -= 1;
                    }
                    return;
                }
                Action::MoveDown => {
                    if state.cursor + 1 < state.items.len() {
                        state.cursor += 1;
                    }
                    return;
                }
                Action::DismissDialog => {
                    self.input_mode = InputMode::Normal;
                    return;
                }
                // Any selected action - close menu and dispatch
                other => {
                    self.input_mode = InputMode::Normal;
                    return self.dispatch(other);
                }
            }
        }

        // Confirm filter when navigating with arrow keys
        if matches!(self.input_mode, InputMode::Filter(_))
            && matches!(action, Action::MoveUp | Action::MoveDown)
        {
            self.input_mode = InputMode::Normal;
        }

        if self.dispatch_fs(action.clone()) {
            return;
        }

        if self.dispatch_ssh(action.clone()) {
            return;
        }

        match action {
            Action::Quit => {
                use crate::components::dual_pane::PaneContent;
                use crate::config::PaneSide;
                let modified = [
                    (PaneSide::Left, &self.dual_pane.left),
                    (PaneSide::Right, &self.dual_pane.right),
                ]
                .into_iter()
                .find_map(|(side, pane)| {
                    matches!(pane, PaneContent::Editor(e) if e.modified).then_some(side)
                });
                if let Some(side) = modified {
                    self.dual_pane.active = side;
                    self.dispatch(Action::CloseEditor);
                    return;
                }
                self.jobs.retain(|task| !task.is_finished());
                if !self.file_operations.is_empty() {
                    self.dialog=Some(Dialog::confirm("File operations running","Stop after the current top-level item in each local job? Completed changes stay in place. Remote jobs and commands continue. Quit again when finished.").with_operation(PendingOp::StopLocalJobs));
                    return;
                }
                if !self.jobs.is_empty() || self.task.as_ref().is_some_and(|t| t.running) {
                    self.notify(Dialog::info(
                        "A task or transfer is still running. Quit again after it finishes.",
                    ));
                    return;
                }
                self.cancel_connection();
                self.save_session();
                self.should_quit = true;
            }
            Action::Noop | Action::Tick => {}
            Action::Resize(_, _) => {}
            Action::OpenBookmarks => {
                self.bookmark_panel = Some(BookmarkPanel::new(0));
            }
            Action::OpenDrives { for_side } => {
                if let Some(side) = for_side {
                    self.dual_pane.active = side;
                }
                self.inspect(
                    "Reading drives",
                    crate::fs::drives::list_drives,
                    Action::DrivesReady,
                );
            }
            Action::DriveNavigate | Action::DriveClose => {}
            Action::OpenThemeEditor => {
                self.theme_editor = Some(ThemeEditor::new());
            }
            Action::DismissDialog => {
                if let Some((_, task)) = self.inspection.take() {
                    task.abort();
                }
                self.dialog = None;
            }
            Action::DialogScrollUp => {
                if let Some(ref mut dialog) = self.dialog {
                    dialog.scroll_up();
                }
            }
            Action::DialogScrollDown => {
                if let Some(ref mut dialog) = self.dialog {
                    dialog.scroll_down();
                }
            }
            Action::ConfirmDialog => {
                if let Some(op) = self.dialog.take().and_then(|d| d.operation) {
                    match op {
                        PendingOp::CloseEditor => {
                            // Save then close
                            let result = self
                                .dual_pane
                                .active_editor_mut()
                                .map(|e| e.save())
                                .unwrap_or(Ok(()));
                            if let Err(msg) = result {
                                self.dialog = Some(Dialog::error(msg));
                                return;
                            }
                            self.dual_pane.close_editor_in_active();
                        }
                        other => self.execute_op(other),
                    }
                }
                self.dialog = None;
            }
            Action::OpenFile => {
                if let Some(entry) = self
                    .dual_pane
                    .active_explorer()
                    .and_then(|e| e.current_entry())
                    && !entry.is_dir
                    && let Err(msg) = crate::fs::open::open_file(&entry.path)
                {
                    self.dialog = Some(Dialog::error(msg));
                }
            }
            Action::OpenEditor { path } => {
                if let Err(msg) = self.dual_pane.open_editor_in_active(path) {
                    self.dialog = Some(Dialog::error(msg));
                }
            }
            Action::OpenAsText => {
                if let Some(entry) = self
                    .dual_pane
                    .active_explorer()
                    .and_then(|e| e.current_entry())
                    && !entry.is_dir
                {
                    let path = entry.path.clone();
                    if let Err(msg) = self.dual_pane.open_editor_in_active(path) {
                        self.dialog = Some(Dialog::error(msg));
                    }
                }
            }
            Action::OpenWithDefault => {
                if let Some(entry) = self
                    .dual_pane
                    .active_explorer()
                    .and_then(|e| e.current_entry())
                    && !entry.is_dir
                    && let Err(msg) = crate::fs::open::open_file(&entry.path)
                {
                    self.dialog = Some(Dialog::error(msg));
                }
            }
            Action::OpenContextMenu => {
                if let Some(entry) = self
                    .dual_pane
                    .active_explorer()
                    .and_then(|e| e.current_entry())
                {
                    let is_dir = entry.is_dir;
                    let is_archive = !is_dir && crate::util::is_archive(&entry.name);
                    let mut items = Vec::new();

                    if !is_dir {
                        items.push(ContextMenuItem {
                            label: "Open with OS default".to_string(),
                            action: Action::OpenWithDefault,
                        });
                    }
                    if !is_dir {
                        items.push(ContextMenuItem {
                            label: "Open as text in editor".to_string(),
                            action: Action::OpenAsText,
                        });
                    }
                    if is_archive {
                        items.push(ContextMenuItem {
                            label: "Unpack archive".to_string(),
                            action: Action::UnpackArchive,
                        });
                    }

                    if !items.is_empty() {
                        self.input_mode =
                            InputMode::ContextMenu(ContextMenuState { items, cursor: 0 });
                    }
                }
            }
            Action::CloseEditor => {
                let modified = self
                    .dual_pane
                    .active_editor()
                    .map(|e| e.modified)
                    .unwrap_or(false);
                if modified {
                    let op = PendingOp::CloseEditor;
                    self.dialog = Some(
                        Dialog::close_editor_confirm("Close editor", "File has unsaved changes.")
                            .with_operation(op),
                    );
                } else {
                    self.dual_pane.close_editor_in_active();
                }
            }
            Action::RecoverEditor => {
                if let Some(editor) = self.dual_pane.active_editor() {
                    self.notify(match editor.recovery_copy() {
                        Ok(path) => Dialog::info(format!(
                            "Recovery copy saved at {}. The original buffer remains open.",
                            path.display()
                        )),
                        Err(e) => Dialog::error(format!("Could not write recovery copy: {e}")),
                    });
                }
            }
            Action::SaveEditor => {
                let result = self
                    .dual_pane
                    .active_editor_mut()
                    .map(|e| e.save())
                    .unwrap_or(Ok(()));
                if let Err(msg) = result {
                    self.dialog = Some(Dialog::error(msg));
                }
            }
            Action::SaveAndCloseEditor => {
                let result = self
                    .dual_pane
                    .active_editor_mut()
                    .map(|e| e.save())
                    .unwrap_or(Ok(()));
                match result {
                    Ok(()) => self.dual_pane.close_editor_in_active(),
                    Err(msg) => self.dialog = Some(Dialog::error(msg)),
                }
            }
            Action::DiscardAndCloseEditor => {
                if matches!(
                    self.dialog.as_ref().and_then(|d| d.operation.as_ref()),
                    Some(PendingOp::CloseEditor)
                ) {
                    self.dialog = None;
                    self.dual_pane.close_editor_in_active();
                }
            }
            Action::ToggleEditorFullscreen => {
                if self.dual_pane.active_editor().is_some() {
                    self.dual_pane.editor_fullscreen = !self.dual_pane.editor_fullscreen;
                }
            }
            Action::EditorKeyInput(key) => {
                if let Some(inner_action) = self.dual_pane.handle_editor_key(key) {
                    self.dispatch(inner_action);
                }
            }
            Action::ViewFile => {
                if self.dual_pane.active_remote().is_some() {
                    self.dispatch(Action::RemoteViewFile);
                } else if let Some(entry) = self
                    .dual_pane
                    .active_explorer()
                    .and_then(|e| e.current_entry())
                    && !entry.is_dir
                {
                    self.pending_view_file = Some(entry.path.clone());
                }
            }
            Action::StartFilter => {
                self.input_mode = InputMode::Filter(String::new());
                self.dual_pane.handle_action(&Action::StartFilter);
            }
            Action::FilterInput(ch) => {
                if let InputMode::Filter(ref mut text) = self.input_mode {
                    text.push(ch);
                }
                self.dual_pane.handle_action(&Action::FilterInput(ch));
            }
            Action::FilterBackspace => {
                if let InputMode::Filter(ref mut text) = self.input_mode {
                    text.pop();
                }
                self.dual_pane.handle_action(&Action::FilterBackspace);
            }
            Action::FilterConfirm => {
                self.input_mode = InputMode::Normal;
            }
            Action::FilterCancel => {
                self.input_mode = InputMode::Normal;
                self.dual_pane.handle_action(&Action::FilterCancel);
            }
            Action::InputChar(ch) => match self.input_mode {
                InputMode::Rename { ref mut text, .. }
                | InputMode::MkDir(ref mut text)
                | InputMode::CreateFile(ref mut text)
                | InputMode::Command(ref mut text)
                | InputMode::UnpackCustomPath { ref mut text, .. } => {
                    text.push(ch);
                }
                InputMode::SshConnect(ref mut state) => {
                    state.fields[state.active_field].push(ch);
                }
                _ => {}
            },
            Action::InputBackspace => match self.input_mode {
                InputMode::Rename { ref mut text, .. }
                | InputMode::MkDir(ref mut text)
                | InputMode::CreateFile(ref mut text)
                | InputMode::Command(ref mut text)
                | InputMode::UnpackCustomPath { ref mut text, .. } => {
                    text.pop();
                }
                InputMode::SshConnect(ref mut state) => {
                    state.fields[state.active_field].pop();
                }
                _ => {}
            },
            Action::InputConfirm => {
                match self.input_mode.clone() {
                    InputMode::Rename { side, source, text } => {
                        if self.dual_pane.active == side {
                            self.do_rename(source, &text);
                        } else {
                            self.dialog =
                                Some(Dialog::error("Rename cancelled because the pane changed"));
                        }
                        self.input_mode = InputMode::Normal;
                    }
                    InputMode::MkDir(name) => {
                        self.do_mkdir(&name);
                        self.input_mode = InputMode::Normal;
                    }
                    InputMode::CreateFile(name) => {
                        self.do_create_file(&name);
                        self.input_mode = InputMode::Normal;
                    }
                    InputMode::Command(cmd) => {
                        // do_command sets input_mode itself (Normal or TaskOutput)
                        self.do_command(&cmd);
                    }
                    InputMode::UnpackCustomPath { archive, text } => {
                        let dest = PathBuf::from(text.trim());
                        if dest.as_os_str().is_empty() {
                            self.input_mode = InputMode::Normal;
                        } else {
                            self.do_unpack(&archive, &dest);
                        }
                    }
                    _ => {}
                }
            }
            Action::StartCommand(ch) => {
                if self.task.as_ref().map(|t| t.running).unwrap_or(false) {
                    // Task running - restore window so user can see it
                    self.input_mode = InputMode::TaskOutput;
                } else {
                    self.input_mode = InputMode::Command(String::from(ch));
                }
            }
            Action::InputCancel => {
                if matches!(
                    self.input_mode,
                    InputMode::Normal | InputMode::SshConnect(_)
                ) {
                    self.cancel_connection();
                }
                self.input_mode = InputMode::Normal;
            }
            Action::TaskMinimize => {
                // Esc/Ctrl+Z from task window - always minimize to Normal
                if self.task.is_some() {
                    self.input_mode = InputMode::Normal;
                }
            }
            Action::TaskRestore => {
                // Ctrl+Z from Normal mode - restore task window
                if self.task.is_some() {
                    self.input_mode = InputMode::TaskOutput;
                }
            }
            Action::TaskDismiss => {
                // Esc/Enter from task window
                if let Some(ref task) = self.task {
                    if task.running {
                        // Still running: minimize instead of close
                        self.input_mode = InputMode::Normal;
                    } else {
                        self.task = None;
                        self.input_mode = InputMode::Normal;
                    }
                }
            }
            Action::TaskScrollUp => {
                if let Some(ref mut task) = self.task {
                    task.scroll_up();
                }
            }
            Action::TaskScrollDown => {
                if let Some(ref mut task) = self.task {
                    task.scroll_down();
                }
            }
            // TaskLine/Complete/Error handled early above; these are unreachable
            Action::TaskLine(_) | Action::TaskComplete(_) | Action::TaskError(_) => {}
            Action::ShowHelp => {
                self.dialog = Some(Dialog::info(
                    "(Up/Down to scroll this help)\n\
                     \n\
                     Usage: cpt [left-path] [right-path] [--debug]\n\
                     \n\
                     Shortcuts:\n\
                     Up/Down - navigate\n\
                     Home/End - top/bottom\n\
                     PgUp/PgDn - page scroll\n\
                     Enter - open dir / edit text file / unpack archive\n\
                     Shift+Enter - open with OS default app\n\
                     Ctrl+Enter - context menu (open as...)\n\
                     F3 - view in pager\n\
                     Backspace - parent dir\n\
                     Tab - switch pane\n\
                     Space/Insert - toggle select\n\
                     Ctrl+A - select/deselect all\n\
                     F1 - this help\n\
                     F2 - rename\n\
                     F4 - create new file or directory\n\
                     F5 - copy to other pane\n\
                     F6 - move to other pane\n\
                     F8/Del - delete\n\
                     Ctrl+B - bookmarks\n\
                     Alt+F1 - drives panel (left pane)\n\
                     Alt+F2 - drives panel (right pane)\n\
                     Ctrl+\\ - drives panel (active pane)\n\
                     Ctrl+F - quick filter\n\
                     Ctrl+O - SSH connect (remote browsing)\n\
                     Ctrl+O on remote pane - disconnect\n\
                     Ctrl+T - theme editor\n\
                     Ctrl+R - refresh\n\
                     Ctrl+Q - quit\n\
                     \n\
                     In editor (Enter on file to open):\n\
                     Ctrl+S - save\n\
                     Ctrl+Q or Esc - close editor\n\
                     Tab - switch to other pane\n\
                     Ctrl+I - insert tab character\n\
                     \n\
                     Archive extraction:\n\
                     Enter on archive shows extraction options:\n\
                     [E] extract here, [F] create folder, [C] custom path\n\
                     \n\
                     New files (copied, moved, extracted) are highlighted\n\
                     until focused with cursor or app restart.\n\
                     \n\
                     Debug mode:\n\
                     --debug flag enables diagnostic logging to file.\n\
                     Log location: %APPDATA%/cpt/cpt.log (Windows)\n\
                                   ~/.config/cpt/cpt.log (Linux/macOS)\n\
                     \n\
                     Type any character for command line (cd, shell commands)",
                ));
            }
            Action::Error(msg) => {
                self.dialog = Some(Dialog::error(msg));
            }
            // Bookmark panel actions without panel open are no-ops
            Action::BookmarkNavigate
            | Action::BookmarkAdd
            | Action::BookmarkRemove
            | Action::BookmarkClose => {}
            // Theme editor actions without editor open are no-ops
            Action::ThemeEditorClose
            | Action::ThemeEditorCycleBase
            | Action::ThemeEditorSave
            | Action::ThemeEditorSaveAs
            | Action::ThemeEditorOpenFile
            | Action::ThemeEditorDelete
            | Action::ThemeEditorOpenPicker
            | Action::ThemeEditorPickerLeft
            | Action::ThemeEditorPickerRight => {}
            other => {
                if let Some(follow_up) = self.dual_pane.handle_action(&other) {
                    self.dispatch(follow_up);
                }
            }
        }
    }
}
