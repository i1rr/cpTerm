use std::path::{Path, PathBuf};

use crate::action::Action;
use crate::components::dialog::Dialog;
use crate::fs::ops;

use super::{App, InputMode, PendingOp, RenameSource};

impl App {
    fn start_file_operation(
        &mut self,
        verb: &'static str,
        total: usize,
        new_files: Vec<PathBuf>,
    ) -> ops::OperationEvents {
        let events = ops::OperationEvents::from(self.action_tx.clone());
        self.file_operations.insert(
            events.id,
            super::FileProgress {
                verb,
                done: 0,
                total: total as u64,
                current: None,
                new_files,
            },
        );
        events
    }

    fn copy_files(
        &mut self,
        pairs: Vec<(PathBuf, PathBuf)>,
        overwrites: std::collections::HashSet<PathBuf>,
    ) {
        let events = self.start_file_operation(
            "Copying",
            pairs.len(),
            pairs.iter().map(|(_, t)| t.clone()).collect(),
        );
        tokio::spawn(ops::copy_entries_with_overwrites(pairs, overwrites, events));
    }

    pub(super) fn execute_op(&mut self, op: PendingOp) {
        let tx = self.action_tx.clone();
        match op {
            PendingOp::Copy { pairs, .. } => {
                self.copy_files(pairs, Default::default());
            }
            PendingOp::Move { pairs, conflicts } => {
                let events = self.start_file_operation(
                    "Moving",
                    pairs.len(),
                    pairs.iter().map(|(_, t)| t.clone()).collect(),
                );
                tokio::spawn(ops::move_approved(pairs, conflicts, events));
            }
            PendingOp::Delete(sources) => {
                let events = self.start_file_operation("Deleting", sources.len(), Vec::new());
                tokio::spawn(ops::delete_entries(sources, events));
            }
            // CloseEditor is handled in ConfirmDialog dispatch directly; not routed here.
            PendingOp::CloseEditor => {}
            PendingOp::RemoteDelete { entries, session } => {
                tokio::spawn(async move {
                    let sess = session.lock().await;
                    let mut errors = Vec::new();
                    let total = entries.len();
                    for (path, is_dir) in &entries {
                        let r = if *is_dir {
                            sess.remove_dir_recursive(path).await
                        } else {
                            sess.remove_file(path).await
                        };
                        if let Err(e) = r {
                            errors.push(e);
                        }
                    }
                    let result = if errors.is_empty() {
                        Ok(format!("Deleted {total} item(s)"))
                    } else {
                        Err(errors.join("; "))
                    };
                    let _ = tx.send(Action::RemoteOpFinished {
                        session: session.clone(),
                        result,
                    });
                });
            }
            PendingOp::RemoteDownload {
                paths,
                session,
                dest,
            } => {
                tokio::spawn(async move {
                    let sess = session.lock().await;
                    let mut errors = Vec::new();
                    let total = paths.len();
                    for remote_path in &paths {
                        let filename = remote_path.rsplit('/').next().unwrap_or_default();
                        if !crate::util::valid_filename(filename) {
                            errors.push(format!("Invalid download filename: {filename:?}"));
                            continue;
                        }
                        let local = dest.join(filename);
                        if let Err(e) = sess.download(remote_path, &local).await {
                            errors.push(e);
                        }
                    }
                    let result = if errors.is_empty() {
                        Ok(format!("Downloaded {total} item(s)"))
                    } else {
                        Err(errors.join("; "))
                    };
                    let _ = tx.send(Action::DownloadFinished(result));
                });
            }
            PendingOp::RemoteUpload {
                paths,
                session,
                remote_dest,
            } => {
                tokio::spawn(async move {
                    let sess = session.lock().await;
                    let mut errors = Vec::new();
                    let total = paths.len();
                    for local_path in &paths {
                        let Some(filename) = local_path.file_name().and_then(|n| n.to_str()) else {
                            errors.push(format!(
                                "Cannot upload non-UTF-8 filename: {}",
                                local_path.display()
                            ));
                            continue;
                        };
                        let rpath = format!("{}/{}", remote_dest.trim_end_matches('/'), filename);
                        if let Err(e) = sess.upload(local_path, &rpath).await {
                            errors.push(e);
                        }
                    }
                    let result = if errors.is_empty() {
                        Ok(format!("Uploaded {total} item(s)"))
                    } else {
                        Err(errors.join("; "))
                    };
                    let _ = tx.send(Action::RemoteOpFinished {
                        session: session.clone(),
                        result,
                    });
                });
            }
        }
    }

