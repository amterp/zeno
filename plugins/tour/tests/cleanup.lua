local t = require("zeno.test")

-- A tour bound to otter in window-2, with birch as the second pane and the keyboard back on
-- otter, standing at step 5 with its demo agent maple running.
local function at_act_two()
  local otter = t.pane { callsign = "otter" }
  t.run_action("start", {}, { interactive = true })
  local asked = t.expect_intent { intent = "window.new" }
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-practice" } } },
    },
    focused_window = "window-2",
    focused_pane = otter,
  }
  t.finish(asked, "done", { window = "window-2" })
  t.eq(t.resumed().exit, 0)
  t.overlay_action("guide", "begin")
  local birch = t.pane { callsign = "birch" }
  t.workspace { focused_window = "window-2", focused_pane = birch }
  t.overlay_applied("guide")
  t.workspace { focused_window = "window-2", focused_pane = otter }
  for _ = 1, 3 do t.overlay_action("guide", "skip") end
  local made = t.expect_intent { intent = "new" }
  local maple = t.pane { callsign = "maple" }
  t.finish(made, "done", { pane = maple.id, callsign = "maple" })
  t.eq(t.expect_intent { intent = "close" }.pane, birch.id)
  t.expect_no_intent()
  return otter, maple
end

local function to_helper(maple)
  t.overlay_action("guide", "continue")
  local helper = t.expect_intent { intent = "new" }
  local ember = t.pane { callsign = "ember", parent = maple.id, hidden = true, quiet = true }
  t.finish(helper, "done", { pane = ember.id, callsign = "ember" })
  t.expect_intent { intent = "post" }
  return ember
end

local function to_canvas(helper)
  t.overlay_action("guide", "continue")
  t.eq(t.expect_intent { intent = "close" }.pane, helper.id)
  local opened = t.expect_intent { intent = "canvas_open" }
  local cedar = t.pane { callsign = "cedar", canvas = { kind = "html" } }
  t.finish(opened, "done", { pane = cedar.id, callsign = "cedar" })
  return cedar
end

local function title()
  return t.overlays()[1].spec.card.title
end

local function resume_ok()
  local ran = t.run_action("resume", {}, { interactive = true })
  t.eq(ran.waits, true)
  local focus = t.expect_intent { intent = "window.focus", window = "window-2" }
  t.finish(focus, "done")
  t.eq(t.resumed().exit, 0)
end

t.case("Back from the helper step closes the helper and replays the agent", function()
  local _, maple = at_act_two()
  local ember = to_helper(maple)
  t.overlay_action("guide", "back")
  t.eq(title(), "5/10  Watch agents at a glance")
  t.eq(t.expect_intent { intent = "close" }.pane, ember.id)
  t.expect_no_intent()
end)

t.case("Replay on the helper step closes the first helper before starting another", function()
  local _, maple = at_act_two()
  local ember = to_helper(maple)
  t.overlay_action("guide", "replay")
  t.eq(t.expect_intent { intent = "close" }.pane, ember.id)
  local again = t.expect_intent { intent = "new" }
  t.eq(again.helper_of, maple.id)
end)

t.case("a helper that starts after the tour moved on is closed at once", function()
  local _, maple = at_act_two()
  t.overlay_action("guide", "continue")
  local helper = t.expect_intent { intent = "new" }
  t.overlay_action("guide", "back")
  local late = t.pane { callsign = "ember", parent = maple.id }
  t.finish(helper, "done", { pane = late.id, callsign = "ember" })
  t.eq(t.expect_intent { intent = "close" }.pane, late.id)
  t.expect_no_intent()
end)

t.case("Pause takes down the canvas and the demo agent, and Resume starts both again", function()
  local _, maple = at_act_two()
  local cedar = to_canvas(to_helper(maple))
  t.eq(title(), "7/10  Interactive canvases")
  t.overlay_action("guide", "pause")
  t.eq(#t.overlays(), 0)
  t.eq(t.expect_intent { intent = "close" }.pane, cedar.id)
  t.expect_no_intent()

  -- The canvas's reply is refused while the tour is paused.
  t.eq(t.run_action("canvas_reply", { ttl_hours = 12 }).exit, 1)

  resume_ok()
  t.eq(title(), "7/10  Interactive canvases")
  local agent = t.expect_intent { intent = "new" }
  t.eq(agent.placement, { tab = maple.id, split = "right" })
  local rowan = t.pane { callsign = "rowan" }
  t.finish(agent, "done", { pane = rowan.id, callsign = "rowan" })
  t.eq(t.expect_intent { intent = "close" }.pane, maple.id)
  local reopened = t.expect_intent { intent = "canvas_open" }
  t.eq(reopened.beside.pane, rowan.id)
end)

t.case("a canvas the person closes is opened again rather than ending the tour", function()
  local _, maple = at_act_two()
  local cedar = to_canvas(to_helper(maple))
  t.close(cedar)
  t.overlay_feedback("guide", { signal = "ended", reason = "target_gone" })
  t.eq(title(), "7/10  Interactive canvases")
  t.eq(t.expect_intent { intent = "canvas_open" }.beside.pane, maple.id)
end)

t.case("Skip past the question forgets it, and a late answer changes nothing", function()
  local _, maple = at_act_two()
  local cedar = to_canvas(to_helper(maple))
  t.overlay_action("guide", "skip")
  t.eq(title(), "8/10  Answer from anywhere")
  t.eq(t.expect_intent { intent = "close" }.pane, cedar.id)
  local asked = t.expect_intent { intent = "post" }
  t.eq(asked.to, { "@human" })
  t.overlay_action("guide", "skip")
  t.eq(title(), "9/10  Built to be programmable")
  t.expect_cancel(asked.operation)
  t.answer_post(asked.operation, { answer = "Approve" })
  t.eq(title(), "9/10  Built to be programmable")
end)

t.case("Restart from the finish removes the badge and starts again in the same window", function()
  local otter = at_act_two()
  for _, button in ipairs({ "continue", "continue", "skip", "skip", "next" }) do
    t.overlay_action("guide", button)
  end
  t.eq(title(), "10/10  Try a live tweak (optional)")
  t.overlay_action("guide", "run")
  t.eq(#t.decorations(otter), 1)
  t.overlay_action("guide", "finish")
  t.eq(title(), "You are ready to go")
  -- The badge stays on the finish card, to show what the snippet did.
  t.eq(#t.decorations(otter), 1)
  t.overlay_action("guide", "restart")
  t.eq(#t.decorations(otter), 0)
  t.eq(title(), "Welcome to Zeno")
  t.eq(t.overlays()[1].spec.window, "window-2")
end)

t.case("Close practice window closes the practice tab and leaves tabs moved into the window", function()
  at_act_two()
  -- Two tabs moved into the practice window from elsewhere, which hold the person's own work.
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-practice" }, { id = "tab-new" }, { id = "tab-imported" } } },
    },
  }
  t.tab_reordered("window-2", { "tab-practice", "tab-new", "tab-imported" })
  for _, button in ipairs({ "continue", "continue", "skip", "skip", "next", "skip_finish" }) do
    t.overlay_action("guide", button)
  end
  t.intents()
  t.overlay_action("guide", "close_window")
  t.eq(#t.overlays(), 0)
  local closed = {}
  for _, intent in ipairs(t.intents()) do
    if intent.intent == "tab.close" then closed[#closed + 1] = intent.tab end
  end
  t.eq(closed, { "tab-practice" })
  t.eq(t.run_action("resume", {}, { interactive = true }).exit, 1)
end)
