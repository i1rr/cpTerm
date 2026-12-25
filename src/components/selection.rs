use std::collections::HashSet;

pub(crate) fn visible(selected: &HashSet<usize>, filtered: &[usize]) -> Vec<usize> {
    let mut indices: Vec<_> = selected
        .iter()
        .copied()
        .filter(|i| filtered.binary_search(i).is_ok())
        .collect();
    indices.sort_unstable();
    indices
}

pub(crate) fn toggle_all(selected: &mut HashSet<usize>, filtered: &[usize]) {
    if filtered.iter().any(|i| selected.contains(i)) {
        for i in filtered {
            selected.remove(i);
        }
    } else {
        selected.extend(filtered);
    }
}

pub(super) fn filter<'a>(
    indices: &mut Vec<usize>,
    names: impl Iterator<Item = &'a str>,
    query: Option<&str>,
) {
    indices.clear();
    let query = query.unwrap_or_default().to_lowercase();
    indices.extend(names.enumerate().filter_map(|(i, name)| {
        (query.is_empty() || name.to_lowercase().contains(&query)).then_some(i)
    }));
}

pub(super) fn navigate(
    action: &crate::action::Action,
    cursor: &mut usize,
    last: usize,
    page: usize,
) -> bool {
    use crate::action::Action;
    *cursor = match action {
        Action::MoveUp => cursor.saturating_sub(1),
        Action::MoveDown => cursor.saturating_add(1).min(last),
        Action::MoveToTop => 0,
        Action::MoveToBottom => last,
        Action::PageUp => cursor.saturating_sub(page),
        Action::PageDown => cursor.saturating_add(page).min(last),
        _ => return false,
    };
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filter_and_navigation_share_display_coordinates() {
        let mut indices = vec![88; 64];
        let capacity = indices.capacity();
        filter(
            &mut indices,
            ["Kat", "KÄSE", "bird"].into_iter(),
            Some("kä"),
        );
        assert_eq!(indices, [1]);
        assert_eq!(indices.capacity(), capacity);
        let mut cursor = 0;
        navigate(&crate::action::Action::PageDown, &mut cursor, 15, 9);
        assert_eq!(cursor, 9);
        navigate(&crate::action::Action::PageDown, &mut cursor, 15, 9);
        assert_eq!(cursor, 15);
    }

    #[test]
    fn select_all_toggles_only_filtered_entries() {
        let mut selected = HashSet::from([1]);
        toggle_all(&mut selected, &[0, 2]);
        assert_eq!(visible(&selected, &[0, 2]), [0, 2]);
        toggle_all(&mut selected, &[0, 2]);
        assert_eq!(selected, HashSet::from([1]));
    }
}
