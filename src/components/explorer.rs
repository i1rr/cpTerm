use std::collections::HashSet;
use std::path::PathBuf;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Row, Table, TableState};

use crate::action::Action;
use crate::config::PaneSide;
use crate::fs::entry::{FileEntry, Listing, scan_directory};
use crate::fs::scan::Scans;
use crate::theme::Theme;
use crate::util::{format_date, format_size};

struct Loading {
    id: u64,
    dir: PathBuf,
    task: tokio::task::AbortHandle,
}

impl Drop for Loading {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub struct Explorer {
    loader: Option<(PaneSide, Scans)>,
    loading: Option<Loading>,
    pub current_dir: PathBuf,
    pub entries: Vec<FileEntry>,
    pub filtered: Vec<usize>,
    pub cursor: usize,
    pub scroll_offset: usize,
    page_size: usize,
    pub selected: HashSet<usize>,
    selected_bytes: u128,
    pub filter_text: Option<String>,
    /// Paths of newly created/copied/extracted files, highlighted until focused.
    pub new_files: HashSet<PathBuf>,
}

impl Explorer {
    pub fn new(dir: PathBuf) -> Self {
        Self::with_loader(dir, None)
    }

    pub(crate) fn with_loader(dir: PathBuf, loader: Option<(PaneSide, Scans)>) -> Self {
        let mut explorer = Self {
            loader,
            loading: None,
            current_dir: dir,
            entries: Vec::new(),
            filtered: Vec::new(),
            cursor: 0,
            scroll_offset: 0,
            page_size: 20,
            selected: HashSet::new(),
            selected_bytes: 0,
            filter_text: None,
            new_files: HashSet::new(),
        };
        explorer.refresh();
        explorer
    }

    pub fn refresh(&mut self) {
        let target = self
            .loading
            .as_ref()
            .map_or_else(|| self.current_dir.clone(), |l| l.dir.clone());
        self.navigate(target);
    }

    pub(crate) fn navigate(&mut self, dir: PathBuf) {
        let Some((side, pool)) = self.loader.clone() else {
            if let Ok(list) = scan_directory(&dir) {
                self.apply_listing(list.dir, list.entries);
            }
            return;
        };
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let target = dir.clone();
        let source = dir.clone();
        let task = pool.submit(
            move || scan_directory(&source).map_err(|e| e.to_string()),
            move |result| Action::LocalListing {
                side,
                id,
                dir: target,
                result: result.flatten(),
            },
        );
        self.loading = Some(Loading { id, dir, task });
    }

    pub(crate) fn receive(
        &mut self,
        id: u64,
        dir: PathBuf,
        result: Result<Listing, String>,
    ) -> Option<String> {
        if self
            .loading
            .as_ref()
            .is_none_or(|l| l.id != id || l.dir != dir)
        {
            return None;
        }
        self.loading = None;
        match result {
            Ok(list) => {
                self.apply_listing(list.dir, list.entries);
                (list.skipped > 0).then(|| {
                    format!(
                        "{} unreadable entries skipped in {}",
                        list.skipped,
                        self.current_dir.display()
                    )
                })
            }
            Err(error) => Some(format!("Could not list {}: {error}", dir.display())),
        }
    }

    fn apply_listing(&mut self, dir: PathBuf, entries: Vec<FileEntry>) {
        let changed = dir != self.current_dir;
        let focus = if changed {
            Some(self.current_dir.clone())
        } else {
            self.current_entry().map(|e| e.path.clone())
        };
        if changed {
            self.cursor = 0;
            self.scroll_offset = 0;
            self.filter_text = None;
            self.new_files.clear();
        }
        self.current_dir = dir;
        self.entries = entries;
        if !self.new_files.is_empty() {
            let files: HashSet<_> = self.entries.iter().map(|e| e.path.as_path()).collect();
            self.new_files.retain(|path| files.contains(path.as_path()));
        }
        self.selected.clear();
        self.selected_bytes = 0;
        self.apply_filter();
        if let Some(focus) = focus
            && let Some(i) = self
                .filtered
                .iter()
                .position(|&i| self.entries[i].path == focus)
        {
            self.cursor = i + 1;
        }

        self.clamp_cursor();
    }

    fn apply_filter(&mut self) {
        super::selection::filter(
            &mut self.filtered,
            self.entries.iter().map(|e| e.name.as_str()),
            self.filter_text.as_deref(),
        );
    }

    fn clamp_cursor(&mut self) {
        let len = self.display_len();
        if len == 0 {
            self.cursor = 0;
        } else if self.cursor >= len {
            self.cursor = len - 1;
        }
    }

    /// Total display rows: ".." + filtered entries
    fn display_len(&self) -> usize {
        1 + self.filtered.len() // 1 for ".."
    }

