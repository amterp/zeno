-- The part of the plugin API that is easier to say in Lua: the shape of the tables a plugin
-- sees. Everything that decides or checks anything is `raw`, which is Rust and which no
-- plugin can reach: it is this chunk's argument, and the chunk's locals are closed over.
local raw = ...
local readonly_source = raw.readonly_source

local pcall_, xpcall_, error_, type_ = pcall, xpcall, error, type
local tostring_ = tostring
local setmetatable_, next_, ipairs_, pairs_ = setmetatable, next, ipairs, pairs
local pack, unpack = table.pack, table.unpack
local resume_, yield_ = coroutine.resume, coroutine.yield

-- A handler past its budget is interrupted by an error, and `pcall` would catch it. So every
-- way of catching an error raises it again once the budget is spent, and a handler cannot keep
-- running by wrapping its loop.
local function passed(ok, problem, ...)
  if not ok then
    -- An error raised by Rust arrives as a userdata. A handler that catches one gets its text.
    problem = raw.message(problem)
    if problem == "not enough memory" then raw.out_of_memory() end
  end
  local spent = raw.spent()
  if spent then error_(spent, 0) end
  return ok, problem, ...
end

pcall = function(f, ...) return passed(pcall_(f, ...)) end
xpcall = function(f, handler, ...) return passed(xpcall_(f, handler, ...)) end

-- Ends the handler's stretch until Zeno has what it waits for.
local wait_ = yield_
if raw.view then
  -- An answer that is an error is raised where it was waited for.
  wait_ = function() return raw.view.answer(yield_()) end

  -- What Zeno cannot answer at once is waited for: `true` in place of an answer says so.
  local function waiting(calls, names)
    for _, name in ipairs_(names) do
      local ask = calls[name]
      calls[name] = function(...)
        local answer, reason = ask(...)
        if answer == true then return wait_() end
        return answer, reason
      end
    end
  end
  waiting(raw, { "describe_pane", "forwards", "history", "pane_fields", "pane_items", "read_canvas",
    "read_pane", "screenshot_canvas", "screenshot_window", "scroll_canvas" })
  waiting(raw.fs, { "copy", "read", "stat", "write" })
  waiting(raw.list_methods, { "items" })
end

-- Lua gives each coroutine its own hook, so one made by Lua itself would run uncounted.
-- `raw.thread` makes it with the instruction hook installed.
coroutine.create = function(f)
  if type_(f) ~= "function" then
    error_("bad argument #1 to 'create' (function expected)", 2)
  end
  return raw.thread(f)
end
coroutine.resume = function(co, ...) return passed(resume_(co, ...)) end
coroutine.wrap = function(f)
  local co = coroutine.create(f)
  return function(...)
    local results = pack(passed(resume_(co, ...)))
    if not results[1] then error_(results[2], 0) end
    return unpack(results, 2, results.n)
  end
end

dofile, loadfile, load, collectgarbage, warn = nil, nil, nil, nil, nil
string.dump = nil
print = raw.print
require = raw.require

-- `hint` says what to do instead.
local function readonly(value, what, hint)
  if type_(value) ~= "table" then return value end
  return setmetatable_({}, {
    [readonly_source] = value,
    __index = function(_, key) return readonly(value[key], what, hint) end,
    __newindex = function() error_(what .. " is read-only" .. (hint or ""), 2) end,
    __len = function() return #value end,
    __pairs = function()
      return function(_, key)
        local following, held = next_(value, key)
        return following, readonly(held, what, hint)
      end
    end,
    __metatable = false,
  })
end

-- Copy read-only views into guard options so Rust can read their fields directly.
local function plain(value)
  if type_(value) ~= "table" then return value end
  local copy = {}
  for key, held in pairs_(value) do copy[key] = plain(held) end
  return copy
end

local function copied(opts, what)
  if opts == nil then return {} end
  if type_(opts) ~= "table" then error_(what .. ": expected a table of options", 3) end
  local copy = {}
  for key, value in pairs_(opts) do copy[key] = value end
  copy.expect = plain(copy.expect)
  return copy
end

-- A pane where an id is wanted: the pane a read returned, or its id or callsign.
local function id_of(pane)
  if type_(pane) == "table" then return pane.pane end
  return pane
