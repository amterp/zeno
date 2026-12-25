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

-- The callsign of each pane by its id, those open in the practice tab, the canvas's page, and the
-- hidden helper, and the question waiting for an answer.
local names, open, page, helper, question

local function show(name)
  local spec = t.overlays()[1].spec
  local at = spec.at.pane ~= t.null and names[spec.at.pane] or nil
  print(json { name = name, spec = spec, pane = at, panes = open, page = page, helper = helper,
    question = question })
end

local function pane(callsign, fields)
  fields = fields or {}
  fields.callsign = callsign
  local made = t.pane(fields)
  names[made.id] = callsign
  return made
end

local function started()
  names, open, page, helper, question = {}, { "otter" }, nil, nil, nil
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

local function press(button) t.overlay_action("guide", button) end

t.case("every step, taken as a person takes it", function()
  local otter = started()
  show("welcome")
  press("begin")
  show("split")
  local birch = pane("birch", { state = "idle" })
  open = { "otter", "birch" }
  t.workspace { focused_window = "window-2", focused_pane = birch }
  t.overlay_applied("guide")
  show("sidebar")
  t.workspace { focused_window = "window-2", focused_pane = otter }
  t.overlay_applied("guide")
  show("zoom")
  t.overlay_applied("guide")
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
  show("agents-starting")
  press("run")
  local maple = pane("maple")
  t.finish(t.expect_intent { intent = "new" }, "done", { pane = maple.id, callsign = "maple" })
  open = { "otter", "birch", "maple" }
  show("agents")

  press("skip")
  show("helpers-starting")
  press("run")
  local ember = pane("ember", { parent = maple.id, hidden = true, quiet = true })
  t.finish(t.expect_intent { intent = "new" }, "done", { pane = ember.id, callsign = "ember" })
  t.expect_intent { intent = "post" }
  helper = "ember"
  show("helpers")
  t.advance("16s")
  show("helpers-overdue")
  local name = "tour-helper-" .. ember.id
  t.group { group = "maple+helper", members = { "maple", name } }
  t.post { group = "maple+helper", author = name, to = { "maple" }, body = "All 3 pass." }
  show("helpers-replied")
  t.advance("2s")
  t.expect_intent { intent = "close" }
  helper = nil

  press("continue")
  show("canvas-opening")
  press("run")
  local cedar = pane("cedar", { canvas = { kind = "html" } })
  local opened = t.expect_intent { intent = "canvas_open" }
  t.finish(opened, "done", { pane = cedar.id, callsign = "cedar" })
  open, page = { "otter", "birch", "maple", "cedar" }, opened.document.body
  show("canvas")
  open, page = { "otter", "birch", "maple" }, nil

  press("skip")
  t.expect_intent { intent = "close" }
  show("answer-starting")
  press("run")
  local asked = t.expect_intent { intent = "post" }
  t.group { group = "asked", members = { "@human", "@zeno" } }
  t.post { group = "asked", author = "@zeno", to = { "@human" }, via_plugin = "tour", body = asked.body }
  question = { body = asked.body, options = asked.options }
  show("answer")
  t.answer_post(asked.operation, { answer = "Approve" })
  question = nil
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
  show("finish")
end)

t.case("a demo agent that cannot start", function()
  local otter = started()
  press("begin")
  local birch = pane("birch", { state = "idle" })
  open = { "otter", "birch" }
  t.workspace {
    windows = {
      { id = "window-1", tabs = { { id = "tab-work" } } },
      { id = "window-2", tabs = { { id = "tab-practice", layout = {
        axis = "columns", ratio = 0.5, first = { pane = otter.id, daemon = "local" },
        second = { pane = birch.id, daemon = "local" },
      } } } },
    },
  }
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
