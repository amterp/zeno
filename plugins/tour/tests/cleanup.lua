local t = require("zeno.test")

-- The split the person makes on step 1, as the layout has it before the window reports that the
-- keyboard moved to the new pane.
local function split_made(first, second, window, tab)
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = window or "window-2", tabs = { { id = tab or "tab-practice", layout = {
        axis = "columns", ratio = 0.5,
        first = { pane = first.id, daemon = "local" },
        second = { pane = second.id, daemon = "local" },
      } } } },
    },
  }
end

-- The demo agent as it opens, under the second pane.
local function agent_placed(first, second, agent)
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-practice", layout = {
        axis = "columns", ratio = 0.5,
        first = { pane = first.id, daemon = "local" },
        second = {
          axis = "rows", ratio = 0.5,
          first = { pane = second.id, daemon = "local" },
          second = { pane = agent.id, daemon = "local" },
        },
      } } } },
    },
  }
end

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
  split_made(otter, birch)
  t.overlay_applied("guide")
  for _ = 1, 3 do t.overlay_action("guide", "skip") end
  local made = t.expect_intent { intent = "new" }
  local maple = t.pane { callsign = "maple" }
  t.finish(made, "done", { pane = maple.id, callsign = "maple" })
  agent_placed(otter, birch, maple)
  t.expect_no_intent()
  return otter, maple, birch
end

local function to_helper(maple)
  t.overlay_action("guide", "skip")
  t.expect_no_intent()
  t.overlay_action("guide", "run")
  local helper = t.expect_intent { intent = "new" }
  local ember = t.pane { callsign = "ember", parent = maple.id, hidden = true, quiet = true }
  t.finish(helper, "done", { pane = ember.id, callsign = "ember" })
  t.expect_intent { intent = "post" }
  return ember
end

local function to_canvas(helper)
  t.overlay_action("guide", "skip")
  t.eq(t.expect_intent { intent = "close" }.pane, helper.id)
  t.expect_no_intent()
  t.overlay_action("guide", "run")
  local opened = t.expect_intent { intent = "canvas_open" }
  local cedar = t.pane { callsign = "cedar", canvas = { kind = "html" } }
  t.finish(opened, "done", { pane = cedar.id, callsign = "cedar" })
  return cedar
end

local function has(text, wanted)
  assert(text and text:find(wanted, 1, true), ("%q does not hold %q"):format(tostring(text), wanted))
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

t.case("Back from the helper step closes the helper and offers the agent's run again", function()
  local _, maple = at_act_two()
  local ember = to_helper(maple)
  t.overlay_action("guide", "back")
  t.eq(title(), "5/10  Watch agents at a glance")
  t.eq(t.expect_intent { intent = "close" }.pane, ember.id)
  t.eq(t.overlays()[1].spec.card.actions[2].label, "Start the agent")
  t.expect_no_intent()
end)

t.case("Replay on the helper step closes the first helper before starting another", function()
  local _, maple = at_act_two()
  local ember = to_helper(maple)
  t.advance("16s")
  t.overlay_action("guide", "replay")
  t.eq(t.expect_intent { intent = "close" }.pane, ember.id)
  local again = t.expect_intent { intent = "new" }
  t.eq(again.helper_of, maple.id)
end)

t.case("a helper that starts after the tour moved on is closed at once", function()
  local _, maple = at_act_two()
  t.overlay_action("guide", "skip")
  t.overlay_action("guide", "run")
  local helper = t.expect_intent { intent = "new" }
  t.overlay_action("guide", "back")
  local late = t.pane { callsign = "ember", parent = maple.id }
  t.finish(helper, "done", { pane = late.id, callsign = "ember" })
  t.eq(t.expect_intent { intent = "close" }.pane, late.id)
  t.expect_no_intent()
end)

t.case("Pause takes down the canvas and the demo agent, and Resume offers the canvas again", function()
  local _, maple, birch = at_act_two()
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
  t.eq(agent.placement, { beside = birch.id, split = "down" })
  local rowan = t.pane { callsign = "rowan" }
  t.finish(agent, "done", { pane = rowan.id, callsign = "rowan" })
  t.expect_no_intent()
  t.overlay_action("guide", "run")
  local reopened = t.expect_intent { intent = "canvas_open" }
  t.eq(reopened.beside.pane, rowan.id)
end)

