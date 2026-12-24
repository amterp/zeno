local t = require("zeno.test")

local function begin_at_step_one(opts)
  opts = opts or {}
  local pane = opts.pane or t.pane { callsign = "otter" }
  local ran = t.run_action("start", {}, { interactive = true })
  t.eq(ran.waits, true)
  local asked = t.expect_intent { intent = "window.new" }
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-practice" } } },
    },
    focused_window = "window-2",
    focused_pane = pane,
  }
  t.finish(asked, "done", { window = "window-2" })
  t.eq(t.resumed().exit, 0)
  t.overlay_action("guide", "begin")
  t.eq(t.overlays()[1].spec.observe, "pane.split_right")
  return pane
end

local function resume_ok()
  local ran = t.run_action("resume", {}, { interactive = true })
  t.eq(ran.waits, true)
  local focus = t.expect_intent { intent = "window.focus", window = "window-2" }
  t.finish(focus, "done")
  local done = t.resumed()
  t.eq(done.exit, 0, done.stderr)
end

t.case("pause, dismiss, reload, and restart preserve progress for resume", function()
  begin_at_step_one()
  t.overlay_applied("guide") -- advance to step 2
  t.eq(t.overlays()[1].spec.observe, "pane.selected")

  -- Dismiss pauses without losing progress.
  t.overlay_feedback("guide", { signal = "dismissed" })
  t.eq(#t.overlays(), 0)
  resume_ok()
  t.eq(t.overlays()[1].spec.observe, "pane.selected")

  -- Reload clears live overlays; Resume restores step 2.
  t.reload()
  t.eq(#t.overlays(), 0)
  resume_ok()
  t.eq(t.overlays()[1].spec.observe, "pane.selected")

  -- Restart flushes store and clears live overlays; Resume restores step 2.
  t.restart()
  t.eq(#t.overlays(), 0)
  resume_ok()
  t.eq(t.overlays()[1].spec.observe, "pane.selected")
end)

t.case("window.closed and resync pause cleanly while ignoring other windows", function()
  begin_at_step_one()

  -- Closing a different window leaves the practice overlay untouched.
  t.window_closed("window-1")
  t.eq(#t.overlays(), 1)

  -- Closing the practice window pauses the tour without deleting progress.
  t.window_closed("window-2")
  t.eq(#t.overlays(), 0)
  resume_ok()
  t.eq(t.overlays()[1].spec.observe, "pane.split_right")

  -- Resync pauses cleanly; Resume restores the step.
  t.overlay_feedback("guide", { signal = "resync" })
  t.eq(#t.overlays(), 0)
  resume_ok()
  t.eq(t.overlays()[1].spec.observe, "pane.split_right")
end)

t.case("closing the practice pane offers recovery and rebinds on continue here", function()
  local first = begin_at_step_one()
  local second = t.pane { callsign = "finch" }
  t.overlay_applied("guide") -- step 2

  -- Target disappears while active -> recovery card.
  t.close(first)
  t.overlay_feedback("guide", { signal = "ended", reason = "target_gone" })
  local recovery = t.overlays()[1]
  t.eq(recovery.spec.card.title, "Practice pane closed")
  t.eq(recovery.spec.tab, t.null)
  t.eq(recovery.spec.card.actions, {
    { id = "begin", label = "Continue here" },
    { id = "close_window", label = "Close practice window" },
  })

  -- Continue here rebinds to the currently focused tile in the practice window.
  t.workspace { focused_window = "window-2", focused_pane = second }
  t.overlay_action("guide", "begin")
  local resumed = t.overlays()[1]
  t.eq(resumed.spec.observe, "pane.selected")
  t.eq(resumed.spec.at.pane, second.id)

  -- Closing the pane while paused makes Resume enter recovery automatically.
  t.overlay_action("guide", "pause")
  t.close(second)
  resume_ok()
  t.eq(t.overlays()[1].spec.card.title, "Practice pane closed")

  -- The tab closes after the window, so the empty window never opens a replacement terminal.
  t.overlay_action("guide", "close_window")
  t.window_closed("window-2")
  t.finish(t.expect_intent { intent = "window.close", window = "window-2" }, "done")
  t.eq(#t.overlays(), 0)
  local closed = t.expect_intent { intent = "tab.close" }
  t.eq(closed.tab, "tab-practice")
  t.expect_no_intent()
  t.eq(t.run_action("resume", {}, { interactive = true }).exit, 1)
end)

t.case("moving the practice tab out of the practice window offers to bring it back", function()
  local pane = begin_at_step_one()
  t.overlay_applied("guide") -- step 2

  -- Move tab-practice into window-1; practice window stays open with another tab.
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" }, { id = "tab-practice" } } },
      { id = "window-2", tabs = { { id = "tab-other" } } },
    },
    focused_window = "window-1",
    focused_pane = pane,
  }
  t.tab_reordered("window-1", { "tab-work", "tab-practice" })

  -- Tour stays in window-2 and never follows into window-1.
  local moved = t.overlays()[1]
  t.eq(moved.spec.window, "window-2")
  t.eq(moved.spec.card.title, "Practice tab moved")

  -- Clicking Bring tab back moves and focuses the tab in window-2 via workspace.batch.
  t.overlay_action("guide", "bring_back")
  local batch = t.expect_intent { intent = "workspace.batch" }
  t.eq(batch.changes, {
    { verb = "tab.reorder", tab = "tab-practice", window = "window-2" },
    { verb = "tab.focus", tab = "tab-practice" },
  })
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-other" }, { id = "tab-practice" } }, active_tab = "tab-practice" },
    },
    focused_window = "window-2",
    focused_pane = pane,
  }
  t.finish(batch, "done")
  t.eq(t.overlays()[1].spec.observe, "pane.selected")
  t.eq(t.overlays()[1].spec.tab, "tab-practice")
end)

t.case("a second start is refused while the first is under way, and later goes on with the tour", function()
  local first = t.run_action("start", {}, { interactive = true })
  t.eq(first.waits, true)
  local second = t.run_action("start", {}, { interactive = true })
  t.eq(second.exit, 1)
  assert(second.stderr:find("already starting", 1, true), second.stderr)

  local asked = t.expect_intent { intent = "window.new" }
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-practice" } } },
    },
  }
  t.finish(asked, "done", { window = "window-2" })
  t.eq(t.resumed().exit, 0)

  -- Starting again while window-2 is there brings it forward, with its card as it was.
  local card = t.overlays()[1].generation
  local function start_again()
    t.eq(t.run_action("start", {}, { interactive = true }).waits, true)
    t.finish(t.expect_intent { intent = "window.focus", window = "window-2" }, "done")
    t.eq(t.resumed().exit, 0)
    t.expect_no_intent()
    t.eq(#t.overlays(), 1)
  end
  start_again()
  t.eq(t.overlays()[1].generation, card)

  -- A paused tour goes on from where it was.
  t.overlay_feedback("guide", { signal = "dismissed" })
  t.eq(#t.overlays(), 0)
  start_again()
  t.eq(t.overlays()[1].spec.card.title, "Welcome to Zeno")
end)

t.case("starting again shows a card that is out of sight, or offers a way on", function()
  local otter = begin_at_step_one()
  local function shows(tabs, active)
    t.workspace {
      windows = {
        { id = "window-1", tabs = { { id = "tab-work" } } },
        { id = "window-2", tabs = tabs, active_tab = active },
      },
      focused_window = "window-2",
      focused_pane = otter,
    }
  end
  local function start_again()
    t.run_action("start", {}, { interactive = true })
    t.finish(t.expect_intent { intent = "window.focus", window = "window-2" }, "done")
  end

  shows({ { id = "tab-practice" }, { id = "tab-other" } }, "tab-other")
  t.tab_reordered("window-2", { "tab-practice", "tab-other" })
  start_again()
  t.eq(t.expect_intent { intent = "tab.focus" }.tab, "tab-practice")
  t.eq(t.overlays()[1].spec.card.title, "1/10  Split your workspace")

  shows({ { id = "tab-other" } }, "tab-other")
  start_again()
  t.expect_no_intent()
  t.eq(t.overlays()[1].spec.card.title, "Practice pane closed")
end)

t.case("discarded practice window offers start over on start and resume", function()
  begin_at_step_one()
  t.overlay_action("guide", "pause")

  -- Practice window-2 is discarded; only window-1 remains.
  t.workspace {
    windows = { { id = "window-1", tabs = { { id = "tab-work" } } } },
    focused_window = "window-1",
    focused_pane = t.null,
  }

  -- Cancel leaves saved tour untouched.
  local cancel_prompt = t.run_action("start", {}, { interactive = true })
  assert(cancel_prompt.prompt, "expected Start over prompt")
  t.eq(cancel_prompt.prompt.options, { "Start over", "Cancel" })
  t.eq(t.answer_prompt("Cancel", cancel_prompt).exit, 0)
  t.expect_no_intent()

  -- Start over opens a fresh practice window.
  local restart_prompt = t.run_action("start", {}, { interactive = true })
  assert(restart_prompt.prompt, "expected Start over prompt")
  local waiting = t.answer_prompt("Start over", restart_prompt)
  t.eq(waiting.waits, true)
  local asked = t.expect_intent { intent = "window.new" }
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-3", tabs = { { id = "tab-practice-3" } } },
    },
    focused_window = "window-3",
    focused_pane = t.null,
  }
  t.finish(asked, "done", { window = "window-3" })
  t.eq(t.resumed().exit, 0)
  t.eq(t.overlays()[1].spec.window, "window-3")
  t.eq(t.overlays()[1].spec.card.title, "Welcome to Zeno")

  -- Resume when window.focus is refused offers Start over or Leave tour.
  t.overlay_feedback("guide", { signal = "dismissed" })
  local resuming = t.run_action("resume", {}, { interactive = true })
  t.eq(resuming.waits, true)
  local focus = t.expect_intent { intent = "window.focus", window = "window-3" }
  t.finish(focus, "refused", { reason = "no_pane" })
  local prompt = t.resumed()
  assert(prompt.prompt, "expected Resume recovery prompt")
  t.eq(prompt.prompt.options, { "Start over", "Leave tour" })
  t.eq(t.answer_prompt("Leave tour", prompt).exit, 0)
  t.eq(t.run_action("resume", {}, { interactive = true }).exit, 1)
end)

t.case("failed store saves keep reload working and leave restart clean", function()
  begin_at_step_one()
  -- Persist step 1 to disk first.
  t.advance("1s")

  -- Fail saves before advancing to step 2.
  t.fail_saves(true)
  t.overlay_applied("guide") -- step 2 in memory only
  t.eq(t.overlays()[1].spec.observe, "pane.selected")

  -- Reload keeps in-memory step 2 even while saves fail.
  t.reload()
  t.eq(#t.overlays(), 0)
  resume_ok()
  t.eq(t.overlays()[1].spec.observe, "pane.selected")

  -- Restart drops unsaved step 2 cleanly back to last persisted step 1.
  t.restart()
  t.fail_saves(false)
  t.eq(#t.overlays(), 0)
  resume_ok()
  t.eq(t.overlays()[1].spec.observe, "pane.split_right")
end)

t.case("reused window name after discarding practice window never targets work window", function()
  local work_pane = t.pane { id = "p-work", callsign = "raven", state = "idle" }
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-practice" } } },
    },
    focused_window = "window-2",
    focused_pane = t.null,
  }
  local started = t.run_action("start", {}, { interactive = true })
  t.eq(started.waits, true)
  local asked = t.expect_intent { intent = "window.new" }
  t.finish(asked, "done", { window = "window-2" })
  t.eq(t.resumed().exit, 0)
  t.eq(t.overlays()[1].spec.card.title, "Welcome to Zeno")

  -- Practice window-2 closes and is discarded; a work window reuses window-2 with a different tab.
  t.window_closed("window-2")
  t.eq(#t.overlays(), 0)
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-work-new" } } },
    },
    focused_window = "window-2",
    focused_pane = work_pane,
  }

  -- Resume must not focus or publish into the reused work window.
  local resume_prompt = t.run_action("resume", {}, { interactive = true })
  t.expect_no_intent()
  t.eq(#t.overlays(), 0)
  assert(resume_prompt.prompt, "expected unavailable-window prompt on resume")
  t.eq(resume_prompt.prompt.options, { "Start over", "Leave tour" })
  t.eq(t.dismiss_prompt(resume_prompt).exit, 1)

  -- Start offers Start over rather than refusing as already in progress.
  local start_prompt = t.run_action("start", {}, { interactive = true })
  assert(start_prompt.prompt, "expected Start over prompt on reused window name")
  t.eq(start_prompt.prompt.options, { "Start over", "Cancel" })
  local waiting = t.answer_prompt("Start over", start_prompt)
  t.eq(waiting.waits, true)
  local fresh = t.expect_intent { intent = "window.new" }
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-work-new" } } },
      { id = "window-3", tabs = { { id = "tab-practice-fresh" } } },
    },
    focused_window = "window-3",
    focused_pane = t.null,
  }
  t.finish(fresh, "done", { window = "window-3" })
  t.eq(t.resumed().exit, 0)
  t.eq(t.overlays()[1].spec.window, "window-3")
