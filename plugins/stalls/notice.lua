local notice = {}

function notice.span(ms)
  local secs = math.max(ms, 0) // 1000
  if secs >= 120 then return (secs // 60) .. " minutes" end
  return secs .. "s"
end

local function name(id, short)
  if not id then return "" end
  local pane = zeno.pane(id)
  if not pane then return id end
  return (not short and pane.name) or pane.callsign or id
end

-- What a command names the pane by: a name can hold spaces.
local function address(id)
  return name(id, true)
end

local function shown(id, called, short)
  called = called or name(id, short)
  return called == id and id or called .. " (" .. id .. ")"
end

local function authors(held, short)
  local names, size_bytes = {}, 0
  for index, member in ipairs(held.authors) do
    local label = shown(member, nil, short)
    size_bytes = size_bytes + #label + 2
    if short and size_bytes > 800 then
      names[#names + 1] = (#held.authors - index + 1) .. " more"
      break
    end
    names[#names + 1] = label
  end
  return table.concat(names, ", ")
end

local dialog = "it is at a dialog, waiting for somebody to answer it"

local function unsent(pane)
  return "Zeno's notice of the post is typed into its prompt but has not been sent: "
    .. "the Returns pressed for it were not taken. `zeno pane send --pane "
    .. pane .. " --key Enter --confirm` sends it"
end

function notice.member_state(held)
  local pane = held.pane and zeno.pane(held.pane)
  if not pane then return end
  if pane.state == "crashed" then return "crashed", pane end
  if not pane.harness and pane.display_state == "error" then return "error", pane end
  if not pane.harness or pane.state == "unknown" then return nil, pane end
  return pane.state == "done" and "idle" or pane.state, pane
end

local function why(held, work_ms, short)
  local group = zeno.group(held.group)
  local paused = not held.woken and group and group.paused
    and "the group is paused; resuming it wakes the agent"
  local state, pane = notice.member_state(held)
  local at = address(held.pane)
  local unread = pane and pane.unread_input
  if held.stale then return "its machine cannot be reached, and this was the last message it held unread" end
  if work_ms then
    local after = held.wake == "unsent" and unsent(at)
      or held.held_kind == "compaction" and not short and held.held_reason
        and ("a wake for it is held because " .. held.held_reason)
      or paused
      or "what waits for it to be idle is rung only once it stops; a post with --now reaches it at work"
    return "it has read as working for " .. notice.span(work_ms) .. " without a break, and " .. after
  end
  if unread then
    local program = short and "its program" or ("its program, " .. unread.program .. ",")
    return string.format(
      "%s has stopped reading its input and left %d bytes unread, so "
        .. "nothing reaches it until somebody interrupts it; `zeno pane restart --pane %s` "
        .. "ends it and resumes its session", program, unread.bytes, at)
  end
  if not state then return "no agent is in its pane any more" end
  if state == "crashed" then return "its agent crashed" end
  if state == "error" then return "its command exited with an error" end
  if state == "blocked" then return not short and held.held_reason or dialog end
  if not held.can_ring then
    return "its agent's prompt cannot be read, so it is never rung; it sees the message when it next reads"
  end
  if held.wake == "unsent" then return unsent(at) end
  if held.wake == "rung" then return "a wake for it is typed into its prompt and not yet taken" end
  if held.wake == "held" or held.wake == "pending" then
    local says = not short and held.held_reason and ("a wake for it is held because " .. held.held_reason)
      or "a wake for it is waiting to be rung"
    if held.zoomed_on then
      says = says .. "; its tab is zoomed on " .. shown(held.zoomed_on, nil, short)
      if (held.zoomed_more or 0) > 0 then says = says .. " and " .. held.zoomed_more .. " more" end
      says = says .. ", which hides it"
    end
    if held.held_kind == "no_prompt" and not short then
      says = says .. ". If you can see an empty prompt, use `zeno pane send --pane "
        .. at .. " --enter --confirm 'Read: zeno msg read --group " .. held.group .. "'`"
    end
    return says
  end
  if paused then return paused end
  if held.woken then return "it was rung, and has neither read it nor gone to work" end
  return "it was rung again, and still has not read it"
end

local function subject(held, short)
  local member = held.member
  local pane = held.pane and zeno.pane(held.pane)
  local callsign = pane and pane.callsign or held.closed and held.closed.callsign
  if pane and callsign and not pane.owned and pane.source then
    for _, machine in ipairs(zeno.machines()) do
      if machine.daemon == pane.source.daemon then
        callsign = callsign .. "@" .. machine.name
        break
      end
    end
  end
  if held.pane == member or held.pane == member:match("^([^@]+)@") then
    if held.closed and not callsign and name(held.pane, short) == held.pane then
      return "pane (" .. member .. ")"
    end
    return shown(member, callsign)
  end
  if name(held.pane, short) == member then return shown(held.pane, nil, short) end
  if held.pane == nil then return shown(member, nil, short) end
  return shown(member, callsign) .. " (" .. shown(held.pane, nil, short) .. ")"
end

-- An operation keeps the draft with its log fields in up to 4 KiB of JSON.
local function bounded(render, ...)
  local body = render(false, ...)
  local _, escaped = body:gsub('[%c"\\]', "")
  if #body + 5 * escaped <= 3072 then return body end
  return render(true, ...)
end

local function poster(short, held, now_ms, work_ms)
  return string.format(
    "%s has not read #%d, from %s, %s after it was posted: %s. Zeno says this once; "
      .. "`zeno window` shows its pane.",
    subject(held, short), held.first, authors(held, short),
    notice.span(now_ms - held.first_at_ms), why(held, work_ms, short))
end

function notice.poster(held, now_ms, work_ms)
  return bounded(poster, held, now_ms, work_ms)
end

function notice.interrupted(held, state)
  local what = state == "blocked" and "blocked" or state == "crashed" and "crashed"
    or "exited with an error"
  return string.format("%s %s before Zeno could deliver the wake for #%d. "
    .. "`zeno pane read --pane %s` shows its screen.",
    subject(held, true), what, held.first, address(held.pane))
end

local function person(short, held, now_ms)
  return string.format(
    "%s has had #%d, from %s, waiting unread for %s: %s. Only somebody at its pane "
      .. "can free it, so Zeno tells you, once; `zeno pane show --pane %s` brings it forward.",
    subject(held, short), held.first, authors(held, short), notice.span(now_ms - held.first_at_ms),
    why(held, nil, short), address(held.pane))
end

function notice.person(held, now_ms)
  return bounded(person, held, now_ms)
end

local function long_block(short, pane, now_ms)
  return string.format(
    "%s has been at a dialog for %s, %s, and nothing is waiting on it. Only somebody at its pane "
      .. "can answer it, so Zeno tells you, once; `zeno pane show --pane %s` brings it forward.",
    shown(pane.pane, nil, short), notice.span(now_ms - pane.block.since_ms), dialog, address(pane.pane))
end

function notice.long_block(pane, now_ms)
  return bounded(long_block, pane, now_ms)
end

local function long_wait(short, pane, now_ms)
  local wait = pane.wait
  local deadline = "It gave the wait no deadline, so nothing ends it but its own next turn."
  if wait.deadline_ms and wait.deadline_ms > now_ms then
    deadline = "Zeno ends the wait and wakes it in " .. notice.span(wait.deadline_ms - now_ms)
      .. ", at the deadline it gave."
  elseif wait.ends_on == "message" then
    deadline = "The wait ends when the message it waits for arrives, and it gave no deadline."
  elseif wait.ends_on == "exit" then
    deadline = "The wait ends when the process it waits for exits, and it gave no deadline."
  end
  return string.format(
    "%s has been waiting on %s for %s. Nobody made its pane, so only you are told. %s "
      .. "`zeno pane read --pane %s --turn` shows its last turn. Zeno tells you once for "
      .. "each wait.",
    shown(pane.pane, nil, short), wait.reason, notice.span(now_ms - wait.since_ms), deadline,
    address(pane.pane))
end

function notice.long_wait(pane, now_ms)
  return bounded(long_wait, pane, now_ms)
end

local function crashed(short, pane, now_ms)
  local crash = pane.crash
  local how = crash.signal ~= ""
    and string.format("%s ended it (exit status %d)", crash.signal, crash.exit_status)
    or string.format("it exited with status %d", crash.exit_status)
  local report = ""
  if crash.report_path ~= "" then
    local label = crash.report_path:sub(-4) == ".ips"
      and " macOS wrote a crash report: " or " Linux saved a core dump: "
    report = label .. crash.report_path .. "."
  end
  local next = crash.resumes
    and string.format(
      "Restart Agent in the pane's menu, or `zeno pane restart --pane %s`, resumes its session; "
        .. "nothing restarts it unasked.", address(pane.pane))
    or "It had reported no session, so nothing can resume it."
  return string.format(
    "%s crashed %s ago: its agent (%s) is gone, and %s.%s Nobody made its pane, so only you are "
      .. "told. %s Zeno tells you once for each crash.",
    shown(pane.pane, nil, short), notice.span(now_ms - crash.since_ms), crash.harness, how, report,
    next)
end

function notice.crashed(pane, now_ms)
  return bounded(crashed, pane, now_ms)
end

function notice.stalled(group, held, held_ms, unlock)
  local state, pane = notice.member_state(held)
  local unread = pane and pane.unread_input
  local diagnosis = held.prompt_diagnosis or {}
  local members = {}
  for _, member in ipairs(group.members) do
    local pane = zeno.pane(member)
    members[#members + 1] = member .. ": " .. (pane and pane.state or "not in a pane here")
  end
  local size = held.grid and (held.grid.cols .. "x" .. held.grid.rows) or ""
  zeno.log.warn("stalled", {
    group = held.group, member = held.member, pane = held.pane, first = held.first, held_ms = held_ms,
    activity = state or "no agent", authors = table.concat(held.authors, ","),
    woken = held.woken, waking = held.wake ~= "none",
    held = held.held_kind or (held.prompt ~= "empty" and held.prompt or ""),
    rule = diagnosis.rule or "", shape = diagnosis.shape or "", title = diagnosis.title_shape or "",
    drawn_ms_ago = held.drawn_ms_ago and tostring(held.drawn_ms_ago) or "", size = size,
    zoomed_on = held.zoomed_on or "", rings = held.can_ring,
    program = unread and unread.program or "",
    unread_bytes = unread and unread.bytes or 0,
    members = table.concat(members, ", "), unlock = unlock,
  })
end

return notice