t.case("a canvas the person closes can be opened again and does not end the tour", function()
  local otter, maple = at_act_two()
  local cedar = to_canvas(to_helper(maple))
  t.close(cedar)
  t.overlay_feedback("guide", { signal = "ended", reason = "target_gone" })
  t.eq(title(), "7/10  Interactive canvases")
  t.expect_no_intent()
  t.overlay_action("guide", "run")
  t.eq(t.expect_intent { intent = "canvas_open" }.beside.pane, otter.id)
end)

t.case("the canvas takes room from the wider practice pane", function()
  local first, maple = at_act_two()
  local helper = to_helper(maple)
  local other = t.pane { callsign = "other" }
  local function leaf(pane) return { pane = pane.id, daemon = "local" } end
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-practice", layout = {
        axis = "columns", ratio = 0.5, first = leaf(first),
        second = { axis = "columns", ratio = 0.5, first = leaf(other), second = leaf(maple) },
      } } } },
    },
  }
  t.overlay_action("guide", "skip")
  t.eq(t.expect_intent { intent = "close" }.pane, helper.id)
  t.overlay_action("guide", "run")
  local canvas = t.expect_intent { intent = "canvas_open" }
  t.eq(canvas.beside, { pane = first.id, side = "left", ratio_percent = 40 })
  t.expect_no_intent()
end)

-- The demo agent opens under the second pane, so a small window leaves the canvas no room beside
-- the agent, and it takes the full height beside the first pane.
for _, example in ipairs({
  { name = "beside even panes", ratio = 0.5,
    want = { on = "first", side = "left", ratio_percent = 40 } },
  { name = "beside a narrowed second pane", ratio = 0.75,
    want = { on = "first", side = "left", ratio_percent = 40 } },
  { name = "beside a narrowed first pane", ratio = 0.25,
    want = { on = "agent", side = "right", ratio_percent = 40 } },
  { name = "beside an agent as tall as the window", ratio = 0.4, second_closed = true,
    want = { on = "agent", side = "right", ratio_percent = 40 } },
}) do
  t.case("the canvas has room " .. example.name, function()
    local otter, maple, birch = at_act_two()
    local helper = to_helper(maple)
    t.workspace {
      windows = {
        { id = "window-1", tabs = { { id = "tab-work" } } },
        { id = "window-2", tabs = { { id = "tab-practice", layout = {
          axis = "columns", ratio = example.ratio,
          first = { pane = otter.id, daemon = "local" },
          second = example.second_closed and { pane = maple.id, daemon = "local" } or {
            axis = "rows", ratio = 0.5,
            first = { pane = birch.id, daemon = "local" },
            second = { pane = maple.id, daemon = "local" },
          },
        } } } },
      },
    }
    t.overlay_action("guide", "skip")
    t.eq(t.expect_intent { intent = "close" }.pane, helper.id)
    t.overlay_action("guide", "run")
    local want = example.want
    t.eq(t.expect_intent { intent = "canvas_open" }.beside, {
      pane = want.on == "first" and otter.id or maple.id,
      side = want.side, ratio_percent = want.ratio_percent,
    })
  end)
end

t.case("a question skipped stays the one question, and only ending the tour forgets it", function()
  local _, maple = at_act_two()
  local cedar = to_canvas(to_helper(maple))
  t.eq(t.run_action("canvas_reply", { ttl_hours = 40 }).exit, 0)
  t.overlay_action("guide", "continue")
  t.eq(title(), "8/10  Answer from anywhere")
  t.eq(t.expect_intent { intent = "close" }.pane, cedar.id)
  t.overlay_action("guide", "run")
  local asked = t.expect_intent { intent = "post" }
  t.eq(asked.to, { "@human" })
  has(asked.body, "Rotate token TTL from 24h to 40h?")

  -- A posted question cannot be taken back, so Skip keeps it and Back shows it again rather
  -- than posting a second copy.
  t.overlay_action("guide", "skip")
  t.eq(title(), "9/10  Built to be programmable")
  t.overlay_action("guide", "back")
  t.eq(title(), "8/10  Answer from anywhere")
  t.expect_no_intent()

  -- Answering it once the tour moved on changes nothing on the card.
  t.overlay_action("guide", "skip")
  t.answer_post(asked.operation, { answer = "Approve" })
  t.eq(title(), "9/10  Built to be programmable")

  -- A plugin may only change its cards so often, and this case has pressed a lot at once.
  t.advance("1m")
  -- Leaving the tour forgets an unanswered question.
  t.overlay_action("guide", "back")
  t.overlay_action("guide", "run")
  local again = t.expect_intent { intent = "post" }
  for _, button in ipairs({ "skip", "next", "skip_finish", "close_window" }) do
    t.overlay_action("guide", button)
  end
  local closing = t.expect_intent { intent = "window.close", window = "window-2" }
  t.window_closed("window-2")
  t.finish(closing, "done")
  t.expect_cancel(again.operation)
end)

