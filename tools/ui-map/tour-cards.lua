-- Walks the built-in tour and prints every card it publishes, for the UI map to draw. The cards
-- come from the plugin itself, so the map shows its words as they are now.

local t = require("zeno.test")

local function json(value)
  if value == nil or value == t.null then return "null" end
  if type(value) == "string" then
    return '"' .. value:gsub('[%c"\\]', function(char)
      return ("\\u%04x"):format(char:byte())
    end) .. '"'
  end
  if type(value) ~= "table" then return tostring(value) end
  local parts = {}
  if #value > 0 or next(value) == nil then
    for index, item in ipairs(value) do parts[index] = json(item) end
    return "[" .. table.concat(parts, ",") .. "]"
  end
  for key, item in pairs(value) do parts[#parts + 1] = json(key) .. ":" .. json(item) end
  return "{" .. table.concat(parts, ",") .. "}"
end

-- The callsign of each pane by its id, those open in the practice tab, what the demo agent reports
-- (`lib/demo.lua`), the canvas's page, the hidden helper, the question waiting for an answer, the
-- pane that fills the tab, and the one that floats.
local names, open, agent, page, helper, question, zoomed, floating

local function show(name)
  local spec = t.overlays()[1].spec
  local at = spec.at.pane ~= t.null and names[spec.at.pane] or nil
  print(json { name = name, spec = spec, pane = at, panes = open, agent = agent, page = page,
    helper = helper, question = question, zoomed = zoomed, floating = floating })
end

local function pane(callsign, fields)
  fields = fields or {}
  fields.callsign = callsign
  local made = t.pane(fields)
  names[made.id] = callsign
  return made
end

local function started()
  names, open, agent = {}, { "otter" }, nil
  page, helper, question, zoomed, floating = nil, nil, nil, nil, nil
  local otter = pane("otter", { state = "idle" })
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
  t.resumed()
  return otter
end

-- The practice window once its first pane has been split.
local function split(otter, birch, focused, zoom)
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-practice", layout = {
        axis = "columns", ratio = 0.5, first = { pane = otter.id, daemon = "local" },
        second = { pane = birch.id, daemon = "local" },
      }, zoomed = zoom } } },
    },
    focused_window = "window-2",
    focused_pane = focused,
  }
end

local function press(button) t.overlay_action("guide", button) end

t.case("every step, taken as a person takes it", function()
  local otter = started()
  show("welcome")
  press("begin")
  show("split")
  local birch = pane("birch", { state = "idle" })
  open = { "otter", "birch" }
  split(otter, birch, birch)
  t.overlay_applied("guide")
  show("sidebar")
  split(otter, birch, otter)
  t.overlay_applied("guide")
  show("zoom")
  t.overlay_applied("guide")
  zoomed = "otter"
  show("zoomed")
  zoomed = nil
  t.overlay_applied("guide")
  show("omni-bar")
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = {
        { id = "tab-practice", layout = { pane = birch.id, daemon = "local" } },
      } },
    },
  }
  t.overlay_applied("guide")
  local maple = pane("maple")
  t.finish(t.expect_intent { intent = "new" }, "done", { pane = maple.id, callsign = "maple" })
  open = { "otter", "birch", "maple" }
  agent = { state = "idle", says = "" }
  show("agents-starting")
  press("run")
  agent = { state = "working", says = "Reading src/auth/refresh.rs" }
  show("agents")
  t.advance("16s")
  agent = { state = "done", says = "1 risk found" }
  show("agents-done")

  press("continue")
  agent = { state = "idle", says = "" }
  show("helpers-starting")
  press("run")
  local ember = pane("ember", { parent = maple.id, hidden = true, quiet = true })
  t.finish(t.expect_intent { intent = "new" }, "done", { pane = ember.id, callsign = "ember" })
  t.expect_intent { intent = "post" }
  helper = "ember"
  agent = { state = "idle", says = "Waiting on ember" }
  show("helpers")
  t.advance("16s")
  show("helpers-overdue")
  local name = "tour-helper-" .. ember.id
  t.group { group = "maple+helper", members = { "maple", name } }
  t.post { group = "maple+helper", author = name, to = { "maple" }, body = "All 3 pass." }
  agent = { state = "done", says = "ember replied" }
  t.advance("2s")
  t.expect_intent { intent = "close" }
  helper = nil
  show("helpers-replied")

  press("continue")
  agent = { state = "idle", says = "" }
  show("canvas-opening")
  press("run")
  local cedar = pane("cedar", { canvas = { kind = "html" } })
  local opened = t.expect_intent { intent = "canvas_open" }
  t.finish(opened, "done", { pane = cedar.id, callsign = "cedar" })
  open, page = { "otter", "birch", "maple", "cedar" }, opened.document.body
  agent = { state = "idle", says = "Waiting on your choice in cedar" }
  show("canvas")
  t.run_action("canvas_reply", { ttl_hours = 12 })
  agent = { state = "idle", says = "Got 12h from cedar" }
  page = page:gsub("let sent = null", "let sent = 12")
  show("canvas-replied")
  open, page = { "otter", "birch", "maple" }, nil

  press("continue")
  t.expect_intent { intent = "close" }
  agent = { state = "idle", says = "" }
  show("answer-starting")
  press("run")
  local asked = t.expect_intent { intent = "post" }
  t.group { group = "asked", members = { "@human", "@zeno" } }
  t.post { group = "asked", author = "@zeno", to = { "@human" }, via_plugin = "tour", body = asked.body }
  question = { body = asked.body, options = asked.options }
  agent = { state = "blocked", says = "Rotate token TTL from 24h to 12h?" }
  show("answer")
  local asking = question
  question = nil
  t.overlay_feedback("guide", { signal = "suspended", reason = "hidden" })
  t.advance("2s")
  show("answer-hidden")
  question = asking
  t.answer_post(asked.operation, { answer = "Approve" })
  question = nil
  agent = { state = "done", says = "Answered: Approve" }
  show("answered")
  press("continue")
  show("programmable")
  press("spotlight")
  show("programmable-spotlight")
  press("spotlight")
  press("next")
  show("snippet")
  press("run")
  show("snippet-run")
  press("finish")
  -- The demo agent stops here, and its pane closes with it.
  open, agent = { "otter", "birch" }, nil
  show("finish")
