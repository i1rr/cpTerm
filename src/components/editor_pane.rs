use std::fs;
use std::io::{Read, Seek, Write};
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders};
use ratatui_textarea::{CursorMove, TextArea};

use crate::action::Action;
use crate::theme::Theme;

pub struct EditorPane {
    pub path: PathBuf,
    pub textarea: TextArea<'static>,
    pub read_only: bool,
    pub modified: bool,
    original: String,
    search: Option<String>,
    search_error: Option<&'static str>,
    /// Directory from which the editor was opened - restored when editor is closed.
    pub origin_dir: PathBuf,
}

fn write_buffer(writer: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    writer.write_all(bytes)?;
    writer.flush()
}

impl EditorPane {
    pub fn open(path: PathBuf, origin_dir: PathBuf, read_only: bool) -> Result<Self, String> {
        const LIMIT: u64 = 8 * 1024 * 1024;
        let meta = fs::metadata(&path).map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() > LIMIT {
            return Err(
                "The editor accepts regular text files up to 8 MiB; use F3 for larger files".into(),
            );
        }
        let mut content = String::new();
        let read = fs::File::open(&path)
            .and_then(|f| f.take(LIMIT + 1).read_to_string(&mut content))
            .map_err(|e| format!("Cannot open '{}': {}", path.display(), e))?;
        if read as u64 > LIMIT {
            return Err("File exceeds the 8 MiB editor limit".into());
        }

        // Split into lines preserving empty trailing lines
        let lines: Vec<String> = if content.is_empty() {
            vec![String::new()]
        } else {
            let mut ls: Vec<String> = content.lines().map(str::to_string).collect();
            // If file ends with newline, add an empty line so cursor can sit there
            if content.ends_with('\n') {
                ls.push(String::new());
            }
            ls
        };

        let mut textarea: TextArea<'static> = TextArea::new(lines);

        // Dim line numbers
        textarea.set_line_number_style(Style::default().add_modifier(Modifier::DIM));
        // No special highlighting on the cursor line itself
        textarea.set_cursor_line_style(Style::default());
        // Tab width = 4
        textarea.set_tab_length(4);

        Ok(Self {
            path,
            textarea,
            read_only,
            modified: false,
            original: content,
            search: None,
            search_error: None,
            origin_dir,
        })
    }

    fn buffer_text(&self) -> String {
        let lines = self.textarea.lines();
        let mut old = self
            .original
            .split_inclusive('\n')
            .filter(|s| s.ends_with('\n'));
        let complete = &lines[..lines.len().saturating_sub(1)];
        let suffix = complete
            .iter()
            .rev()
            .zip(old.clone().rev())
            .take_while(|(now, was)| now.as_str() == was.trim_end_matches(['\r', '\n']))
            .count();
        let mut tail = old.clone().skip(old.clone().count() - suffix);
        let mut output = String::with_capacity(self.original.len());
        let mut ending = "\n";
        for (i, line) in complete.iter().enumerate() {
            let original = if i >= complete.len() - suffix {
                tail.next()
            } else {
                old.next()
            };
            if let Some(prev) = original {
                ending = if prev.ends_with("\r\n") { "\r\n" } else { "\n" };
            }
            output.push_str(line);
            output.push_str(ending);
        }
        output.push_str(lines.last().map_or("", String::as_str));
        output
    }

    pub fn recovery_copy(&self) -> Result<PathBuf, String> {
        let dir = self
            .path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let mut file = tempfile::Builder::new()
            .prefix("cpt-recovery-")
            .suffix(".txt")
            .tempfile_in(dir)
            .map_err(|e| e.to_string())?;
        write_buffer(&mut file, self.buffer_text().as_bytes())
            .and_then(|()| file.as_file().sync_all())
            .map_err(|e| e.to_string())?;
        file.keep().map(|(_, path)| path).map_err(|e| e.to_string())
    }

