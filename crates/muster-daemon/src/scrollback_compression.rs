//! When a pane's scrollback is compressed: once the pane has been quiet for a moment, a step at
//! a time.
//!
//! libghostty-vt compresses a terminal's history only when asked, and compressing is too slow
//! for the output path. So a pane's reader asks while it has nothing else to do, as Ghostty's
//! renderer thread does for a surface: it waits [`IDLE`] after the last change, then takes one
//! bounded step per round until the pass is over. Each step holds the pane's lock by itself, so
//! output, a read or a resize waits for one step at most.
//!
//! A pass starts over when the terminal's pages change, and also after a read that reached
//! history, since a read leaves the pages it touched raw.

use std::time::{Duration, Instant};

use muster_vt::{CompressionStep, ScreenMemory};

use crate::screen::{CompressionActivity, Screen};

/// How long a pane is quiet before its history is compressed: Ghostty's own wait.
const IDLE: Duration = Duration::from_millis(250);

/// How long the reader leaves the pane's lock alone between two steps, for whoever else is
/// waiting on it.
const STEP_GAP: Duration = Duration::from_millis(1);

#[derive(Debug, Default)]
pub(crate) struct Schedule {
    seen: Option<CompressionActivity>,
    due: Option<Instant>,
    /// What the primary screen held when the pass under way began.
    began: Option<ScreenMemory>,
}

/// A finished pass that compressed something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pass {
    pub(crate) before: ScreenMemory,
    pub(crate) after: ScreenMemory,
}

impl Schedule {
    /// When [`Schedule::visit`] next has something to do, if it is waiting on the clock.
    pub(crate) fn due(&self) -> Option<Instant> {
        self.due
    }

