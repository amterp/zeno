//! What `zeno.pane.read` finds in a test's pane, paged as a daemon pages a real one.

use serde::{Deserialize, Serialize};
use zeno_api::read_pane::Rows;

use zeno_verbs::Reason;

use crate::host::PaneRead;

/// The rows a test gave a pane, oldest first.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PaneRows {
    pub rows: Vec<String>,
    /// The number of the first of `rows`.
    pub oldest_row: u64,
    /// Where the agent's last turn began. None answers a read of the turn `cannot`.
    pub turn_row: Option<u64>,
    pub turn_moved: bool,
    /// Whether a search reads the alternate screen.
    pub alternate: bool,
}

impl PaneRows {
    pub(super) fn read(&self, rows: Option<&Rows>) -> Result<PaneRead, Reason> {
        let written = self.rows.iter().rposition(|row| !row.trim().is_empty());
        let written_end = self.oldest_row + written.map_or(0, |at| at as u64 + 1);
        let text = match rows {
            None | Some(Rows::Newest(0)) => self.page(self.oldest_row, written_end),
            Some(Rows::Newest(rows)) => {
                self.page(written_end.saturating_sub(u64::from(*rows)), written_end)
            }
            Some(Rows::From(from)) => {
                let end = match from.count {
                    0 => u64::MAX,
                    count => from.row.saturating_add(u64::from(count)),
                };
                self.page(from.row, end)
            }
            Some(Rows::Turn(_)) => {
                let began = self.turn_row.ok_or(Reason::Cannot)?;
                zeno_api::PaneText {
                    turn_row: Some(began),
                    turn_moved: self.turn_moved,
                    ..self.page(began.min(written_end), written_end)
                }
            }
            Some(Rows::Find(text)) => {
                let wanted = text.to_ascii_lowercase();
                let matching = self.rows.iter().zip(self.oldest_row..);
                return Ok(PaneRead::Matches(zeno_api::PaneMatches {
                    rows: matching
                        .filter(|(row, _)| row.to_ascii_lowercase().contains(&wanted))
                        .map(|(_, number)| number)
                        .collect(),
                    alternate: self.alternate,
                }));
            }
        };
        Ok(PaneRead::Text(text))
    }

    /// The rows from `first` up to `end` that the pane still holds.
    fn page(&self, first: u64, end: u64) -> zeno_api::PaneText {
        let end_row = self.oldest_row + self.rows.len() as u64;
        let first_row = first.clamp(self.oldest_row, end_row);
        let held: Vec<&str> = self
            .rows
            .iter()
            .zip(self.oldest_row..)
            .filter(|(_, number)| (first_row..end).contains(number))
            .map(|(row, _)| row.as_str())
            .collect();
        zeno_api::PaneText {
            text: held.join("\n"),
            first_row,
            rows: u32::try_from(held.len()).unwrap_or(u32::MAX),
            oldest_row: self.oldest_row,
            end_row,
            ..zeno_api::PaneText::default()
        }
    }
}
