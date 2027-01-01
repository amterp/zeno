//! One row, before anything is known of how wide its pane is.

use std::fmt;

use zeno_core::file_ref::FileRef;

use crate::piece::Cut;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    pub spans: Vec<Span>,
    /// Kept at the left edge. What goes on below, in a list that wraps, begins after it.
    pub left: Vec<Span>,
    /// Kept at the right edge. What is on the left is cut to make room for it.
    pub right: Vec<Span>,
    /// Where `spans` lose text when they are too long. Columns have one each instead.
    pub cut: Cut,
    /// What the row stands for, for a drag or a click on any of it.
    pub file: Option<FileRef>,
    pub link: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
    /// What this part stands for, in place of what its row does.
    pub file: Option<FileRef>,
    pub link: Option<String>,
}

impl Span {
    /// Other text that looks like this one and stands for the same.
    pub(crate) fn with_text(&self, text: String) -> Span {
        Span { text, style: self.style, file: self.file.clone(), link: self.link.clone() }
    }

    /// About how much memory it takes.
    pub fn size_bytes(&self) -> usize {
        size_of::<Span>()
            + self.text.len()
            + stands_for_bytes(self.file.as_ref(), self.link.as_ref())
    }
}

fn stands_for_bytes(file: Option<&FileRef>, link: Option<&String>) -> usize {
    file.map_or(0, file_bytes) + link.map_or(0, String::len)
}

pub(crate) fn file_bytes(FileRef { daemon, machine, path, .. }: &FileRef) -> usize {
    daemon.len() + machine.len() + path.len()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Style {
    /// None is the theme's own.
    pub fg: Option<Color>,
    pub bg: Option<Color>,
    pub bold: bool,
    pub dim: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Color {
    /// One of the theme's 16.
    Theme {
        named: NamedColor,
        bright: bool,
    },
    Rgb(u8, u8, u8),
}

/// In the order a terminal numbers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedColor {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
}

impl NamedColor {
    const ALL: [(&str, NamedColor); 8] = [
        ("black", NamedColor::Black),
        ("red", NamedColor::Red),
        ("green", NamedColor::Green),
        ("yellow", NamedColor::Yellow),
        ("blue", NamedColor::Blue),
        ("magenta", NamedColor::Magenta),
        ("cyan", NamedColor::Cyan),
        ("white", NamedColor::White),
    ];
}

impl Color {
    /// Reads `red`, `bright_red` or `#a42e80`.
    pub fn parse(text: &str) -> Option<Color> {
        if let Some(hex) = text.strip_prefix('#') {
            let digits = hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit());
            let part = |at: usize| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok();
            return digits.then(|| Some(Color::Rgb(part(0)?, part(2)?, part(4)?)))?;
        }
        let (name, bright) = match text.strip_prefix("bright_") {
            Some(name) => (name, true),
            None => (text, false),
        };
        let (_, named) = NamedColor::ALL.into_iter().find(|(known, _)| *known == name)?;
        Some(Color::Theme { named, bright })
    }
}

/// As [`Color::parse`] reads it.
impl fmt::Display for Color {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Color::Rgb(red, green, blue) => write!(formatter, "#{red:02x}{green:02x}{blue:02x}"),
            Color::Theme { named, bright } => {
                let name = NamedColor::ALL.into_iter().find(|(_, known)| known == named);
                let bright = if *bright { "bright_" } else { "" };
                write!(formatter, "{bright}{}", name.map_or("", |(name, _)| name))
            }
        }
    }
}

impl Row {
    /// About how much memory it takes.
    pub fn size_bytes(&self) -> usize {
        let spans = self.spans.iter().chain(&self.left).chain(&self.right).map(Span::size_bytes);
        size_of::<Row>()
            + spans.sum::<usize>()
            + stands_for_bytes(self.file.as_ref(), self.link.as_ref())
    }

    pub fn plain(text: impl Into<String>) -> Row {
        Row { spans: vec![Span::plain(text)], ..Row::default() }
    }

    pub fn dim(text: impl Into<String>) -> Row {
        let style = Style { dim: true, ..Style::default() };
        Row { spans: vec![Span { style, ..Span::plain(text) }], ..Row::default() }
    }
}

impl Span {
    pub fn plain(text: impl Into<String>) -> Span {
        Span { text: text.into(), ..Span::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_color_is_one_of_the_themes_or_a_hex_value() {
        let blue = |bright| Some(Color::Theme { named: NamedColor::Blue, bright });
        assert_eq!(Color::parse("blue"), blue(false));
        assert_eq!(Color::parse("bright_blue"), blue(true));
        assert_eq!(Color::parse("#a42E80"), Some(Color::Rgb(0xa4, 0x2e, 0x80)));
        for text in ["blue", "bright_blue", "black", "#a42e80", "#00000f"] {
            assert_eq!(Color::parse(text).unwrap().to_string(), text);
        }
        for wrong in ["", "Blue", "#a42e8", "#a42e8é", "a42e80", "bright_#a42e80", "+12345"] {
            assert_eq!(Color::parse(wrong), None, "{wrong}");
        }
    }
}