    /// Write the textarea contents back to the file.
    pub fn save(&mut self) -> Result<(), String> {
        if self.read_only {
            return Err("File is read-only".to_string());
        }
        let content = self.buffer_text();
        if content != self.original {
            // Compare and update the same open file. Preserve permissions, hard links
            // and other metadata, and never recreate a file deleted by someone else.
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.path)
                .map_err(|e| format!("Cannot save '{}': {e}", self.path.display()))?;
            let mut current = Vec::new();
            (&mut file)
                .take(self.original.len() as u64 + 1)
                .read_to_end(&mut current)
                .map_err(|e| e.to_string())?;
            if current != self.original.as_bytes() {
                return Err("File changed on disk. Ctrl+R saves a recovery copy.".into());
            }
            file.rewind()
                .and_then(|()| write_buffer(&mut file, content.as_bytes()))
                .and_then(|()| file.set_len(content.len() as u64))
                .map_err(|e| format!("Save interrupted: {e}. Ctrl+R saves a recovery copy."))?;
            self.original = content;
        }
        self.modified = false;
        Ok(())
    }

    /// Process a key event from the app event loop.
    /// Returns `Some(Action)` for app-level actions; `None` if handled internally.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        if let Some(query) = &mut self.search {
            self.search_error = None;
            match key.code {
                KeyCode::Esc => {
                    self.search = None;
                    let _ = self.textarea.set_search_pattern("");
                }
                KeyCode::Backspace => {
                    query.pop();
                }
                KeyCode::Char(ch)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    query.push(ch)
                }
                KeyCode::Enter | KeyCode::Down | KeyCode::Up if !query.is_empty() => {
                    let first = self
                        .textarea
                        .search_pattern()
                        .is_none_or(|pattern| pattern.as_str() != query);
                    if first && self.textarea.set_search_pattern(query.as_str()).is_err() {
                        self.search_error = Some("Invalid pattern");
                        return None;
                    }
                    let backwards =
                        key.code == KeyCode::Up || key.modifiers.contains(KeyModifiers::SHIFT);
                    let found = if backwards {
                        self.textarea.search_back(first)
                    } else {
                        self.textarea.search_forward(first)
                    };
                    if !found {
                        self.search_error = Some("No match");
                    }
                }
                _ => {}
            }
            return None;
        }

        match (key.modifiers, key.code) {
            (KeyModifiers::CONTROL, KeyCode::Char('f')) => {
                self.search = Some(String::new());
                return None;
            }
            (KeyModifiers::CONTROL, KeyCode::Char('r')) => return Some(Action::RecoverEditor),
            // Ctrl+S - save
            (KeyModifiers::CONTROL, KeyCode::Char('s')) => {
                return Some(Action::SaveEditor);
            }
            // Ctrl+Q or Esc - close editor
            (KeyModifiers::CONTROL, KeyCode::Char('q')) | (_, KeyCode::Esc) => {
                return Some(Action::CloseEditor);
            }
            // Tab - switch to other pane (Ctrl+I inserts a literal tab)
            (KeyModifiers::NONE, KeyCode::Tab) => {
                return Some(Action::SwitchPane);
            }
            // Ctrl+Home / Ctrl+End - jump to top/bottom of file
            (KeyModifiers::CONTROL, KeyCode::Home) => {
                self.textarea.move_cursor(CursorMove::Top);
                return None;
            }
            (KeyModifiers::CONTROL, KeyCode::End) => {
                self.textarea.move_cursor(CursorMove::Bottom);
                return None;
            }
            // Alt+Left / Alt+b - word jump back (Ctrl+Left/Right is taken by macOS)
            (KeyModifiers::ALT, KeyCode::Left) | (KeyModifiers::ALT, KeyCode::Char('b')) => {
                self.textarea.move_cursor(CursorMove::WordBack);
                return None;
            }
            // Alt+Right / Alt+f - word jump forward
            (KeyModifiers::ALT, KeyCode::Right) | (KeyModifiers::ALT, KeyCode::Char('f')) => {
                self.textarea.move_cursor(CursorMove::WordForward);
                return None;
            }
            _ => {
                if self.read_only {
                    // Read-only: allow navigation keys via textarea (scrolling)
                    if matches!(
                        key.code,
                        KeyCode::Left
                            | KeyCode::Right
                            | KeyCode::Up
                            | KeyCode::Down
                            | KeyCode::Home
                            | KeyCode::End
                            | KeyCode::PageUp
                            | KeyCode::PageDown
                    ) {
                        self.textarea.input(key);
                    }
                } else {
                    let changed = self.textarea.input(key);
                    if changed {
                        self.modified = true;
                    }
                }
            }
        }
        None
    }

    /// Returns the current `(row, col)` cursor position (0-indexed).
    pub fn cursor(&self) -> (usize, usize) {
        self.textarea.cursor()
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, is_active: bool, theme: &Theme) {
        let border_style = if is_active {
            Style::default().fg(theme.border_focused)
        } else {
            Style::default().fg(theme.border_unfocused)
        };

        // Build title: filename [+] [RO]  line:col
        let filename = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned());

        let mut label = filename;
        if self.modified {
            label.push_str(" [+]");
        }
        if self.read_only {
            label.push_str(" [RO]");
        }

        let (row, col) = self.textarea.cursor();
        let pos = format!(" {}:{} ", row + 1, col + 1);

        let title = Line::from(vec![
            Span::raw(" "),
            Span::styled(label, border_style),
            Span::styled(pos, Style::default().fg(theme.border_unfocused)),
        ]);

        let mut block = Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title(title);
        if let Some(query) = &self.search {
            block = block.title_bottom(format!(
                " Find: {query}_  {} ",
                self.search_error
                    .unwrap_or("Enter next / Up previous / Esc close")
            ));
        }

        // Render the border block first, then put the textarea inside it
        let inner = block.inner(area);
        frame.render_widget(block, area);

        // Toggle cursor visibility based on focus
        if is_active {
            self.textarea
                .set_cursor_style(Style::default().add_modifier(Modifier::REVERSED));
        } else {
            // Hide cursor in inactive pane
            self.textarea.set_cursor_style(Style::default());
        }

        frame.render_widget(&self.textarea, inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_unicode_moves_both_ways_and_never_edits() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("text");
        std::fs::write(&path, "a猫猫").unwrap();
        let mut e = EditorPane::open(path, d.path().into(), true).unwrap();
        e.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        e.handle_key(key(KeyCode::Char('[')));
        e.handle_key(key(KeyCode::Enter));
        assert!(e.search_error.is_some());
        e.handle_key(key(KeyCode::Backspace));
        e.handle_key(key(KeyCode::Char('猫')));
        for (code, col) in [(KeyCode::Enter, 1), (KeyCode::Enter, 2), (KeyCode::Up, 1)] {
            e.handle_key(key(code));
            assert_eq!(e.cursor(), (0, col));
        }
        assert!(e.handle_key(key(KeyCode::Esc)).is_none());
        assert!(!e.modified && e.search.is_none());
    }

    #[test]
    fn interrupted_save_can_recover_the_buffer_without_overwriting_any_file() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("original");
        std::fs::write(&path, b"first\r\nlast\n").unwrap();
        let mut e = EditorPane::open(path.clone(), d.path().into(), false).unwrap();
        e.textarea.insert_str("start\n");
        e.modified = true;
        let mut partial = [0u8; 4];
        assert!(write_buffer(&mut partial.as_mut_slice(), e.buffer_text().as_bytes()).is_err());
        std::fs::write(&path, partial).unwrap();
        assert!(e.save().is_err());
        let first = e.recovery_copy().unwrap();
        let second = e.recovery_copy().unwrap();
        assert_ne!(first, second);
        assert!(e.modified);
        assert_eq!(std::fs::read(&path).unwrap(), partial);
        assert_eq!(std::fs::read(&first).unwrap(), b"start\r\nfirst\r\nlast\n");
    }

    #[test]
    fn saves_preserve_mixed_line_endings_and_reject_external_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("example.txt");
        fs::write(&path, "one\r\ntwo\n").unwrap();
        let mut editor = EditorPane::open(path.clone(), dir.path().into(), false).unwrap();
        editor.textarea.insert_str("new ");
        editor.save().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new one\r\ntwo\n");
        editor.textarea.insert_str("unsaved");
        fs::write(&path, "external edit").unwrap();
        assert!(editor.save().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"external edit");
    }
}
