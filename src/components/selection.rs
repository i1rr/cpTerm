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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn select_all_toggles_only_filtered_entries() {
        let mut selected = HashSet::from([1]);
        toggle_all(&mut selected, &[0, 2]);
        assert_eq!(visible(&selected, &[0, 2]), [0, 2]);
        toggle_all(&mut selected, &[0, 2]);
        assert_eq!(selected, HashSet::from([1]));
    }
}