for _, example in ipairs({
  { hours = 24, question = "Keep token TTL at 24h?", options = { "Keep 24h", "Ask later" } },
  { hours = 12, question = "Rotate token TTL from 24h to 12h?", options = { "Approve", "Keep 24h", "Ask later" } },
  { question = "Rotate token TTL from 24h to 12h?", options = { "Approve", "Keep 24h", "Ask later" } },
}) do
  t.case("the follow-up reflects the canvas reply " .. tostring(example.hours), function()
    local _, maple = at_act_two()
    local canvas = to_canvas(to_helper(maple))
    if example.hours then
      t.eq(t.run_action("canvas_reply", { ttl_hours = example.hours }).exit, 0)
      t.overlay_action("guide", "continue")
    else
      t.overlay_action("guide", "skip")
    end
    t.eq(t.expect_intent { intent = "close" }.pane, canvas.id)
    t.overlay_action("guide", "run")
    local ask = t.expect_intent { intent = "post" }
    has(ask.body, example.question)
    t.eq(ask.options, example.options)
    if example.hours == 24 then
      t.overlay_action("guide", "back")
      t.overlay_action("guide", "run")
      local reopened = t.expect_intent { intent = "canvas_open" }
      t.finish(reopened, "done", { pane = canvas.id, callsign = "cedar" })
      t.eq(t.run_action("canvas_reply", { ttl_hours = 12 }).exit, 1)
      t.eq(title(), "7/10  Interactive canvases")
      t.expect_no_intent()
    end
  end)
end

t.case("a question refused before it was posted says so on the card", function()
  local _, maple = at_act_two()
  to_canvas(to_helper(maple))
  t.overlay_action("guide", "skip")
  t.refuse("rate_limited")
  t.overlay_action("guide", "run")
  t.eq(title(), "8/10  Answer from anywhere")
  t.eq(t.overlays()[1].spec.card.status,
    "Could not post the question (rate_limited). Try again, or Skip to go on.")
  t.eq(t.overlays()[1].spec.card.actions[2].label, "Ask me")
  t.refuse()
  t.overlay_action("guide", "skip")
  t.eq(title(), "9/10  Built to be programmable")
end)

t.case("a demo agent refused at once says why instead of starting forever", function()
  local otter = t.pane { callsign = "otter" }
  t.run_action("start", {}, { interactive = true })
  local asked = t.expect_intent { intent = "window.new" }
  t.workspace {
    windows = { { id = "window-2", tabs = { { id = "tab-practice" } } } },
    focused_window = "window-2",
    focused_pane = otter,
  }
  t.finish(asked, "done", { window = "window-2" })
  t.resumed()
  t.overlay_action("guide", "begin")
  for _ = 1, 3 do t.overlay_action("guide", "skip") end
  t.refuse("rate_limited")
  t.overlay_action("guide", "skip")
  t.eq(title(), "5/10  Watch agents at a glance")
  t.eq(t.overlays()[1].spec.card.status,
    "Could not start the demo agent (rate_limited). Try again, or Skip to go on.")
  t.eq(t.overlays()[1].spec.card.body.markdown:find("idle for now", 1, true), nil)
end)

