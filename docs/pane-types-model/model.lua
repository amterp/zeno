-- A small model of the interface in docs/pane-types.md, to run pane types against. It is not part of
-- Zeno: it has no threads, terminal or daemon, and only the calls the types in `panes/` use.
local M = {}
local ui = {}
for _, kind in ipairs { "line", "list", "input" } do
  ui[kind] = function(spec) spec.piece = kind return spec end
end
package.loaded["zeno.ui"] = ui

local function sh(argv, cwd)
  local quoted = {}
  for i, a in ipairs(argv) do quoted[i] = "'" .. a:gsub("'", "'\\''") .. "'" end
  local pipe = io.popen((cwd and "cd '" .. cwd .. "' && " or "") .. table.concat(quoted, " ") .. " 2>&1")
  local out = pipe:read("a")
  local ok, _, code = pipe:close()
  return { ok = ok == true, stdout = out, stderr = ok and "" or out, error = not ok and out or nil, exit_code = code }
end

local function same(a, b)
  if type(a) ~= "table" or type(b) ~= "table" then return a == b end
  for k, v in pairs(a) do if not same(v, b[k]) then return false end end
  for k in pairs(b) do if a[k] == nil then return false end end
  return true
end
M.same = same
-- Whether two keys name the same item. A file is named by its machine and path, whatever its `kind`.
local function names_same(a, b)
  if type(a) == "table" and type(b) == "table" and a.path then return a.path == b.path and a.daemon == b.daemon end
  return same(a, b)
end
local function copy(v)
  if type(v) ~= "table" then return v end
  local out = {}
  for k, x in pairs(v) do out[k] = copy(x) end
  return out
end
local function frozen(v)
  if type(v) ~= "table" then return v end
  return setmetatable({}, {
    __index = function(_, k) return frozen(v[k]) end, __len = function() return #v end,
    __newindex = function() error("a value read from view.fields cannot be changed; assign the whole field", 2) end,
    __pairs = function() return pairs(v) end, __raw = v,
  })
end
local function thaw(v)
  local mt = type(v) == "table" and getmetatable(v)
  return copy(mt and mt.__raw or v)
end

local function fits(rule, v)
  if v == nil then return rule.optional or rule.default ~= nil, "is missing" end
  local t = rule.type
  if t == "string" then return type(v) == "string"
  elseif t == "int" then return math.type(v) == "integer"
  elseif t == "bool" then return type(v) == "boolean"
  elseif t == "pane" then return type(v) == "string"
  elseif t == "file" then return type(v) == "table" and type(v.path) == "string" and type(v.daemon) == "string"
  elseif t == "list" then
    if type(v) ~= "table" then return false end
    for _, x in ipairs(v) do if not fits({ type = rule.of }, x) then return false end end
    return true
  end
  error("unknown type " .. tostring(t))
end
local function rule_of(r) return type(r) == "string" and { type = r } or r end

