use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Rows include the parent at index zero. Borders and the heading consume three lines.
pub(super) fn rows(
    cursor: usize,
    offset: &mut usize,
    len: usize,
    height: u16,
) -> std::ops::Range<usize> {
    let capacity = usize::from(height.saturating_sub(3));
    if capacity == 0 || len == 0 {
        return 0..0;
    }
    *offset = (*offset)
        .min(cursor)
        .max((cursor + 1).saturating_sub(capacity))
        .min(len.saturating_sub(capacity));
    *offset..(*offset + capacity).min(len)
}

pub(super) fn title(text: &str, width: u16) -> String {
    let max = usize::from(width.saturating_sub(4));
    if text.width() <= max {
        return text.to_owned();
    }
    if max < 3 {
        return String::new();
    }
    let mut left = max - 2;
    let mut start = text.len();
    for (i, c) in text.char_indices().rev() {
        let Some(next) = left.checked_sub(c.width().unwrap_or(0)) else {
            break;
        };
        start = i;
        left = next;
    }
    format!("..{}", &text[start..])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_stays_visible_with_parent_header_and_resize() {
        let mut offset = 0;
        assert_eq!(rows(0, &mut offset, 10001, 24), 0..21);
        assert_eq!(rows(9999, &mut offset, 10001, 4), 9999..10000);
        assert_eq!(rows(10000, &mut offset, 10001, 24), 9980..10001);
        assert_eq!(rows(5, &mut offset, 7, 24), 0..7);
        for height in 0..4 {
            assert!(rows(0, &mut offset, 7, height).is_empty());
        }
        assert_eq!(title("home/東京", 10), "..東京");
        assert_eq!(title("東京", 4), "");
    }
}
