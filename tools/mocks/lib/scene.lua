-- What the scenes share: sample panes, made in place of the shell a new Zeno opens with.

local where = require("lib.where")

local M = {}

local function done(intent, what)
  if intent.outcome ~= "done" then
    error(what .. ": " .. (intent.message or intent.reason or intent.outcome))
  end
  return intent
end

local function open_window()
  for _, window in ipairs(zeno.windows()) do
    if window.open and #zeno.tabs(window.id) > 0 then return window.id end
  end
end

local function quoted(text) return "'" .. text:gsub("'", "'\\''") .. "'" end

-- The options that make one sample pane: `state`, `progress`, `message` and `name`.
local function sample(operation, pane)
  return {
    operation = operation,
    name = pane.name,
    directory = where.directory,
    run = "exec /bin/sh " .. quoted(where.scene .. "/lib/pane.sh") .. " " .. pane.state .. " "
      .. (pane.progress or "-") .. " " .. quoted(pane.message or ""),
    await = true,
  }
end

-- Makes a tab of its own for the first pane, and splits it for each of the rest. A pane's
-- `beside` is the place in `panes` of the one it splits. Returns the tab and the panes' ids.
function M.tab(key, name, panes)
  local ids, tab = {}, nil
  for index, pane in ipairs(panes) do
    local options = sample(key .. "-" .. index, pane)
    if index == 1 then
      local label = options.name
      options.name, options.focus, options.window = nil, true, open_window()
      local made = done(zeno.tab.new(options), "tab " .. name)
      tab, ids[1] = made.tab, made.pane
      done(zeno.tab.rename(tab, name, { await = true }), "rename")
      if label then done(zeno.pane.rename(ids[1], label, { await = true }), "rename") end
    else
      options.beside, options.split, options.ratio = ids[pane.beside], pane.split, pane.ratio
      options.helper_of = pane.helper_of and ids[pane.helper_of] or nil
      ids[index] = done(zeno.pane.new(options), "pane " .. index).pane
    end
  end
  return tab, ids
end

-- Registers the action the launcher runs to make the sample. It says to try again, rather than
-- failing, while the app has not opened its window yet.
function M.build(fn)
  zeno.action("build", { title = "Build the sample" }, function()
    if not open_window() then return { exit = 1, stderr = "no window is open yet" } end
    fn()
  end)
end

-- Closes every pane that is not in `keep`.
function M.close_others(keep)
  local kept = {}
  for _, ids in ipairs(keep) do
    for _, id in ipairs(ids) do kept[id] = true end
  end
  for _, pane in ipairs(zeno.panes()) do
    if not kept[pane.pane] then pane:close({ await = true }) end
  end
end

M.done = done

return M
