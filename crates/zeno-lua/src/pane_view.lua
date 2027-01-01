-- The `view` that a pane type's functions are given. As in the prelude, everything that decides or
-- checks anything is `raw`, which is Rust.
local raw, readonly, call = ...
local held = raw.view

local error_, next_, setmetatable_ = error, next, setmetatable

local assign_whole = ", so assign the whole field instead"

local fields = setmetatable_({}, {
  __index = function(_, name)
    return readonly(held.field(name), "a value in `view.fields`", assign_whole)
  end,
  __newindex = function(_, name, value) held.set_field(name, value) end,
  __pairs = function(self)
    local names, at = held.field_names(), 0
    return function()
      at = at + 1
      local name = names[at]
      if name then return name, self[name] end
    end
  end,
  __metatable = false,
})

local scratch = {}
local pane = held.pane()

local methods = {}
function methods:emit(name, value) held.emit(name, value) end
function methods:fail(message, opts) held.fail(message, opts) end
function methods:load(name, fn) held.load(name, fn) end
function methods:task(name, fn) held.task(name, fn) end
function methods:cancel(name) held.cancel(name) end
function methods:close() call("close", pane) end
function methods:open_pane(opts)
  local given = {}
  for name, value in next_, opts or given do given[name] = value end
  if given.operation ~= nil then
    error_("view:open_pane: the pane's id names the call, so leave `operation` out", 2)
  end
  local opened = held.draw_pane()
  given.operation = "open_pane " .. opened
  if not given.floating then
    given.split = given.split or "right"
    given.beside = given.beside or pane
  end
  return opened, call("open_pane", opened, given)
end
function methods:act() error_("view:act moves a list, and this pane holds none", 2) end

local view = setmetatable_({}, {
  __index = function(_, name)
    if name == "fields" then return fields end
    if name == "scratch" then return scratch end
    return methods[name] or held.get(name)
  end,
  __newindex = function(_, name, value) held.set(name, value) end,
  __metatable = false,
})

return view, scratch