    pub(super) fn get_operation_sources(&self) -> Vec<PathBuf> {
        let Some(explorer) = self.dual_pane.active_explorer() else {
            return vec![];
        };
        let mut sources = explorer.selected_paths();
        if explorer.selected.is_empty()
            && let Some(entry) = explorer.current_entry()
        {
            sources.push(entry.path.clone());
        }
        sources
    }

    pub(super) fn do_rename(&mut self, source: RenameSource, new_name: &str) {
        if !crate::util::valid_filename(new_name) {
            self.dialog = Some(Dialog::error("Enter a single valid filename"));
            return;
        }
        let stale =
            || Dialog::error("Rename cancelled because the original directory or session changed");
        let old_path = match source {
            RenameSource::Local(path) => path,
            RenameSource::Remote {
                session,
                directory: parent_path,
                path: old_remote_path,
            } => {
                if !self.dual_pane.active_remote().is_some_and(|r| {
                    std::sync::Arc::ptr_eq(&r.session, &session) && r.current_path == parent_path
                }) {
                    self.dialog = Some(stale());
                    return;
                }
                let new_name_owned = new_name.to_string();
                let new_remote_path = if parent_path.ends_with('/') {
                    format!("{}{}", parent_path, new_name_owned)
                } else {
                    format!("{}/{}", parent_path, new_name_owned)
                };
                let tx = self.action_tx.clone();
                tokio::spawn(async move {
                    let sess = session.lock().await;
                    let result = sess
                        .rename(&old_remote_path, &new_remote_path)
                        .await
                        .map(|()| format!("Renamed to {new_name_owned}"))
                        .map_err(|e| format!("Rename failed: {e}"));
                    let _ = tx.send(Action::RemoteOpFinished {
                        session: session.clone(),
                        result,
                    });
                });
                return;
            }
        };
        let Some(parent) = old_path.parent() else {
            return;
        };
        if !self
            .dual_pane
            .active_explorer()
            .is_some_and(|e| e.current_dir == parent)
        {
            self.dialog = Some(stale());
            return;
        }
        let new_path = parent.join(new_name);
        if new_path == old_path {
            return;
        }
        if new_path.symlink_metadata().is_ok() {
            self.dialog = Some(Dialog::error("Rename destination already exists"));
            return;
        }
        if let Err(e) = ops::rename_new(&old_path, &new_path) {
            self.dialog = Some(Dialog::error(format!("Rename failed: {}", e)));
        }
        if let Some(e) = self.dual_pane.active_explorer_mut() {
            e.refresh();
        }
    }

    pub(super) fn do_mkdir(&mut self, name: &str) {
        if !crate::util::valid_filename(name) {
            self.dialog = Some(Dialog::error("Enter a single valid directory name"));
            return;
        }
        // Handle remote mkdir
        if let Some(remote) = self.dual_pane.active_remote() {
            let current_path = remote.current_path.clone();
            let session = remote.session.clone();
            let name_owned = name.to_string();
            let new_path = if current_path.ends_with('/') {
                format!("{}{}", current_path, name_owned)
            } else {
                format!("{}/{}", current_path, name_owned)
            };
            let tx = self.action_tx.clone();
            tokio::spawn(async move {
                let sess = session.lock().await;
                let result = sess
                    .mkdir(&new_path)
                    .await
                    .map(|()| format!("Created directory {name_owned}"))
                    .map_err(|e| format!("Mkdir failed: {e}"));
                let _ = tx.send(Action::RemoteOpFinished {
                    session: session.clone(),
                    result,
                });
            });
            return;
        }

        // Local mkdir
        let dir = self.dual_pane.active_dir();
        let new_dir = dir.join(name);
        if let Err(e) = std::fs::create_dir(&new_dir) {
            self.dialog = Some(Dialog::error(format!("Mkdir failed: {}", e)));
        }
        if let Some(e) = self.dual_pane.active_explorer_mut() {
            e.refresh();
        }
    }

