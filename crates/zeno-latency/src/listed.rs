//! A key in a list of 10,000 items, one of a type in Rust and one of a type in Lua, beside the same
//! key echoed by `cat`: idle, and with a plugin that never rests in the same daemon.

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

/// A list as a plugin writes one: each key runs `changed`, `draw`, and `row` for the rows on screen.
const LUA_LIST: &str = r#"
local ui = require("zeno.ui")
return {
  content = "rows",
  fields = { selected = { type = "int", optional = true }, moves = { type = "int", default = 0 } },
  open = function(view)
    local items = {}
    for number = 1, 10000 do
      items[number] = { number = number, name = "item " .. number, even = number % 2 == 0 }
    end
    view.scratch.items = zeno.list({ key = "number", text = "name" })
    view.scratch.items:set(items)
  end,
  changed = { selected = function(view) view.fields.moves = view.fields.moves + 1 end },
  draw = function(view)
    return {
      ui.line({ { view.fields.moves .. " moves", bold = true } }),
      ui.list({
        id = "items", source = view.scratch.items, selected = "selected",
        columns = { { min = 20 }, { width = 6 } },
        row = function(item)
          local kind = item.even and "even" or "odd"
          return { { item.name, bold = item.even }, { kind, dim = true } }
        end,
      }),
    }
  end,
}
"#;

pub(crate) fn run(binary: &Path, samples: usize) -> (Vec<Row>, Vec<Verdict>) {
    let mut daemon = Daemon::spawn_with_test_types(binary);
    let in_lua = daemon.push_type("listed", LUA_LIST);
    let (mut rows, mut verdicts) = (Vec::new(), Vec::new());
    for beside in ["idle", "beside a busy plugin"] {
        if !rows.is_empty() {
            daemon.watch("busy", BUSY);
        }
        let [cat, rust, lua] = compared(&mut daemon, &in_lua, samples, beside);
        verdicts.extend(stats::against_cat(&format!("in Rust, {beside}"), &rust, &cat));
        verdicts.extend(stats::against_cat(&format!("in Lua, {beside}"), &lua, &cat));
        rows.extend([cat, rust, lua]);
    }
    (rows, verdicts)
}

const NAMES: [&str; 3] = ["cat", "list of 10,000 in Rust", "list of 10,000 in Lua"];

fn compared(daemon: &mut Daemon, in_lua: &str, samples: usize, beside: &str) -> [Row; 3] {
    let panes = [daemon.pane("cat"), daemon.typed_pane("test.list"), daemon.typed_pane(in_lua)];
    for list in &panes[1..] {
        daemon.wait_until_it_shows(list, "item 2");
    }
    let mut streams = panes.each_ref().map(|pane| Stream::attach(daemon.socket(), pane));
    let mut timings = [(); 3].map(|()| Vec::with_capacity(samples));
    for index in 0..samples {
        for step in 0..panes.len() {
            let which = (index + step) % panes.len();
            let pressed = Instant::now();
            daemon.key(&panes[which], b'j');
            let shown = if which == 0 {
                streams[which].wait_for(b'j', pressed, TIMEOUT)
            } else {
                // The first item is selected before any key, and its number is 1.
                streams[which].wait_for_text(&format!("item {}", index + 2), pressed, TIMEOUT)
            };
            let shown = shown.unwrap_or_else(|| {
                let screen = daemon.screen(&panes[which]).join("\n");
                panic!("key {index} does not show in time in {}:\n{screen}", NAMES[which])
            });
            timings[which].push(shown);
            std::thread::sleep(TYPING_GAP / 2);
        }
    }
    for pane in &panes {
        daemon.close(pane);
    }
    std::array::from_fn(|which| crate::row(&format!("{}, {beside}", NAMES[which]), &timings[which]))
}
