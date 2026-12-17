-- Built-in interactive walkthrough in a dedicated practice window.

local steps = {
  {
    role = "pane.header",
    observe = "pane.split_right",
    title = "Split your workspace",
    body = function()
      return "Choose Split Right to open a shell beside this pane."
    end,
    shortcut = "core.split_right",
  },
  {
    role = "sidebar.row",
    observe = "pane.selected",
    title = "Find your pane",
    body = function(pane)
      if pane and pane.callsign and pane.callsign ~= "" then
        local state = pane.display_state or pane.state
        if state and state ~= "" and state ~= "unknown" then
          return "Find " .. pane.callsign .. " (" .. state
            .. ") in the agent list, then select its row to return to your original pane."
        end
        return "Find " .. pane.callsign
          .. " in the agent list, check its state, then select its row to return to your original pane."
      end
      return "Read the state in the agent list, then select this row to return to your original pane."
    end,
  },
  {
    role = "pane.header",
    observe = "tab.zoomed",
    title = "Give one pane room",
    body = function()
      return "Zoom this pane. The other tiles stay open."
    end,
    shortcut = "core.zoom",
  },
  {
    role = "pane.header",
    observe = "tab.unzoomed",
    title = "Bring the split back",
    body = function()
      return "Toggle Zoom Pane again to restore all tiles."
    end,
    shortcut = "core.zoom",
  },
  {
    role = "window.chrome",
    observe = "omni_bar.opened",
    title = "Open the omni bar",
    body = function()
      return "Open the omni bar to search panes and actions."
    end,
    shortcut = "core.omni_bar",
  },
  {
    role = "window.omni_bar",
    observe = "pane.floated",
    title = "Float the original pane",
    body = function(pane)
      if pane and pane.callsign and pane.callsign ~= "" then
        return "Focus " .. pane.callsign
          .. " first. Open the omni bar and choose Float Pane."
      end
      return "Focus the original pane first. Open the omni bar and choose Float Pane."
    end,
  },
  {
    role = "window.chrome",
    observe = "tab.created",
    title = "Start a second tab",
    body = function()
      return "Choose New Tab. Your first tab keeps its split."
    end,
    shortcut = "core.new_tab",
  },
}

local step_controls = {
  { id = "pause", label = "Pause" },
  { id = "skip", label = "Skip" },
}

local generation
local starting = false
local pending_bring_back
local next_op = 0
local pause_epoch = 0
local resume_seq = 0
local active_resume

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

local function pause()
  pause_epoch = pause_epoch + 1
  active_resume = nil
  generation = nil
  pending_bring_back = nil
  ui.remove_overlay("guide")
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

local function tab_owner_window(tab_id)
  if not tab_id then return nil end
  for _, window in ipairs(zeno.windows()) do
    for _, tab in ipairs(zeno.tabs(window.id)) do
      if tab.id == tab_id then return window.id end
    end
  end
  return nil
end

local function build_spec(s)
  local spec = {
    window = s.window,
    at = { role = "window", position = "center" },
  }
  if s.recover == "need_tile" then
    local begin_label = (s.step and s.step > 0) and "Continue here" or "Start practicing"
    spec.card = {
      title = "Select a tile in this practice window",
      body = {
        text = s.need_tile_reason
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
        text = "The practice tab moved to another window. Bring it back here, or select a tile "
          .. "in this practice window to continue.",
      },
      actions = {
        { id = "bring_back", label = "Bring tab back" },
        { id = "begin", label = "Continue here" },
      },
    }
    return spec
  end
  if s.recover == "pane_missing" then
    spec.card = {
      title = "Pick up where you left off",
      body = {
        text = "The original practice pane is closed. Reopen it, or select another tile in this "
          .. "practice window and continue here.",
      },
      actions = {
        { id = "begin", label = "Continue here" },
        { id = "leave", label = "Leave tour" },
      },
    }
    return spec
  end
  if s.step == 0 then
    spec.card = {
      title = "Make this window your own",
      body = {
        text = "Split a terminal, find your way back to it, then float it above your other "
          .. "panes. Try the shortcuts or use the mouse. This is a real shell in a separate "
          .. "practice window. Your other windows stay as they are.",
      },
      actions = {
        { id = "begin", label = "Start practicing" },
        { id = "leave", label = "Leave tour" },
      },
    }
    return spec
  end
  if s.step > #steps then
    spec.at.position = "top_center"
    spec.card = {
      title = "Tour complete",
      body = { text = "Your practice panes stay open. Close them whenever you like." },
      actions = {
        { id = "leave", label = "Done" },
      },
    }
    return spec
  end
  local step = steps[s.step]
  local live_pane = s.pane and zeno.pane(s.pane) or nil
  spec.tab = s.tab
  spec.at = { role = step.role, daemon = s.daemon, pane = s.pane }
  spec.observe = step.observe
  spec.emphasis = s.spotlight and "spotlight" or "ring"
  spec.card = {
    title = s.step .. "/" .. #steps .. "  " .. step.title,
    body = { text = step.body(live_pane) },
    shortcut = step.shortcut,
    actions = step_controls,
  }
  return spec
