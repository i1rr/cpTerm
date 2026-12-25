use std::collections::HashSet;
use std::sync::Arc;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Row, Table, TableState};
use tokio::sync::Mutex;

use crate::action::Action;
use crate::ssh::{RemoteEntry, SshSession};
use crate::theme::Theme;
use crate::util::{format_date, format_size};

pub struct RemoteExplorer {
    pub session: Arc<Mutex<SshSession>>,
    pub current_path: String,
    pub(crate) local_dir: std::path::PathBuf,
    pub entries: Vec<RemoteEntry>,
    pub filtered: Vec<usize>,
    pub cursor: usize,
    pub scroll_offset: usize,
    page_size: usize,
    pub selected: HashSet<usize>,
    pub filter_text: Option<String>,
    pub loading: bool,
    pub(crate) generation: std::cell::Cell<u64>,
    pub host_label: String,
}

impl RemoteExplorer {
    pub fn new(
        session: Arc<Mutex<SshSession>>,
        initial_path: String,
        entries: Vec<RemoteEntry>,
        host_label: String,
    ) -> Self {
        let mut explorer = Self {
            session,
            current_path: initial_path,
            local_dir: std::env::home_dir().unwrap_or_else(|| ".".into()),
            entries,
            filtered: Vec::new(),
            cursor: 0,
            scroll_offset: 0,
            page_size: 20,
            selected: HashSet::new(),
            filter_text: None,
            loading: false,
            generation: Default::default(),
            host_label,
        };
        explorer.apply_filter();
        explorer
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

    fn display_len(&self) -> usize {
        1 + self.filtered.len() // 1 for ".."
    }

    pub fn current_entry(&self) -> Option<&RemoteEntry> {
        if self.cursor == 0 {
            return None;
        }
        self.filtered
            .get(self.cursor - 1)
            .map(|&i| &self.entries[i])
    }

    pub fn selected_entries(&self) -> Vec<&RemoteEntry> {
        self.selected_remote_entries()
    }

    pub fn selected_remote_entries(&self) -> Vec<&RemoteEntry> {
        if self.selected.is_empty() {
            if let Some(e) = self.current_entry() {
                return vec![e];
            }
            return vec![];
        }
        super::selection::visible(&self.selected, &self.filtered)
            .into_iter()
            .map(|i| &self.entries[i])
            .collect()
    }

    /// Returns the parent path string, or None if already at root.
    pub fn parent_path(&self) -> Option<String> {
        let path = self.current_path.trim_end_matches('/');
        if path.is_empty() {
            return None;
        }
        if let Some(pos) = path.rfind('/') {
            let parent = &path[..pos];
            if parent.is_empty() {
                Some("/".to_string())
            } else {
                Some(parent.to_string())
            }
        } else {
            None
        }
    }

    pub fn update_listing(&mut self, path: String, entries: Vec<RemoteEntry>) {
        let same = self.current_path == path;
        let focus = self.current_entry().map(|e| e.remote_path.clone());
        if same {
            let selected: HashSet<_> = self
                .selected
                .iter()
                .map(|&i| self.entries[i].remote_path.as_str())
                .collect();
            self.selected = entries
                .iter()
                .enumerate()
                .filter_map(|(i, e)| selected.contains(e.remote_path.as_str()).then_some(i))
                .collect();
        } else {
            self.selected.clear();
            self.cursor = 0;
            self.scroll_offset = 0;
            self.filter_text = None;
        }
        self.current_path = path;
        self.entries = entries;
        self.loading = false;
        self.apply_filter();
        if same
            && let Some(path) = focus
            && let Some(i) = self
                .filtered
                .iter()
                .position(|&i| self.entries[i].remote_path == path)
        {
            self.cursor = i + 1;
        }
        self.clamp_cursor();
    }

    fn entry_index_at_cursor(&self) -> Option<usize> {
        if self.cursor == 0 {
            return None;
        }
        self.filtered.get(self.cursor - 1).copied()
    }

    pub fn handle_action(&mut self, action: &Action) -> Option<Action> {
        if super::selection::navigate(
            action,
            &mut self.cursor,
            self.filtered.len(),
            self.page_size,
        ) {
            return None;
        }
        match action {
            Action::EnterDir => {
                if self.cursor == 0 {
                    // ".." row - go to parent
                    return Some(Action::ParentDir);
                }
                if let Some(entry) = self.current_entry() {
                    if entry.is_dir {
                        let path = entry.remote_path.clone();
                        self.loading = true;
                        return Some(Action::RemoteNavigate(path));
                    } else {
                        return Some(Action::RemoteViewFile);
                    }
                }
                None
            }
            Action::ParentDir => {
                if let Some(parent) = self.parent_path() {
                    self.loading = true;
                    Some(Action::RemoteNavigate(parent))
                } else {
                    None
                }
            }
            Action::ToggleSelect => {
                if let Some(idx) = self.entry_index_at_cursor() {
                    if self.selected.contains(&idx) {
                        self.selected.remove(&idx);
                    } else {
                        self.selected.insert(idx);
                    }
                }
                if self.cursor + 1 < self.display_len() {
                    self.cursor += 1;
                }
                None
            }
            Action::SelectAll => {
                super::selection::toggle_all(&mut self.selected, &self.filtered);
                None
            }
            Action::DeselectAll => {
                self.selected.clear();
                None
            }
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

        let title = super::viewport::title(
            &format!("{}{}", self.host_label, self.current_path),
            area.width,
        );
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title(Line::from(vec![
                Span::raw(" "),
                Span::styled(&title, border_style),
                Span::raw(" "),
            ]));

        if self.loading {
            let paragraph = Paragraph::new("Loading...")
                .block(block)
                .style(Style::default().fg(theme.filter_fg));
            frame.render_widget(paragraph, area);
            return;
        }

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
                Cell::from(format!("{}/", entry.name))
            } else {
                Cell::from(entry.name.as_str())
            };

            let size = if entry.is_dir {
                Cell::from("<DIR>")
            } else {
                Cell::from(format_size(entry.size))
            };

            let date = entry.modified.as_ref().map(format_date).unwrap_or_default();

            let mut style = Style::default();
            if entry.is_dir {
                style = style.fg(theme.new_file_fg).add_modifier(Modifier::BOLD);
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
            .row_highlight_style(Style::default());

        frame.render_stateful_widget(table, area, &mut table_state);
    }
}
