local t = require("zeno.test")

local function start_practice_window(opts)
  opts = opts or {}
  local window_id = opts.window or "window-2"
  local tab_id = opts.tab or "tab-practice"
  local pane = opts.pane or t.pane { callsign = "otter", state = "idle" }

  local ran = t.run_action("start", {}, { interactive = true })
  t.eq(ran.waits, true, "start waits for window.new")
  local asked = t.expect_intent { intent = "window.new", machine = "local" }
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = window_id, tabs = { { id = tab_id } } },
    },
    focused_window = window_id,
    focused_pane = pane,
  }
  t.finish(asked, "done", { window = window_id })
  local finished = t.resumed()
  t.eq(finished.exit, 0, finished.stderr)
  return pane, window_id, tab_id
end

t.case("full seven-step walkthrough binds live pane, checks effects, and completes cleanly", function()
  local non_interactive = t.run_action("start")
  t.eq(non_interactive.exit, 2)
  assert(non_interactive.stderr:find("needs_window", 1, true), non_interactive.stderr)

  local pane, window_id, tab_id = start_practice_window()

  -- Step 0: welcome card centered in the practice window, no tab scope or observe yet.
  local overlays = t.overlays()
  t.eq(#overlays, 1)
  local welcome = overlays[1]
  t.eq(welcome.key, "guide")
  t.eq(welcome.spec.window, window_id)
  t.eq(welcome.spec.tab, t.null)
  t.eq(welcome.spec.at.role, "window")
  t.eq(welcome.spec.at.position, "center")
  t.eq(welcome.spec.observe, t.null)
  t.eq(welcome.spec.card.title, "Make this window your own")
  local welcome_gen = welcome.generation

  -- Bind to the live pane on Start practicing.
  t.overlay_action("guide", "begin")

  local expected_steps = {
    { role = "pane.header", observe = "pane.split_right", shortcut = "core.split_right", title = "1/7  Split your workspace" },
    { role = "sidebar.row", observe = "pane.selected", shortcut = t.null, title = "2/7  Find your pane" },
    { role = "pane.header", observe = "tab.zoomed", shortcut = "core.zoom", title = "3/7  Give one pane room" },
    { role = "pane.header", observe = "tab.unzoomed", shortcut = "core.zoom", title = "4/7  Bring the split back" },
    { role = "window.chrome", observe = "omni_bar.opened", shortcut = "core.omni_bar", title = "5/7  Open the omni bar" },
    { role = "window.omni_bar", observe = "pane.floated", shortcut = t.null, title = "6/7  Float the original pane" },
    { role = "window.chrome", observe = "tab.created", shortcut = "core.new_tab", title = "7/7  Start a second tab" },
  }

  for index, want in ipairs(expected_steps) do
    local current = t.overlays()[1]
    t.eq(current.spec.window, window_id, "step " .. index .. " window")
    t.eq(current.spec.tab, tab_id, "step " .. index .. " tab")
    t.eq(current.spec.at.role, want.role, "step " .. index .. " role")
    t.eq(current.spec.at.daemon, "local", "step " .. index .. " daemon")
    t.eq(current.spec.at.pane, pane.id, "step " .. index .. " pane")
    t.eq(current.spec.observe, want.observe, "step " .. index .. " observe")
    t.eq(current.spec.emphasis, "ring", "step " .. index .. " emphasis")
    t.eq(current.spec.card.title, want.title, "step " .. index .. " title")
    t.eq(current.spec.card.shortcut, want.shortcut, "step " .. index .. " shortcut")

    if index == 1 then
      -- Stale generation and wrong effect must not advance the step.
      t.overlay_applied("guide", { effect = want.observe, generation = welcome_gen })
      t.eq(t.overlays()[1].spec.card.title, want.title)
      t.overlay_applied("guide", { effect = "tab.zoomed" })
      t.eq(t.overlays()[1].spec.card.title, want.title)
    elseif index == 2 then
      assert(current.spec.card.body.text:find("otter", 1, true), current.spec.card.body.text)
      assert(current.spec.card.body.text:find("idle", 1, true), current.spec.card.body.text)
    elseif index == 6 then
      assert(current.spec.card.body.text:find("otter", 1, true), current.spec.card.body.text)
    elseif index == 7 then
      -- Step 7 may suspend on tab switch before the confirmed tab.created effect arrives.
      t.overlay_feedback("guide", { signal = "suspended", reason = "hidden" })
    end

    t.overlay_applied("guide")
  end

  -- Step 8: completion card at top_center with no tab restriction so it shows on the new tab.
  local done = t.overlays()[1]
  t.eq(done.spec.window, window_id)
  t.eq(done.spec.tab, t.null)
  t.eq(done.spec.at.role, "window")
  t.eq(done.spec.at.position, "top_center")
  t.eq(done.spec.card.title, "Tour complete")

  t.overlay_action("guide", "leave")
  t.eq(#t.overlays(), 0)

  local after = t.run_action("resume", {}, { interactive = true })
  t.eq(after.exit, 1)
end)

t.case("skipping zoom and unzoom advances cleanly through both steps", function()
  start_practice_window()
  t.overlay_action("guide", "begin")
  t.overlay_applied("guide") -- 1 -> 2
  t.overlay_applied("guide") -- 2 -> 3
  t.eq(t.overlays()[1].spec.observe, "tab.zoomed")

  t.overlay_action("guide", "skip") -- 3 -> 4
  t.eq(t.overlays()[1].spec.observe, "tab.unzoomed")

  t.overlay_action("guide", "skip") -- 4 -> 5
  t.eq(t.overlays()[1].spec.observe, "omni_bar.opened")
end)

t.case("toggle tour spotlight switches emphasis and requires an active overlay", function()
  local before = t.run_action("spotlight", {}, { interactive = true })
  t.eq(before.exit, 1)

  start_practice_window()
  t.overlay_action("guide", "begin")
  t.eq(t.overlays()[1].spec.emphasis, "ring")

  local on = t.run_action("spotlight", {}, { interactive = true })
  t.eq(on.exit, 0, on.stderr)
  t.eq(t.overlays()[1].spec.emphasis, "spotlight")

  -- Spotlight preference survives Pause and Resume.
  t.overlay_action("guide", "pause")
  t.eq(#t.overlays(), 0)
  local while_paused = t.run_action("spotlight", {}, { interactive = true })
  t.eq(while_paused.exit, 1)

  local resuming = t.run_action("resume", {}, { interactive = true })
  t.eq(resuming.waits, true)
  local focus = t.expect_intent { intent = "window.focus", window = "window-2" }
  t.finish(focus, "done")
  t.eq(t.resumed().exit, 0)
  t.eq(t.overlays()[1].spec.emphasis, "spotlight")

  local off = t.run_action("spotlight", {}, { interactive = true })
  t.eq(off.exit, 0, off.stderr)
  t.eq(t.overlays()[1].spec.emphasis, "ring")
end)

t.case("begin explains when focus is outside the practice window or on a floating pane", function()
  local tile = t.pane { callsign = "otter" }
  local floater = t.pane { callsign = "heron", floating = { scope = "tab" } }
  start_practice_window { pane = tile }

  -- Focus in another window: card explains what to select.
  t.workspace { focused_window = "window-1", focused_pane = tile }
  t.overlay_action("guide", "begin")
  local wrong_win = t.overlays()[1]
  t.eq(wrong_win.spec.card.title, "Select a tile in this practice window")
  assert(wrong_win.spec.card.body.text:find("Focus the practice window", 1, true), wrong_win.spec.card.body.text)

  -- Focus on a floating pane before Step 7: rejected with explanation.
  t.workspace { focused_window = "window-2", focused_pane = floater }
  t.overlay_action("guide", "begin")
  local floating_card = t.overlays()[1]
  t.eq(floating_card.spec.card.title, "Select a tile in this practice window")
  assert(floating_card.spec.card.body.text:find("floating", 1, true), floating_card.spec.card.body.text)

  -- Focusing the tiled pane binds cleanly to Step 1.
  t.workspace { focused_window = "window-2", focused_pane = tile }
  t.overlay_action("guide", "begin")
  t.eq(t.overlays()[1].spec.observe, "pane.split_right")
  t.eq(t.overlays()[1].spec.at.pane, tile.id)
end)