end)

t.case("moved tab recovery still resumes genuine practice window but rejects reused name", function()
  local pane = begin_at_step_one()
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" }, { id = "tab-practice" } } },
      { id = "window-2", tabs = { { id = "tab-other" } } },
    },
    focused_window = "window-1",
    focused_pane = pane,
  }
  t.tab_reordered("window-1", { "tab-work", "tab-practice" })
  t.eq(t.overlays()[1].spec.card.title, "Practice tab moved")

  -- Pause and resume while window-2 still holds tab-other: resumes cleanly into window-2.
  t.overlay_feedback("guide", { signal = "dismissed" })
  t.eq(#t.overlays(), 0)
  resume_ok()
  t.eq(t.overlays()[1].spec.window, "window-2")
  t.eq(t.overlays()[1].spec.card.title, "Practice tab moved")

  -- Discard window-2 and reuse its name for a work window: resume refuses to touch it.
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" }, { id = "tab-practice" } } },
    },
    focused_window = "window-1",
    focused_pane = pane,
  }
  t.window_closed("window-2")
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-work-reused" }, { id = "tab-practice" } } },
    },
    focused_window = "window-1",
    focused_pane = pane,
  }
  local prompt = t.run_action("resume", {}, { interactive = true })
  t.expect_no_intent()
  t.eq(#t.overlays(), 0)
  assert(prompt.prompt, "expected unavailable-window prompt after name reuse")
  t.eq(t.answer_prompt("Leave tour", prompt).exit, 0)
end)

