use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use crate::task::TaskState;
use crate::theme::Theme;

pub fn draw_task_window(frame: &mut Frame, area: Rect, task: &TaskState, theme: &Theme) {
    let height = ((area.height as f32 * 0.8) as u16).max(6);
    let popup_area = centered_rect(80, height, area);
    frame.render_widget(Clear, popup_area);

    let title = format!(" {} - {} ", task.cmd, task.exit_summary());
    let border_color = if task.running {
        theme.info_border
    } else if task.exit_code.unwrap_or(0) != 0 {
        theme.error_border
    } else {
        theme.confirm_border
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color))
        .title(Line::from(title));

    let hint = if task.running {
        "Ctrl+Z: minimize  Esc: minimize"
    } else {
        "Up/Down: scroll  Esc/Enter: close"
    };

    let inner = block.inner(popup_area);
    frame.render_widget(block.title_bottom(hint), popup_area);
    let lines = page(task, inner.width as usize, inner.height as usize);
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().fg(theme.info_fg)),
        inner,
    );
}

fn page(task: &TaskState, width: usize, height: usize) -> Vec<Line<'_>> {
    use unicode_width::UnicodeWidthChar;
    if width == 0 || height == 0 {
        return vec![];
    }
    if task.lines.is_empty() {
        return vec![Line::raw("(no output yet)")];
    }
    let end = (usize::from(task.scroll) + 1).min(task.lines.len());
    let mut rows = std::collections::VecDeque::with_capacity(height);
    for line in task.lines.range(..end).rev() {
        let remaining = height - rows.len();
        let mut wrapped = std::collections::VecDeque::new();
        let mut start = 0;
        let mut cells = 0;
        for (i, ch) in line.char_indices() {
            let n = ch.width().unwrap_or(0);
            if cells > 0 && cells + n > width {
                if wrapped.len() == remaining {
                    wrapped.pop_front();
                }
                wrapped.push_back(&line[start..i]);
                start = i;
                cells = 0;
            }
            cells += n;
        }
        if wrapped.len() == remaining {
            wrapped.pop_front();
        }
        wrapped.push_back(&line[start..]);
        for row in wrapped.into_iter().rev() {
            rows.push_front(Line::raw(row));
        }
        if rows.len() == height {
            break;
        }
    }
    rows.into()
}

fn centered_rect(percent_x: u16, height: u16, area: Rect) -> Rect {
    let vertical = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .split(area);
    Layout::horizontal([Constraint::Percentage(percent_x)])
        .flex(Flex::Center)
        .split(vertical[0])[0]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn follows_the_whole_last_page_and_keeps_the_reading_position() {
        let mut task = TaskState::new("test");
        for s in ["first", "東京x", "last"] {
            task.push_line(s.into());
        }
        assert_eq!(
            page(&task, 4, 3),
            [Line::raw("東京"), Line::raw("x"), Line::raw("last")]
        );
        task.scroll_up();
        task.push_line("later".into());
        assert_eq!(
            page(&task, 4, 3),
            [
                Line::raw("firs"),
                Line::raw("t"),
                Line::raw("東京"),
                Line::raw("x")
            ][1..]
        );
        assert!(page(&task, 0, 3).is_empty());
    }
}