t.case("a demo agent that starts after Back closes only its own pane", function()
  local otter = t.pane { callsign = "otter" }
  t.run_action("start", {}, { interactive = true })
  local asked = t.expect_intent { intent = "window.new" }
  t.workspace {
    windows = { { id = "window-2", tabs = { { id = "tab-practice" } } } },
    focused_window = "window-2",
    focused_pane = otter,
  }
  t.finish(asked, "done", { window = "window-2" })
  t.resumed()
  t.overlay_action("guide", "begin")
  local birch = t.pane { callsign = "birch" }
  split_made(otter, birch)
  t.overlay_applied("guide")
  for _ = 1, 3 do t.overlay_action("guide", "skip") end
  local made = t.expect_intent { intent = "new" }
  t.overlay_action("guide", "back")
  local late = t.pane { callsign = "maple" }
  t.finish(made, "done", { pane = late.id, callsign = "maple" })
  t.eq(t.expect_intent { intent = "close" }.pane, late.id)
  -- Neither practice pane was touched.
  t.expect_no_intent()
  t.eq(title(), "4/10  Float otter over this tab")
end)

t.case("a helper that never replies is reported, not replied for", function()
  local _, maple = at_act_two()
  to_helper(maple)
  t.advance("16s")
  t.eq(t.overlays()[1].spec.card.status, "ember has not replied. Replay to try again, or Continue.")
  t.eq(t.overlays()[1].spec.card.body.markdown:find("The helper's message wakes", 1, true), nil)
end)

t.case("a helper's late reply takes back the notice that it has not replied", function()
  local _, maple = at_act_two()
  local ember = to_helper(maple)
  t.advance("16s")
  local name = "tour-helper-" .. ember.id
  t.group { group = "maple+helper", members = { "maple", name } }
  t.post { group = "maple+helper", author = name, to = { "maple" }, body = "All covered." }
  t.eq(t.overlays()[1].spec.card.status, "ember replied and woke maple, then closed.")
end)

t.case("a helper's reply leaves the notice that the demo agent is starting again", function()
  local _, maple = at_act_two()
  local ember = to_helper(maple)
  t.close(maple)
  t.overlay_feedback("guide", { signal = "ended", reason = "target_gone" })
  t.eq(t.overlays()[1].spec.card.status, "Starting an offline demo agent...")
  local name = "tour-helper-" .. ember.id
  t.group { group = "maple+helper", members = { "maple", name } }
  t.post { group = "maple+helper", author = name, to = { "maple" }, body = "All covered." }
  t.eq(t.overlays()[1].spec.card.status, "Starting an offline demo agent...")
end)

t.case("Restart leaves the person's second pane open", function()
  at_act_two()
  for _, button in ipairs({ "skip", "skip", "skip", "skip", "next", "skip_finish" }) do
    t.overlay_action("guide", button)
  end
  t.intents()
  t.overlay_action("guide", "restart")
  t.eq(title(), "Welcome to Zeno")
  t.expect_no_intent()
end)

t.case("the tour will not bind to a tab moved into the practice window", function()
  local otter = t.pane { callsign = "otter" }
  local work = t.pane { callsign = "raven" }
  t.run_action("start", {}, { interactive = true })
  local asked = t.expect_intent { intent = "window.new" }
  t.workspace {
    windows = { { id = "window-2", tabs = { { id = "tab-practice" } } } },
    focused_window = "window-2",
    focused_pane = otter,
  }
  t.finish(asked, "done", { window = "window-2" })
  t.resumed()
  t.workspace {
    windows = {
      { id = "window-2", tabs = { { id = "tab-practice" }, { id = "tab-work" } },
        active_tab = "tab-work" },
    },
    focused_window = "window-2",
    focused_pane = work,
  }
  t.tab_reordered("window-2", { "tab-practice", "tab-work" })
  t.overlay_action("guide", "begin")
  t.eq(title(), "Select a tiled pane in this practice window")
  has(t.overlays()[1].spec.card.body.markdown, "not opened for the tour")
  t.overlay_action("guide", "leave")
  t.expect_no_intent()
end)

