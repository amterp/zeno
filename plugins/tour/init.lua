-- Built-in interactive walkthrough in a dedicated practice window, in three acts: the workspace,
-- Zeno built for AI agents, and Zeno built to be programmed. The second act runs an offline demo
-- agent, a hidden helper of it, an HTML canvas and a question for the person, all through the
-- same primitives an agent uses, and takes every one of them down again when the tour leaves the
-- step that made it. Each of those steps has three moments, kept in `moment`: "read" says what is
-- about to happen while the agent sits idle, "run" begins when the person presses the step's
-- button, and "recap" says what they saw.

local demo = require("lib.demo")
local canvas_page = require("lib.canvas")
local practice_frame = require("lib.frame")

local FINISH = 11
local STEP_COUNT = 10

local BACK = { id = "back", label = "Back" }
local PAUSE = { id = "pause", label = "Pause" }
local SKIP = { id = "skip", label = "Skip" }
local CONTINUE = { id = "continue", label = "Continue" }
local REPLAY = { id = "replay", label = "Replay" }
local CLOSE_WINDOW = { id = "close_window", label = "Close practice window" }
local CLOSE_TABS = { id = "close_tabs", label = "Close practice tabs" }

local HELPER_REPLY = "All 3 integration tests cover the 12h TTL cleanly."
local STARTING_AGENT = "Starting an offline demo agent..."
local DEFAULT_TTL_HOURS = 12
local CURRENT_TTL_HOURS = 24
local function question(hours)
  if hours == CURRENT_TTL_HOURS then return "Keep token TTL at 24h?" end
  return "Rotate token TTL from 24h to " .. hours .. "h?"
end
local ANSWERS = { "Approve", "Keep 24h", "Ask later" }

local generation
-- What the card on show says. Publishing it again unchanged would only replace the card under
-- the person's pointer, and a press on a replaced card reaches nobody.
local shown_spec
local starting = false
local pending_bring_back
local next_op = 0
local pause_epoch = 0
local resume_seq = 0
local active_resume
local cue_count = 0
-- What each in-flight intent the tour asked for does once it ends, by operation.
local waiting = {}
local agent_job
-- The second practice pane being opened, for a person who skipped the step that asks for it.
local second_job
-- The changes that put the practice panes back where a step needs them, while they are under way,
-- and whether another step opened meanwhile.
local arranging
local arrange_again = false
local helper_job
local canvas_job
local helper_fallback
-- Looks again, while step 3 or 4 shows, for a zoom or a float of the wrong pane.
local mistake_check
local question_check
local mistake_shown
local audit_fallback
-- Whether the agent has reported work since the audit was last started: until then, a "done" is
-- the one it left before.
local audit_working = false
local closing_window
local refused_window

local function operation_id(kind)
  while true do
    next_op = next_op + 1
    local op = "tour:" .. kind .. ":" .. zeno.now_ms() .. ":" .. next_op
    if not zeno.intent(op) then return op end
  end
end

local function failure(reason)
  return { exit = 1, stderr = reason }
end

local function is_open(pane_id)
  return pane_id ~= nil and zeno.pane.lifecycle(pane_id) == "open"
end

local function callsign(pane_id, fallback)
  local pane = pane_id and zeno.pane(pane_id) or nil
  if pane and pane.callsign and pane.callsign ~= "" then return pane.callsign end
  return fallback
end

local function chip(text)
  return "`" .. text .. "`"
end

local function quoted(text)
  return "'" .. text:gsub("'", "'\\''") .. "'"
end

local function close_pane(pane_id)
  local pane = pane_id and zeno.pane(pane_id) or nil
  if pane then pane:close { operation = operation_id("close") } end
end

-- Calls `fn(ended)` once the intent `asked` ends. Returns nil and the reason when it never
-- began, which the caller reports on the state it is about to publish.
local function when_ended(asked, op, fn)
  if type(asked) == "table" and (asked.outcome == "refused" or asked.outcome == "gave_up") then
    return nil, asked.reason or asked.outcome
  end
  waiting[op] = fn
  return true
end

-- The demo agent and helper scripts, and the file the tour cues the agent's scenes through.
local function demo_dir()
  local home = zeno.machine and zeno.machine.home
  if type(home) ~= "string" or home == "" then home = "/tmp" end
  return home .. "/.zeno/tour"
end

local function write_scripts()
  local dir = demo_dir()
  for name, body in pairs({ ["agent.sh"] = demo.agent, ["helper.sh"] = demo.helper }) do
    local wrote = zeno.fs.write(dir .. "/" .. name, body, { create_parents = true })
    if not wrote.ok then return nil, wrote.reason or "write failed" end
  end
  return true
end

local function cue(scene, a, b, c)
  cue_count = cue_count + 1
  local lines = { zeno.now_ms() .. "." .. cue_count, scene, a or "", b or "", c or "" }
  zeno.fs.write(demo_dir() .. "/cue", table.concat(lines, "\n") .. "\n", { create_parents = true })
end

-- Ends the tour's interest in its question, for good: an answer to it changes nothing after.
local function forget_question(s)
  if s and s.question then
    zeno.forget(s.question)
    s.question, s.message = nil, nil
  end
end

-- Deletes the tour, forgetting its question.
local function discard()
  forget_question(zeno.store:get("tour"))
  zeno.store:delete("tour")
end

local function cancel_audit_fallback()
  if audit_fallback then audit_fallback:cancel() end
  audit_fallback = nil
end

local function agent_ready(s)
  return s.agent_live and is_open(s.agent)
end

-- Takes down whatever the tour made for a demo that the step `to` does not show. `to` of 0 takes
-- down all of it, as a pause does. The second practice pane stays, whoever opened it: by then the
-- person may be using it.
local function teardown(s, to)
  cancel_audit_fallback()
  if to ~= 6 then
    if s.helper then close_pane(s.helper) end
    s.helper = nil
    s.helper_replied, s.helper_overdue = nil, nil
    if helper_fallback then
      helper_fallback:cancel()
      helper_fallback = nil
    end
  end
  if to ~= 7 and s.canvas then
    close_pane(s.canvas)
    s.canvas = nil
  end
  if to ~= 10 and to ~= FINISH and s.decorated then
    local pane = zeno.pane(s.pane)
    if pane then pane:undecorate("tour") end
    s.decorated = nil
  end
  if s.agent and (to < 5 or to > 10) then
    if s.agent_live then
      cue(to == FINISH and "stop" or "reset")
    else
      close_pane(s.agent)
    end
    s.leaving, s.agent, s.agent_live = s.agent, nil, nil
  end
end

local function pause(keep_demo)
  pause_epoch = pause_epoch + 1
  active_resume = nil
  generation = nil
  pending_bring_back = nil
  ui.remove_overlay("guide")
  if keep_demo then return end
  local s = zeno.store:get("tour")
  if s then
    teardown(s, 0)
    zeno.store:set("tour", s)
  end
end

local function find_window(window_id)
  if not window_id then return nil end
  for _, window in ipairs(zeno.windows()) do
    if window.id == window_id then return window end
  end
  return nil
end

local function list_contains(list, target)
  if type(list) ~= "table" then return false end
  for _, value in ipairs(list) do
    if value == target then return true end
  end
  return false
end

