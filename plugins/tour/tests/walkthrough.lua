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

local function card()
  return t.overlays()[1].spec.card
end

local function markdown()
  return card().body.markdown
end

local function has(text, wanted)
  assert(text and text:find(wanted, 1, true), ("%q does not hold %q"):format(tostring(text), wanted))
end

local function near(got, wanted)
  assert(type(got) == "number" and math.abs(got - wanted) < 1e-6,
    ("%s is not %s"):format(tostring(got), tostring(wanted)))
end

local function button_ids()
  local ids = {}
  for _, button in ipairs(card().actions) do ids[#ids + 1] = button.id end
  return ids
end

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

-- Splits once the tour has bound to `pane`, and walks the rest of Act 1 by its effects. Returns
-- the second pane.
local function through_act_one(pane)
  local birch = t.pane { callsign = "birch", state = "idle" }
  split_made(pane, birch)
  t.overlay_applied("guide") -- 1 -> 2
  t.overlay_applied("guide") -- 2 -> 3
  t.overlay_applied("guide") -- zoomed
  t.overlay_applied("guide") -- unzoomed, 3 -> 4
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = {
        { id = "tab-practice", layout = { pane = birch.id, daemon = "local" } },
      } },
    },
  }
  t.overlay_applied("guide") -- floated, 4 -> 5
  return birch
end

-- The demo agent's own report of its state.
local function reports(pane, state, title)
  t.update_pane(pane, { program_status = {
    { id = "tour/demo", app = "demo-agent", state = state, title = title or "", since_ms = 1 },
  } })
end

local READ = { "back", "run", "pause", "skip" }
local RUN = { "back", "pause", "skip" }
local RECAP = { "back", "continue", "replay", "pause" }

-- Finishes the demo agent's pane, which opens under the second pane and leaves it open.
local function agent_started(birch)
  local made = t.expect_intent { intent = "new" }
  assert(made.run:find("agent.sh", 1, true), made.run)
  assert(made.run:find("exec /bin/sh", 1, true), made.run)
  t.eq(made.env.ZDOTDIR, made.env.ZENO_TOUR_DIR)
  t.eq(made.placement, { beside = birch.id, split = "down" })
  local maple = t.pane { callsign = "maple" }
  t.finish(made, "done", { pane = maple.id, callsign = "maple" })
  t.expect_no_intent()
  return maple
end

t.case("Act 1 binds the live pane, checks each effect, and names both panes", function()
  local non_interactive = t.run_action("start")
  t.eq(non_interactive.exit, 2)
  assert(non_interactive.stderr:find("needs_window", 1, true), non_interactive.stderr)

  local pane, window_id, tab_id = start_practice_window()

  local welcome = t.overlays()[1]
  t.eq(welcome.key, "guide")
  t.eq(welcome.spec.window, window_id)
  t.eq(welcome.spec.tab, t.null)
  t.eq(welcome.spec.at.role, "window")
  t.eq(welcome.spec.at.position, "center")
  t.eq(welcome.spec.observe, t.null)
  t.eq(welcome.spec.card.title, "Welcome to Zeno")
  has(welcome.spec.card.body.markdown, "safe practice window")
  t.eq(button_ids(), { "begin", "close_window" })
  local welcome_gen = welcome.generation

  t.overlay_action("guide", "begin")

  local want = {
    { role = "pane.header", observe = "pane.split_right", shortcut = "core.split_right",
      title = "1/10  Split your workspace", way = "Split Right in the Pane menu" },
    { role = "sidebar.row", observe = "pane.selected", shortcut = "core.numbered_chord_1",
      title = "2/10  Find panes in the sidebar", way = "Click `otter` in the sidebar" },
    { role = "pane.header", observe = "tab.zoomed", shortcut = "core.zoom",
      title = "3/10  Zoom one pane", way = "Zoom Pane in the Pane menu" },
    { role = "pane.header", observe = "tab.unzoomed", shortcut = "core.zoom",
      title = "3/10  Zoom one pane", way = "Zoom Pane in the Pane menu" },
    { role = "pane.header", observe = "pane.floated", shortcut = "core.omni_bar",
      title = "4/10  Float otter over this tab", way = "Omni Bar in the Window menu" },
  }
  local birch = t.pane { callsign = "birch", state = "idle" }
  for index, step in ipairs(want) do
    local current = t.overlays()[1]
    local what = "card " .. index
    t.eq(current.spec.window, window_id, what)
    t.eq(current.spec.tab, tab_id, what)
    t.eq(current.spec.at.role, step.role, what)
    t.eq(current.spec.at.daemon, "local", what)
    t.eq(current.spec.at.pane, pane.id, what)
    t.eq(current.spec.observe, step.observe, what)
    t.eq(current.spec.emphasis, "ring", what)
    t.eq(current.spec.card.title, step.title, what)
    t.eq(current.spec.card.shortcut, step.shortcut, what)
    t.eq(button_ids(), { "back", "pause", "skip" }, what)
    -- The card has no shortcut to show once the person has removed it, so each text names
    -- another way.
    has(markdown(), step.way)
    if index == 1 then
      has(markdown(), "`otter`")
      -- A stale generation or another effect does not advance the step.
      t.overlay_applied("guide", { effect = step.observe, generation = welcome_gen })
      t.eq(card().title, step.title)
      t.overlay_applied("guide", { effect = "tab.zoomed" })
      t.eq(card().title, step.title)
      split_made(pane, birch, window_id, tab_id)
    elseif index == 2 then
      has(markdown(), "(`otter`, `birch`)")
      t.workspace { focused_window = window_id, focused_pane = pane }
    elseif index == 3 then
      has(markdown(), "`birch` stays open")
    end
    t.overlay_applied("guide")
  end
  t.eq(card().title, "5/10  Watch agents at a glance")
end)