t.case("Restart from the finish removes the badge and starts again in the same window", function()
  local otter = at_act_two()
  for _, button in ipairs({ "skip", "skip", "skip", "skip", "next" }) do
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

t.case("Close practice window waits before closing the practice tabs", function()
  at_act_two()
  for _, button in ipairs({ "skip", "skip", "skip", "run", "skip", "next", "skip_finish" }) do
    t.overlay_action("guide", button)
  end
  t.intents()
  local finish = t.overlays()[1].spec.card
  t.eq(finish.actions[1].label, "Close practice window")
  has(finish.body.markdown, "Needs You")
  t.overlay_action("guide", "close_window")
  local closing = t.expect_intent { intent = "window.close", window = "window-2" }
  t.expect_no_intent()
  t.window_closed("window-2")
  t.finish(closing, "done")
  t.eq(t.expect_intent { intent = "tab.close" }.tab, "tab-practice")
  t.eq(#t.overlays(), 0)
end)

t.case("a refused window close offers to close only the practice tabs", function()
  at_act_two()
  for _, button in ipairs({ "skip", "skip", "skip", "skip", "next", "skip_finish" }) do
    t.overlay_action("guide", button)
  end
  t.intents()
  t.overlay_action("guide", "close_window")
  local closing = t.expect_intent { intent = "window.close", window = "window-2" }
  t.finish(closing, "refused", { reason = "cannot" })
  local finish = t.overlays()[1].spec.card
  t.eq(finish.actions[1].label, "Close practice tabs")
  has(finish.status, "Could not close the practice window")
  t.expect_no_intent()
end)

t.case("the last open window offers to close only the practice tabs", function()
  at_act_two()
  t.window_closed("window-1")
  for _, button in ipairs({ "skip", "skip", "skip", "run", "skip", "next", "skip_finish" }) do
    t.overlay_action("guide", button)
  end
  t.intents()
  local finish = t.overlays()[1].spec.card
  t.eq(finish.actions[1].label, "Close practice tabs")
  has(finish.body.markdown, "The window stays open.")
  t.overlay_action("guide", "close_tabs")
  t.eq(t.expect_intent { intent = "tab.close" }.tab, "tab-practice")
  t.eq(#t.cancels(), 1)
  t.expect_no_intent()
end)

t.case("Close practice tabs leaves tabs moved into the window", function()
  at_act_two()
  -- Two tabs moved into the practice window from elsewhere, which hold the person's own work.
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-practice" }, { id = "tab-new" }, { id = "tab-imported" } } },
    },
  }
  t.tab_reordered("window-2", { "tab-practice", "tab-new", "tab-imported" })
  for _, button in ipairs({ "skip", "skip", "skip", "skip", "next", "skip_finish" }) do
    t.overlay_action("guide", button)
  end
  t.intents()
  t.eq(t.overlays()[1].spec.card.actions[1].label, "Close practice tabs")
  t.overlay_action("guide", "close_tabs")
  t.eq(#t.overlays(), 0)
  local closed = {}
  for _, intent in ipairs(t.intents()) do
    if intent.intent == "tab.close" then closed[#closed + 1] = intent.tab end
  end
  t.eq(closed, { "tab-practice" })
  t.eq(t.run_action("resume", {}, { interactive = true }).exit, 1)
end)

t.case("a daemon that restarts under the demo agent gets it a new pane", function()
  local _, maple = at_act_two()
  t.restart("1m")
  t.run_action("resume", {}, { interactive = true })
  t.finish(t.expect_intent { intent = "window.focus" }, "done")
  t.eq(t.resumed().exit, 0)
  t.eq(title(), "5/10  Watch agents at a glance")
  local made = t.expect_intent { intent = "new" }
  local rowan = t.pane { callsign = "rowan" }
  t.finish(made, "done", { pane = rowan.id, callsign = "rowan" })
  t.eq(t.expect_intent { intent = "close" }.pane, maple.id)
end)

t.case("the audit's recap comes when the agent's done is cleared as seen", function()
  local _, maple = at_act_two()
  local function shows(status)
    t.update_pane(maple, { program_status = status })
  end
  t.overlay_action("guide", "run")
  shows { { id = "tour/demo", app = "demo-agent", state = "working", title = "", since_ms = 1 } }
  t.eq(t.overlays()[1].spec.card.actions[2].id, "pause")
  shows {}
  t.eq(t.overlays()[1].spec.card.actions[2].id, "continue")
end)