-- Sources ---------------------------------------------------------------------------------------
local Source = {}
Source.__index = Source
function Source:key_of(item, i) return self.key and item[self.key] or item.number or i end
function Source:set(items) self.items, self.loaded = items, true end
function Source:append(items)
  for _, x in ipairs(items) do
    self.count = (self.count or 0) + 1
    x.number = x.number or self.count
    self.items[#self.items + 1] = x
  end
  while self.max_items and #self.items > self.max_items do table.remove(self.items, 1) end
  self.loaded = true
end
function Source:get(key)
  for i, item in ipairs(self.items) do if names_same(self:key_of(item, i), key) then return item end end
end
local sources = {}
local function source(o)
  o.items = o.items or {}
  sources[#sources + 1] = setmetatable(o, Source)
  return o
end

-- The world: tasks waiting, panes, files ----------------------------------------------------------
function M.world()
  local W = { panes = {}, waiting = {}, loading = {}, next = 1, log = {} }
  zeno = { fs = {}, pane = setmetatable({}, { __call = function(_, id) return id and W.panes[id] and { pane = id, directory = W.panes[id].directory, canvas = W.panes[id].document } or W.opening[id] and { pane = id, opening = true } end }) }
  local home = os.getenv("HOME")
  local function file(path, kind, machine) return { daemon = machine or "mac", path = (path:gsub("^~", home)), kind = kind or "directory" } end
  -- Where each machine's files are on this one, and which machines cannot be reached.
  W.disks, W.away, W.returning, W.ran = { mac = "" }, {}, {}, {}
  local function on_disk(f) return assert(W.disks[f.daemon], "no machine " .. f.daemon) .. f.path end
  -- Runs `load` for a source, or once the machine is back.
  local function from(f, s, load)
    W.loading[#W.loading + 1] = function()
      if not W.away[f.daemon] then s.away = nil return load() end
      s.away = f.daemon
      W.returning[#W.returning + 1] = function() from(f, s, load) end
    end
  end
  function W.connect(machine)
    W.away[machine] = nil
    local again = W.returning
    W.returning = {}
    for _, load in ipairs(again) do load() end
  end
  -- A command runs on the machine its `cwd` names.
  function W.exec(argv, opts)
    local cwd = opts and thaw(opts.cwd) or file("/")
    if type(cwd) == "string" then cwd = file(cwd) end
    if W.away[cwd.daemon] then return { ok = false, reason = "unreachable", error = cwd.daemon .. " is not connected" } end
    W.ran[#W.ran + 1] = cwd.daemon
    if W.programs[argv[1]] then return W.programs[argv[1]](argv) end
    return sh(argv, on_disk(cwd))
  end
  zeno.fs.file = file
  zeno.fs.parent = function(f)
    if f.path == "/" then return nil end
    return file(f.path:match("^(.+)/[^/]*$") or "/", nil, f.daemon)
  end
  zeno.fs.stat = function(f)
    local function is(flag) return sh({ "test", flag, on_disk(f) }).ok end
    return { ok = true, exists = is("-e"), kind = is("-d") and "directory" or "file" }
  end
  zeno.fs.open_list = function(root)
    root = thaw(root)
    local s = source { key = "file", text = "name" }
    from(root, s, function()
      local items = {}
      for line in sh({ "/bin/ls", "-1Ap", on_disk(root) }).stdout:gmatch("[^\n]+") do
        local dir = line:sub(-1) == "/"
        local name = dir and line:sub(1, -2) or line
        items[#items + 1] = { name = name, directory = dir, file = file((root.path == "/" and "" or root.path) .. "/" .. name, dir and "directory" or "file", root.daemon) }
      end
      s:set(items)
    end)
    return s
  end
  zeno.fs.open_lines = function(f)
    f = thaw(f)
    local s = source { text = "text" }
    from(f, s, function()
      local items = {}
      for text in io.lines(on_disk(f)) do items[#items + 1] = { number = #items + 1, text = text } end
      s.count = #items
      s:set(items)
    end)
    W.lines = s
    return s
  end
  zeno.list = function(o) return source { key = o.key, text = o.text or o.key, max_items = o.max_items } end
  zeno.exec = function(argv, opts)
    local co, main = coroutine.running()
    if main or not W.may_wait then error("zeno.exec waits, so it needs a load, a task, a method or `on_exit`", 2) end
    return coroutine.yield { argv = argv, opts = opts }
  end
  W.programs, W.timers = {}, {}
  zeno.json = { decode = function(text) return load("return " .. text)() end }
  zeno.every = function(_, fn)
    local pane = W.current
    W.timers[#W.timers + 1] = function() return pane:step(fn, "timer") end
  end
  zeno.spawn = function(argv, opts) W.spawned = { argv = argv, opts = opts, pane = W.current } end
  zeno.canvas = { write = function(id, document) W.outbox[#W.outbox + 1] = function() W.panes[id].document = document end end }
  zeno.pane.call = function(id, method, args)
    W.outbox[#W.outbox + 1] = function() W.panes[id]:call(method, args) end
  end
  W.outbox, W.opening = {}, {}
  -- Only the newest call that is still waiting is made, once its pane is open.
  zeno.pane.call_latest = function(id, method, args)
    W.outbox[#W.outbox + 1] = function()
      if W.panes[id] then W.panes[id]:call(method, args) else W.opening[id] = { method, args } end
    end
  end
  return W
end

-- A pane ------------------------------------------------------------------------------------------
local Pane = {}
Pane.__index = Pane

local function check_args(rules, args)
  for name, r in pairs(rules or {}) do
    local fit, why = fits(rule_of(r), thaw(args[name]))
    if not fit then return "`" .. name .. "` " .. (why or "is not a " .. rule_of(r).type) end
  end
  for name in pairs(args) do if not (rules or {})[name] then return "no argument `" .. name .. "`" end end
end

-- `type` is a file in `panes/`, or a table for a type a test makes.
function M.open(W, type_, args, saved, rows, given)
  local spec = type(type_) == "table" and type_ or dofile("panes/" .. type_ .. ".lua")
  local wrong = check_args(spec.args, args or {})
  if wrong then return nil, wrong end
  local id = given or "p" .. W.next
  if not given then W.next = W.next + 1 end
  local self = setmetatable({ W = W, id = id, spec = spec, args = args or {}, saved = {}, running = {},
    queued = {}, events = {}, rows = rows or 14, at = {}, kept = {}, dropped = 0,
    program = {}, directory = "/" }, Pane)
  W.panes[id] = self
  for f, r in pairs(spec.fields or {}) do
    local v = saved and saved[f]
    if v ~= nil and fits(rule_of(r), v) then self.saved[f] = copy(v) else self.saved[f] = copy(rule_of(r).default) end
  end
  self:make_view()
  self:step(function(view) if spec.open then spec.open(view, copy(self.args)) end end, "open")
  return self
end

-- New code for an open pane, or nil when its plugin is off or does not load. The pane keeps what it
-- holds, and code made for another content is not run.
function Pane:reload(spec)
  local fields = self.saved
  self.running, self.queued, self.detached = {}, {}, not spec or spec.content ~= self.spec.content
  if self.detached then return end
  self.spec, self.saved = spec, {}
  for f, r in pairs(spec.fields or {}) do
    local v = fields[f]
    if v ~= nil and fits(rule_of(r), v) then self.saved[f] = v else self.saved[f] = copy(rule_of(r).default) end
  end
  self:make_view()
  self:step(function(view) if spec.open then spec.open(view, copy(self.args)) end end, "open")
end

function Pane:make_view()
  local pane = self
  local live = copy(self.saved)
  self.live = live
  local fields = setmetatable({}, {
    __index = function(_, k)
      if not pane.spec.fields[k] then error("no field `" .. tostring(k) .. "`", 2) end
      return frozen(live[k])
    end,
    __newindex = function(_, k, v)
      if pane.drawing then error("`draw` may not change the fields", 2) end
      local r = pane.spec.fields[k]
      if not r then error("no field `" .. tostring(k) .. "`", 2) end
      v = thaw(v)
      if v ~= nil and not fits(rule_of(r), v) then error("`" .. k .. "` is not a " .. rule_of(r).type, 2) end
      if v == nil then v = copy(rule_of(r).default) end
      live[k] = v
    end,
  })
  local view = { fields = fields, pane = self.id }
  local function later(fn) pane.W.outbox[#pane.W.outbox + 1] = fn end
  function view:emit(name, value)
    assert(pane.spec.events and pane.spec.events[name], "no event " .. name)
    later(function() pane.events[#pane.events + 1] = { name = name, value = thaw(value) } end)
  end
  function view:open_pane(o)
    local id = "p" .. pane.W.next
    pane.W.next = pane.W.next + 1
    pane.W.opening[id] = {}
    later(function()
      pane.W.loading[#pane.W.loading + 1] = function()
        local held = pane.W.opening[id]
        pane.W.opening[id] = nil
        local made = assert(M.open(pane.W, o.type:match("%.(.+)"), thaw(o.args), nil, nil, id))
        if held[1] then made:call(held[1], held[2]) end
      end
    end)
    return id
  end
  function view:fail(message) error({ fail = message }, 0) end
  -- The newest load of a name replaces the one before. Tasks of one name run one after another.
  function view:load(name, fn)
    later(function() pane:cancel(name) pane:start { name = name, fn = fn } end)
  end
  function view:task(name, fn)
    later(function()
      if pane.running[name] then
        pane.queued[name] = pane.queued[name] or {}
        table.insert(pane.queued[name], fn)
      else pane:start { name = name, fn = fn } end
    end)
  end
  function view:cancel(name) later(function() pane:cancel(name) end) end
  function view:act(command) pane:act(command) end
  self.scratch = {}
  self.view = setmetatable(view, {
    __index = function(_, k)
      if k == "focus" then return pane.focus elseif k == "scratch" then return pane.scratch end
    end,
    __newindex = function(_, k, v)
      if k ~= "focus" then error("`view." .. k .. "` cannot be set", 2) end
      pane.focus = v
    end,
  })
end

-- Runs one handler, `changed` and `draw`. All of what they did is kept, or all of it is undone.
function Pane:step(fn, what)
  local W, before, had, focus = self.W, copy(self.saved), #self.W.outbox, self.focus
  local scratch, lists = {}, {}
  for k, v in pairs(self.scratch) do scratch[k] = v end
  for i, s in ipairs(sources) do lists[i] = { items = table.move(s.items, 1, #s.items, 1, {}), loaded = s.loaded, count = s.count } end
  W.current, self.draws = self, 0
  local ok, err = pcall(function()
    fn(self.view)
    self:settle(before, what == "open")
    for f, r in pairs(self.spec.fields or {}) do
      local fit, why = fits(rule_of(r), self.live[f])
      if not fit then error("`" .. f .. "` " .. (why or "does not fit") .. " after `" .. what .. "`", 0) end
    end
    self.drawing = true
    self.screen = self:render(self.pieces)
    self.title = self.spec.title and self.spec.title(self.view)
  end)
  self.drawing = false
  local out = {}
  for i = had + 1, #W.outbox do out[#out + 1] = W.outbox[i] W.outbox[i] = nil end
  if ok then
    self.saved, self.error = copy(self.live), nil
    for _, send in ipairs(out) do send() end
  else
    for k in pairs(self.live) do self.live[k] = nil end
    for k, v in pairs(before) do self.live[k] = v end
    for i, was in ipairs(lists) do sources[i].items, sources[i].loaded, sources[i].count = was.items, was.loaded, was.count end
    self.scratch, self.focus = scratch, focus
    self.error = type(err) == "table" and err.fail or tostring(err)
  end
  return ok, err
end

-- `changed` for the fields that changed, then `draw`, then the lists settle, until nothing moves.
function Pane:settle(before, opening)
  local seen = opening and copy(self.live) or before
  for _ = 1, 8 do
    local now, moved = copy(self.live), {}
    for f in pairs(self.spec.fields or {}) do if not same(seen[f], now[f]) then moved[#moved + 1] = f end end
    table.sort(moved)
    if #moved > 0 then
      self.moved = moved
      for _, f in ipairs(moved) do
        local react = self.spec.changed and self.spec.changed[f]
        if react then react(self.view) end
      end
      seen = now
    else
      self:draw()
      self:fit_lists()
      if same(seen, self.live) then return end
    end
  end
  error("these fields keep changing: " .. table.concat(self.moved, ", "), 0)
end

function Pane:draw()
  self.drawing, self.draws = true, self.draws + 1
  local drawn = self.spec.draw and self.spec.draw(self.view) or {}
  self.drawing, self.pieces = false, {}
  for i = 1, 20 do
    local p = drawn[i]
    if p then
      self.pieces[#self.pieces + 1] = p
      if p.id then self.pieces[p.id] = p end
    end
  end
  if not self.pieces[self.focus or ""] then
    self.focus = nil
    for _, p in ipairs(self.pieces) do if p.piece == "list" then self.focus = p.id break end end
  end
end

function Pane:lists()
  local out = {}
  for _, p in ipairs(self.pieces or {}) do if p.piece == "list" then out[#out + 1] = p out[p.id] = p end end
  return out
end

local function shown(list, live)
  local s, out, want = list.source, {}, list.filter and live[list.filter] or ""
  for i, item in ipairs(s.items) do
    if want == "" or tostring(item[s.text] or ""):lower():find(want:lower(), 1, true) then
      out[#out + 1] = { key = s:key_of(item, i), item = item }
    end
  end
  return out
end

function Pane:fit_lists()
  for _, list in ipairs(self:lists()) do
    local field, s = list.selected, list.source
    if field and s and s.loaded then
      local rows, at = shown(list, self.live), nil
      if list.follow and self.live[list.follow] then at = #rows > 0 and #rows or nil
      else
        for i, r in ipairs(rows) do if names_same(r.key, self.live[field]) then at = i end end
        at = at or (#rows > 0 and math.min(self.live[field] ~= nil and self.at[list.id] or 1, #rows) or nil)
      end
      self.at[list.id] = at
      local key = at and rows[at].key or nil
      if not names_same(key, self.live[field]) then self.live[field] = copy(key) end
      local kept = self.kept[list.id]
      self.kept[list.id] = nil
      if kept and kept.source == s then for _, verb in ipairs(kept) do self:act(list.id .. "." .. verb) end end
    end
  end
end

function Pane:act(command)
  local id, verb = command:match("^(.-)%.(.+)$")
  local lists = self:lists()
  id, verb = id or self.focus or lists[1].id, verb or command
  local list = lists[id]
  if list.selected and not list.source.loaded then
    -- Where a move ends shows once the list has its items.
    local kept = self.kept[id]
    if not kept or kept.source ~= list.source then kept = { source = list.source } self.kept[id] = kept end
    kept[#kept + 1] = verb
    return
  end
  local rows = shown(list, self.live)
  if list.selected then
    local at = self.at[id] or 1
    at = ({ down = at + 1, up = at - 1, top = 1, bottom = #rows, page_down = at + 10, page_up = at - 10 })[verb]
    at = math.max(1, math.min(at, #rows))
    if list.follow then self.live[list.follow] = verb == "bottom" or (self.live[list.follow] and at == #rows) end
    if rows[at] then self.at[id], self.live[list.selected] = at, copy(rows[at].key) end
  elseif list.top then
    local at = self.live[list.top] + (({ down = 1, up = -1, page_down = 10, page_up = -10 })[verb] or 0)
    self.live[list.top] = math.max(1, math.min(at, #rows))
  end
end

local DEFAULT = { j = "down", k = "up", down = "down", up = "up", g = "top", G = "bottom", ["ctrl+d"] = "page_down", ["ctrl+u"] = "page_up" }
function Pane:key(key)
  local bound = not self.detached and self.spec.keys and self.spec.keys[key]
  if self.spec.content ~= "rows" and self.spec.content then
    if not bound then self.program[#self.program + 1] = key return true end
    return self:step(bound, "key " .. key)
  end
  local on = self.pieces and self.pieces[self.focus or ""]
  return self:step(function(view)
    if on and on.piece == "input" and (#key == 1 or key == "backspace" or key == "enter" or key == "esc") then
      local text = self.live[on.field]
      if key == "enter" then on.submit(view, text)
      elseif key == "esc" then if on.cancel then on.cancel(view) end
      elseif key == "backspace" then self.live[on.field] = text:sub(1, -2)
      else self.live[on.field] = text .. key end
    elseif type(bound) == "function" then bound(view)
    elseif key == "tab" then
      local ids = {}
      for _, p in ipairs(self.pieces) do if p.id then ids[#ids + 1] = p.id end end
      for i, id in ipairs(ids) do if id == self.focus then self.focus = ids[i % #ids + 1] break end end
    elseif bound or DEFAULT[key] then self:act(bound or DEFAULT[key]) end
  end, "key " .. key)
end
function Pane:type(text) for c in text:gmatch(".") do self:key(c) end end
function Pane:set(field, value) return self:step(function() self.live[field] = value end, "input") end

-- A method runs as a task does. The answer's `outcome` is absent until it ends.
function Pane:call(method, args)
  local m = self.spec.methods and self.spec.methods[method]
  if not m then return { outcome = "refused", reason = "no_method" } end
  local wrong = check_args(m.args, args or {})
  if wrong then return { outcome = "refused", reason = "invalid", message = wrong } end
  local answer = {}
  self.calls = (self.calls or 0) + 1
  self:start { name = "call " .. self.calls, answer = answer, fn = function(view) return m.run(view, copy(thaw(args or {}))) end }
  return answer
end

function Pane:start(job)
  self.running[job.name] = job
  job.co = coroutine.create(function() return job.fn(self.view) end)
  self:resume(job)
end
function Pane:cancel(name)
  if self.running[name] then self.dropped = self.dropped + 1 end
  self.running[name], self.queued[name] = nil, nil
end

-- Each stretch of a load, a task or a method between waits is one handler.
function Pane:resume(job, ...)
  if self.running[job.name] ~= job then return end
  local given, got = table.pack(...), nil
  local ok, err = self:step(function()
    self.W.may_wait = true
    if given[1] and type(given[1]) == "table" and given[1].reason == "unknown" then job.unknown = true end
    local ran, said = coroutine.resume(job.co, table.unpack(given, 1, given.n))
    self.W.may_wait = false
    if not ran then error(said, 0) end
    got = said
  end, job.name)
  if ok and coroutine.status(job.co) == "suspended" then
    job.waited = true
    self.W.waiting[#self.W.waiting + 1] = { pane = self, job = job, asked = got }
    return
  end
  if self.running[job.name] == job then
    self.running[job.name] = nil
    local next_ = self.queued[job.name] and table.remove(self.queued[job.name], 1)
    if job.answer then
      local a, failed = job.answer, type(err) == "table" and err.fail
      if ok then a.outcome, a.result = "done", got
      else
        a.outcome, a.reason = (failed or not job.waited) and not job.unknown and "refused" or "unknown", "failed"
        a.message = failed or tostring(err)
      end
    end
    if next_ then
      local said = self.error
      self:start { name = job.name, fn = next_ }
      self.error = self.error or said
    end
  end
end

local function pane_ids(W)
  local ids = {}
  for id in pairs(W.panes) do ids[#ids + 1] = id end
  table.sort(ids)
  return ids
end

-- Lets everything that is waiting end, oldest first.
function M.run(W)
  while #W.loading + #W.waiting > 0 do
    if #W.loading > 0 then
      table.remove(W.loading, 1)()
      for _, p in pairs(pane_ids(W)) do W.panes[p]:step(function() end, "loaded") end
    else
      local w = table.remove(W.waiting, 1)
      if w.pane.running[w.job.name] == w.job then
        w.pane:resume(w.job, W.exec(w.asked.argv, w.asked.opts))
      end
    end
  end
end

-- Rows --------------------------------------------------------------------------------------------
local function text_of(row, columns, width)
  if columns then
    local fixed, out = 0, {}
    for _, c in ipairs(columns) do fixed = fixed + (c.width or 0) end
    for i, c in ipairs(columns) do
      local room, dropped = c.width or width - fixed, false
      for _, x in ipairs(columns) do if x.min and width - fixed < x.min and c.drop then dropped = true end end
      if not dropped then out[#out + 1] = ("%-" .. room .. "s"):format(row[i][1]:sub(1, room - 1)) end
    end
    return (table.concat(out):gsub("%s+$", ""))
  end
  local out = {}
  for _, span in ipairs(row.left or {}) do out[#out + 1] = span[1] end
  for _, span in ipairs(row) do out[#out + 1] = span[1] end
  local right = row.right and row.right[1] and row.right[1][1]
  return table.concat(out) .. (right and right ~= "" and "  >> " .. right or "")
end
function Pane:render(pieces)
  local rows, fixed, open = {}, 0, 0
  for _, p in ipairs(pieces) do
    if p.piece == "list" and not p.height then open = open + 1 else fixed = fixed + (p.height or 1) end
  end
  for _, p in ipairs(pieces) do
    if p.piece == "line" then rows[#rows + 1] = "  " .. text_of(p)
    elseif p.piece == "input" then rows[#rows + 1] = "  " .. (p.prompt or "") .. self.live[p.field] .. (self.focus == p.id and "_" or "")
    else
      local height = p.height or math.floor((self.rows - fixed) / open)
      local items, s = shown(p, self.live), p.source
      local at = self.at[p.id]
      local first = p.top and self.live[p.top] or math.max(1, math.min((at or 1) - height // 2, #items - height + 1))
      for i = first, first + height - 1 do
        local r = items[i]
        if r then rows[#rows + 1] = (p.selected and i == at and "> " or "  ") .. text_of(p.row(frozen(r.item)), p.columns, 50)
        elseif i == first then rows[#rows + 1] = "  " .. (s.away and s.away .. " is not connected" or s.loaded and (p.empty or "Nothing here") or "Loading") end
      end
    end
  end
  return rows
end
function Pane:show(label)
  print(("-- %s [%s] %s%s"):format(label, self.id, self.title or "", self.error and "  ERROR: " .. self.error or ""))
  for _, r in ipairs(self.screen or {}) do print("   " .. r) end
end
return M
