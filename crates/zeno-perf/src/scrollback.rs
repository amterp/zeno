use std::io::Write as _;

use zeno_core::daemon_settings::DEFAULT_SCROLLBACK_BYTES;
use zeno_perf::Cost;
use zeno_vt::{CompressionStep, Terminal, TerminalOptions};

pub(crate) const NAME: &str = "vt.idle_scrollback";
const LINES_PER_BATCH: usize = 1_000;
const MAX_LINES: usize = 400_000;

pub(crate) fn measure() -> Result<Cost, String> {
    let scrollback_bytes = usize::try_from(DEFAULT_SCROLLBACK_BYTES)
        .map_err(|_| "scrollback limit does not fit in usize")?;
    let mut terminal = Terminal::with_options(TerminalOptions {
        scrollback_bytes: Some(scrollback_bytes),
        ..TerminalOptions::new(80, 24)
    })
    .map_err(|error| format!("cannot open a terminal: {error}"))?;

    let mut output = Vec::new();
    for first_line in (0..MAX_LINES).step_by(LINES_PER_BATCH) {
        output.clear();
        for line in first_line..first_line + LINES_PER_BATCH {
            write!(
                output,
                "\x1b[32mtest_{line:06}\x1b[0m: read src/session.rs and checked layout\r\n"
            )
            .expect("writing to a Vec succeeds");
        }
        terminal.write(&output);
        if terminal.rows_trimmed() > 0 {
            break;
        }
    }
    if terminal.rows_trimmed() == 0 {
        return Err(format!("output did not fill the {scrollback_bytes}-byte history"));
    }

    // With no intervening writes or reads, one pass plus verification is enough.
    let before = terminal.memory_usage().primary;
    for _ in 0..=2 * before.pages {
        match terminal.compress_step() {
            CompressionStep::Pending => {}
            CompressionStep::Unsupported => return Err("compression is unsupported".into()),
            CompressionStep::Complete => {
                let resident_bytes = u32::try_from(terminal.memory_usage().primary.resident_bytes)
                    .map_err(|_| "resident bytes exceeded u32::MAX")?;
                if resident_bytes == 0 {
                    return Err("could not read terminal memory usage".into());
                }
                let resident_bytes = f64::from(resident_bytes);
                return Ok(Cost {
                    name: NAME.into(),
                    unit: "bytes/pane".into(),
                    best: resident_bytes,
                    median: resident_bytes,
                    iterations: 1,
                    units: Some(scrollback_bytes),
                    nanos: None,
                    tolerance: None,
                });
            }
        }
    }
    Err("compression did not finish".into())
}