t.case("Step 5 tiles the only practice pane again before the demo agent opens", function()
  local otter, _, tab = start_practice_window()
  t.overlay_action("guide", "begin")
  for _ = 1, 3 do t.overlay_action("guide", "skip") end
  t.update_pane(otter, { floating = { scope = "tab", tab = tab } })
  t.overlay_applied("guide")

  local tiled = t.expect_intent { intent = "workspace.batch" }
  t.eq(tiled.changes, { { verb = "pane.move", pane = otter.id, floating = false } })
  t.expect_no_intent()
  t.update_pane(otter, { floating = t.null })
  t.finish(tiled, "done")
  local made = t.expect_intent { intent = "new" }
  t.eq(made.placement, { tab = tab })
  t.finish(made, "refused", { reason = "cannot" })
  has(card().status, "Try again, or Skip")
  -- The step's button tries the start again, and goes on to run the demo.
  t.overlay_action("guide", "run")
  t.eq(button_ids(), { "back", "pause", "skip" })
  local again = t.expect_intent { intent = "new" }
  local maple = t.pane { callsign = "maple" }
  t.finish(again, "done", { pane = maple.id, callsign = "maple" })
end)

t.case("a tour paused beside its demo agent resumes on a pane that is still open", function()
  local otter = start_practice_window()
  t.overlay_action("guide", "begin")
  local birch = through_act_one(otter)
  local maple = agent_started(birch)
  t.eq(t.overlays()[1].spec.at.pane, maple.id)

  -- Pausing stops the demo agent, whose pane closes with it.
  t.overlay_action("guide", "pause")
  t.close(maple)

  t.eq(t.run_action("resume", {}, { interactive = true }).waits, true)
  t.finish(t.expect_intent { intent = "window.focus", window = "window-2" }, "done")
  t.eq(t.resumed().exit, 0)
  t.eq(card().title, "5/10  Watch agents at a glance")
  t.eq(t.overlays()[1].spec.at.pane, otter.id)

  local made = t.expect_intent { intent = "new" }
  t.eq(made.placement, { beside = birch.id, split = "down" })
  local rowan = t.pane { callsign = "rowan" }
  t.finish(made, "done", { pane = rowan.id, callsign = "rowan" })
  t.eq(t.overlays()[1].spec.at.pane, rowan.id)
end)

