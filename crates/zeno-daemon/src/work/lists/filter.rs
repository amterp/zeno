//! The text that a list's items are to hold, and which of them do.

use zeno_lua::host::IoFailure;
use zeno_rows::Search;

use super::lines::Looked;
use super::matches::Matches;
use crate::work::failure;

#[derive(Debug)]
pub(super) struct Filter {
    pub(super) text: Search,
    pub(super) matches: Matches,
    pub(super) looked: Looked,
}

impl Filter {
    pub(super) fn new(text: &str) -> Result<Filter, IoFailure> {
        let text = Search::new(text).map_err(|why| failure::said("too_large", why))?;
        Ok(Filter { text, matches: Matches::default(), looked: Looked::default() })
    }
}

/// Adds each of these whole lines to `matches`. The first one holds the text for certain when
/// `first_holds`. Gives how many lines were looked at in all.
pub(super) fn look(text: &Search, lines: &[u8], first_holds: bool, matches: &mut Matches) -> usize {
    let count = |bytes: &[u8]| bytes.iter().map(|byte| usize::from(*byte == b'\n')).sum::<usize>();
    let mut from = 0;
    let mut found = first_holds.then_some(0);
    loop {
        if let Some(at) = found {
            matches.skip_to(matches.known() + count(&lines[from..at]));
            matches.push(true);
            let end = lines[at..].iter().position(|byte| *byte == b'\n');
            from = end.map_or(lines.len(), |end| at + end + 1);
        }
        found = text.next_in(lines, from);
        if found.is_none() {
            matches.skip_to(matches.known() + count(&lines[from..]));
            return matches.known();
        }
    }
}