    /// Looks at the pane while its program is writing nothing, and takes one step when one is
    /// due.
    pub(crate) fn visit(&mut self, screen: &mut Screen, now: Instant) -> Option<Pass> {
        let activity = screen.compression_activity();
        if self.seen != Some(activity) {
            self.seen = Some(activity);
            self.due = Some(now + IDLE);
            self.began = None;
            return None;
        }
        if self.due.is_none_or(|due| now < due) {
            return None;
        }
        let before = *self.began.get_or_insert_with(|| screen.terminal().memory_usage().primary);
        match screen.compress_step() {
            CompressionStep::Pending => {
                self.due = Some(now + STEP_GAP);
                None
            }
            CompressionStep::Complete => {
                (self.due, self.began) = (None, None);
                let after = screen.terminal().memory_usage().primary;
                (after != before).then_some(Pass { before, after })
            }
            CompressionStep::Unsupported => {
                (self.due, self.began) = (None, None);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pty::Grid;
    use crate::screen::{PAGE_BYTES, page};

    /// Few enough to fit under the default scrollback limit, many enough to fill several pages.
    const ROWS: u64 = 10_000;

    fn with_history() -> Screen {
        let mut screen = Screen::for_tests(Grid { cols: 80, rows: 24, width_px: 0, height_px: 0 });
        let lines: Vec<u8> = (0..ROWS).flat_map(|n| format!("line {n}\r\n").into_bytes()).collect();
        drop(screen.output(&lines));
        screen
    }

    /// Visits every [`STEP_GAP`] from `now` until nothing is due, and returns the pass that
    /// finished and when.
    fn run(
        schedule: &mut Schedule,
        screen: &mut Screen,
        mut now: Instant,
    ) -> (Option<Pass>, Instant) {
        for _ in 0..100_000 {
            let pass = schedule.visit(screen, now);
            if schedule.due().is_none() {
                return (pass, now);
            }
            now += STEP_GAP;
        }
        panic!("a pass over {ROWS} rows ends");
    }

    fn compressed_pages(screen: &Screen) -> u64 {
        screen.terminal().memory_usage().primary.compressed_pages
    }

    #[test]
    fn history_is_compressed_once_the_pane_has_been_quiet_for_a_moment() {
        let mut screen = with_history();
        let mut schedule = Schedule::default();
        let start = Instant::now();

        assert_eq!(schedule.visit(&mut screen, start), None);
        assert_eq!(schedule.due(), Some(start + IDLE));
        assert_eq!(schedule.visit(&mut screen, start + IDLE / 2), None);
        assert_eq!(compressed_pages(&screen), 0, "not yet quiet for long enough");

        let (pass, _) = run(&mut schedule, &mut screen, start + IDLE);
        let pass = pass.expect("the pass compressed something");
        assert!(pass.after.compressed_pages > 0);
        assert!(pass.after.resident_bytes < pass.before.resident_bytes / 2, "{pass:?}");
    }

    #[test]
    fn output_during_a_pass_starts_the_wait_over() {
        let mut screen = with_history();
        let mut schedule = Schedule::default();
        let start = Instant::now();
        schedule.visit(&mut screen, start);
        schedule.visit(&mut screen, start + IDLE);
        assert_eq!(schedule.due(), Some(start + IDLE + STEP_GAP), "a pass is under way");

        let more: Vec<u8> = (0..1_000).flat_map(|n| format!("more {n}\r\n").into_bytes()).collect();
        drop(screen.output(&more));
        let written = start + IDLE + STEP_GAP;
        let part_way = compressed_pages(&screen);
        assert_eq!(schedule.visit(&mut screen, written), None);
        assert_eq!(schedule.due(), Some(written + IDLE));
        assert_eq!(compressed_pages(&screen), part_way, "no step while the pane is busy");
    }

    #[test]
    fn a_read_of_history_is_compressed_again_and_a_read_of_the_screen_asks_for_nothing() {
        let mut screen = with_history();
        let mut schedule = Schedule::default();
        let start = Instant::now();
        schedule.visit(&mut screen, start);
        let (_, done) = run(&mut schedule, &mut screen, start + IDLE);
        let compressed = compressed_pages(&screen);

        let top = screen.oldest_row() + screen.terminal().scrollback_rows() as u64;
        assert_eq!(screen.rows(top, 24).lines.len(), 24);
        assert_eq!(schedule.visit(&mut screen, done), None);
        assert_eq!(schedule.due(), None, "the rows on the screen are never compressed");

        let all = page(0, 0, PAGE_BYTES, |at, n| screen.rows(at, n));
        assert!(all.text.starts_with("line 0\nline 1\n"));
        assert!(compressed_pages(&screen) < compressed, "the read restored pages");
        schedule.visit(&mut screen, done);
        assert_eq!(schedule.due(), Some(done + IDLE));
        run(&mut schedule, &mut screen, done + IDLE);
        assert_eq!(compressed_pages(&screen), compressed);
    }

    #[test]
    fn a_replay_for_a_surface_is_compressed_again() {
        let mut screen = with_history();
        let mut schedule = Schedule::default();
        let start = Instant::now();
        schedule.visit(&mut screen, start);
        let (_, done) = run(&mut schedule, &mut screen, start + IDLE);
        let compressed = compressed_pages(&screen);

        let replay = screen.replay();
        assert!(compressed_pages(&screen) < compressed, "composing it restored pages");
        schedule.visit(&mut screen, done);
        run(&mut schedule, &mut screen, done + IDLE);
        assert_eq!(compressed_pages(&screen), compressed);
        assert_eq!(screen.replay(), replay, "and the replay is what it was");
    }

    #[test]
    fn a_pane_with_nothing_to_compress_is_left_alone_after_one_look() {
        let mut screen = Screen::for_tests(Grid { cols: 80, rows: 24, width_px: 0, height_px: 0 });
        let mut schedule = Schedule::default();
        let start = Instant::now();
        schedule.visit(&mut screen, start);
        let (pass, _) = run(&mut schedule, &mut screen, start + IDLE);
        assert_eq!(pass, None);
        assert_eq!(schedule.due(), None);
    }
}