local function add_tab(list, tab_id)
  if not tab_id or list_contains(list, tab_id) then return false end
  list[#list + 1] = tab_id
  return true
end

local function remember_window_tabs(s)
  if not s or not s.window then return end
  s.practice_tabs = s.practice_tabs or {}
  for _, tab in ipairs(zeno.tabs(s.window)) do
    add_tab(s.practice_tabs, tab.id)
  end
  if s.tab then add_tab(s.practice_tabs, s.tab) end
end

local function window_holds_practice_tab(s)
  if not s or not s.window then return false end
  if type(s.practice_tabs) ~= "table" or #s.practice_tabs == 0 then
    return true
  end
  for _, tab in ipairs(zeno.tabs(s.window)) do
    if list_contains(s.practice_tabs, tab.id) then return true end
  end
  return false
end

local function is_practice_window(s)
  if not s or not s.window or s.window_replaced then return false end
  local windows = zeno.windows()
  if #windows == 0 then return true end
  if not find_window(s.window) then return false end
  return window_holds_practice_tab(s)
end

local function tab_in_window(window_id, tab_id)
  if not window_id or not tab_id then return false end
  for _, tab in ipairs(zeno.tabs(window_id)) do
    if tab.id == tab_id then return true end
  end
  return false
end

local function practice_layout(s)
  for _, tab in ipairs(zeno.tabs(s.window)) do
    if tab.id == s.tab then return tab.layout end
  end
end

local function holds(node, pane_id)
  if not node then return false end
  if node.pane then return node.pane == pane_id end
  return holds(node.first, pane_id) or holds(node.second, pane_id)
end

-- The nearest split with the two panes on opposite sides.
local function parting(node, a, b)
  if not node or node.pane then return nil end
  for _, side in ipairs({ "first", "second" }) do
    if holds(node[side], a) and holds(node[side], b) then return parting(node[side], a, b) end
  end
  if holds(node.first, a) and holds(node.second, b) then return node, true end
  if holds(node.first, b) and holds(node.second, a) then return node, false end
  return nil
end

local function tab_owner_window(tab_id)
  if not tab_id then return nil end
  for _, window in ipairs(zeno.windows()) do
    for _, tab in ipairs(zeno.tabs(window.id)) do
      if tab.id == tab_id then return window.id end
    end
  end
  return nil
end

-- Names for the panes the copy mentions, as chips.
local function first(s) return chip(callsign(s.pane, "the first pane")) end
local function second(s) return chip(callsign(s.pane2, "the second pane")) end
local function agent(s) return chip(s.agent_cs or callsign(s.agent, "the demo agent")) end

local function floats_here(s, pane_id)
  local pane = is_open(pane_id) and zeno.pane(pane_id)
  local floating = pane and pane.floating
  return floating and (floating.tab == s.tab or floating.window == s.window) or false
end

-- The tab whose tiles hold the pane, of every window.
local function tab_holding(pane_id)
  for _, window in ipairs(zeno.windows()) do
    for _, tab in ipairs(zeno.tabs(window.id)) do
      if holds(tab.layout, pane_id) then return tab.id, window.id end
    end
  end
  return nil
end

-- Where an open pane is to the practice tab: "tiled" in it, "floating" over it, "elsewhere", or
-- nil while the window has not said.
local function place(s, pane_id)
  local pane = zeno.pane(pane_id)
  if not pane then return nil end
  if pane.floating then return floats_here(s, pane_id) and "floating" or "elsewhere" end
  if holds(practice_layout(s), pane_id) then return "tiled" end
  if pane.hidden or tab_holding(pane_id) then return "elsewhere" end
  return nil
end

local function tiles(node, found)
  if not node then return found end
  if node.pane then
    found[#found + 1] = node.pane
    return found
  end
  return tiles(node.second, tiles(node.first, found))
end

-- The practice pane beside the first one: the one the person's split made, or any other they
-- have there now.
local function second_pane(s)
  if s.pane2 ~= s.pane and is_open(s.pane2) and place(s, s.pane2) ~= "elsewhere" then
    return s.pane2
  end
  for _, pane_id in ipairs(tiles(practice_layout(s), {})) do
    local pane = zeno.pane(pane_id)
    if pane and not pane.canvas and pane_id ~= s.pane and pane_id ~= s.agent
        and pane_id ~= s.leaving then
      return pane_id
    end
  end
  return nil
end

-- The pane the person zoomed or floated where the step asks for the first one, or the first one
-- itself when it floats over the whole window. Neither credits the step, and no event tells a
-- plugin about them.
local function mistaken(s)
  if arranging then return nil end
  if s.step == 3 and not s.zoomed then
    for _, tab in ipairs(zeno.tabs(s.window)) do
      for _, pane_id in ipairs(tab.id == s.tab and tab.zoomed or {}) do
        if pane_id ~= s.pane then return pane_id end
      end
    end
  elseif s.step == 4 and not floats_here(s, s.pane) then
    for _, pane in ipairs(zeno.panes()) do
      if pane.pane ~= s.pane and floats_here(s, pane.pane) then return pane.pane end
    end
  elseif s.step == 4 and zeno.pane(s.pane).floating.scope == "window" then
    return s.pane
  end
  return nil
end

-- The buttons of a step with a demo, whose own button is there only until it is pressed.
local function demo_actions(label, recap)
  return function(s)
    if s.moment == "run" then return { BACK, PAUSE, SKIP } end
    if s.moment == "recap" then return recap or { BACK, CONTINUE, REPLAY, PAUSE } end
    return { BACK, { id = "run", label = label }, PAUSE, SKIP }
  end
end

local steps = {
  {
    title = "Split your workspace",
    at = function(s) return "pane.header", s.pane end,
    observe = "pane.split_right",
    shortcut = "core.split_right",
    actions = { BACK, PAUSE, SKIP },
    body = function(s)
      return "Press the shortcut at the top right of this card, or choose Split Right in the "
        .. "Pane menu, to open a second terminal beside " .. first(s) .. ". Each pane keeps "
        .. "running in the background even if you close the app."
    end,
  },
  {
    title = "Find panes in the sidebar",
    at = function(s) return "sidebar.row", s.pane end,
    observe = "pane.selected",
    shortcut = "core.numbered_chord_1",
    actions = { BACK, PAUSE, SKIP },
    body = function(s)
      return "Click " .. first(s) .. " in the sidebar, or press the shortcut at the top right "
        .. "of this card, to jump back to it. Every pane gets a short name (" .. first(s) .. ", "
        .. second(s) .. ") and a live status dot."
    end,
  },
  {
    title = "Zoom one pane",
    -- A zoom of another pane hides the first one, and a card pointing at it with it.
    at = function(s) return "pane.header", mistaken(s) or s.pane end,
    observe = function(s)
      return (s.zoomed or mistaken(s)) and "tab.unzoomed" or "tab.zoomed"
    end,
    shortcut = "core.zoom",
    actions = { BACK, PAUSE, SKIP },
    body = function(s)
      local other = mistaken(s)
      if other then
        return "That zoomed " .. chip(callsign(other, "another pane")) .. ". Zoom it again to "
          .. "bring the split back, then click " .. first(s) .. " and zoom that."
      end
      if s.zoomed then
        return first(s) .. " fills the tab, and " .. second(s) .. " stays open underneath. Press "
          .. "the shortcut again, or choose Zoom Pane in the Pane menu, to bring the split back."
      end
      return "Click " .. first(s) .. ", then press the shortcut at the top right of this card or "
        .. "choose Zoom Pane in the Pane menu. It fills the tab while " .. second(s)
        .. " stays open underneath."
    end,
  },
  {
    title = function(s)
      return "Float " .. callsign(s.pane, "the first pane") .. " over this tab"
    end,
    at = function(s) return "pane.header", s.pane end,
    observe = "pane.floated",
    shortcut = "core.omni_bar",
    actions = { BACK, PAUSE, SKIP },
    body = function(s)
      local other = mistaken(s)
      if other == s.pane then
        return first(s) .. " now floats over every tab of this window, not only this one. That "
          .. "is Float Pane in Window, and it works too. Press Skip to go on."
      end
      if other then
        return "That floated " .. chip(callsign(other, "another pane")) .. ". Now click "
          .. first(s) .. " and float it the same way."
      end
      return "1. Click " .. first(s) .. ".\n"
        .. "2. Open the omni bar: press the shortcut at the top right of this card, or choose "
        .. "Omni Bar in the Window menu.\n"
        .. "3. Type `>float pane` and press Return.\n\n"
        .. "The omni bar finds any pane and runs any command. The `>` lists commands alone."
    end,
  },
  {
    title = "Watch agents at a glance",
    at = function(s) return "sidebar.row", s.agent or s.pane end,
    actions = function(s)
      if s.status == STARTING_AGENT then return { BACK, PAUSE, SKIP } end
      return demo_actions("Start the agent")(s)
    end,
    body = function(s)
      if s.status == STARTING_AGENT then
        return "This row shows what an agent is doing. Once the offline demo agent starts, "
          .. "watch this row move from idle to working to done."
      end
      if s.moment == "run" then
        return "The dot and the text in this row follow what " .. agent(s) .. " is doing. The "
          .. "header of its pane shows the same."
      end
      if s.moment == "recap" then
        return agent(s) .. " worked for a few seconds and is done. You could tell from this row, "
          .. "without reading its pane. With several agents running, this is where you see which "
          .. "one needs you."
      end
      if s.status and not s.agent_live then
        return "This row shows what an agent is doing. Press Start the agent to try starting the "
          .. "offline demo agent again."
      end
      return "This row shows what an agent is doing. " .. agent(s) .. " is an offline demo agent, "
        .. "idle for now. Press Start the agent, then watch this row go from idle to working to "
        .. "done."
    end,
  },
  {
    title = "Helpers and agent messaging",
    at = function(s) return "sidebar.row", s.agent or s.pane end,
    actions = demo_actions("Start a helper"),
    body = function(s)
      if s.moment == "run" then
        return agent(s) .. " asks a helper to check its work. The helper is hidden and quiet, so "
          .. "it opens no tab. " .. agent(s) .. " waits idle until the reply arrives."
      end
      if s.moment == "recap" then
        if s.helper_overdue and not s.helper_replied then
          return "An agent can start helper agents, message them, and be woken by the reply. "
            .. agent(s) .. " is still waiting on " .. chip(s.helper_cs or "the helper") .. "."
        end
        return "The helper's message wakes " .. agent(s) .. ", so it never has to keep checking "
          .. "for one. Any agent can message another this way."
      end
      return "An agent can start helper agents, message them, and be woken by the reply. Press "
        .. "Start a helper, then watch the pane of " .. agent(s) .. "."
    end,
    status = function(s)
      if not s.helper_cs or s.moment == "read" then return nil end
      if s.helper_replied then
        return s.helper_cs .. " replied and woke " .. (s.agent_cs or "the demo agent")
          .. ", then closed."
      end
      if s.helper_overdue then
        return s.helper_cs .. " has not replied. Replay to try again, or Continue."
      end
      return s.helper_cs .. " is checking the tests, hidden and quiet under "
        .. (s.agent_cs or "the demo agent") .. "."
    end,
  },
  {
    title = "Interactive canvases",
    at = function(s)
      if s.moment == "recap" then return "pane.header", s.agent end
      if s.canvas then return "pane.header", s.canvas end
      return "sidebar.row", s.agent or s.pane
    end,
    -- The canvas can send another choice, so there is nothing for a Replay to do.
    actions = demo_actions("Open the canvas", { BACK, CONTINUE, PAUSE }),
    body = function(s)
      if s.moment == "recap" then
        return "Your choice of " .. s.ttl_hours .. "h arrived here, in " .. agent(s) .. ". You can "
          .. "move the slider and send another. Continue closes the canvas."
      end
      if s.moment == "run" then
        local canvas = s.canvas and chip(s.canvas_cs or "the canvas") or "the canvas"
        return "Move the slider in " .. canvas .. ", then press its Reply button to send your "
          .. "choice to " .. agent(s) .. "."
      end
      return "An agent can open a web page beside its terminal, and the page can answer it. Press "
        .. "Open the canvas to see what " .. agent(s) .. " found."
    end,
  },
  {
    title = "Answer from anywhere",
    -- The question itself while it waits for an answer. The window's own chrome stands in once
    -- nothing shows the question, so that the card and its Skip stay on screen.
    at = function(s)
      if not s.message then return "pane.header", s.agent or s.pane end
      if s.message_out_of_sight then return "window.chrome" end
      return "message", nil, s.message
    end,
    actions = demo_actions("Ask me"),
    body = function(s)
      if s.moment == "run" and s.message_out_of_sight then
        return agent(s) .. " is blocked until you answer, and its question is out of sight. In "
          .. "the Window menu, choose Conversations, then @human, to open it and pick an answer."
      end
      if s.moment == "run" then
        return agent(s) .. " is blocked until you answer. Pick an answer under its question."
      end
      if s.moment == "recap" then
        return "Your answer reached " .. agent(s) .. " and it went on. The banner shows "
          .. "whichever pane you are in, so you never have to go and find the agent."
      end
      return "When an agent needs a decision, it asks you in a message banner. Press Ask me, and "
        .. agent(s) .. " asks about the token TTL it found."
    end,
  },
  {
    title = "Built to be programmable",
    at = function(s) return "pane.header", s.pane end,
    actions = { BACK, { id = "spotlight", label = "Toggle Spotlight" },
      { id = "next", label = "Next" }, PAUSE },
    body = function()
      return "This tour itself is a Lua plugin. Zeno is designed as a programmable foundation "
        .. "- its CLI and Lua API let you customize your workspace, automate routines, and "
        .. "orchestrate agents the way you work. Try toggling Spotlight below to see it update "
        .. "live.\n\n"
        .. "```lua\n"
        .. "ui.overlay(\"guide\", {\n"
        .. "  at = { role = \"pane.header\", pane = p },\n"
        .. "  emphasis = spot and \"spotlight\" or \"ring\",\n"
        .. "})\n"
        .. "```"
    end,
  },
  {
    title = "Try a live tweak (optional)",
    at = function(s) return "pane.header", s.pane end,
    actions = function(s)
      if s.decorated then
        return { BACK, { id = "finish", label = "Finish" } }
      end
      return { BACK, { id = "run", label = "Run snippet" },
        { id = "skip_finish", label = "Skip to finish" } }
    end,
    body = function(s)
      return "Want to see Lua change this window live with no restart? Click Run snippet to "
        .. "add a custom badge to " .. first(s) .. " - or click Skip to finish.\n\n"
        .. "```lua\n"
        .. "zeno.pane(\"" .. callsign(s.pane, "otter") .. "\"):decorate(\"tour\", {\n"
        .. "  kind = \"badge\",\n"
        .. "  text = \"Live Lua\",\n"
        .. "})\n"
        .. "```"
    end,
    status = function(s)
      if s.decorated then return "Added a Live Lua badge to " .. callsign(s.pane, "the pane") .. "." end
      return nil
    end,
  },
}

local function observed(s)
  local step = steps[s.step]
  if not step then return nil end
  if type(step.observe) == "function" then return step.observe(s) end
  return step.observe
end

local function cleanup_choice(s)
  if refused_window == s.window then return CLOSE_TABS end
  local open, other_open = false, false
  for _, window in ipairs(zeno.windows()) do
    if window.id == s.window then
      open = window.open
    elseif window.open then
      other_open = true
    end
  end
  if not open or not other_open or s.window_replaced then return CLOSE_TABS end
  for _, tab in ipairs(zeno.tabs(s.window)) do
    if not list_contains(s.own_tabs, tab.id) then return CLOSE_TABS end
  end
  return CLOSE_WINDOW
end

local function cleanup_card(s, card, index)
  if closing_window == s.window then
    card.actions = nil
    card.status = "Closing the practice window..."
    return card
  end
  local choice = cleanup_choice(s)
  table.insert(card.actions, index, choice)
  if choice == CLOSE_TABS then
    card.body.markdown = card.body.markdown
      .. "\n\nThe window stays open. If its last tab closes, Zeno opens a new terminal."
  end
  if refused_window == s.window then card.status = "Could not close the practice window." end
  if s.question then
    card.body.markdown = card.body.markdown
      .. "\n\nThe practice question stays in Needs You. Open its conversation there to answer it."
  end
  return card
end

local function build_spec(s)
  local spec = {
    window = s.window,
    at = { role = "window", position = "center" },
  }
  if s.recover == "need_tile" then
    local begin_label = (s.step and s.step > 0) and "Continue here" or "Start tour"
    spec.card = {
      title = "Select a tiled pane in this practice window",
      body = {
        markdown = s.need_tile_reason
          or "Select a tiled pane in this practice window, then try again.",
      },
      actions = {
        { id = "begin", label = begin_label },
        { id = "leave", label = "Leave tour" },
      },
    }
    return spec
  end
  if s.recover == "tab_moved" then
    spec.card = {
      title = "Practice tab moved",
      body = {
        markdown = "The practice tab moved to another window. Bring it back here, or select a "
          .. "tiled pane in this practice window to continue.",
      },
      actions = {
        { id = "bring_back", label = "Bring tab back" },
        { id = "begin", label = "Continue here" },
      },
    }
    return spec
  end
  if s.recover == "pane_missing" then
    spec.card = cleanup_card(s, {
      title = "Practice pane closed",
      body = {
        markdown = "The original practice pane is gone. Continue in another pane in this "
          .. "window, or end the tour.",
      },
      actions = { { id = "begin", label = "Continue here" } },
    }, 2)
    return spec
  end
  if s.step == 0 then
    spec.card = cleanup_card(s, {
      title = "Welcome to Zeno",
      body = {
        markdown = "Zeno is a terminal workspace built for running coding agents side by side. "
          .. "This 2-minute tour uses a safe practice window - your own tabs stay untouched.",
      },
      actions = { { id = "begin", label = "Start tour" } },
    }, 2)
    return spec
  end
  if s.step == FINISH then
    spec.card = cleanup_card(s, {
      title = "You are ready to go",
      body = {
        markdown = "Run `zeno docs` in any terminal to explore commands, SSH machines side by "
          .. "side, and configuration. Better yet, start your AI coding agent in a pane and ask "
          .. "it to walk you through Zeno or set things up for you - once its adapter is "
          .. "installed, it already knows `zeno`.",
      },
      actions = {
        { id = "keep", label = "Keep practice panes" },
        { id = "restart", label = "Restart" },
      },
    }, 1)
    return spec
  end
  local step = steps[s.step]
  local role, pane, message = step.at(s)
  local title = step.title
  if type(title) == "function" then title = title(s) end
  local actions = step.actions
  if type(actions) == "function" then actions = actions(s) end
  spec.tab = s.tab
  spec.at = { role = role, daemon = s.daemon, pane = pane }
  if role == "window.chrome" then spec.at.daemon = nil end
  if message then spec.at.group, spec.at.number = message.group, message.number end
  spec.observe = observed(s)
  spec.emphasis = s.spotlight and "spotlight" or "ring"
  spec.card = {
    title = s.step .. "/" .. STEP_COUNT .. "  " .. title,
    body = { markdown = step.body(s) },
    shortcut = step.shortcut,
    status = s.status or (step.status and step.status(s)) or nil,
    actions = actions,
  }
  return spec
end

local watch_for_mistakes

local function same(a, b)
  if type(a) ~= "table" or type(b) ~= "table" then return a == b end
  for key, value in pairs(a) do
    if not same(value, b[key]) then return false end
  end
  for key in pairs(b) do
    if a[key] == nil then return false end
  end
  return true
end

local present
function present(s)
  local ok, reason = zeno.store:set("tour", s)
  if not ok then
    pause()
    return failure(reason or "Could not save tour progress.")
  end
  local spec = build_spec(s)
  if not generation or not same(spec, shown_spec) then
    local id, why = ui.overlay("guide", spec)
    if not id and spec.at.role == "message" then
      -- An app from before the role cannot point at a message.
      s.message_out_of_sight = true
      return present(s)
    end
    if not id then
      pause()
      return failure(why or "Could not show the tour card.")
    end
    generation, shown_spec = id, spec
  end
  mistake_shown = mistaken(s)
  watch_for_mistakes()
  return nil
end

local function present_logged(s)
  local result = present(s)
  if result then
    zeno.log.warn("tour.paused", { reason = result.stderr })
  end
end

-- The tour as it stands when it is showing `step` and nothing has taken it elsewhere.
local function showing(step)
  local s = zeno.store:get("tour")
  if not s or not generation or s.recover or s.step ~= step then return nil end
  return s
end

function watch_for_mistakes()
  if mistake_check then mistake_check:cancel() end
  mistake_check = nil
  if not (showing(3) or showing(4)) then return end
  mistake_check = zeno.after("1s", function()
    mistake_check = nil
    local s = showing(3) or showing(4)
    if not s then return end
    if mistaken(s) ~= mistake_shown then return present_logged(s) end
    watch_for_mistakes()
  end)
end

-- The demo agent ---------------------------------------------------------------------------

-- A demo that could not start goes back to its button, which tries again.
local function demo_failed(s, detail)
  s.moment = "read"
  s.status = detail .. " Try again, or Skip to go on."
end

-- How many points the layout gives a pane, each way, in a node of the size given.
local function pane_points(node, pane, width_points, height_points)
  if not node then return 0, 0 end
  if node.pane then
    if node.pane == pane then return width_points, height_points end
    return 0, 0
  end
  local columns = node.axis == "columns"
  for _, side in ipairs({ "first", "second" }) do
    if holds(node[side], pane) then
      local share = side == "first" and node.ratio or 1 - node.ratio
      return pane_points(node[side], pane, columns and width_points * share or width_points,
        columns and height_points or height_points * share)
    end
  end
  return 0, 0
end

local DEFAULT_WINDOW_WIDTH_POINTS = 960
local DEFAULT_WINDOW_HEIGHT_POINTS = 600
local DEFAULT_SIDEBAR_WIDTH_POINTS = 200
local TITLE_BAR_HEIGHT_POINTS = 28

-- The size of a pane in the practice tab, in points.
local function practice_points(s, pane)
  local window = find_window(s.window)
  local frame = window and window.frame or {}
  local width_points = frame.w or DEFAULT_WINDOW_WIDTH_POINTS
  if window and window.sidebar then
    width_points = width_points - (window.sidebar_width_points or DEFAULT_SIDEBAR_WIDTH_POINTS)
  end
  local height_points = (frame.h or DEFAULT_WINDOW_HEIGHT_POINTS) - TITLE_BAR_HEIGHT_POINTS
  return pane_points(practice_layout(s), pane, width_points, height_points)
end

local AGENT_MIN_WIDTH_POINTS = 200
local AGENT_MIN_HEIGHT_POINTS = 200

-- Where the demo agent opens. Under the second pane it takes no width from any pane, which leaves
-- the canvas its room in a small window. One whose pane outlived it, as after a daemon restart,
-- takes that pane's place.
local function agent_placement(s)
  local former = is_open(s.agent) and s.agent or nil
  if former and place(s, former) == "tiled" then
    return { beside = former, split = "right" }, former
  end
  local second = second_pane(s)
  if second and place(s, second) == "tiled" then
    local width_points, height_points = practice_points(s, second)
    local stacks = height_points / 2 >= AGENT_MIN_HEIGHT_POINTS
      or width_points / 2 < AGENT_MIN_WIDTH_POINTS
    return { beside = second, split = stacks and "down" or "right" }, former
  end
  if place(s, s.pane) == "tiled" then return { beside = s.pane, split = "right" }, former end
  return { tab = s.tab }, former
end

local function agent_made(e)
  local job = agent_job
  agent_job = nil
  local s = zeno.store:get("tour")
  if e.outcome ~= "done" or not e.pane then
    if s and generation and not s.recover then
      demo_failed(s, "Could not start the demo agent.")
      present_logged(s)
    end
    return
  end
  -- A start the tour no longer wants, after Back, Pause or the tour's end, touches no other
  -- pane: closing its own pane ends its shell, and the demo agent with it.
  local wanted = s and generation and not s.recover and s.step >= 5 and s.step <= 10
    and tab_in_window(s.window, s.tab)
  if not wanted then return close_pane(e.pane) end
  s.agent, s.agent_cs, s.agent_live = e.pane, e.callsign, true
  if job.former then close_pane(job.former) end
  s.status = nil
  if s.step == job.step then job.fn(s) end
  present_logged(s)
end

-- Runs `fn(s)` with the demo agent running, starting it first when it is not. The agent runs in
-- a new pane, because a plugin cannot type into a plain shell.
local function with_agent(s, step, fn)
  if agent_ready(s) then return fn(s) end
  if agent_job then
    agent_job.step, agent_job.fn = step, fn
    return
  end
  local wrote, why = write_scripts()
  if not wrote then
    demo_failed(s, "Could not write the demo agent (" .. why .. ").")
    return
  end
  cue("idle")
  local dir = demo_dir()
  local at, former = agent_placement(s)
  local op = operation_id("agent")
  agent_job = { step = step, fn = fn, former = former }
  s.status = STARTING_AGENT
  local asked = zeno.pane.new {
    operation = op,
    tab = at.tab,
    beside = at.beside,
    split = at.split,
    run = 'exec /bin/sh "$ZENO_TOUR_DIR/agent.sh" "$ZENO_TOUR_DIR"',
    env = {
      ZENO_TOUR_DIR = dir,
      HOME = dir,
      ZDOTDIR = dir,
      XDG_CONFIG_HOME = dir,
      ENV = "/dev/null",
      BASH_ENV = "/dev/null",
    },
  }
  local began, reason = when_ended(asked, op, agent_made)
  if not began then
    agent_job = nil
    demo_failed(s, "Could not start the demo agent (" .. reason .. ").")
  end
end

-- Step 5: the demo agent works through a task -------------------------------------------------

local function audited()
  cancel_audit_fallback()
  local s = showing(5)
  if not s or s.moment ~= "run" then return end
  s.moment = "recap"
  present_logged(s)
end

local function audit()
  cancel_audit_fallback()
  audit_working = false
  cue("audit")
  -- The recap follows the agent's own report. This is for a report that never comes.
  audit_fallback = zeno.after("15s", audited)
end

-- Step 6: a hidden, quiet helper of the demo agent --------------------------------------------

local function helper_replied(s, body)
  s.helper_replied = true
  s.moment = "recap"
  if helper_fallback then
    helper_fallback:cancel()
    helper_fallback = nil
  end
  cue("woken", s.helper_cs, body)
  local helper = s.helper
  zeno.after("1500ms", function()
    local now = zeno.store:get("tour")
    if not now or now.helper ~= helper then return end
    close_pane(helper)
    now.helper = nil
    zeno.store:set("tour", now)
  end)
end

local function helper_made(e)
  helper_job = nil
  local s = showing(6)
  if e.outcome ~= "done" or not e.pane then
    if s then
      demo_failed(s, "Could not start the helper.")
      present_logged(s)
    end
    return
  end
  if not s then return close_pane(e.pane) end
  s.helper, s.helper_cs, s.status = e.pane, e.callsign, nil
  s.helper_replied, s.helper_overdue = nil, nil
  cue("helper", e.callsign)
  zeno.post {
    operation = operation_id("brief"),
    to = e.pane,
    body = "Double-check the 3 TTL tests in tests/auth/ttl.rs.",
    no_reply = true,
  }
  -- The helper posts its reply with `zeno msg post`; should that never land, the card says so
  -- rather than leaving the person watching for a wake that will not come.
  helper_fallback = zeno.after("15s", function()
    helper_fallback = nil
    local now = showing(6)
    if now and now.helper == e.pane and not now.helper_replied then
      now.helper_overdue = true
      now.moment = "recap"
      present_logged(now)
    end
  end)
  present_logged(s)
end

local function start_helper(s)
  if helper_job or (s.helper and is_open(s.helper)) then return end
  local dir = demo_dir()
  local op = operation_id("helper")
  helper_job = op
  s.helper, s.helper_cs, s.helper_replied = nil, nil, nil
  s.status = "Starting a hidden helper..."
  local asked = zeno.pane.new {
    operation = op,
    helper_of = s.agent,
    hidden = true,
    quiet = true,
    run = "sh " .. quoted(dir .. "/helper.sh") .. " " .. quoted(s.agent) .. " "
      .. quoted(s.agent_cs or "the demo agent"),
  }
  local began, reason = when_ended(asked, op, helper_made)
  if not began then
    helper_job = nil
    demo_failed(s, "Could not start the helper (" .. reason .. ").")
  end
end

-- Step 7: an HTML canvas beside the demo agent ------------------------------------------------

local CANVAS_MIN_WIDTH_POINTS = 224
local TERMINAL_MIN_WIDTH_POINTS = 120
local CANVAS_MIN_HEIGHT_POINTS = 320
local TERMINAL_SHARE = 0.4

-- Which pane the canvas splits, on which side, and the share that pane keeps. It goes beside the
-- demo agent where the page has room there, and otherwise takes its room from the wider of the
-- two practice panes that are tall enough for it.
local function canvas_placement(s)
  local layout = practice_layout(s)
  if not holds(layout, s.agent) then return s.agent, "right", TERMINAL_SHARE end
  local agent_width_points, agent_height_points = practice_points(s, s.agent)
  local first_width_points, first_height_points = practice_points(s, s.pane)
  local agent_tall = agent_height_points >= CANVAS_MIN_HEIGHT_POINTS
  if agent_tall and agent_width_points * (1 - TERMINAL_SHARE) >= CANVAS_MIN_WIDTH_POINTS then
    return s.agent, "right", TERMINAL_SHARE
  end
  local first_tall = first_height_points >= CANVAS_MIN_HEIGHT_POINTS
  local on_first = first_width_points > agent_width_points
  if first_tall ~= agent_tall
      and math.min(first_width_points, agent_width_points)
        >= CANVAS_MIN_WIDTH_POINTS + TERMINAL_MIN_WIDTH_POINTS then
    on_first = first_tall
  end
  local anchor, other = s.agent, s.pane
  local anchor_points = agent_width_points
  if on_first then
    anchor, other, anchor_points = s.pane, s.agent, first_width_points
  end
  if anchor_points < CANVAS_MIN_WIDTH_POINTS + TERMINAL_MIN_WIDTH_POINTS then
    return anchor, "down", TERMINAL_SHARE
  end
  local split, anchor_first = parting(layout, anchor, other)
  local side = split and split.axis == "columns" and anchor_first and "left" or "right"
  return anchor, side, math.min(TERMINAL_SHARE, 1 - CANVAS_MIN_WIDTH_POINTS / anchor_points)
end

local function canvas_made(e)
  canvas_job = nil
  local s = showing(7)
  if e.outcome ~= "done" or not e.pane then
    if s then
      demo_failed(s, "Could not open the canvas.")
      present_logged(s)
    end
    return
  end
  if not s then return close_pane(e.pane) end
  s.canvas, s.canvas_cs, s.status = e.pane, e.callsign, nil
  cue("canvas", e.callsign)
  present_logged(s)
end

local function open_canvas(s)
  if canvas_job or (s.canvas and is_open(s.canvas)) then return end
  local page = canvas_page.page(
    { id = s.agent, callsign = s.agent_cs },
    { callsign = callsign(s.pane, "") },
    (s.question and s.asked_ttl) or s.ttl_hours or DEFAULT_TTL_HOURS
  )
  if not page then
    demo_failed(s, "Could not build the canvas.")
    return
  end
  local op = operation_id("canvas")
  local anchor, side, ratio = canvas_placement(s)
  canvas_job = op
  s.canvas, s.canvas_cs = nil, nil
  s.status = "Opening a canvas..."
  local asked = zeno.canvas.open {
    operation = op,
    kind = "html",
    body = page,
    title = canvas_page.title,
    beside = anchor,
    side = side,
    ratio = ratio,
  }
  local began, reason = when_ended(asked, op, canvas_made)
  if not began then
    canvas_job = nil
    demo_failed(s, "Could not open the canvas (" .. reason .. ").")
  end
end

-- Step 8: a question for the person, answered from Zeno's banner -----------------------------

local function question_failed(e)
  if e.outcome == "done" then return end
  local s = zeno.store:get("tour")
  if not s or s.question ~= e.operation then return end
  s.question, s.message = nil, nil
  if s.step == 8 and generation and not s.recover then
    demo_failed(s, "Could not post the question.")
    present_logged(s)
  else
    zeno.store:set("tour", s)
  end
end

-- Posts the question once, with the TTL the person chose on the canvas; a question already
-- posted and not yet answered is still in the banner and the conversation, so coming back to
-- the step reuses it.
local function ask(s)
  local target = (s.question and s.asked_ttl) or s.ttl_hours or DEFAULT_TTL_HOURS
  local prompt = question(target)
  if s.question then
    cue("ask", prompt)
    return
  end
  local op = operation_id("ask")
  local asked = zeno.post {
    operation = op,
    to = "@human",
    body = chip(s.agent_cs or "the demo agent") .. " asks: " .. prompt,
    options = target == CURRENT_TTL_HOURS and { "Keep 24h", "Ask later" } or ANSWERS,
    track_reply = true,
  }
  local began, reason = when_ended(asked, op, question_failed)
  if not began then
    demo_failed(s, "Could not post the question (" .. reason .. ").")
    return
  end
  s.question, s.asked_ttl, s.message = op, target, nil
  cue("ask", prompt)
end

local demos = { [5] = audit, [6] = start_helper, [7] = open_canvas, [8] = ask }

local function run_demo(s)
  s.moment = "run"
  s.status = nil
  if arranging then return end
  with_agent(s, s.step, demos[s.step])
end

-- What each step needs of the practice window --------------------------------------------------

local provide

local function second_failed(s)
  return "Could not open a second pane. Split " .. callsign(s.pane, "the first pane")
    .. " yourself, or Skip to go on."
end

local function second_made(e)
  second_job = nil
  local s = zeno.store:get("tour")
  local wanted = s and generation and not s.recover and s.step >= 2 and s.step <= 4
  if e.outcome ~= "done" or not e.pane then
    if wanted then
      s.status = second_failed(s)
      present_logged(s)
    end
    return
  end
  if not wanted or not tab_in_window(s.window, s.tab) then return close_pane(e.pane) end
  s.pane2, s.status = e.pane, nil
  -- Step 2 asks the person to go back to the first pane, so the keyboard has to be off it.
  if s.step == 2 then
    zeno.pane.focus(e.pane, { operation = operation_id("second_focus") })
  end
  present_logged(s)
end

local function open_second_pane(s)
  s.status = "Opening a second pane..."
  if second_job then return end
  local op = operation_id("second")
  second_job = op
  local asked = zeno.pane.new { operation = op, beside = s.pane, split = "right" }
  if not when_ended(asked, op, second_made) then
    second_job = nil
    s.status = second_failed(s)
  end
end

-- The changes that put the practice panes back as every step expects to find them: tiled in the
-- practice tab, none hidden by a zoom, with the sizes the person gave them.
local function rearrangement(s, credited)
  local changes = {}
  if not tab_in_window(s.window, s.tab) then return changes end
  for _, tab in ipairs(zeno.tabs(s.window)) do
    if tab.id == s.tab and tab.zoomed and #tab.zoomed > 0 then
      changes[1] = { "tab.unzoom", s.tab }
    end
  end
  local second = s.step > 1 and second_pane(s) or nil
  for _, pane_id in ipairs({ s.pane, second }) do
    local where = is_open(pane_id) and place(s, pane_id)
    if where == "floating" then
      changes[#changes + 1] = { "pane.move", pane_id, floating = false }
    elseif where == "elsewhere" then
      changes[#changes + 1] = { "pane.move", pane_id, tab = s.tab }
    end
  end
  -- The split the person just made on step 1 moves the keyboard to its new pane by itself.
  if s.step == 2 and second and not credited then
    local focused = zeno.pane.focused()
    if focused and focused.pane == s.pane then
      changes[#changes + 1] = { "pane.focus", second }
    end
  end
  return changes
end

local function log_not_arranged(reason)
  zeno.log.warn("tour.panes_not_arranged", {
    reason = reason,
    impact = "The step's card may ask for a pane that is floating, zoomed away or in another tab.",
    solution = "Tile the practice panes by hand, or press Back and then Skip to try again.",
  })
end

local function arranged(e)
  arranging = nil
  if e.outcome ~= "done" then log_not_arranged(e.message or e.reason or e.outcome) end
  local again = arrange_again
  arrange_again = false
  local s = zeno.store:get("tour")
  if not s or not generation or s.recover or not steps[s.step] then return end
  provide(s, again)
  present_logged(s)
end

-- Gives the step on show the panes it needs. A step that finds them as it needs them asks for
-- nothing.
function provide(s, rearrange, credited)
  if rearrange then
    -- Until the panes are back, the card of a demo has no agent to point at.
    local waits_for_agent = demos[s.step] and not agent_ready(s)
    if arranging then
      arrange_again = true
      if waits_for_agent then s.status = STARTING_AGENT end
      return
    end
    local changes = rearrangement(s, credited)
    if #changes > 0 then
      local op = operation_id("arrange")
      arranging = op
      local asked = zeno.workspace.batch(changes, { operation = op })
      local began, reason = when_ended(asked, op, arranged)
      if began then
        if waits_for_agent then s.status = STARTING_AGENT end
        return
      end
      arranging = nil
      log_not_arranged(reason)
    end
  end
  if demos[s.step] then
    if s.moment == "run" then return run_demo(s) end
    with_agent(s, s.step, function() cue("idle") end)
  elseif s.step >= 2 and s.step <= 4 then
    local second = second_pane(s)
    if second then
      s.pane2 = second
    elseif place(s, s.pane) == "tiled" then
      open_second_pane(s)
    end
  end
end

-- Follows the first pane to a tab of the practice window when the practice tab closed behind it.
local function follow_first_pane(s)
  if tab_in_window(s.window, s.tab) then return end
  local tab, window = tab_holding(s.pane)
  if window ~= s.window then return end
  s.tab = tab
  remember_window_tabs(s)
end

-- Opens a step at its first moment, with the panes it needs there, and the demo agent idle, so
-- that the step's button answers at once. A question still open cannot be asked afresh, so its
-- step goes on from there. `credited` says the person's own action finished the step before.
local function enter(s, credited)
  if s.recover or not steps[s.step] then return end
  follow_first_pane(s)
  s.zoomed = nil
  s.message_out_of_sight = nil
  if demos[s.step] then s.moment = s.step == 8 and s.question and "run" or "read" end
  provide(s, true, credited)
end

local function go(s, to, credited)
  teardown(s, to)
  s.step = to
  s.moment = nil
  s.status = nil
  enter(s, credited)
end

local function replay(s)
  if s.step == 6 then
    if helper_job then return end
    teardown(s, 5)
  end
  s.moment = "run"
  s.status = nil
  provide(s, true)
end

local function close_practice_tabs(s)
  pause(true)
  teardown(s, 0)
  if not s.window_replaced then
    for _, tab in ipairs(zeno.tabs(s.window)) do
      if list_contains(s.own_tabs, tab.id) then
        zeno.tab.close(tab.id, { operation = operation_id("close_tab") })
      end
    end
  end
  discard()
end

local function close_practice_window(s)
  if cleanup_choice(s) ~= CLOSE_WINDOW then return present_logged(s) end
  local window = s.window
  local op = operation_id("close_window")
  local function ended(result)
    closing_window = nil
    local current = zeno.store:get("tour")
    if not current or current.window ~= window then return end
    if result.outcome == "done" then
      close_practice_tabs(current)
    else
      refused_window = window
      if generation then present_logged(current) end
    end
  end
  local began = when_ended(zeno.window.close(window, { operation = op }), op, ended)
  if began then
    closing_window = window
  else
    refused_window = window
  end
  present_logged(s)
end

local function start_new_tour()
  if starting then return failure("A tour is already starting.") end
  starting = true
  local epoch = pause_epoch
  local frame, display = practice_frame.practice(zeno.displays(), zeno.window.focused())
  local made = zeno.window.new {
    machine = zeno.machine.daemon,
    operation = operation_id("start"),
    await = true,
  }
  starting = false
  if made.outcome ~= "done" or not made.window then
    return failure(made.reason or "Could not open the practice window.")
  end
  if frame then
    zeno.window.set_frame(made.window, frame, { operation = operation_id("size"), display = display })
  end
  local s = { window = made.window, step = 0, spotlight = false }
  refused_window = nil
  remember_window_tabs(s)
  s.own_tabs = {}
  for _, tab in ipairs(s.practice_tabs) do s.own_tabs[#s.own_tabs + 1] = tab end
  if pause_epoch ~= epoch then
    zeno.store:set("tour", s)
    return { exit = 0 }
  end
  return present(s)
end

local function prompt_unavailable_window()
  starting = true
  local choice = ui.pick({
    title = "The practice window is unavailable. Start a new tour?",
    options = { "Start over", "Leave tour" },
  })
  starting = false
  if choice == "Start over" then
    pause()
    discard()
    return start_new_tour()
  elseif choice == "Leave tour" then
    pause()
    discard()
    return { exit = 0 }
  end
  return failure("The practice window is unavailable.")
end

-- Brings the practice window forward and goes on with the tour in it.
local function resume_tour()
  if starting then return failure("A tour is already starting.") end
  if closing_window then return failure("The practice window is closing.") end
  local s = zeno.store:get("tour")
  if not s then return failure("No tour is in progress. Run Zeno Tour to begin.") end
  if not is_practice_window(s) then
    return prompt_unavailable_window()
  end
  resume_seq = resume_seq + 1
  local my_resume = resume_seq
  local epoch = pause_epoch
  active_resume = my_resume
  local result = zeno.window.focus(s.window, {
    operation = operation_id("resume"),
    await = true,
  })
  if active_resume ~= my_resume or pause_epoch ~= epoch then
    return { exit = 0 }
  end
  active_resume = nil
  if result.outcome ~= "done" then
    return prompt_unavailable_window()
  end
  s = zeno.store:get("tour")
  if not s then return { exit = 0 } end
  if not is_practice_window(s) then
    return prompt_unavailable_window()
  end
  local tab_here = tab_in_window(s.window, s.tab)
  local active = zeno.tab.active(s.window)
  if tab_here and active and active.id ~= s.tab then
    zeno.tab.focus(s.tab, { operation = operation_id("tab") })
  end
  -- A card that is up already says where the tour is, and its demo may be under way. One whose
  -- tab has closed is drawn nowhere.
  if generation and (tab_here or not s.tab) then return { exit = 0 } end
  remember_window_tabs(s)
  if s.step == 0 then
    s.recover = nil
    s.need_tile_reason = nil
  elseif steps[s.step] then
    local windows = zeno.windows()
    local have_tabs = #windows > 0
    if s.tab and have_tabs and not tab_in_window(s.window, s.tab) then
      if tab_owner_window(s.tab) then
        s.recover = "tab_moved"
      else
        s.recover = "pane_missing"
      end
      s.need_tile_reason = nil
    elseif s.pane and zeno.pane.lifecycle(s.pane) ~= "open" then
      s.recover = "pane_missing"
      s.need_tile_reason = nil
    elseif s.recover then
      s.recover = nil
      s.need_tile_reason = nil
    end
  end
  s.status = nil
  enter(s)
  return present(s)
end

zeno.action("start", {
  title = "Zeno Tour",
  interactive = true,
  run_on = "workstation",
}, function()
  if starting then return failure("A tour is already starting.") end
  if closing_window then return failure("The practice window is closing.") end
  local existing = zeno.store:get("tour")
  if existing then
    if existing.step and existing.step >= FINISH then
      pause()
      discard()
    elseif is_practice_window(existing) then
      return resume_tour()
    else
      starting = true
      local choice = ui.pick({
        title = "The earlier practice window is gone. Start a new tour?",
        options = { "Start over", "Cancel" },
      })
      starting = false
      if choice ~= "Start over" then return { exit = 0 } end
      pause()
      discard()
    end
  end
  return start_new_tour()
end)

zeno.action("resume", {
  title = "Resume Zeno Tour",
  interactive = true,
  run_on = "workstation",
}, resume_tour)

zeno.action("spotlight", {
  title = "Toggle Tour Spotlight",
  interactive = true,
  run_on = "workstation",
}, function()
  local s = zeno.store:get("tour")
  if not s or not generation then return failure("Resume the tour first.") end
  s.spotlight = not s.spotlight
  return present(s)
end)

-- The step 7 canvas's reply button, run through the page's `window.zeno`. It sends the reply and
-- leaves the canvas open. It is in no menu: the person reaches it only from the canvas.
zeno.action("canvas_reply", {
  title = "Reply from the tour canvas",
  menus = {},
  args = { ttl_hours = { type = "int", required = true } },
}, function(ctx)
  local s = showing(7)
  if not s then return failure("The tour is not waiting on its canvas.") end
  local hours = ctx.args and ctx.args.ttl_hours
  if type(hours) ~= "number" or hours < 4 or hours > 48 then
    return failure("ttl_hours must be from 4 to 48.")
  end
  hours = math.floor(hours)
  if s.question and hours ~= s.asked_ttl then
    return failure("Answer the open practice question in Needs You before sending a different TTL.")
  end
  s.ttl_hours = hours
  s.moment = "recap"
  cue("reply", s.canvas_cs or "the canvas", tostring(hours))
  local result = present(s)
  if result then return result end
  return { text = "Sent " .. hours .. "h TTL to " .. (s.agent_cs or "the demo agent") .. ".\n",
    json = { ttl_hours = hours } }
end)

-- The step 7 canvas's Widen buttons ------------------------------------------------------------

-- How far one press moves the divider between the two panes, as a share of their split.
local WIDEN_STEP = 0.1
-- The least share of a split the tour leaves either side of a divider it moves.
local NARROWEST = 0.15

local function resize(pane_id, direction, by)
  return { "pane.resize", pane_id, direction = direction, by = by }
end

-- A divider stops this share of its split from either edge, as the core holds it.
local EDGE = 0.1

-- Whether a resize of `pane` toward the first or second side of `split` moves that split's own
-- divider. A resize moves the nearest divider on that side of the pane, so a split on the same
-- axis further in, with the pane on the same side of it, takes the resize instead.
local function reaches(split, pane, first)
  local node = first and split.first or split.second
  while not node.pane do
    local in_first = holds(node.first, pane)
    if node.axis == split.axis and in_first == first then return false end
    node = in_first and node.first or node.second
  end
  return true
end

-- When a terminal shares its side of the split with the canvas, move both dividers to keep
-- the canvas's width fixed.
local function widening(layout, s, wide, narrow)
  local split, wide_first = parting(layout, wide, narrow)
  if not split then return nil, "The two panes are no longer in one tab." end
  local toward = split.axis == "columns" and { "right", "left" } or { "down", "up" }
  if not reaches(split, wide, wide_first) then
    return nil, "Put the two panes side by side again to widen one from here."
  end
  if split.axis == "rows" or not holds(split, s.canvas) then
    return { resize(wide, wide_first and toward[1] or toward[2], WIDEN_STEP) }
  end

  local canvas_first = holds(split.first, s.canvas)
  local inner = canvas_first and split.first or split.second
  -- A pane above or below spans the same width, so the canvas's own divider is further in.
  while inner.axis == "rows" do
    inner = holds(inner.first, s.canvas) and inner.first or inner.second
  end
  if inner.pane then
    return nil, "The canvas shares a column with a terminal. Widening either terminal would also resize the canvas."
  end
  local edge_pane = canvas_first and inner.first or inner.second
  if inner.axis ~= "columns" or not edge_pane or edge_pane.pane ~= s.canvas then
    return nil, "The panes cannot be resized here while keeping the canvas width."
  end
  local branch_share = canvas_first and split.ratio or (1 - split.ratio)
  local canvas_share = branch_share * (canvas_first and inner.ratio or (1 - inner.ratio))
  local growing = wide_first == canvas_first
  local moved = growing
    and math.min(branch_share + WIDEN_STEP, 1 - NARROWEST, canvas_share / EDGE)
    or math.max(branch_share - WIDEN_STEP, EDGE, canvas_share / (1 - NARROWEST))
  local by = growing and (moved - branch_share) or (branch_share - moved)
  if by < 0.01 then
    return nil, "That pane is as wide as it goes here."
  end
  local changes = { resize(wide, wide_first and "right" or "left", by) }
  local divider = canvas_first and (canvas_share / moved) or (1 - canvas_share / moved)
  -- A divider dragged with the mouse can sit nearer an edge than a resize puts one.
  if divider < EDGE or divider > 1 - EDGE then
    return nil, "That pane is as wide as it goes here."
  end
  local back = divider - inner.ratio
  if math.abs(back) >= 0.001 then
    changes[2] = resize(s.canvas, back > 0 and "right" or "left", math.abs(back))
  end
  return changes
end

-- It is in no menu: the person reaches it only from the canvas.
zeno.action("canvas_resize", {
  title = "Resize from the tour canvas",
  menus = {},
  args = { widen = { type = "enum", values = { "first", "agent" }, required = true } },
}, function(ctx)
  local s = showing(7)
  if not s or not s.canvas then return failure("The tour is not waiting on its canvas.") end
  local widen = ctx.args and ctx.args.widen
  local wide, narrow = s.pane, s.agent
  if widen == "agent" then wide, narrow = s.agent, s.pane end
  local changes, why = widening(practice_layout(s), s, wide, narrow)
  if not changes then return failure(why) end
  local ended = zeno.workspace.batch(changes, { operation = operation_id("widen"), await = true })
  if ended.outcome ~= "done" then
    return failure("Could not resize (" .. (ended.message or ended.reason or ended.outcome) .. ").")
  end
  if ended.already then return failure("That pane is as wide as it goes here.") end
  return { text = "Widened " .. callsign(wide, "the pane") .. ".\n" }
end)

local function bind_to_focus(s)
  local w, p = zeno.window.focused(), zeno.pane.focused()
  local t = zeno.tab.active(s.window)
  local next_step = math.max(1, s.step or 0)
  if not w or w.id ~= s.window then
    s.recover = "need_tile"
    s.need_tile_reason =
      "Focus the practice window and select a tiled pane inside it, then try again."
  elseif not p or not t or not p.source or not p.source.daemon then
    s.recover = "need_tile"
    s.need_tile_reason = "Select a tiled pane in this practice window, then try again."
  elseif type(s.own_tabs) == "table" and not list_contains(s.own_tabs, t.id) then
    s.recover = "need_tile"
    s.need_tile_reason =
      "That tab was not opened for the tour. Select a pane in the practice tab, then try again."
  elseif p.floating and next_step < 5 then
    s.recover = "need_tile"
    s.need_tile_reason =
      "That pane is floating. Select a tiled pane in this practice window, then try again."
  else
    s.recover = nil
    s.need_tile_reason = nil
    s.pane = p.pane
    s.daemon = p.source.daemon
    s.tab = t.id
    s.step = next_step
    remember_window_tabs(s)
    enter(s)
  end
end

local function pane_after_split(node, pane_id)
  if not node or node.pane then return nil end
  if node.first.pane == pane_id then
    local beside = node.second
    while beside.first do beside = beside.first end
    return beside.pane
  end
  return pane_after_split(node.first, pane_id) or pane_after_split(node.second, pane_id)
end

-- The pane the person's split made. The layout has it as soon as the split is credited, while
-- the window can report the keyboard's move to it later.
local function remember_second_pane(s)
  s.pane2 = pane_after_split(practice_layout(s), s.pane) or s.pane2
end

local function on_step_signal(s, e)
  local button = e.signal == "button" and e.button or nil
  if button == "back" then
    go(s, math.max(0, s.step - 1))
    return true
  end
  if s.step == FINISH then
    if button == "restart" then
      teardown(s, 0)
      forget_question(s)
      s.step, s.pane2, s.agent_cs, s.zoomed, s.status = 0, nil, nil, nil, nil
      s.ttl_hours, s.asked_ttl = nil, nil
      return true
    end
    return false
  end
  if not steps[s.step] then return false end
  if button == "skip" or button == "continue" or button == "next" then
    go(s, s.step + 1)
  elseif button == "run" and demos[s.step] then
    run_demo(s)
  elseif button == "replay" and demos[s.step] then
    replay(s)
  elseif button == "spotlight" and s.step == 9 then
    s.spotlight = not s.spotlight
  elseif button == "run" and s.step == 10 then
    local pane = zeno.pane(s.pane)
    if not pane then return false end
    pane:decorate("tour", { kind = "badge", text = "Live Lua", tone = "info" })
    s.decorated = true
  elseif (button == "finish" or button == "skip_finish") and s.step == 10 then
    go(s, FINISH)
  elseif e.signal == "applied" and s.step == 3 and mistake_shown then
    -- The wrong pane's zoom ended, which finishes nothing: the card goes back to the first pane.
    return true
  elseif e.signal == "applied" and e.effect == observed(s) then
    if s.step == 1 then remember_second_pane(s) end
    if s.step == 3 and not s.zoomed then
      s.zoomed = true
    else
      go(s, s.step + 1, true)
    end
  else
    return false
  end
  return true
end

-- Whether the card still has a question to point at. The person can put the banner away and hide
-- the sidebar, and a banner takes a moment to come up.
local function watch_question(signal)
  if signal ~= "suspended" and signal ~= "visible" and signal ~= "ended" then return end
  if question_check then question_check:cancel() end
  question_check = nil
  if signal ~= "suspended" then return end
  question_check = zeno.after("1s", function()
    question_check = nil
    local s = showing(8)
    if not s or not s.message then return end
    local active = zeno.tab.active(s.window)
    -- Coming back to a card still out of sight tells the tour nothing new, so it goes on looking.
    if not active or active.id ~= s.tab then return watch_question("suspended") end
    s.message_out_of_sight = true
    present_logged(s)
  end)
end

zeno.on("ui.feedback", function(e)
  if e.key ~= "guide" or not generation or e.generation ~= generation then return end
  local s = zeno.store:get("tour")
  if not s then return pause() end
  if closing_window == s.window then return end
  if e.signal == "ended" then shown_spec = nil end
  watch_question(e.signal)

  if e.signal == "ended" and e.reason == "target_gone" and steps[s.step] and not s.recover then
    if is_open(s.pane) and is_practice_window(s) then
      -- A demo pane the card pointed at closed: start it again and carry on.
      if s.canvas and not is_open(s.canvas) then s.canvas = nil end
      if s.helper and not is_open(s.helper) then s.helper = nil end
      if s.agent and not is_open(s.agent) then s.agent, s.agent_live = nil, nil end
      enter(s)
    else
      local owner = tab_owner_window(s.tab)
      if owner and owner ~= s.window then
        remember_window_tabs(s)
        s.recover = "tab_moved"
      else
        s.recover = "pane_missing"
      end
      s.need_tile_reason = nil
      teardown(s, 0)
    end
  elseif e.signal == "dismissed" or e.signal == "ended" then
    pause()
    if s.step and s.step >= FINISH then discard() end
    return
  elseif e.signal == "button" and e.button == "leave" then
    pause()
    discard()
    return
  elseif e.signal == "button" and e.button == "close_window" then
    return close_practice_window(s)
  elseif e.signal == "button" and e.button == "close_tabs" then
    return close_practice_tabs(s)
  elseif e.signal == "button" and e.button == "keep" and s.step == FINISH then
    pause()
    discard()
    return
  elseif e.signal == "button" and e.button == "pause" then
    return pause()
  elseif e.signal == "button" and e.button == "bring_back" and s.recover == "tab_moved" then
    if not s.tab or not s.window then
      s.recover = "pane_missing"
    else
      local op = operation_id("bring_back")
      local asked = zeno.workspace.batch({
        { "tab.reorder", s.tab, placement = { window = s.window } },
        { "tab.focus", s.tab },
      }, { operation = op })
      if asked.outcome == "refused" then
        s.recover = "pane_missing"
      else
        pending_bring_back = op
        return
      end
    end
  elseif e.signal == "button" and e.button == "begin" then
    if not is_practice_window(s) then return pause() end
    bind_to_focus(s)
  elseif s.recover or not on_step_signal(s, e) then
    return
  end

  present_logged(s)
end)

zeno.on("intent.ended", function(e)
  local after = waiting[e.operation]
  if after then
    waiting[e.operation] = nil
    return after(e)
  end
  if not pending_bring_back or e.operation ~= pending_bring_back then return end
  pending_bring_back = nil
  local s = zeno.store:get("tour")
  if not s then return pause() end
  if e.outcome == "done" and s.pane and zeno.pane.lifecycle(s.pane) == "open" then
    s.recover = nil
    s.need_tile_reason = nil
    enter(s)
  else
    s.recover = "pane_missing"
    s.need_tile_reason = nil
  end
  present_logged(s)
end)

-- The tour's own question, now that it has a number to point at it by.
zeno.on("msg.posted", function(e)
  local post = e.entry and e.entry.post
  if not post or post.via_plugin ~= "tour" or not list_contains(post.to, "@human") then return end
  local s = zeno.store:get("tour")
  if not s or not s.question or s.message then return end
  s.message = { group = e.group, number = e.entry.number }
  if showing(8) then return present_logged(s) end
  zeno.store:set("tour", s)
end)

-- The helper's reply to the demo agent, which wakes it in the demo's story.
zeno.on("msg.posted", function(e)
  local post = e.entry and e.entry.post
  if not post or type(post.author) ~= "string" then return end
  local s = showing(6)
  if not s or not s.helper or s.helper_replied then return end
  -- Each helper posts under a name of its own, so a late reply from one a Replay closed does
  -- not finish the step for the next.
  if post.author ~= "tour-helper-" .. s.helper then return end
  helper_replied(s, post.body or HELPER_REPLY)
  present_logged(s)
end)

-- The demo agent's own report that it is done, which finishes step 5.
zeno.on("pane.changed", function(e)
  local s = showing(5)
  if not s or s.moment ~= "run" or e.pane ~= s.agent then return end
  local pane = zeno.pane(s.agent)
  if not pane then return end
  local state
  for _, report in ipairs(pane.program_status or {}) do
    if report.id == "tour/demo" then state = report.state end
  end
  if state == "working" then
    audit_working = true
  elseif audit_working and (state == "done" or not state) then
    -- A "done" is cleared at once when the person is already in the agent's pane.
    audited()
  end
end)

-- The person's answer on the banner, which finishes step 8.
zeno.on("msg.answered", function(e)
  local s = zeno.store:get("tour")
  if not s or not s.question or e.operation ~= s.question then return end
  s.question, s.message, s.message_out_of_sight = nil, nil, nil
  cue("answered", e.answer or e.reply or "answered", tostring(s.asked_ttl or DEFAULT_TTL_HOURS))
  if s.step ~= 8 or not generation or s.recover then
    return zeno.store:set("tour", s)
  end
  s.moment = "recap"
  s.status = nil
  present_logged(s)
end)

zeno.on("window.opened", function(e)
  local s = zeno.store:get("tour")
  if not s or s.window ~= e.window or s.window_replaced then return end
  if type(s.practice_tabs) == "table" and #s.practice_tabs > 0
      and not window_holds_practice_tab(s) then
    s.window_replaced = true
    zeno.store:set("tour", s)
    pause()
  end
end)

zeno.on("tab.opened", function(e)
  local s = zeno.store:get("tour")
  if not s or s.window ~= e.window or s.window_replaced or not e.tab then return end
  if type(s.practice_tabs) ~= "table" or #s.practice_tabs == 0 then return end
  -- While a card is up the window is still the tour's, even when closing its last practice tab
  -- made Zeno open this one in its place.
  if not generation and not window_holds_practice_tab(s) then return end
  local changed = add_tab(s.practice_tabs, e.tab)
  s.own_tabs = s.own_tabs or {}
  if add_tab(s.own_tabs, e.tab) then changed = true end
  if changed then zeno.store:set("tour", s) end
end)

zeno.on("tab.reordered", function(e)
  local s = zeno.store:get("tour")
  if not s or not s.window then return end
  if e.window == s.window then
    if not s.window_replaced and type(s.practice_tabs) == "table" and #s.practice_tabs > 0
        and window_holds_practice_tab(s) then
      local changed = false
      if type(e.tabs) == "table" then
        for _, tab_id in ipairs(e.tabs) do
          if add_tab(s.practice_tabs, tab_id) then changed = true end
        end
      end
      if changed then zeno.store:set("tour", s) end
    end
    return
  end
  if not generation or not s.tab or s.recover then return end
  if not list_contains(e.tabs, s.tab) then return end
  local practice = find_window(s.window)
  if practice and practice.open and not s.window_replaced then
    remember_window_tabs(s)
    s.recover = "tab_moved"
    s.need_tile_reason = nil
    teardown(s, 0)
    present_logged(s)
  else
    pause()
  end
end)

zeno.on("window.closed", function(e)
  local s = zeno.store:get("tour")
  if s and s.window == e.window then
    if type(s.practice_tabs) == "table" and #s.practice_tabs > 0
        and not is_practice_window(s) then
      s.window_replaced = true
      zeno.store:set("tour", s)
    end
    pause()
  end
end)

zeno.on("resync", function() pause() end)

-- A daemon that restarts brings the demo agent's pane back with a plain shell in it.
zeno.on("daemon.started", function(e)
  local s = zeno.store:get("tour")
  if e.how == "handoff" or not s or not s.agent_live then return end
  s.agent_live = nil
  zeno.store:set("tour", s)
end)
