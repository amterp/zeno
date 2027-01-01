//! Lines out of the pieces that a pipe gives.

/// Puts lines together, each of at most so many bytes.
#[derive(Debug)]
pub(super) struct Lines {
    most_bytes: usize,
    begun: Vec<u8>,
    /// The line that has begun is longer than any may be, and the rest of it is left out.
    is_too_long: bool,
}

/// A line without its break. One that was too long has only its start.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Line {
    pub(super) bytes: Vec<u8>,
    pub(super) is_too_long: bool,
}

impl Lines {
    pub(super) fn new(most_bytes: usize) -> Lines {
        Lines { most_bytes, begun: Vec::new(), is_too_long: false }
    }

    /// Takes the next bytes, and gives each line that they end.
    pub(super) fn read(&mut self, bytes: &[u8]) -> Vec<Line> {
        let mut lines = Vec::new();
        let mut parts = bytes.split(|byte| *byte == b'\n');
        let last = parts.next_back().unwrap_or_default();
        for part in parts {
            self.add(part);
            lines.push(self.take());
        }
        self.add(last);
        lines
    }

    /// What came after the last line break, once no more comes.
    pub(super) fn end(&mut self) -> Option<Line> {
        let line = self.take();
        (!line.bytes.is_empty()).then_some(line)
    }

    fn add(&mut self, part: &[u8]) {
        let room = self.most_bytes - self.begun.len();
        self.is_too_long |= part.len() > room;
        self.begun.extend_from_slice(&part[..part.len().min(room)]);
    }

    fn take(&mut self) -> Line {
        Line {
            bytes: std::mem::take(&mut self.begun),
            is_too_long: std::mem::take(&mut self.is_too_long),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_come_whole_from_any_pieces_and_a_long_one_costs_only_itself() {
        let mut lines = Lines::new(4);
        let line = |text: &str, is_too_long| Line { bytes: text.into(), is_too_long };
        assert_eq!(lines.read(b"ab"), []);
        assert_eq!(lines.read(b"c\n\nde"), [line("abc", false), line("", false)]);
        assert_eq!(lines.read(b"fghij"), []);
        assert_eq!(lines.read(b"k\nabcd\nx"), [line("defg", true), line("abcd", false)]);
        assert_eq!(lines.end(), Some(line("x", false)));
        assert_eq!(lines.end(), None);
    }
}
