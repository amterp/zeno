use std::borrow::Borrow;
use std::collections::HashSet;
use std::hash::Hash;

pub fn normalize_zoom<'a, T, Id>(
    mut zoomed: Vec<T>,
    tiles: impl IntoIterator<Item = &'a Id>,
) -> Vec<T>
where
    T: Borrow<Id>,
    Id: Eq + Hash + ?Sized + 'a,
{
    if zoomed.is_empty() {
        return zoomed;
    }
    let mut remaining: HashSet<_> = tiles.into_iter().collect();
    zoomed.retain(|pane| remaining.remove(pane.borrow()));
    if remaining.is_empty() {
        zoomed.clear();
    }
    zoomed
}

pub fn swap_zoomed<T: Clone + Eq>(zoomed: &mut [T], first: &T, second: &T) {
    let at = zoomed.iter().position(|pane| pane == first);
    let with = zoomed.iter().position(|pane| pane == second);
    match (at, with) {
        (Some(at), None) => zoomed[at] = second.clone(),
        (None, Some(with)) => zoomed[with] = first.clone(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_only_holds_distinct_tiles_and_clears_when_every_tile_is_visible() {
        let tiles = ["a", "b", "c"];
        let zoomed = |panes: &[&str]| {
            normalize_zoom(panes.iter().map(|pane| pane.to_string()).collect(), tiles)
        };
        assert_eq!(zoomed(&["c", "missing", "a", "c"]), ["c", "a"]);
        assert!(zoomed(&["a", "c", "b", "a"]).is_empty());
        assert!(zoomed(&["missing"]).is_empty());
        assert!(zoomed(&[]).is_empty());
    }
}