end

-- A post to one recipient can guard that member's pane.
local function post_subject(to)
  if type_(to) == "table" and #to == 1 then to = id_of(to[1]) end
  if type_(to) ~= "string" then return nil end
  local named = raw.pane(to)
  return named and named.pane
end

local function store_for(pane)
  local store = {}
  function store:get(key) return raw.store_get(pane, key) end
  function store:set(key, value) return raw.store_set(pane, key, value) end
  function store:update(key, fn) return raw.store_update(pane, key, fn) end
  function store:delete(key) return raw.store_delete(pane, key) end
  function store:keys() return raw.store_keys(pane) end
  return store
end

local pane_methods = {}

local function pane_from(data)
  if data == nil then return nil end
  return setmetatable_({}, {
    [readonly_source] = data,
    __index = function(_, key)
      local method = pane_methods[key]
      if method ~= nil then return method end
      if key == "kind" then
        error_("a pane no longer has a `kind`: `type` is the name of its type, such as terminal or "
          .. "canvas, and `content` is what it holds: shell, rows, web or conversation", 2)
      end
      return readonly(data[key], "a pane")
    end,
    __newindex = function() error_("a pane is read-only", 2) end,
    __pairs = function()
      return function(_, key)
        local following, held = next_(data, key)
        return following, readonly(held, "a pane")
      end
    end,
    __tostring = function() return "pane " .. data.pane end,
    __metatable = false,
  })
end

-- Calls a verb. One called with `await` in flight suspends the handler here, and the runtime
-- resumes it with the intent as it ended.
local function call(name, pane, opts)
  local intent, waits, later = raw.call(name, pane, opts)
  if waits then return wait_() end
  if later then
    return setmetatable_(intent, {
      __index = function(_, key)
        error_("a call in a pane goes out once the handler has ended, so its `" .. tostring(key)
          .. "` is not known here: pass `await = true` in a load, a task or a method, or listen for "
          .. "`intent.ended`", 2)
      end,
      __metatable = false,
    })
  end
  return intent
end

function pane_methods:compact(opts) return call("compact", self.pane, copied(opts, "pane:compact")) end
function pane_methods:clear(opts) return call("clear", self.pane, copied(opts, "pane:clear")) end
function pane_methods:type_line(text, opts)
  opts = copied(opts, "pane:type_line")
  opts.text = text
  return call("type", self.pane, opts)
end
-- An operation's name is the plugin's and not the pane's, so this is `zeno.cancel` said where
-- the pane is at hand.
function pane_methods:cancel(operation) raw.cancel_operation("pane:cancel", operation) end
function pane_methods:forget(operation) raw.forget_operation("pane:forget", operation) end
function pane_methods:intent(operation) return raw.intent("pane:intent", operation) end
function pane_methods:close(opts) return call("close", self.pane, copied(opts, "pane:close")) end
function pane_methods:expect(...) return raw.expect(self.pane, ...) end
function pane_methods:store() return store_for(self.pane) end
function pane_methods:config() return readonly(raw.config(self.pane), "a plugin's settings") end
function pane_methods:decorate(key, spec) return raw.decorate(self.pane, key, spec, false) end
function pane_methods:undecorate(key) return raw.decorate(self.pane, key, nil, true) end
function pane_methods:tag(name) return raw.tag(self.pane, name, true) end
function pane_methods:untag(name) return raw.tag(self.pane, name, false) end
function pane_methods:set_record(namespace, key, value, opts)
  return raw.record(namespace, key, self.pane, value, opts, false)
end
function pane_methods:delete_record(namespace, key)
  return raw.record(namespace, key, self.pane, nil, nil, true)
end
function pane_methods:emit(namespace, name, value)
  return raw.emit(namespace, name, self.pane, value)
end

-- A filter may name a parent by the pane a read returned. Rust is given its id.
local function filter_arg(filter)
  if type_(filter) ~= "table" then return filter end
  local copy = {}
  for key, value in pairs_(filter) do copy[key] = value end
  copy.parent = id_of(copy.parent)
  return copy
end