    pub(super) fn do_create_file(&mut self, name: &str) {
        if !crate::util::valid_filename(name) {
            self.dialog = Some(Dialog::error("Enter a single valid filename"));
            return;
        }
        let dir = self.dual_pane.active_dir();
        let new_file = dir.join(name);
        if let Err(e) = std::fs::File::create_new(&new_file) {
            self.dialog = Some(Dialog::error(format!("Create file failed: {}", e)));
        }
        if let Some(e) = self.dual_pane.active_explorer_mut() {
            e.refresh();
        }
    }

    pub(super) fn do_unpack(&mut self, archive: &Path, dest: &Path) {
        if self.task.as_ref().is_some_and(|t| t.running) {
            self.input_mode = InputMode::TaskOutput;
            return;
        }
        let dest = self.dual_pane.active_dir().join(dest);
        let dest = dest.as_path();
        // Snapshot the destination directory before extraction for new-file highlighting
        let snapshot = self.dual_pane.snapshot_dir(dest);

        let cwd = self.dual_pane.active_dir();
        log::debug!(
            "unpack: archive={}, dest={}, cwd={}, active_pane={:?}",
            archive.display(),
            dest.display(),
            cwd.display(),
            self.dual_pane.active
        );
        match crate::fs::archive::resolve_unpack_command(archive, dest) {
            Ok(unpack_cmd) => {
                self.pre_extract_snapshot = Some((dest.to_path_buf(), snapshot));
                let tx = self.task_tx.clone();
                let label = unpack_cmd.display();
                self.task = Some(crate::task::TaskState::new(&label));
                self.input_mode = InputMode::TaskOutput;
                tokio::spawn(async move {
                    let action = match unpack_cmd.run().await {
                        Ok(()) => Action::TaskComplete(0),
                        Err(e) => Action::TaskError(e),
                    };
                    let _ = tx.send(action).await;
                });
            }
            Err(msg) => {
                log::debug!("unpack: resolve error: {}", msg);
                self.input_mode = InputMode::Normal;
                self.dialog = Some(Dialog::error(msg));
            }
        }
    }

    fn operation_preview(&self) -> Option<(String, bool)> {
        let (mut names, hidden) = if let Some(e) = self.dual_pane.active_explorer() {
            let visible = crate::components::selection::visible(&e.selected, &e.filtered);
            let hidden = e.selected.len() - visible.len();
            let names = if e.selected.is_empty() {
                e.current_entry()
                    .map(|x| x.name.as_str())
                    .into_iter()
                    .collect::<Vec<_>>()
            } else {
                visible
                    .iter()
                    .take(4)
                    .map(|&i| e.entries[i].name.as_str())
                    .collect()
            };
            (names, hidden)
        } else {
            let e = self.dual_pane.active_remote()?;
            let entries = e.selected_remote_entries();
            let hidden = e.selected.len().saturating_sub(entries.len());
            (
                entries.iter().take(4).map(|x| x.name.as_str()).collect(),
                hidden,
            )
        };
        let mut text = String::new();
        if hidden > 0 {
            text.push_str(&format!(
                "\n{hidden} hidden selection(s) excluded. Clear the filter to include them."
            ));
        }
        if names.is_empty() && hidden == 0 {
            return None;
        }
        let empty = names.is_empty();
        let more = names.len() > 3;
        names.truncate(3);
        for name in names {
            text.push_str(&format!("\n{name:?}"));
        }
        if more {
            text.push_str("\n...");
        }
        Some((text, empty))
    }