    /// Get the FileEntry at the current cursor, if it's not ".."
    pub fn current_entry(&self) -> Option<&FileEntry> {
        if self.cursor == 0 {
            return None; // ".." row
        }
        self.filtered
            .get(self.cursor - 1)
            .map(|&i| &self.entries[i])
    }

    /// Get the actual entry index (into self.entries) for cursor position
    fn entry_index_at_cursor(&self) -> Option<usize> {
        if self.cursor == 0 {
            return None;
        }
        self.filtered.get(self.cursor - 1).copied()
    }

    #[allow(dead_code)]
    pub fn selected_entries(&self) -> Vec<&FileEntry> {
        self.selected.iter().map(|&i| &self.entries[i]).collect()
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        super::selection::visible(&self.selected, &self.filtered)
            .into_iter()
            .map(|i| self.entries[i].path.clone())
            .collect()
    }

    pub fn selected_total_size(&self) -> u64 {
        self.selected_bytes.min(u128::from(u64::MAX)) as u64
    }

    /// Remove the file at the current cursor position from the new_files set.
    fn clear_new_highlight_at_cursor(&mut self) {
        if self.cursor == 0 {
            return;
        }
        if let Some(&idx) = self.filtered.get(self.cursor - 1) {
            self.new_files.remove(&self.entries[idx].path);
        }
    }

