//! How many cells text takes, by the terminal's own table and cluster rules.

use crate::ffi;

/// Splits `text` into the clusters a terminal with grapheme clustering on (mode 2027) draws as
/// one, each with the cells it takes: none, one or two.
pub fn clusters(text: &str) -> Vec<(&str, u8)> {
    let codepoints: Vec<u32> = text.chars().map(u32::from).collect();
    let mut clusters = Vec::new();
    let (mut rest, mut left) = (text, codepoints.as_slice());
    while !left.is_empty() {
        let mut width = 0u8;
        // SAFETY: `left` is live for the call with an honest length, and `width` is ours.
        let taken = unsafe {
            ffi::ghostty_unicode_grapheme_width(left.as_ptr(), left.len(), &raw mut width)
        };
        let taken = taken.clamp(1, left.len());
        let bytes = rest.chars().take(taken).map(char::len_utf8).sum();
        let (cluster, after) = rest.split_at(bytes);
        clusters.push((cluster, width));
        (rest, left) = (after, &left[taken..]);
    }
    clusters
}

#[cfg(test)]
mod tests {
    use super::clusters;

    #[test]
    fn text_is_measured_a_cluster_at_a_time() {
        assert_eq!(clusters("ab"), [("a", 1), ("b", 1)]);
        assert_eq!(clusters("e\u{301}x"), [("e\u{301}", 1), ("x", 1)]);
        assert_eq!(clusters("日本"), [("日", 2), ("本", 2)]);
        assert_eq!(clusters("👩‍👩‍👧!"), [("👩‍👩‍👧", 2), ("!", 1)]);
        assert_eq!(clusters(""), []);
    }
}