    /// Handle FS-related actions. Returns true if the action was consumed.
    pub(super) fn dispatch_fs(&mut self, action: Action) -> bool {
        if matches!(
            action,
            Action::CopySelected | Action::MoveSelected | Action::DeleteSelected
        ) {
            let Some((preview, empty)) = self.operation_preview() else {
                return true;
            };
            if empty {
                self.dialog = Some(Dialog::info(format!(
                    "No selected items are visible.{preview}"
                )));
                return true;
            }
            self.prepare_operation(action);
            if let Some(Dialog {
                kind:
                    crate::components::dialog::DialogKind::Confirm { message, .. }
                    | crate::components::dialog::DialogKind::Conflict { message, .. },
                ..
            }) = &mut self.dialog
            {
                message.push_str(&preview);
            }
            return true;
        }
        self.dispatch_file_result(action)
    }

    fn prepare_operation(&mut self, action: Action) -> bool {
        match action {
            Action::CopySelected => {
                let active_is_remote = self.dual_pane.active_remote().is_some();
                let inactive_is_remote = self.dual_pane.inactive_remote().is_some();

                if active_is_remote && inactive_is_remote {
                    self.dialog = Some(Dialog::error("Cannot copy between two remote panes"));
                } else if active_is_remote && !inactive_is_remote {
                    // Download from remote to local
                    if let Some(remote) = self.dual_pane.active_remote() {
                        let selected = remote.selected_remote_entries();
                        if selected.is_empty() {
                            return true;
                        }
                        if selected.iter().any(|entry| entry.is_dir) {
                            self.dialog = Some(Dialog::error(
                                "Select files only; directory downloads are not supported",
                            ));
                            return true;
                        }
                        let paths: Vec<String> =
                            selected.iter().map(|e| e.remote_path.clone()).collect();
                        let dest = self.dual_pane.inactive_dir();
                        let session = remote.session.clone();
                        let count = paths.len();
                        let op = PendingOp::RemoteDownload {
                            paths,
                            session,
                            dest: dest.clone(),
                        };
                        self.dialog = Some(
                            Dialog::confirm(
                                "Download",
                                format!("Download {} file(s) to {}?", count, dest.display()),
                            )
                            .with_operation(op),
                        );
                    }
                } else if !active_is_remote && inactive_is_remote {
                    // Upload from local to remote
                    let sources = self.get_operation_sources();
                    if sources.is_empty() {
                        return true;
                    }
                    if sources.iter().any(|path| !path.is_file()) {
                        self.dialog = Some(Dialog::error("Select regular files only for upload"));
                        return true;
                    }
                    if let Some(remote) = self.dual_pane.inactive_remote() {
                        let remote_dest = remote.current_path.clone();
                        let session = remote.session.clone();
                        let count = sources.len();
                        let op = PendingOp::RemoteUpload {
                            paths: sources,
                            session,
                            remote_dest: remote_dest.clone(),
                        };
                        self.dialog = Some(
                            Dialog::confirm(
                                "Upload",
                                format!("Upload {} item(s) to {}?", count, remote_dest),
                            )
                            .with_operation(op),
                        );
                    }
                } else {
                    // Both local
                    let sources = self.get_operation_sources();
                    if sources.is_empty() {
                        return true;
                    }
                    let dest = self.dual_pane.inactive_dir();
                    let pairs = ops::build_pairs(&sources, &dest);
                    let conflicts = ops::copy_conflicts(&pairs);
                    let conflict_count =
                        pairs.iter().filter(|(_, t)| conflicts.contains(t)).count();
                    let count = pairs.len();
                    let op = PendingOp::Copy { pairs, conflicts };
                    if conflict_count == 0 {
                        self.dialog = Some(
                            Dialog::confirm(
                                "Copy",
                                format!("Copy {} item(s) to {}?", count, dest.display()),
                            )
                            .with_operation(op),
                        );
                    } else {
                        self.dialog = Some(
                            Dialog::conflict(
                                "Copy",
                                format!(
                                    "{} of {} item(s) already exist in {}\n\n\
                                 (O)verwrite  (R)ename  Esc: Cancel",
                                    conflict_count,
                                    count,
                                    dest.display()
                                ),
                            )
                            .with_operation(op),
                        );
                    }
                }
                true
            }
            Action::MoveSelected => {
                let active_is_remote = self.dual_pane.active_remote().is_some();
                let inactive_is_remote = self.dual_pane.inactive_remote().is_some();

                if active_is_remote || inactive_is_remote {
                    // For remote panes, treat Move as Copy (moving across hosts is complex)
                    self.prepare_operation(Action::CopySelected);
                } else {
                    let sources = self.get_operation_sources();
                    if sources.is_empty() {
                        return true;
                    }
                    let dest = self.dual_pane.inactive_dir();
                    let pairs = ops::build_pairs(&sources, &dest);
                    let conflicts = match ops::MoveConflicts::inspect(&pairs) {
                        Ok(c) => c,
                        Err(e) => {
                            self.dialog =
                                Some(Dialog::error(format!("Move preflight failed: {e}")));
                            return true;
                        }
                    };
                    let count = pairs.len();
                    let conflict_count =
                        pairs.iter().filter(|(_, p)| conflicts.contains(p)).count();
                    let op = PendingOp::Move { pairs, conflicts };
                    if conflict_count == 0 {
                        self.dialog = Some(
                            Dialog::confirm(
                                "Move",
                                format!("Move {} item(s) to {}?", count, dest.display()),
                            )
                            .with_operation(op),
                        );
                    } else {
                        self.dialog = Some(
                            Dialog::conflict(
                                "Move",
                                format!(
                                    "{} of {} item(s) already exist in {}\n\n\
                                 (O)verwrite  (R)ename  Esc: Cancel",
                                    conflict_count,
                                    count,
                                    dest.display()
                                ),
                            )
                            .with_operation(op),
                        );
                    }
                }
                true
            }
            Action::DeleteSelected => {
                if let Some(remote) = self.dual_pane.active_remote() {
                    let selected = remote.selected_remote_entries();
                    if selected.is_empty() {
                        return true;
                    }
                    let entries: Vec<(String, bool)> = selected
                        .iter()
                        .map(|e| (e.remote_path.clone(), e.is_dir))
                        .collect();
                    let count = entries.len();
                    let session = remote.session.clone();
                    let op = PendingOp::RemoteDelete { entries, session };
                    self.dialog = Some(
                        Dialog::confirm(
                            "Remote Delete",
                            format!("Delete {} remote item(s)?", count),
                        )
                        .with_operation(op),
                    );
                } else {
                    let sources = self.get_operation_sources();
                    if sources.is_empty() {
                        return true;
                    }
                    let count = sources.len();
                    let op = PendingOp::Delete(sources);
                    self.dialog = Some(
                        Dialog::confirm("Delete", format!("Delete {} item(s)?", count))
                            .with_operation(op),
                    );
                }
                true
            }
            _ => false,
        }
    }