    pub fn handle_action(&mut self, action: &Action) -> Option<Action> {
        if super::selection::navigate(
            action,
            &mut self.cursor,
            self.filtered.len(),
            self.page_size,
        ) {
            self.clear_new_highlight_at_cursor();
            return None;
        }
        match action {
            Action::EnterDir => {
                if self.cursor == 0 {
                    // ".." - go to parent
                    return Some(Action::ParentDir);
                }
                if let Some(entry) = self.current_entry() {
                    if entry.is_dir {
                        self.navigate(entry.path.clone());
                    } else if crate::util::is_archive(&entry.name) {
                        log::debug!("enter: archive detected: {}", entry.path.display());
                        return Some(Action::UnpackArchive);
                    } else if crate::util::is_text_file(&entry.path) {
                        log::debug!("enter: text file, opening editor: {}", entry.path.display());
                        return Some(Action::OpenEditor {
                            path: entry.path.clone(),
                        });
                    } else {
                        log::debug!(
                            "enter: binary/unknown file, opening with OS: {}",
                            entry.path.display()
                        );
                        return Some(Action::OpenFile);
                    }
                }
                None
            }
            Action::ParentDir => {
                if let Some(parent) = self.current_dir.parent() {
                    self.navigate(parent.to_owned());
                    None
                } else {
                    // Already at filesystem root: surface the drives picker.
                    Some(Action::OpenDrives { for_side: None })
                }
            }
            Action::ToggleSelect => {
                if let Some(idx) = self.entry_index_at_cursor() {
                    if self.selected.contains(&idx) {
                        self.selected.remove(&idx);
                        self.selected_bytes -= u128::from(self.entries[idx].size);
                    } else {
                        self.selected.insert(idx);
                        self.selected_bytes += u128::from(self.entries[idx].size);
                    }
                }
                // Move down after toggle
                if self.cursor + 1 < self.display_len() {
                    self.cursor += 1;
                }
                None
            }
            Action::SelectAll => {
                super::selection::toggle_all(&mut self.selected, &self.filtered);
                self.selected_bytes = self
                    .selected
                    .iter()
                    .map(|&i| u128::from(self.entries[i].size))
                    .sum();
                None
            }
            Action::DeselectAll => {
                self.selected.clear();
                self.selected_bytes = 0;
                None
            }
            Action::Refresh => {
                self.refresh();
                None
            }
            // Filter actions
            Action::StartFilter => {
                self.filter_text = Some(String::new());
                self.apply_filter();
                None
            }
            Action::FilterInput(ch) => {
                if let Some(ref mut filter) = self.filter_text {
                    filter.push(*ch);
                    self.apply_filter();
                    self.cursor = 0;
                }
                None
            }
            Action::FilterBackspace => {
                if let Some(ref mut filter) = self.filter_text {
                    filter.pop();
                    self.apply_filter();
                    self.cursor = 0;
                }
                None
            }
            Action::FilterConfirm => {
                // Keep filter active but exit filter input mode
                // (handled by app - filter_text stays)
                None
            }
            Action::FilterCancel => {
                self.filter_text = None;
                self.apply_filter();
                self.clamp_cursor();
                None
            }
            _ => None,
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, focused: bool, theme: &Theme) {
        let border_style = if focused {
            Style::default().fg(theme.border_focused)
        } else {
            Style::default().fg(theme.border_unfocused)
        };

        let mut title = super::viewport::title(&self.current_dir.to_string_lossy(), area.width);
        if self.loading.is_some() {
            title.insert_str(0, "Loading... ");
        }
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title(Line::from(vec![
                Span::raw(" "),
                Span::styled(&title, border_style),
                Span::raw(" "),
            ]));

        // Build rows
        self.page_size = usize::from(area.height.saturating_sub(3)).max(1);
        let visible = super::viewport::rows(
            self.cursor,
            &mut self.scroll_offset,
            self.filtered.len() + 1,
            area.height,
        );
        let mut rows = Vec::with_capacity(visible.len());
        for cursor_pos in visible {
            if cursor_pos == 0 {
                let style = if self.cursor == 0 && focused {
                    Style::default().add_modifier(Modifier::REVERSED)
                } else {
                    Style::default()
                };
                rows.push(Row::new(["..", "", ""]).style(style));
                continue;
            }
            let entry_idx = self.filtered[cursor_pos - 1];
            let entry = &self.entries[entry_idx];
            let is_cursor = cursor_pos == self.cursor && focused;
            let is_selected = self.selected.contains(&entry_idx);

            use ratatui::widgets::Cell;
            let name = if entry.is_dir {
                Cell::from(format!("{}\\", entry.name))
            } else {
                Cell::from(entry.name.as_str())
            };

            let size = if entry.is_dir {
                Cell::from("<DIR>")
            } else {
                Cell::from(format_size(entry.size))
            };

            let date = entry.modified.as_ref().map(format_date).unwrap_or_default();

            let is_new = self.new_files.contains(&entry.path);

            let mut style = Style::default();
            if entry.is_dir {
                style = style.fg(theme.dir_fg).add_modifier(Modifier::BOLD);
            }
            if is_new {
                style = style.fg(theme.new_file_fg);
            }
            if entry.is_hidden {
                style = style.add_modifier(Modifier::DIM);
            }
            if is_selected {
                style = style.bg(theme.selected_bg).fg(theme.selected_fg);
            }
            if is_cursor {
                style = style.add_modifier(Modifier::REVERSED);
            }

            rows.push(Row::new([name, size, Cell::from(date)]).style(style));
        }

        let widths = [
            ratatui::layout::Constraint::Min(10),
            ratatui::layout::Constraint::Length(10),
            ratatui::layout::Constraint::Length(12),
        ];

        let header = Row::new(vec!["Name", "Size", "Date"])
            .style(Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED));

        let mut table_state = TableState::default();
        table_state.select(Some(self.cursor.saturating_sub(self.scroll_offset)));

        let table = Table::new(rows, widths)
            .header(header)
            .block(block)
            .row_highlight_style(Style::default()); // we handle highlight manually

        frame.render_stateful_widget(table, area, &mut table_state);
    }
}

#[cfg(test)]
mod scan_tests {
    use super::*;
    #[test]
    fn selection_totals_survive_hidden_items_and_large_sizes() {
        let root = tempfile::tempdir().unwrap();
        for file in ["one", "two"] {
            std::fs::write(root.path().join(file), "xy").unwrap();
        }
        let mut e = Explorer::new(root.path().into());
        e.entries[0].size = u64::MAX;
        e.handle_action(&Action::SelectAll);
        assert_eq!(e.selected_total_size(), u64::MAX);
        e.handle_action(&Action::StartFilter);
        e.handle_action(&Action::FilterInput('n'));
        e.handle_action(&Action::SelectAll);
        assert_eq!(e.selected_total_size(), 2);
        e.handle_action(&Action::DeselectAll);
        assert_eq!(e.selected_total_size(), 0);
    }
    #[tokio::test]
    async fn async_parent_navigation_uses_resolved_child_paths() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut e = Explorer::new(child.clone());
        e.loader = Some((PaneSide::Left, Scans::new(tx)));
        e.navigate(child.join(".."));
        let Action::LocalListing {
            id, dir, result, ..
        } = rx.recv().await.unwrap()
        else {
            panic!()
        };
        e.receive(id, dir, result);
        assert_eq!(
            e.current_dir,
            crate::util::clean_canonicalize(root.path()).unwrap()
        );
        assert_eq!(e.entries[0].path, e.current_dir.join("child"));
    }

    #[tokio::test]
    async fn stale_and_failed_loads_leave_the_last_listing_intact() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("keep"), b"x").unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut e = Explorer::new(root.path().into());
        e.loader = Some((PaneSide::Left, Scans::new(tx)));
        let missing = root.path().join("missing");
        e.navigate(missing.clone());
        let first = e.loading.as_ref().unwrap().id;
        e.navigate(missing.clone());
        let second = e.loading.as_ref().unwrap().id;
        assert!(
            e.receive(
                first,
                missing.clone(),
                Ok(Listing {
                    dir: root.path().into(),
                    entries: vec![],
                    skipped: 0
                })
            )
            .is_none()
        );
        assert!(e.receive(second, missing, Err("missing".into())).is_some());
        assert_eq!(e.current_dir, root.path());
        assert_eq!(e.entries[0].name, "keep");
    }
}