t.case("paused tour tracks tabs moved into practice window before practice tab leaves", function()
  local pane = begin_at_step_one()
  t.overlay_action("guide", "pause")
  t.eq(#t.overlays(), 0)

  -- While paused, an existing tab moves into window-2, then tab-practice moves out to window-1.
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-practice" }, { id = "tab-imported" } } },
    },
    focused_window = "window-2",
    focused_pane = pane,
  }
  t.tab_reordered("window-2", { "tab-practice", "tab-imported" })

  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" }, { id = "tab-practice" } } },
      { id = "window-2", tabs = { { id = "tab-imported" } } },
    },
    focused_window = "window-1",
    focused_pane = pane,
  }
  t.tab_reordered("window-1", { "tab-work", "tab-practice" })

  -- Resume still recognizes window-2 as the practice window and offers Practice tab moved.
  resume_ok()
  t.eq(t.overlays()[1].spec.window, "window-2")
  t.eq(t.overlays()[1].spec.card.title, "Practice tab moved")
end)

t.case("pending resume does not republish after resync or pause", function()
  begin_at_step_one()

  -- Start a resume while the guide is active, then deliver resync before window.focus ends.
  local resuming = t.run_action("resume", {}, { interactive = true })
  t.eq(resuming.waits, true)
  local focus = t.expect_intent { intent = "window.focus", window = "window-2" }
  t.overlay_feedback("guide", { signal = "resync" })
  t.eq(#t.overlays(), 0)
  t.finish(focus, "done")
  t.eq(t.resumed().exit, 0)
  t.eq(#t.overlays(), 0)

  -- An explicit Resume afterward restores the guide.
  resume_ok()
  t.eq(t.overlays()[1].spec.observe, "pane.split_right")

  -- Same guard when Pause is clicked while a Resume focus is pending.
  local resuming_again = t.run_action("resume", {}, { interactive = true })
  t.eq(resuming_again.waits, true)
  local focus_again = t.expect_intent { intent = "window.focus", window = "window-2" }
  t.overlay_action("guide", "pause")
  t.eq(#t.overlays(), 0)
  t.finish(focus_again, "done")
  t.eq(t.resumed().exit, 0)
  t.eq(#t.overlays(), 0)
end)