    fn dispatch_file_result(&mut self, action: Action) -> bool {
        match action {
            Action::ConflictOverwrite => {
                if let Some(op) = self.dialog.take().and_then(|d| d.operation) {
                    if let PendingOp::Copy { pairs, conflicts } = op {
                        self.copy_files(pairs, conflicts);
                    } else {
                        self.execute_op(op);
                    }
                    self.dialog = None;
                }
                true
            }
            Action::ConflictRename => {
                if let Some(op) = self.dialog.take().and_then(|d| d.operation) {
                    let op = match op {
                        PendingOp::Copy { mut pairs, .. } => {
                            ops::rename_conflicts(&mut pairs);
                            PendingOp::Copy {
                                pairs,
                                conflicts: Default::default(),
                            }
                        }
                        PendingOp::Move { mut pairs, .. } => {
                            ops::rename_conflicts(&mut pairs);
                            PendingOp::Move {
                                pairs,
                                conflicts: Default::default(),
                            }
                        }
                        other => other,
                    };
                    self.execute_op(op);
                    self.dialog = None;
                }
                true
            }
            Action::UnpackArchive => {
                // If we're in UnpackChoice mode, extract to archive's parent dir.
                // Otherwise show the choice dialog.
                if let InputMode::UnpackChoice { ref archive } = self.input_mode {
                    let archive = archive.clone();
                    let dest = archive
                        .parent()
                        .map(|p| p.to_path_buf())
                        .unwrap_or_else(|| self.dual_pane.active_dir());
                    self.do_unpack(&archive, &dest);
                } else if let Some(entry) = self
                    .dual_pane
                    .active_explorer()
                    .and_then(|e| e.current_entry())
                    && !entry.is_dir
                {
                    self.input_mode = InputMode::UnpackChoice {
                        archive: entry.path.clone(),
                    };
                }
                true
            }
            Action::UnpackArchiveTo { dest } => {
                if let InputMode::UnpackChoice { ref archive } = self.input_mode {
                    let archive = archive.clone();
                    if dest.as_os_str() == "\x00" {
                        // Switch to custom path input
                        let default_path = archive
                            .parent()
                            .map(|p| p.to_string_lossy().to_string())
                            .unwrap_or_default();
                        self.input_mode = InputMode::UnpackCustomPath {
                            archive,
                            text: default_path,
                        };
                    } else {
                        // Create folder mode: use archive stem as subfolder name
                        let parent = archive
                            .parent()
                            .map(|p| p.to_path_buf())
                            .unwrap_or_else(|| self.dual_pane.active_dir());
                        let stem = archive
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| "extracted".to_string());
                        // Strip double extensions like .tar.gz
                        let stem = stem.strip_suffix(".tar").unwrap_or(&stem).to_string();
                        if !crate::util::valid_filename(&stem) {
                            self.dialog = Some(Dialog::error(
                                "Choose a custom extraction directory for this archive",
                            ));
                            return true;
                        }
                        let folder_dest = parent.join(&stem);
                        self.do_unpack(&archive, &folder_dest);
                    }
                }
                true
            }
            Action::Rename => {
                let side = self.dual_pane.active;
                if let Some(remote) = self.dual_pane.active_remote()
                    && let Some(entry) = remote.current_entry()
                {
                    self.input_mode = InputMode::Rename {
                        side,
                        text: entry.name.clone(),
                        source: RenameSource::Remote {
                            session: remote.session.clone(),
                            directory: remote.current_path.clone(),
                            path: entry.remote_path.clone(),
                        },
                    };
                } else if let Some(entry) = self
                    .dual_pane
                    .active_explorer()
                    .and_then(|e| e.current_entry())
                {
                    self.input_mode = InputMode::Rename {
                        side,
                        text: entry.name.clone(),
                        source: RenameSource::Local(entry.path.clone()),
                    };
                }
                true
            }
            Action::CreateNew => {
                self.input_mode = InputMode::CreateTypeChoice;
                true
            }
            Action::MkDir => {
                self.input_mode = InputMode::MkDir(String::new());
                true
            }
            Action::CreateFile => {
                if self.dual_pane.active_remote().is_some() {
                    self.dialog = Some(Dialog::error(
                        "Cannot create files in remote pane (not yet supported)",
                    ));
                } else {
                    self.input_mode = InputMode::CreateFile(String::new());
                }
                true
            }
            Action::OperationComplete(id, msg) => {
                self.dual_pane.refresh_both();
                if let Some(op) = self.file_operations.remove(&id) {
                    self.dual_pane.mark_new_files(&op.new_files);
                }
                self.notify(Dialog::info(msg));
                true
            }
            Action::OperationError(id, msg) => {
                self.file_operations.remove(&id);
                self.dual_pane.refresh_both();
                self.notify(Dialog::error(msg));
                true
            }
            Action::CopyFileProgress { id, current } => {
                if let Some(op) = self.file_operations.get_mut(&id) {
                    op.current = current;
                }
                true
            }
            Action::OperationProgress { id, done, total } => {
                if let Some(op) = self.file_operations.get_mut(&id) {
                    op.done = done;
                    op.total = total;
                }
                true
            }
            Action::DownloadFinished(result) => {
                self.dual_pane.refresh_both();
                self.notify(match result {
                    Ok(msg) => Dialog::info(msg),
                    Err(msg) => Dialog::error(msg),
                });
                true
            }
            Action::RemoteDownload => {
                if let Some(op) = self.dialog.take().and_then(|d| d.operation) {
                    self.execute_op(op);
                }
                self.dialog = None;
                true
            }
            Action::RemoteUpload => {
                if let Some(op) = self.dialog.take().and_then(|d| d.operation) {
                    self.execute_op(op);
                }
                self.dialog = None;
                true
            }
            _ => false,
        }
    }
}
