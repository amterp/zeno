-- Every step finds the panes it needs, whatever the person did to them on the step before.

local t = require("zeno.test")

local TITLES = {
  "Split your workspace", "Find panes in the sidebar", "Zoom one pane", "Float otter over this tab",
  "Watch agents at a glance", "Helpers and agent messaging", "Interactive canvases",
  "Answer from anywhere", "Built to be programmable", "Try a live tweak (optional)",
}

-- The practice window as the daemon would hold it, which carries out what the tour asks for.
local world

local function leaf(pane) return { pane = pane.id, daemon = "local" } end

local function without(node, id)
  if not node then return nil end
  if node.pane then return node.pane ~= id and node or nil end
  local first, second = without(node.first, id), without(node.second, id)
  if not first or not second then return first or second end
  return { axis = node.axis, ratio = node.ratio, first = first, second = second }
end

local function holds(node, id)
  if not node then return false end
  if node.pane then return node.pane == id end
  return holds(node.first, id) or holds(node.second, id)
end

local function beside(node, id, split, new)
  if node.pane then
    if node.pane ~= id then return node end
    return {
      axis = split == "down" and "rows" or "columns", ratio = 0.5, first = node, second = leaf(new),
    }
  end
  return {
    axis = node.axis, ratio = node.ratio,
    first = beside(node.first, id, split, new), second = beside(node.second, id, split, new),
  }
end

local function publish()
  local tabs = { { id = "tab-practice", layout = world.layout, zoomed = world.zoomed } }
  if world.other then tabs[2] = { id = "tab-other", layout = world.other } end
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = tabs, active_tab = "tab-practice" },
    },
    focused_window = "window-2",
    focused_pane = world.focused,
  }
end

local function tile(id)
  t.update_pane(id, { floating = t.null })
  world.other = without(world.other, id)
  if not holds(world.layout, id) then
    world.layout = world.layout
      and { axis = "columns", ratio = 0.5, first = { pane = id, daemon = "local" }, second = world.layout }
      or { pane = id, daemon = "local" }
  end
end

local carry_out = {
  ["tab.unzoom"] = function() world.zoomed = {} end,
  ["pane.move"] = function(change)
    assert(change.floating == false or change.tab == "tab-practice", "a move to nowhere")
    tile(change.pane)
  end,
  ["pane.focus"] = function(change) world.focused = change.pane end,
}