local function panes(filter)
  local found = {}
  for _, data in ipairs_(raw.panes(filter_arg(filter))) do found[#found + 1] = pane_from(data) end
  return found
end

-- Turns the panes a post names into their ids, and returns the pane it is about: `about`, or
-- else its one recipient's.
local function posted_about(opts)
  if type_(opts.to) == "table" and id_of(opts.to) ~= nil then opts.to = id_of(opts.to) end
  if type_(opts.between) == "table" then
    local between = {}
    for index, each in ipairs_(opts.between) do between[index] = id_of(each) end
    opts.between = between
  end
  local about = id_of(opts.about)
  opts.about = nil
  if type_(about) == "string" then
    local named = raw.pane(about)
    return named and named.pane or about
  end
  if about ~= nil then return about end
  return post_subject(opts.to)
end

local function pane(reference) return pane_from(raw.pane(id_of(reference))) end

-- The id of a pane given as a record, an id or a callsign.
local function pane_id(reference, what)
  local id = id_of(reference)
  if type_(id) ~= "string" then error_(what .. ": expected a pane, its id or its callsign", 3) end
  local named = raw.pane(id)
  return named and named.pane or id
end

-- A verb on a pane given as a record, an id or a callsign. `set` puts the verb's own arguments
-- among its options.
local function on_pane(name, reference, opts, set)
  local what = "zeno." .. (name:find(".", 1, true) and name or "pane." .. name)
  opts = copied(opts, what)
  if set then set(opts) end
  local id = id_of(reference)
  if type_(id) ~= "string" then error_(what .. ": expected a pane, its id or its callsign", 3) end
  local named = raw.pane(id)
  return call(name, named and named.pane or id, opts)
end

-- The id of a pane given as a record, an id or a callsign.
local function pane_id(reference, what)
  local id = id_of(reference)
  if type_(id) ~= "string" then error_(what .. ": expected a pane, its id or its callsign", 3) end
  local named = raw.pane(id)
  return named and named.pane or id
end

local pane_verbs = setmetatable_({
  lifecycle = raw.pane_lifecycle,
  focused = function() return pane_from(raw.focused_pane()) end,
  focus = function(reference, opts) return on_pane("pane.focus", reference, opts) end,
  move = function(reference, opts)
    return on_pane("pane.move", reference, opts, function(given)
      if given.onto ~= nil then given.onto = pane_id(given.onto, "zeno.pane.move") end
    end)
  end,
  resize = function(reference, opts) return on_pane("pane.resize", reference, opts) end,
  set_rect = function(reference, rect, opts)
    return on_pane("pane.set_rect", reference, opts, function(given) given.rect = rect end)
  end,
  font_size = function(reference) return raw.pane_font_size(pane_id(reference, "zeno.pane.font_size")) end,
  set_font_size = function(reference, size, opts)
    return on_pane("pane.set_font_size", reference, opts, function(given) given.size = size end)
  end,
  rename = function(reference, name, opts)
    return on_pane("rename", reference, opts, function(given) given.name = name end)
  end,
  color = function(reference, color, opts)
    return on_pane("color", reference, opts, function(given) given.color = color end)
  end,
  quiet = function(reference, quiet, opts)
    return on_pane("quiet", reference, opts, function(given) given.quiet = quiet end)
  end,
  mark_unread = function(reference, opts) return on_pane("mark_unread", reference, opts) end,
  mark_seen = function(reference, opts) return on_pane("mark_seen", reference, opts) end,
  hide = function(reference, opts) return on_pane("hide", reference, opts) end,
  show = function(reference, opts) return on_pane("show", reference, opts) end,
  restart = function(reference, opts) return on_pane("restart", reference, opts) end,
  restart_type = function(reference, opts) return on_pane("restart_type", reference, opts) end,
  send = function(reference, opts) return on_pane("send", reference, opts) end,
  call = function(reference, method, args, opts)
    return on_pane("call", reference, opts, function(given)
      given.method = method
      given.args = args
    end)
  end,
  read = function(reference, opts)
    local read, reason = raw.read_pane(pane_id(reference, "zeno.pane.read"), opts)
    if read == nil then return nil, reason end
    return readonly(read, "a pane read")
  end,
  call_latest = function(reference, method, args)
    return raw.call_latest(pane_id(reference, "zeno.pane.call_latest"), method, args)
  end,
  describe = function(reference)
    local described, reason = raw.describe_pane(pane_id(reference, "zeno.pane.describe"))
    if described == nil then return nil, reason end
    return readonly(described, "a pane's description")
  end,
  get = function(reference, field)
    local held, reason = raw.pane_fields(pane_id(reference, "zeno.pane.get"), field)
    if held == nil then return nil, reason end
    return readonly(held, "a pane's fields")
  end,
  items = function(reference, list, opts)
    local page, reason = raw.pane_items(pane_id(reference, "zeno.pane.items"), list, opts)
    if page == nil then return nil, reason end
    return readonly(page, "a list's items")
  end,
  new = function(opts)
    opts = copied(opts, "zeno.pane.new")
    local parent = id_of(opts.helper_of)
    if type_(parent) == "string" then
      local named = raw.pane(parent)
      parent = named and named.pane or parent
    end
    opts.helper_of = parent
    if opts.beside ~= nil then opts.beside = pane_id(opts.beside, "zeno.pane.new") end
    return call("new", nil, opts)
  end,
  reopenable = function()
    local closed = {}
    for index, data in ipairs_(raw.reopenable()) do closed[index] = readonly(data, "a closed pane") end
    return closed
  end,
  -- Passed on as it is given: an open pane may have taken the closed one's callsign.
  reopen = function(reference, opts)
    local id = id_of(reference)
    if type_(id) ~= "string" then
      error_("zeno.pane.reopen: expected a closed pane, its id or its callsign", 2)
    end
    opts = copied(opts, "zeno.pane.reopen")
    if opts.machine == nil and type_(reference) == "table" and reference.source then
      opts.machine = reference.source.daemon
    end
    return call("reopen", id, opts)
  end,
  -- `target` is a helper, or `{ helpers_of = pane }` for every helper of a pane.
  adopt = function(target, parent, opts)
    local what = "zeno.pane.adopt"
    opts = copied(opts, what)
    opts.parent = pane_id(parent, what)
    local old = type_(target) == "table" and target.helpers_of or nil
    if old ~= nil then
      opts.helpers_of = pane_id(old, what)
      return call("adopt", nil, opts)
    end
    return on_pane("adopt", target, opts)
  end,
}, {
  __call = function(_, reference) return pane(reference) end,
  __newindex = function() error_("zeno.pane is read-only", 2) end,
  __metatable = false,
})

local canvas = setmetatable_({
  open = function(opts)
    opts = copied(opts, "zeno.canvas.open")
    if opts.beside ~= nil then opts.beside = pane_id(opts.beside, "zeno.canvas.open") end
    return call("canvas_open", nil, opts)
  end,
  write = function(reference, opts)
    opts = copied(opts, "zeno.canvas.write")
    return call("canvas_write", pane_id(reference, "zeno.canvas.write"), opts)
  end,
  emit = function(reference, event, data)
    return raw.emit_canvas(pane_id(reference, "zeno.canvas.emit"), event, data)
  end,
  read = function(reference)
    local document, reason = raw.read_canvas(pane_id(reference, "zeno.canvas.read"))
    if document == nil then return nil, reason end
    return readonly(document, "a canvas document")
  end,
  screenshot = function(reference, opts)
    local what = "zeno.canvas.screenshot"
    local shot, reason = raw.screenshot_canvas(pane_id(reference, what), copied(opts, what))
    if shot == nil then return nil, reason end
    return readonly(shot, "a canvas screenshot")
  end,
  scroll = function(reference, opts)
    local what = "zeno.canvas.scroll"
    local at, reason = raw.scroll_canvas(pane_id(reference, what), copied(opts, what))
    if at == nil then return nil, reason end
    return readonly(at, "where a canvas is")
  end,
  reload = function(reference) return raw.canvas_reload(pane_id(reference, "zeno.canvas.reload")) end,
  back = function(reference) return raw.canvas_back(pane_id(reference, "zeno.canvas.back")) end,
  forward = function(reference) return raw.canvas_forward(pane_id(reference, "zeno.canvas.forward")) end,
}, {
  __newindex = function() error_("zeno.canvas is read-only", 2) end,
  __metatable = false,
})

-- The name of a group given as a record or a name.
local function group_name(reference, what)
  local name = reference
  if type_(reference) == "table" then name = reference.group end
  if type_(name) ~= "string" then error_(what .. ": expected a group or its name", 3) end
  return name
end

-- The members a call names, as a list of names and pane ids: one, or a list, each a name or a pane.
local function member_names(members, what)
  if type_(members) == "string" or (type_(members) == "table" and id_of(members) ~= nil) then
    members = { members }
  end
  if type_(members) ~= "table" then error_(what .. ": expected a member or a list of members", 3) end
  local names, entries = {}, 0
  for _ in pairs_(members) do entries = entries + 1 end
  -- Counted first, because a nil among the members would end the list at it.
  for index = 1, entries do
    names[index] = id_of(members[index])
    if type_(names[index]) ~= "string" then error_(what .. ": each member is a name or a pane", 3) end
  end
  return names
end

local function change_group(verb)
  local what = "zeno.msg." .. verb
  return function(reference, opts)
    opts = copied(opts, what)
    opts.group = group_name(reference, what)
    return call("msg." .. verb, nil, opts)
  end
end

-- A member may be a pane's record, as a post's recipient may.
local function change_members(verb)
  local what = "zeno.msg." .. verb
  return function(reference, members, opts)
    opts = copied(opts, what)
    opts.group = group_name(reference, what)
    opts.members = member_names(members, what)
    return call("msg." .. verb, nil, opts)
  end
end

local msg = setmetatable_({
  group_new = function(reference, opts)
    local what = "zeno.msg.group_new"
    opts = copied(opts, what)
    opts.group = group_name(reference, what)
    opts.members = member_names(opts.members, what)
    return call("msg.group_new", nil, opts)
  end,
  group_set = change_group("group_set"),
  group_add = change_members("group_add"),
  group_remove = change_members("group_remove"),
  group_delete = change_group("group_delete"),
  pause = change_group("pause"),
  resume = change_group("resume"),
  open = change_group("open"),
  -- A name that is a conversation pane's id or callsign is that pane, and any other is a group's.
  close = function(reference, opts)
    local what = "zeno.msg.close"
    opts = copied(opts, what)
    local id = id_of(reference)
    local named = type_(id) == "string" and raw.pane(id) or nil
    if named ~= nil and named.content == "conversation" then
      opts.pane = named.pane
    elseif type_(reference) == "table" and id ~= nil then
      opts.pane = id
    else
      opts.group = group_name(reference, what)
    end
    return call("msg.close", nil, opts)
  end,
  history = function(reference, opts)
    local page, reason = raw.history(group_name(reference, "zeno.msg.history"), opts)
    if page == nil then return nil, reason end
    return readonly(page, "a page of history")
  end,
}, {
  __newindex = function() error_("zeno.msg is read-only", 2) end,
  __metatable = false,
})

local forward = setmetatable_({
  add = function(opts) return call("forward.add", nil, copied(opts, "zeno.forward.add")) end,
  list = function(machine)
    local forwards, reason = raw.forwards(machine)
    if forwards == nil then return nil, reason end
    return readonly(forwards, "a list of forwards")
  end,
  -- A forward is named by its id, or by a table with one: a row of the list, or an intent.
  remove = function(reference, opts)
    local what = "zeno.forward.remove"
    opts = copied(opts, what)
    opts.id = type_(reference) == "table" and reference.id or reference
    if type_(opts.id) ~= "string" then error_(what .. ": expected a forward or its id", 2) end
    return call("forward.remove", nil, opts)
  end,
  open = function(reference, opts)
    local what = "zeno.forward.open"
    opts = copied(opts, what)
    opts.pane = pane_id(reference, what)
    return call("forward.open", nil, opts)
  end,
}, {
  __newindex = function() error_("zeno.forward is read-only", 2) end,
  __metatable = false,
})

-- An action's and a command's handler is given the pane it runs for, not that pane's id.
local function with_pane(handler, what)
  if type_(handler) ~= "function" then error_(what .. ": expected a function", 3) end
  return function(ctx)
    if ctx.pane ~= nil then
      local named = ctx.pane
      ctx.pane = pane(named)
      if ctx.pane == nil and ctx.caller == "link" then
        ctx.pane = pane_from({pane = named})
      end
      if ctx.pane == nil then error_("there is no pane `" .. named .. "`", 0) end
    end
    -- The caller's pane may be gone, or on a machine this one does not see: then it has none.
    if ctx.caller_pane ~= nil then ctx.caller_pane = pane(ctx.caller_pane) end
    return handler(ctx)
  end
end

-- A command's spec holds its handlers, and Rust wants the two apart: the spec as plain data,
-- and each `run` under the words that reach it.
local function runs_of(spec, path, runs)
  if type_(spec) ~= "table" then error_("zeno.command: expected a table for the spec", 0) end
  local data = {}
  for key, value in pairs_(spec) do
    if key == "run" then
      runs[path] = with_pane(value, "zeno.command: `run`")
    elseif key == "subcommands" then
      if type_(value) ~= "table" then
        error_("zeno.command: `subcommands` must be a table", 0)
      end
      data.subcommands = {}
      for name, sub in pairs_(value) do
        local below = path == "" and name or (path .. " " .. name)
        data.subcommands[name] = runs_of(sub, below, runs)
      end
    else
      data[key] = value
    end
  end
  return data
end

-- A timer as a plugin holds it. `timer:cancel()` and `timer.cancel()` both work.
local function timer(id)
  return { cancel = function() raw.cancel(id) end }
end

local function watch(index)
  return { run = function(_, about) return raw.watch_run(index, id_of(about)) end }
end

local live = {
  person = function() return readonly(raw.person(), "zeno.person") end,
  machine = function() return readonly(raw.machine(), "zeno.machine") end,
  config = function() return readonly(raw.config(nil), "a plugin's settings") end,
}

zeno = setmetatable_({
  api_version = raw.api_version,
  plugin = readonly(raw.plugin, "zeno.plugin"),

  on = raw.on,
  every = function(duration, handler) return timer(raw.every(duration, handler)) end,
  after = function(duration, handler) return timer(raw.after(duration, handler)) end,
  at = function(at_ms, handler) return timer(raw.at(at_ms, handler)) end,
  watch_panes = function(kinds, filter, handler)
    if type_(handler) ~= "function" then
      error_("zeno.watch_panes: expected kinds, a filter and a function", 2)
    end
    -- A pane that closed between the change and the run has nothing to judge.
    return watch(raw.watch(kinds, true, filter_arg(filter), function(id)
      local about = pane_from(raw.pane(id))
      if about ~= nil then return handler(about) end
    end))
  end,
  watch = function(kinds, handler) return watch(raw.watch(kinds, false, nil, handler)) end,
  again = function(opts)
    opts = copied(opts, "zeno.again")
    opts.pane = id_of(opts.pane)
    opts.panes = filter_arg(opts.panes)
    return raw.again(opts)
  end,
  action = function(name, spec, handler)
    return raw.action(name, spec, with_pane(handler, "zeno.action"))
  end,
  link_rule = raw.link_rule,
  command = function(name, spec)
    local runs = {}
    local ok, data = pcall_(runs_of, spec, "", runs)
    if not ok then error_(data, 2) end
    return raw.command(name, data, runs)
  end,

  group_defaults = raw.group_defaults,
  panes = panes,
  pane = pane_verbs,
  windows = function() return readonly(raw.windows(), "workspace windows") end,
  window = {
    focused = function() return readonly(raw.focused_window(), "a window") end,
    new = function(opts) return call("window.new", nil, copied(opts, "zeno.window.new")) end,
    close = function(window, opts)
      return call("window.close", window, copied(opts, "zeno.window.close"))
    end,
    forget = function(window, opts)
      return call("window.forget", window, copied(opts, "zeno.window.forget"))
    end,
    focus = function(window, opts)
      return call("window.focus", window, copied(opts, "zeno.window.focus"))
    end,
    set_frame = function(window, frame, opts)
      opts = copied(opts, "zeno.window.set_frame")
      opts.frame = plain(frame)
      return call("window.set_frame", window, opts)
    end,
    set_sidebar = function(window, shown, opts)
      opts = copied(opts, "zeno.window.set_sidebar")
      opts.shown = shown
      return call("window.set_sidebar", window, opts)
    end,
    screenshot = function(window)
      if type_(window) ~= "string" then error_("zeno.window.screenshot: expected a window ID", 2) end
      local shot, reason = raw.screenshot_window(window)
      if shot == nil then return nil, reason end
      return readonly(shot, "a window screenshot")
    end,
  },
  workspace = {
    batch = function(changes, opts)
      opts = copied(opts, "zeno.workspace.batch")
      if type_(changes) ~= "table" then
        error_("zeno.workspace.batch: expected a list of changes", 2)
      end
      -- Each change is `{ verb, target, name = value, ... }` or `{ verb, target, options }`.
      -- The verb and target go by name so that Rust reads every change as one table of options.
      local count = 0
      for _ in pairs_(changes) do count = count + 1 end
      if count ~= #changes then
        error_("zeno.workspace.batch: expected a list of changes with no gaps or named keys", 2)
      end
      local list = {}
      for index, change in ipairs_(changes) do
        local function refuse(problem)
          error_("zeno.workspace.batch: change " .. index .. " " .. problem .. "; write it as "
            .. "{ verb, target, name = value, ... } or { verb, target, { name = value, ... } }", 3)
        end
        if type_(change) ~= "table" then refuse("is a " .. type_(change) .. ", not a table") end
        local entry = {}
        -- The pane a `pane.move` goes onto may be a pane a read returned, as its target may.
        local function option(key, value)
          if key == "onto" then
            return pane_id(value, "zeno.workspace.batch: change " .. index .. " `onto`")
          end
          return plain(value)
        end
        -- The third element is read from `pairs` like the named options, so a metatable's
        -- `__index` cannot make one up.
        local options
        for key, value in pairs_(change) do
          if type_(key) == "string" then
            entry[key] = option(key, value)
          elseif key == 3 then
            options = value
          elseif key ~= 1 and key ~= 2 then
            refuse("has an element at index " .. tostring_(key)
              .. ", past the verb, the target and an options table")
          end
        end
        if options ~= nil and type_(options) ~= "table" then
          refuse("has a " .. type_(options) .. " third, where its options table goes")
        end
        for key, value in pairs_(options or {}) do
          if type_(key) ~= "string" then
            refuse("has an option named by a " .. type_(key) .. ", not a string")
          end
          if entry[key] ~= nil then
            refuse("sets " .. key .. " both by name and in its options table")
          end
          entry[key] = option(key, value)
        end
        entry.verb = change[1]
        local target = id_of(change[2])
        local on_a_pane = type_(entry.verb) == "string" and entry.verb:sub(1, 5) == "pane."
        if on_a_pane and type_(target) == "string" then
          local named = raw.pane(target)
          if named then target = named.pane end
        end
        if entry.verb == "pane.move" and type_(entry.onto) == "string" then
          local named = raw.pane(entry.onto)
          if named then entry.onto = named.pane end
        end
        entry.target = target
        list[index] = entry
      end
      opts.changes = list
      return call("workspace.batch", nil, opts)
    end,
  },
  tabs = function(window) return readonly(raw.tabs(window), "workspace tabs") end,
  tab = {
    active = function(window) return readonly(raw.active_tab(window), "a tab") end,
    new = function(opts) return call("tab.new", nil, copied(opts, "zeno.tab.new")) end,
    focus = function(tab, opts) return call("tab.focus", tab, copied(opts, "zeno.tab.focus")) end,
    reorder = function(tab, placement, opts)
      opts = copied(opts, "zeno.tab.reorder")
      opts.placement = plain(placement)
      return call("tab.reorder", tab, opts)
    end,
    rename = function(tab, name, opts)
      opts = copied(opts, "zeno.tab.rename")
      opts.name = name
      return call("tab.rename", tab, opts)
    end,
    color = function(tab, color, opts)
      opts = copied(opts, "zeno.tab.color")
      opts.color = color
      return call("tab.color", tab, opts)
    end,
    close = function(tab, opts) return call("tab.close", tab, copied(opts, "zeno.tab.close")) end,
    hide = function(tab, opts) return call("tab.hide", tab, copied(opts, "zeno.tab.hide")) end,
    zoom = function(tab, panes, opts)
      opts = copied(opts, "zeno.tab.zoom")
      opts.panes = plain(panes)
      return call("tab.zoom", tab, opts)
    end,
    unzoom = function(tab, opts) return call("tab.unzoom", tab, copied(opts, "zeno.tab.unzoom")) end,
  },
  displays = function() return readonly(raw.displays(), "workspace displays") end,
  canvas = canvas,
  open_url = raw.open_url,
  msg = msg,
  forward = forward,
  groups = function() return readonly(raw.groups(), "a group") end,
  group = function(name)
    local group = type_(name) == "string" and raw.groups(name)[1]
    return group and readonly(group, "a group") or nil
  end,
  holding = function(filter)
    if filter ~= nil and type_(filter) ~= "table" then
      error_("zeno.holding: expected a table of filters", 2)
    end
    filter = filter or {}
    for key in pairs_(filter) do
      if key ~= "group" and key ~= "member" and key ~= "pane" and key ~= "own" then
        error_("zeno.holding: the filters are group, member, pane and own", 2)
      end
    end
    if filter.own ~= nil and type_(filter.own) ~= "boolean" then
      error_("zeno.holding: own must be a boolean", 2)
    end
    local pane = id_of(filter.pane)
    local held = {}
    for _, each in ipairs_(raw.holding(filter.own == true)) do
      if (filter.group == nil or each.group == filter.group)
          and (filter.member == nil or each.member == filter.member)
          and (pane == nil or each.pane == pane) then
        held[#held + 1] = each
      end
    end
    return readonly(held, "a holding")
  end,
  machines = function() return readonly(raw.machines(), "a machine") end,
  now_ms = raw.now_ms,
  duration_ms = raw.duration_ms,
  fs = readonly(raw.fs, "zeno.fs"),
  list = raw.list,
  json = readonly(raw.json, "zeno.json"),
  exec = function(argv, opts)
    local result, waits = raw.exec(argv, opts)
    if waits then return wait_() end
    return result
  end,
  spawn = function(argv, opts)
    local handle, err, waits = raw.spawn(argv, opts)
    if waits then return wait_() end
    return handle, err
  end,
  proc = readonly(raw.proc, "zeno.proc"),

  post = function(opts)
    opts = copied(opts, "zeno.post")
    return call("post", posted_about(opts), opts)
  end,
  ring = function(opts) return call("ring", nil, copied(opts, "zeno.ring")) end,
  cancel = function(operation) raw.cancel_operation("zeno.cancel", operation) end,
  forget = function(operation) raw.forget_operation("zeno.forget", operation) end,
  intent = function(operation) return raw.intent("zeno.intent", operation) end,

  store = store_for(nil),
  schedule = function(opts)
    opts = copied(opts, "zeno.schedule")
    opts.pane = id_of(opts.pane)
    return raw.schedule(opts)
  end,
  unschedule = raw.unschedule,
  scheduled = raw.scheduled,

  set_record = function(namespace, key, value, opts)
    return raw.record(namespace, key, nil, value, opts, false)
  end,
  delete_record = function(namespace, key) return raw.record(namespace, key, nil, nil, nil, true) end,
  emit = function(namespace, name, value) return raw.emit(namespace, name, nil, value) end,
  null = raw.null,
  array = raw.array,

  log = {
    debug = function(event, fields) return raw.log("debug", event, fields) end,
    info = function(event, fields) return raw.log("info", event, fields) end,
    warn = function(event, fields) return raw.log("warn", event, fields) end,
    error = function(event, fields) return raw.log("error", event, fields) end,
  },
}, {
  __index = function(_, key)
    local read = live[key]
    if read then return read() end
    return nil
  end,
})

-- What a plugin asks of the person (`docs/contracts.md`, section 5.9).
ui = {
  overlay = raw.put_overlay,
  remove_overlay = raw.remove_overlay,
  respond = raw.respond_overlay,
  -- Each suspends the handler until the person answers, and returns nil when they dismissed
  -- it. The handler's thread is resumed by the runtime, so the yield is the unwrapped one.
  pick = function(opts)
    raw.prompt("pick", copied(opts, "ui.pick"))
    return wait_()
  end,
  input = function(opts)
    raw.prompt("input", copied(opts, "ui.input"))
    return wait_()
  end,
  confirm = function(opts)
    raw.prompt("confirm", copied(opts, "ui.confirm"))
    return wait_()
  end,
}

-- The last one is what `pane_view.lua` is built with.
return pane_methods, live, { readonly = readonly, call = call }
