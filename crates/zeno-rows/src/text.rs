//! Editing one line of text that a field holds.

use crate::bindings::To;
use crate::layout::Clusters;

/// The cursor in a text, and the text it was put in. When a type has since given the field other
/// text, the cursor is at the end of that.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Caret {
    text: String,
    at_byte: usize,
}

impl Caret {
    pub(crate) fn at_byte(&self, text: &str) -> usize {
        if self.text == text { self.at_byte } else { text.len() }
    }

    /// Puts the cursor at the cluster that `at_byte` is in.
    pub(crate) fn put(&mut self, text: &str, at_byte: usize, clusters: Clusters) {
        let mut starts = starts(text, clusters);
        let at_byte = starts.rfind(|(at, _)| *at <= at_byte).map_or(0, |(at, _)| at);
        *self = Caret { text: text.to_string(), at_byte };
    }

    pub(crate) fn go(&mut self, text: &str, to: To, clusters: Clusters) {
        let at_byte = reached(text, self.at_byte(text), to, clusters);
        *self = Caret { text: text.to_string(), at_byte };
    }

    /// The text with what is between the cursor and `to` taken out.
    pub(crate) fn delete(&mut self, text: &str, to: To, clusters: Clusters) -> String {
        let at = self.at_byte(text);
        let other = reached(text, at, to, clusters);
        let (from, to) = (at.min(other), at.max(other));
        self.replaced(text, from, to, "")
    }

    /// The text with `more` put in at the cursor. It stays one line: a line break becomes a space
    /// and other control characters go.
    pub(crate) fn insert(&mut self, text: &str, more: &str) -> String {
        let more = more.replace("\r\n", " ").replace(['\r', '\n'], " ");
        let more: String = more.chars().filter(|c| !c.is_control()).collect();
        let at = self.at_byte(text);
        self.replaced(text, at, at, &more)
    }

    fn replaced(&mut self, text: &str, from: usize, to: usize, with: &str) -> String {
        let text = format!("{}{with}{}", &text[..from], &text[to..]);
        *self = Caret { text: text.clone(), at_byte: from + with.len() };
        text
    }
}

/// Where each cluster begins, with whether it is part of a word, and last the end of the text.
fn starts(text: &str, clusters: Clusters) -> impl DoubleEndedIterator<Item = (usize, bool)> {
    let mut at = 0;
    let mut starts = Vec::new();
    for (cluster, _) in clusters(text) {
        starts.push((at, cluster.starts_with(|c: char| c.is_alphanumeric() || c == '_')));
        at += cluster.len();
    }
    starts.push((at, false));
    starts.into_iter()
}

fn reached(text: &str, from: usize, to: To, clusters: Clusters) -> usize {
    let before = || starts(text, clusters).rev().filter(|(at, _)| *at < from);
    let after = || starts(text, clusters).filter(|(at, _)| *at > from);
    match to {
        To::Start => 0,
        To::End => text.len(),
        To::Left => before().next().map_or(from, |(at, _)| at),
        To::Right => after().next().map_or(from, |(at, _)| at),
        // Over what is between two words, and then over the word.
        To::WordLeft => {
            let word = before().skip_while(|(_, in_word)| !in_word);
            word.take_while(|(_, in_word)| *in_word).last().map_or(0, |(at, _)| at)
        }
        To::WordRight => {
            let ahead = starts(text, clusters).filter(|(at, _)| *at >= from);
            let word = ahead.skip_while(|(_, in_word)| !in_word);
            word.into_iter().find(|(_, in_word)| !in_word).map_or(text.len(), |(at, _)| at)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::one_cell_each;

    fn moved(text: &str, from: usize, to: To) -> usize {
        reached(text, from, to, one_cell_each)
    }

    #[test]
    fn a_word_ends_where_letters_and_digits_do() {
        let text = "src/main.rs  or";
        assert_eq!(moved(text, 15, To::WordLeft), 13);
        assert_eq!(moved(text, 13, To::WordLeft), 9);
        assert_eq!(moved(text, 10, To::WordLeft), 9);
        assert_eq!(moved(text, 0, To::WordLeft), 0);
        assert_eq!(moved(text, 0, To::WordRight), 3);
        assert_eq!(moved(text, 3, To::WordRight), 8);
        assert_eq!(moved(text, 13, To::WordRight), 15);
        assert_eq!(moved(text, 15, To::Right), 15);
    }

    #[test]
    fn text_goes_in_and_out_at_the_cursor() {
        let mut caret = Caret::default();
        let mut text = caret.insert("", "héllo");
        caret.go(&text, To::WordLeft, one_cell_each);
        caret.go(&text, To::Right, one_cell_each);
        caret.go(&text, To::Right, one_cell_each);
        text = caret.delete(&text, To::Left, one_cell_each);
        assert_eq!((text.as_str(), caret.at_byte(&text)), ("hllo", 1));
        text = caret.insert(&text, "a\r\nb\tc\u{1b}");
        assert_eq!(text, "ha bcllo");
        text = caret.delete(&text, To::End, one_cell_each);
        assert_eq!(text, "ha bc");
        assert_eq!(caret.at_byte("the type set this"), 17);
        caret.put("né", 2, one_cell_each);
        assert_eq!(caret.at_byte("né"), 1, "not inside a letter");
    }
}