end)

t.case("the wrong pane zoomed or floated, or one floated over the whole window", function()
  local otter = started()
  press("begin")
  local birch = pane("birch", { state = "idle" })
  open = { "otter", "birch" }
  split(otter, birch, otter)
  t.overlay_applied("guide")
  t.overlay_applied("guide")
  split(otter, birch, birch, { birch.id })
  t.advance("2s")
  zoomed = "birch"
  show("zoomed-other")
  zoomed = nil
  split(otter, birch, otter, {})
  t.overlay_applied("guide", { effect = "tab.unzoomed" })
  press("skip")
  t.update_pane(birch, { floating = { scope = "tab", tab = "tab-practice" } })
  t.advance("2s")
  floating = { pane = "birch", scope = "tab" }
  show("floated-other")
  t.update_pane(birch, { floating = t.null })
  t.update_pane(otter, { floating = { scope = "window", window = "window-2" } })
  t.advance("2s")
  floating = { pane = "otter", scope = "window" }
  show("floated-in-window")
  press("skip")
  show("agents-opening")
end)

t.case("a demo agent that cannot start", function()
  local otter = started()
  press("begin")
  local birch = pane("birch", { state = "idle" })
  open = { "otter", "birch" }
  split(otter, birch, otter)
  press("skip")
  t.finish(t.expect_intent { intent = "workspace.batch" }, "done")
  for _ = 1, 3 do press("skip") end
  press("run")
  t.finish(t.expect_intent { intent = "new" }, "refused", { reason = "cannot" })
  show("agents-failed")
end)

t.case("a practice window being closed", function()
  started()
  press("close_window")
  show("closing")
end)

t.case("a practice pane that closed", function()
  local otter = started()
  press("begin")
  t.close(otter)
  t.overlay_feedback("guide", { signal = "ended", reason = "target_gone" })
  show("pane-closed")
end)

t.case("a practice tab that moved to another window", function()
  local otter = started()
  press("begin")
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" }, { id = "tab-practice" } } },
      { id = "window-2", tabs = { { id = "tab-other" } } },
    },
    focused_window = "window-1",
    focused_pane = otter,
  }
  t.tab_reordered("window-1", { "tab-work", "tab-practice" })
  show("tab-moved")
end)

t.case("the tour started with another window in front", function()
  local otter = started()
  t.workspace { focused_window = "window-1", focused_pane = otter }
  press("begin")
  show("select-a-pane")
end)