-- Carries out everything the tour asks for until it asks for nothing more. Returns the kinds.
local function settle()
  local asked = {}
  while true do
    local intents = t.intents()
    if #intents == 0 then return asked end
    for _, intent in ipairs(intents) do
      asked[#asked + 1] = intent.intent
      if intent.intent == "workspace.batch" then
        for _, change in ipairs(intent.changes) do
          asked[#asked + 1] = change.verb
          assert(carry_out[change.verb], change.verb)(change)
        end
        publish()
        t.finish(intent, "done")
      elseif intent.intent == "new" then
        assert(intent.placement.beside, "a pane with no place in the practice tab")
        local is_agent = intent.run ~= nil and intent.run:find("agent.sh", 1, true) ~= nil
        local pane = t.pane { callsign = is_agent and "maple" or "rowan" }
        world.layout = beside(world.layout, intent.placement.beside, intent.placement.split, pane)
        if is_agent then world.agent = pane end
        publish()
        t.finish(intent, "done", { pane = pane.id, callsign = is_agent and "maple" or "rowan" })
      elseif intent.intent == "pane.focus" then
        world.focused = intent.pane
        publish()
        t.finish(intent, "done")
      elseif intent.intent == "window.focus" then
        t.finish(intent, "done")
        t.eq(t.resumed().exit, 0)
      else
        error("the tour asked for " .. intent.intent)
      end
    end
  end
end

local function card() return t.overlays()[1].spec.card end

-- The demo agent's script exits when the tour leaves its steps, and its pane goes with it.
local function agent_left()
  if not world.agent then return end
  world.layout = without(world.layout, world.agent.id)
  t.close(world.agent)
  world.agent = nil
  publish()
end

local function press(button, to)
  t.advance("1m")
  t.overlay_action("guide", button)
  local asked = settle()
  if to and to < 5 then agent_left() end
  return asked
end

-- A tour standing on `step`, reached by Skip after the person split the first pane 3 to 7.
local function stand(step)
  local otter = t.pane { callsign = "otter" }
  world = { layout = leaf(otter), zoomed = {}, focused = otter, first = otter }
  t.run_action("start", {}, { interactive = true })
  local opening = t.expect_intent { intent = "window.new" }
  publish()
  t.finish(opening, "done", { window = "window-2" })
  t.eq(t.resumed().exit, 0)
  press("begin")
  if step == 1 then return end
  local birch = t.pane { callsign = "birch" }
  world.second, world.focused = birch, birch
  world.layout = { axis = "columns", ratio = 0.3, first = leaf(otter), second = leaf(birch) }
  publish()
  t.overlay_applied("guide")
  for at = 2, step - 1 do press(at == 9 and "next" or "skip") end
  settle()
end

local function shows(step)
  local want = step .. "/10  " .. TITLES[step]
  t.eq(card().title, want)
end

local function floats(pane, scope)
  world.layout = without(world.layout, pane.id)
  t.update_pane(pane, { floating = scope == "window" and { scope = "window", window = "window-2" }
    or { scope = "tab", tab = "tab-practice" } })
end

local function to_other_tab(pane)
  world.layout = without(world.layout, pane.id)
  world.other = leaf(pane)
end

local function closes(pane)
  world.layout = without(world.layout, pane.id)
  if world.focused == pane then world.focused = world.first end
  t.close(pane)
end

local MESSES = {
  ["left alone"] = function() end,
  ["the keyboard on the first pane"] = function() world.focused = world.first end,
  ["the first pane zoomed"] = function() world.zoomed = { world.first.id } end,
  ["the second pane zoomed"] = function() world.zoomed = { world.second.id } end,
  ["the first pane floating over the tab"] = function() floats(world.first, "tab") end,
  ["the first pane floating over the window"] = function() floats(world.first, "window") end,
  ["the second pane floating"] = function() floats(world.second, "tab") end,
  ["both panes floating"] = function() floats(world.first, "tab") floats(world.second, "tab") end,
  ["the first pane in another tab"] = function() to_other_tab(world.first) end,
  ["the second pane in another tab"] = function() to_other_tab(world.second) end,
  ["the second pane closed"] = function() closes(world.second) end,
}

local function check(step)
  shows(step)
  t.eq(#world.zoomed, 0, "the tab is still zoomed")
  assert(holds(world.layout, world.first.id), "the first pane is not tiled in the practice tab")
  if step >= 2 and step <= 4 then
    assert(not world.layout.pane, "no second pane")
  end
  if step == 2 then
    assert(world.focused ~= world.first and world.focused ~= world.first.id,
      "the keyboard is on the pane the step asks for")
  end
  if step >= 5 and step <= 8 then
    assert(world.agent and holds(world.layout, world.agent.id), "no demo agent")
    t.eq(card().status, t.null)
  end
end

for step = 2, 10 do
  for name, mess in pairs(MESSES) do
    if step < 10 then
      t.case(("step %d goes on with %s"):format(step, name), function()
        stand(step)
        mess()
        publish()
        press(step == 9 and "next" or "skip", step + 1)
        check(step + 1)
      end)
    end
    t.case(("step %d goes back with %s"):format(step, name), function()
      stand(step)
      mess()
      publish()
      press("back", step - 1)
      check(step - 1)
    end)
    t.case(("step %d resumes with %s"):format(step, name), function()
      stand(step)
      mess()
      publish()
      t.overlay_feedback("guide", { signal = "dismissed" })
      settle()
      agent_left()
      t.eq(#t.overlays(), 0)
      t.run_action("resume", {}, { interactive = true })
      settle()
      check(step)
    end)
  end
end

t.case("a split the person resized keeps its size through every step and back", function()
  stand(2)
  local function split_ratio()
    t.eq(world.layout.first.pane, world.first.id)
    return world.layout.ratio
  end
  for step = 3, 10 do
    local asked = press(step == 10 and "next" or "skip")
    t.eq(asked, step == 5 and { "new" } or {}, "step " .. step)
    t.eq(split_ratio(), 0.3)
  end
  for step = 9, 2, -1 do
    t.eq(press("back", step), {}, "back to step " .. step)
    t.eq(split_ratio(), 0.3)
  end
end)

t.case("skipping the split opens the second pane the next steps ask about", function()
  stand(1)
  t.overlay_action("guide", "skip")
  t.eq(card().status, "Opening a second pane...")
  t.eq(settle(), { "new", "pane.focus" })
  t.eq(card().status, t.null)
  assert(card().body.markdown:find("(`otter`, `rowan`)", 1, true), card().body.markdown)
  -- Coming back to it finds the pane there.
  t.eq(press("skip"), {})
  t.eq(press("back"), {})
end)

t.case("a second pane that opens after the tour left for the demo agent is closed", function()
  stand(1)
  t.overlay_action("guide", "skip")
  local second = t.expect_intent { intent = "new" }
  t.overlay_action("guide", "back")
  t.expect_no_intent()
  local late = t.pane { callsign = "rowan" }
  t.finish(second, "done", { pane = late.id, callsign = "rowan" })
  t.eq(t.expect_intent { intent = "close" }.pane, late.id)
end)

t.case("a second pane that cannot open says what to do instead", function()
  stand(1)
  t.overlay_action("guide", "skip")
  t.finish(t.expect_intent { intent = "new" }, "refused", { reason = "cannot" })
  t.eq(card().status,
    "Could not open a second pane. Split otter yourself, or Skip to go on.")
end)

t.case("step 5 says the demo agent is starting while the first pane is tiled again", function()
  stand(4)
  floats(world.first, "tab")
  publish()
  t.overlay_action("guide", "skip")
  t.eq(t.overlays()[1].spec.at.pane, world.first.id)
  t.eq(card().status, "Starting an offline demo agent...")
  settle()
  t.eq(t.overlays()[1].spec.at.pane, world.agent.id)
  t.eq(card().status, t.null)
end)