end

local function present(s)
  local ok, reason = zeno.store:set("tour", s)
  if not ok then
    pause()
    return failure(reason or "Could not save tour progress.")
  end
  local id, why = ui.overlay("guide", build_spec(s))
  if not id then
    pause()
    return failure(why or "Could not show the tour card.")
  end
  generation = id
  return nil
end

local function start_new_tour()
  if starting then return failure("A tour is already starting.") end
  starting = true
  local epoch = pause_epoch
  local made = zeno.window.new {
    machine = zeno.machine.daemon,
    operation = operation_id("start"),
    await = true,
  }
  starting = false
  if made.outcome ~= "done" or not made.window then
    return failure(made.reason or "Could not open the practice window.")
  end
  local s = { window = made.window, step = 0, spotlight = false }
  remember_window_tabs(s)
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
    zeno.store:delete("tour")
    return start_new_tour()
  elseif choice == "Leave tour" then
    pause()
    zeno.store:delete("tour")
    return { exit = 0 }
  end
  return failure("The practice window is unavailable.")
end

zeno.action("start", {
  title = "Start Zeno Tour",
  interactive = true,
  run_on = "workstation",
}, function()
  if starting then return failure("A tour is already starting.") end
  local existing = zeno.store:get("tour")
  if existing then
    if existing.step and existing.step > #steps then
      pause()
      zeno.store:delete("tour")
    elseif is_practice_window(existing) then
      return failure("A tour is already in progress. Use Resume Zeno Tour to return to it.")
    else
      starting = true
      local choice = ui.pick({
        title = "The earlier practice window is gone. Start a new tour?",
        options = { "Start over", "Cancel" },
      })
      starting = false
      if choice ~= "Start over" then return { exit = 0 } end
      pause()
      zeno.store:delete("tour")
    end
  end
  return start_new_tour()
end)

zeno.action("resume", {
  title = "Resume Zeno Tour",
  interactive = true,
  run_on = "workstation",
}, function()
  if starting then return failure("A tour is already starting.") end
  local s = zeno.store:get("tour")
  if not s then return failure("No tour is in progress. Run Start Zeno Tour to begin.") end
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
  return present(s)
end)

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

zeno.on("ui.feedback", function(e)
  if e.key ~= "guide" or not generation or e.generation ~= generation then return end
  local s = zeno.store:get("tour")
  if not s then return pause() end

  if e.signal == "ended" and e.reason == "target_gone" and steps[s.step] and not s.recover then
    local owner = tab_owner_window(s.tab)
    if owner and owner ~= s.window then
      remember_window_tabs(s)
      s.recover = "tab_moved"
    else
      s.recover = "pane_missing"
    end
    s.need_tile_reason = nil
  elseif e.signal == "dismissed" or e.signal == "ended" then
    pause()
    if s.step and s.step > #steps then zeno.store:delete("tour") end
    return
  elseif e.signal == "button" and e.button == "leave" then
    pause()
    zeno.store:delete("tour")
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
    elseif p.floating and next_step < 7 then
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
    end
  elseif steps[s.step] and not s.recover and (
    (e.signal == "button" and e.button == "skip")
    or (e.signal == "applied" and e.effect == steps[s.step].observe)
  ) then
    s.step = s.step + 1
  else
    return
  end

  local result = present(s)
  if result then
    zeno.log.warn("tour.paused", { reason = result.stderr })
  end
end)

zeno.on("intent.ended", function(e)
  if not pending_bring_back or e.operation ~= pending_bring_back then return end
  pending_bring_back = nil
  local s = zeno.store:get("tour")
  if not s then return pause() end
  if e.outcome == "done" and s.pane and zeno.pane.lifecycle(s.pane) == "open" then
    s.recover = nil
    s.need_tile_reason = nil
  else
    s.recover = "pane_missing"
    s.need_tile_reason = nil
  end
  local result = present(s)
  if result then
    zeno.log.warn("tour.paused", { reason = result.stderr })
  end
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
  if not window_holds_practice_tab(s) then return end
  if add_tab(s.practice_tabs, e.tab) then
    zeno.store:set("tour", s)
  end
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
    local result = present(s)
    if result then
      zeno.log.warn("tour.paused", { reason = result.stderr })
    end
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

zeno.on("resync", pause)