t.case("Act 2 runs a real demo agent, helper, canvas and question, offline", function()
  local otter = start_practice_window()
  t.overlay_action("guide", "begin")
  local birch = through_act_one(otter)

  -- Step 5: the demo agent starts in a pane of its own, and writes nothing but its scripts and
  -- its cues.
  t.eq(card().title, "5/10  Watch agents at a glance")
  t.eq(card().status, "Starting an offline demo agent...")
  t.eq(button_ids(), RUN)
  t.eq(markdown():find("idle for now", 1, true), nil)
  local maple = agent_started(birch)
  t.eq(card().status, t.null)
  has(markdown(), "`maple` is an offline demo agent")
  t.eq(t.overlays()[1].spec.at.role, "sidebar.row")
  t.eq(t.overlays()[1].spec.at.pane, maple.id)
  -- Nothing runs until its button is pressed, and the recap follows the agent's own report.
  reports(maple, "idle")
  t.eq(button_ids(), READ)
  t.overlay_action("guide", "run")
  t.eq(button_ids(), RUN)
  reports(maple, "working")
  t.eq(button_ids(), RUN)
  reports(maple, "done")
  t.eq(button_ids(), RECAP)
  has(markdown(), "`maple` worked for a few seconds")
  -- On a replay, the "done" left from the first run does not end the second.
  t.overlay_action("guide", "replay")
  t.eq(button_ids(), RUN)
  reports(maple, "done", "still the first run")
  t.eq(button_ids(), RUN)
  reports(maple, "working")
  -- A report that never comes does not strand the step.
  t.advance("16s")
  t.eq(button_ids(), RECAP)
  t.expect_no_intent()

  -- Step 6: a hidden, quiet helper of the demo agent, briefed by a real post, whose reply wakes
  -- the agent in the story and then closes it.
  t.overlay_action("guide", "continue")
  t.eq(card().title, "6/10  Helpers and agent messaging")
  t.eq(button_ids(), READ)
  t.expect_no_intent()
  t.overlay_action("guide", "run")
  t.eq(button_ids(), RUN)
  local helper = t.expect_intent { intent = "new" }
  t.eq(helper.helper_of, maple.id)
  t.eq(helper.hidden, true)
  t.eq(helper.quiet, true)
  assert(helper.run:find("helper.sh", 1, true), helper.run)
  local ember = t.pane { callsign = "ember", parent = maple.id, hidden = true, quiet = true }
  t.finish(helper, "done", { pane = ember.id, callsign = "ember" })
  local brief = t.expect_intent { intent = "post" }
  t.eq(brief.to, { ember.id })
  t.eq(card().status, "ember is checking the tests, hidden and quiet under maple.")
  -- A reply under another helper's name, as a closed helper's late one would be, is not it.
  local name = "tour-helper-" .. ember.id
  t.group { group = "maple+stale", members = { "maple", "tour-helper-p-old" } }
  t.post { group = "maple+stale", author = "tour-helper-p-old", to = { "maple" }, body = "late" }
  t.eq(card().status, "ember is checking the tests, hidden and quiet under maple.")
  t.group { group = "maple+helper", members = { "maple", name } }
  t.post {
    group = "maple+helper",
    author = name,
    to = { "maple" },
    body = "All 3 integration tests cover the 12h TTL cleanly.",
  }
  t.eq(card().status, "ember replied and woke maple, then closed.")
  t.eq(button_ids(), RECAP)
  t.advance("2s")
  local gone = t.expect_intent { intent = "close" }
  t.eq(gone.pane, ember.id)

  -- Step 7: an HTML canvas beside the agent, whose reply runs the tour's hidden action.
  t.overlay_action("guide", "continue")
  t.eq(card().title, "7/10  Interactive canvases")
  t.eq(button_ids(), READ)
  t.expect_no_intent()
  t.overlay_action("guide", "run")
  t.eq(button_ids(), RUN)
  local opened = t.expect_intent { intent = "canvas_open" }
  t.eq(opened.beside, { pane = maple.id, side = "right", ratio_percent = 40 })
  t.eq(opened.document.kind, "html")
  t.eq(opened.document.title, "Auth Refresh Audit")
  has(opened.document.body, "window.zeno")
  has(opened.document.body, "\"" .. maple.id .. "\"")
  has(opened.document.body, "Reply 12h TTL to maple")
  has(opened.document.body, 'step="any" value="12"')
  local cedar = t.pane { callsign = "cedar", canvas = { kind = "html" } }
  t.finish(opened, "done", { pane = cedar.id, callsign = "cedar" })
  t.eq(t.overlays()[1].spec.at.role, "pane.header")
  t.eq(t.overlays()[1].spec.at.pane, cedar.id)
  has(markdown(), "slider in `cedar`")

  -- The canvas's Widen buttons move the divider between the two panes, and the canvas's own
  -- divider by what keeps the canvas as wide as it was.
  has(opened.document.body, "Widen otter")
  has(opened.document.body, "Widen maple")
  has(opened.document.body, "tour.canvas_resize")
  local function laid_out(layout)
    t.workspace {
      windows = {
        { id = "window-1", tabs = { { id = "tab-work" } } },
        { id = "window-2", tabs = { { id = "tab-practice", layout = layout } } },
      },
      focused_window = "window-2",
      focused_pane = maple,
    }
  end
  local function leaf(of) return { pane = of.id, daemon = "local" } end
  local function widened(widen)
    local ran = t.run_action("canvas_resize", { widen = widen })
    t.eq(ran.waits, true, "the action waits for the resize to end")
    local batch = t.expect_intent { intent = "workspace.batch" }
    t.finish(batch, "done")
    local finished = t.resumed()
    t.eq(finished.exit, 0, finished.stderr)
    return batch.changes
  end
  -- The first pane has half the tab, and the canvas 0.4 of the agent's half: a fifth of the tab.
  laid_out {
    axis = "columns", ratio = 0.5, first = leaf(otter),
    second = { axis = "columns", ratio = 0.6, first = leaf(maple), second = leaf(cedar) },
  }
  local first = widened("first")
  t.eq(#first, 2)
  t.eq(first[1].verb, "pane.resize")
  t.eq({ first[1].pane, first[1].direction }, { otter.id, "right" })
  near(first[1].by_fraction, 0.1)
  -- The agent's side is then 0.4 of the tab, so a fifth of the tab is half of it.
  t.eq({ first[2].pane, first[2].direction }, { cedar.id, "left" })
  near(first[2].by_fraction, 0.1)
  local agent = widened("agent")
  t.eq({ agent[1].pane, agent[1].direction }, { maple.id, "left" })
  near(agent[1].by_fraction, 0.1)
  -- The agent's side is then 0.6 of the tab, of which a fifth of the tab is a third.
  t.eq({ agent[2].pane, agent[2].direction }, { cedar.id, "right" })
  near(agent[2].by_fraction, 2 / 3 - 0.6)

  -- The person's own second pane above the two of them changes none of that.
  local birch_above = {
    axis = "columns", ratio = 0.5, first = leaf(otter),
    second = {
      axis = "rows", ratio = 0.5, first = leaf(birch),
      second = { axis = "columns", ratio = 0.6, first = leaf(maple), second = leaf(cedar) },
    },
  }
  laid_out(birch_above)
  local below = widened("first")
  t.eq({ below[1].pane, below[1].direction }, { otter.id, "right" })
  t.eq({ below[2].pane, below[2].direction }, { cedar.id, "left" })
  near(below[2].by_fraction, 0.1)

  -- In a narrow tab the canvas can sit to the left of the first pane instead.
  laid_out {
    axis = "columns", ratio = 0.5,
    first = { axis = "columns", ratio = 0.4, first = leaf(cedar), second = leaf(otter) },
    second = leaf(maple),
  }
  local recovered = widened("first")
  t.eq({ recovered[1].pane, recovered[1].direction }, { otter.id, "right" })
  t.eq({ recovered[2].pane, recovered[2].direction }, { cedar.id, "left" })
  near(recovered[2].by_fraction, 0.4 - 1 / 3)

  -- With the canvas moved under both panes, the divider between them is not the canvas's too.
  laid_out {
    axis = "rows", ratio = 0.7,
    first = { axis = "columns", ratio = 0.5, first = leaf(maple), second = leaf(otter) },
    second = leaf(cedar),
  }
  local alone = widened("first")
  t.eq(#alone, 1)
  t.eq({ alone[1].pane, alone[1].direction }, { otter.id, "left" })

  -- When the canvas shares one terminal's column, either horizontal resize changes its width.
  laid_out {
    axis = "columns", ratio = 0.4,
    first = { axis = "rows", ratio = 0.4, first = leaf(otter), second = leaf(cedar) },
    second = leaf(maple),
  }
  for _, pane in ipairs({ "first", "agent" }) do
    local stacked = t.run_action("canvas_resize", { widen = pane })
    t.eq(stacked.exit, 1)
    has(stacked.stderr, "Widening either terminal would also resize the canvas")
  end
  t.expect_no_intent()

  -- An agent pane with no room left to give is not narrowed further.
  laid_out {
    axis = "columns", ratio = 0.7, first = leaf(otter),
    second = { axis = "columns", ratio = 0.15, first = leaf(maple), second = leaf(cedar) },
  }
  local full = t.run_action("canvas_resize", { widen = "first" })
  t.eq(full.exit, 1)
  has(full.stderr, "as wide as it goes")
  t.eq(t.run_action("canvas_resize", { widen = "sideways" }).exit ~= 0, true)

  -- Dragged far over, the first pane widens only as far as its divider goes, and the canvas's
  -- divider moves by what that leaves the canvas: 0.06 of the tab, of the 0.1 beside the pane.
  laid_out {
    axis = "columns", ratio = 0.85, first = leaf(otter),
    second = { axis = "columns", ratio = 0.6, first = leaf(maple), second = leaf(cedar) },
  }
  local held = widened("first")
  near(held[1].by_fraction, 0.05)
  t.eq(held[2].direction, "left")
  near(held[2].by_fraction, 0.2)

  -- With the canvas between the two panes, a resize of the first pane would move the canvas's
  -- divider and take nothing from the agent, so the button says how to get there instead.
  laid_out {
    axis = "columns", ratio = 0.6,
    first = { axis = "columns", ratio = 0.5, first = leaf(otter), second = leaf(cedar) },
    second = leaf(maple),
  }
  local apart = t.run_action("canvas_resize", { widen = "first" })
  t.eq(apart.exit, 1)
  has(apart.stderr, "side by side")

  -- A resize the daemon refuses is the action's failure, which the page shows.
  laid_out {
    axis = "columns", ratio = 0.5, first = leaf(otter),
    second = { axis = "columns", ratio = 0.6, first = leaf(maple), second = leaf(cedar) },
  }
  t.run_action("canvas_resize", { widen = "agent" })
  t.finish(t.expect_intent { intent = "workspace.batch" }, "refused", { reason = "cannot" })
  local refused = t.resumed()
  t.eq(refused.exit, 1)
  has(refused.stderr, "Could not resize")

  -- A canvas divider dragged past where a resize reaches cannot be put back where it was.
  laid_out {
    axis = "columns", ratio = 0.5, first = leaf(otter),
    second = { axis = "columns", ratio = 0.95, first = leaf(maple), second = leaf(cedar) },
  }
  local dragged = t.run_action("canvas_resize", { widen = "first" })
  t.eq(dragged.exit, 1)
  has(dragged.stderr, "as wide as it goes")
  local out_of_range = t.run_action("canvas_reply", { ttl_hours = 3 })
  t.eq(out_of_range.exit, 1)
  local replied = t.run_action("canvas_reply", { ttl_hours = 12 })
  t.eq(replied.exit, 0, replied.stderr)
  t.eq(replied.json, { ttl_hours = 12 })

  -- The reply is all the button does: the canvas stays open for another, and the card points at
  -- the pane the reply reached.
  t.expect_no_intent()
  t.eq(card().title, "7/10  Interactive canvases")
  t.eq(t.overlays()[1].spec.at.pane, maple.id)
  t.eq(button_ids(), { "back", "continue", "pause" })
  has(markdown(), "Your choice of 12h")
  t.eq(t.run_action("canvas_reply", { ttl_hours = 17 }).exit, 0)
  has(markdown(), "Your choice of 17h")
  t.expect_no_intent()
  t.overlay_action("guide", "continue")

  -- Step 8: leaving step 7 closed the canvas; a tracked question for the person, answered from
  -- the banner, finishes the step.
  local canvas_closed = t.expect_intent { intent = "close" }
  t.eq(canvas_closed.pane, cedar.id)
  t.eq(card().title, "8/10  Answer from anywhere")
  t.eq(t.overlays()[1].spec.at.role, "pane.header")
  t.eq(t.overlays()[1].spec.at.pane, maple.id)
  t.eq(button_ids(), READ)
  t.expect_no_intent()
  t.overlay_action("guide", "run")
  t.eq(button_ids(), RUN)
  local question = t.expect_intent { intent = "post" }
  t.eq(question.to, { "@human" })
  t.eq(question.options, { "Approve", "Keep 24h", "Ask later" })
  t.eq(question.track_reply, true)
  has(question.body, "Rotate token TTL from 24h to 17h?")
  t.group { group = "asked", members = { "@human", "@zeno" } }
  t.post { group = "asked", author = "@zeno", to = { "@human" }, body = "Not the tour's." }
  t.eq(t.overlays()[1].spec.at.role, "pane.header")
  t.post { group = "asked", author = "@zeno", to = { "@human" }, via_plugin = "tour",
    body = question.body }
  local at = t.overlays()[1].spec.at
  t.eq({ at.role, at.group, at.number, at.pane }, { "message", "asked", 2, t.null })
  has(markdown(), "Pick an answer under its question.")

  -- The banner takes a moment to come up. Put away for good, it leaves the card on the window.
  t.overlay_feedback("guide", { signal = "suspended", reason = "hidden" })
  t.overlay_feedback("guide", { signal = "visible", window = "window-2" })
  t.advance("2s")
  t.eq(t.overlays()[1].spec.at.role, "message")
  -- In another tab the question is only elsewhere, and no more is said of it on the way back.
  local function look_at(tab)
    t.workspace { windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-practice" }, { id = "tab-other" } }, active_tab = tab },
    } }
  end
  look_at("tab-other")
  t.overlay_feedback("guide", { signal = "suspended", reason = "hidden" })
  t.advance("5s")
  t.eq(t.overlays()[1].spec.at.role, "message")
  look_at("tab-practice")
  t.advance("2s")
  t.eq(t.overlays()[1].spec.at.role, "window.chrome")
  has(markdown(), "Window menu")
  t.eq(button_ids(), RUN)
  t.eq(t.run_action("canvas_reply", { ttl_hours = 12 }).exit, 1)
  -- A question still open cannot be asked afresh, so its step goes on from there.
  t.overlay_action("guide", "skip")
  t.overlay_action("guide", "back")
  t.eq(button_ids(), RUN)
  t.eq(t.overlays()[1].spec.at.role, "message")
  t.expect_no_intent()
  t.answer_post(question.operation, { answer = "Approve" })
  t.eq(card().title, "8/10  Answer from anywhere")
  t.eq(button_ids(), RECAP)
  t.eq(t.overlays()[1].spec.at.pane, maple.id)
  t.overlay_action("guide", "continue")
  t.eq(card().title, "9/10  Built to be programmable")
end)

t.case("Act 3 toggles the spotlight live, runs the optional snippet, and finishes", function()
  local otter = start_practice_window()
  t.overlay_action("guide", "begin")
  for _, button in ipairs({ "skip", "skip", "skip", "skip", "skip", "skip", "skip", "skip" }) do
    t.overlay_action("guide", button)
  end
  -- Skipping through Act 2 starts its agent and leaves nothing behind once past it.
  t.eq(card().title, "9/10  Built to be programmable")
  t.eq(button_ids(), { "back", "spotlight", "next", "pause" })
  has(markdown(), "```lua")
  -- The card is too narrow to scroll code sideways, so no line of it may be wider than 46.
  local code = markdown():match("```lua\n(.-)```")
  for line in code:gmatch("[^\n]+") do
    assert(utf8.len(line) <= 46, "a code line is too wide for the card: " .. line)
  end
  t.eq(t.overlays()[1].spec.emphasis, "ring")
  t.overlay_action("guide", "spotlight")
  t.eq(t.overlays()[1].spec.emphasis, "spotlight")
  t.overlay_action("guide", "spotlight")
  t.eq(t.overlays()[1].spec.emphasis, "ring")

  t.overlay_action("guide", "next")
  t.eq(card().title, "10/10  Try a live tweak (optional)")
  t.eq(button_ids(), { "back", "run", "skip_finish" })
  has(markdown(), "zeno.pane(\"otter\"):decorate(\"tour\", {")
  t.overlay_action("guide", "run")
  t.eq(#t.decorations(otter), 1)
  t.eq(t.decorations(otter)[1].kind, "badge")
  t.eq(t.decorations(otter)[1].text, "Live Lua")
  t.eq(button_ids(), { "back", "finish" })
  t.eq(card().status, "Added a Live Lua badge to otter.")

  -- Back takes the badge off again.
  t.overlay_action("guide", "back")
  t.eq(#t.decorations(otter), 0)
  t.overlay_action("guide", "next")
  t.overlay_action("guide", "skip_finish")
  local done = t.overlays()[1]
  t.eq(done.spec.at.role, "window")
  t.eq(done.spec.at.position, "center")
  t.eq(done.spec.tab, t.null)
  t.eq(done.spec.card.title, "You are ready to go")
  has(done.spec.card.body.markdown, "`zeno docs`")
  t.eq(button_ids(), { "close_window", "keep", "restart" })

  t.overlay_action("guide", "keep")
  t.eq(#t.overlays(), 0)
  t.eq(t.run_action("resume", {}, { interactive = true }).exit, 1)
end)

t.case("skipping zoom advances past both of its phases", function()
  start_practice_window()
  t.overlay_action("guide", "begin")
  t.overlay_applied("guide") -- 1 -> 2
  t.overlay_applied("guide") -- 2 -> 3
  t.eq(t.overlays()[1].spec.observe, "tab.zoomed")
  t.overlay_action("guide", "skip") -- 3 -> 4
  t.eq(t.overlays()[1].spec.observe, "pane.floated")
  t.overlay_action("guide", "back")
  t.eq(t.overlays()[1].spec.observe, "tab.zoomed")
end)

t.case("zooming or floating the other pane is explained, and does not finish the step", function()
  local otter, window, tab = start_practice_window()
  t.overlay_action("guide", "begin")
  local birch = t.pane { callsign = "birch", state = "idle" }
  split_made(otter, birch, window, tab)
  t.overlay_applied("guide")
  local function zoomed(panes)
    t.workspace {
      windows = {
        { id = "window-1", tabs = { { id = "tab-work" } } },
        { id = window, tabs = { { id = tab, zoomed = panes } } },
      },
      focused_window = window, focused_pane = otter,
    }
  end
  t.overlay_action("guide", "skip")
  zoomed { birch.id }
  t.advance("2s")
  has(markdown(), "That zoomed `birch`.")
  t.eq(card().title, "3/10  Zoom one pane")
  -- The zoom hides every other pane, and a card that points at a hidden one is hidden too.
  t.eq(t.overlays()[1].spec.at.pane, birch.id)
  zoomed {}
  t.overlay_applied("guide", { effect = "tab.unzoomed" })
  t.eq(t.overlays()[1].spec.at.pane, otter.id)
  t.eq(t.overlays()[1].spec.observe, "tab.zoomed")
  has(markdown(), "`birch` stays open")

  zoomed { birch.id }
  t.advance("2s")
  -- The window can report the end of the zoom after the card hears of it.
  t.overlay_applied("guide", { effect = "tab.unzoomed" })
  t.eq(card().title, "3/10  Zoom one pane")
  zoomed {}
  t.advance("2s")
  t.eq(t.overlays()[1].spec.at.pane, otter.id)
  t.eq(t.overlays()[1].spec.observe, "tab.zoomed")
  has(markdown(), "`birch` stays open")
  t.overlay_action("guide", "skip")

  has(markdown(), "1. Click `otter`.")
  t.update_pane(birch, { floating = { scope = "tab", tab = tab } })
  t.advance("2s")
  t.eq(card().title, "4/10  Float otter over this tab")
  has(markdown(), "That floated `birch`. Now click `otter`")
  t.update_pane(birch, { floating = t.null })
  t.advance("2s")
  has(markdown(), "1. Click `otter`.")
  t.update_pane(birch, { floating = t.null })
  t.update_pane(otter, { floating = { scope = "window", window = window } })
  t.advance("2s")
  has(markdown(), "`otter` now floats over every tab of this window")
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

  t.workspace { focused_window = "window-1", focused_pane = tile }
  t.overlay_action("guide", "begin")
  t.eq(card().title, "Select a tiled pane in this practice window")
  has(markdown(), "Focus the practice window")

  t.workspace { focused_window = "window-2", focused_pane = floater }
  t.overlay_action("guide", "begin")
  t.eq(card().title, "Select a tiled pane in this practice window")
  has(markdown(), "floating")

  t.workspace { focused_window = "window-2", focused_pane = tile }
  t.overlay_action("guide", "begin")
  t.eq(t.overlays()[1].spec.observe, "pane.split_right")
  t.eq(t.overlays()[1].spec.at.pane, tile.id)
end)
