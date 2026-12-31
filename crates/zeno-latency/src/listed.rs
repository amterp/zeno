//! A key in a list of 10,000 items, beside the same key echoed by `cat`: idle, and with a plugin
//! that never rests in the same daemon.

use std::path::Path;
use std::time::Instant;

use crate::daemon::{Daemon, Stream};
use crate::stats::{self, Row, Verdict};
use crate::{TIMEOUT, TYPING_GAP};

/// Runs for about as long as a handler may, then again.
const BUSY: &str = r#"
local function busy()
  local sum = 0
  for i = 1, 2000000 do sum = sum + i end
  zeno.after("1ms", busy)
end
zeno.after("1ms", busy)
"#;

pub(crate) fn run(binary: &Path, samples: usize) -> (Vec<Row>, Vec<Verdict>) {
    let mut daemon = Daemon::spawn_with_test_types(binary);
    let (mut rows, mut verdicts) = (Vec::new(), Vec::new());
    for beside in ["idle", "beside a busy plugin"] {
        if !rows.is_empty() {
            daemon.watch("busy", BUSY);
        }
        let (cat, list) = compared(&mut daemon, samples, beside);
        verdicts.extend(stats::against_cat(beside, &list, &cat));
        rows.extend([cat, list]);
    }
    (rows, verdicts)
}

fn compared(daemon: &mut Daemon, samples: usize, beside: &str) -> (Row, Row) {
    let (cat, list) = (daemon.pane("cat"), daemon.typed_pane("test.list"));
    let mut echoed = Stream::attach(daemon.socket(), &cat);
    let mut listed = Stream::attach(daemon.socket(), &list);
    let mut timings = [Vec::with_capacity(samples), Vec::with_capacity(samples)];
    for index in 0..samples {
        for step in 0..2 {
            let which = (index + step) % 2;
            let pressed = Instant::now();
            let shown = if which == 0 {
                daemon.key(&cat, b'j');
                echoed.wait_for(b'j', pressed, TIMEOUT)
            } else {
                daemon.key(&list, b'j');
                // The first item is selected before any key, and its number is 1.
                listed.wait_for_text(&format!("item {}", index + 2), pressed, TIMEOUT)
            };
            timings[which].push(shown.expect("the key shows in time"));
            std::thread::sleep(TYPING_GAP / 2);
        }
    }
    daemon.close(&cat);
    daemon.close(&list);
    let name = |what: &str| format!("{what}, {beside}");
    (crate::row(&name("cat"), &timings[0]), crate::row(&name("list of 10,000"), &timings[1]))
}
