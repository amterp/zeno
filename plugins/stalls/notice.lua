local notice = {}

function notice.span(ms)
  local secs = math.max(ms, 0) // 1000
  if secs >= 120 then return (secs // 60) .. " minutes" end
  return secs .. "s"
end

local function name(id)
  if not id then return "" end
  local pane = muster.pane(id)
  if not pane then return id end
  local called = pane.name ~= "" and pane.name or pane.callsign
  return called ~= "" and called or id
end

local function shown(id, called)
  called = called or name(id)
  return called == id and id or called .. " (" .. id .. ")"
end

local function authors(held)
  local names = {}
  for _, member in ipairs(held.authors) do
    names[#names + 1] = shown(member)
  end
  return table.concat(names, ", ")
end

local dialog = "it is at a dialog, waiting for somebody to answer it"

local function unsent(pane)
  return "Muster's notice of the post is typed into its prompt but has not been sent: "
    .. "the Returns pressed for it were not taken. `muster pane send --pane "
    .. pane .. " --key Enter --confirm` sends it"
end

local function why(held, work_ms)
  local facts, pane = held.pane_facts, name(held.pane)
  if held.stale then return "its machine cannot be reached, and this was the last message it held unread" end
  if work_ms then
    local after = held.wake == "unsent" and unsent(pane)
      or "what waits for it to be idle is rung only once it stops; a post with --now reaches it at work"
    return "it has read as working for " .. notice.span(work_ms) .. " without a break, and " .. after
  end
  if facts.unread_input then
    return string.format(
      "its program, %s, has stopped reading its input and left %d bytes unread, so "
        .. "nothing reaches it until somebody interrupts it; `muster pane restart --pane %s` "
        .. "ends it and resumes its session", facts.unread_input.program, facts.unread_input.bytes, pane)
  end
  if not facts.activity then return "no agent is in its pane any more" end
  if facts.activity == "blocked" then return dialog end
  if not held.can_ring then
    return "its agent's prompt cannot be read, so it is never rung; it sees the message when it next reads"
  end
  if held.wake == "rung" then return "a wake for it is typed into its prompt and not yet taken" end
  if held.wake == "held" or held.wake == "pending" then
    local says = held.held_reason and ("a wake for it is held because " .. held.held_reason)
      or "a wake for it is waiting to be rung"
    if facts.zoomed_on then
      says = says .. "; its tab is zoomed on " .. shown(facts.zoomed_on) .. ", which hides it"
    end
    return says
  end
  if held.woken then return "it was rung, and has neither read it nor gone to work" end
  return "it was rung again, and still has not read it"
end

local function subject(held)
  local member = held.member
  if held.pane == member or held.pane == member:match("^([^@]+)@") then
    if held.closed and not held.member_callsign and name(held.pane) == held.pane then
      return "pane (" .. member .. ")"
    end
    return shown(member, held.member_callsign)
  end
  if name(held.pane) == member then return shown(held.pane) end
  if held.pane == nil then return shown(member) end
  return shown(member, held.member_callsign) .. " (" .. shown(held.pane) .. ")"
end

function notice.poster(held, now_ms, work_ms)
  return string.format(
    "%s has not read #%d, from %s, %s after it was posted: %s. Muster says this once; "
      .. "`muster window` shows its pane.",
    subject(held), held.first, authors(held), notice.span(now_ms - held.first_at_ms), why(held, work_ms))
end

function notice.person(held, now_ms)
  return string.format(
    "%s has had #%d, from %s, waiting unread for %s: %s. Only somebody at its pane "
      .. "can free it, so Muster tells you, once; `muster pane show --pane %s` brings it forward.",
    subject(held), held.first, authors(held), notice.span(now_ms - held.first_at_ms),
    why(held), name(held.pane))
end

function notice.long_block(pane, now_ms)
  return string.format(
    "%s has been at a dialog for %s, %s, and nothing is waiting on it. Only somebody at its pane "
      .. "can answer it, so Muster tells you, once; `muster pane show --pane %s` brings it forward.",
    shown(pane.id), notice.span(now_ms - pane.block_since_ms), dialog, name(pane.id))
end

function notice.stalled(group, held, held_ms, unlock)
  local facts = held.pane_facts
  local diagnosis = facts.prompt_diagnosis or {}
  local members = {}
  for _, member in ipairs(group.members) do
    local pane = member.pane and muster.pane(member.pane)
    members[#members + 1] = member.name .. ": " .. (pane and pane.state or "not in a pane here")
  end
  local size = facts.grid and (facts.grid.cols .. "x" .. facts.grid.rows) or ""
  muster.log.warn("stalled", {
    group = held.group, member = held.member, pane = held.pane, first = held.first, held_ms = held_ms,
    activity = facts.activity or "no agent", authors = table.concat(held.authors, ","),
    woken = held.woken, waking = held.wake ~= "none",
    held = facts.held_kind or (held.prompt ~= "empty" and held.prompt or ""),
    rule = diagnosis.rule or "", shape = diagnosis.shape or "", title = diagnosis.title_shape or "",
    drawn_ms_ago = facts.drawn_ms_ago and tostring(facts.drawn_ms_ago) or "", size = size,
    zoomed_on = facts.zoomed_on or "", rings = held.can_ring,
    program = facts.unread_input and facts.unread_input.program or "",
    unread_bytes = facts.unread_input and facts.unread_input.bytes or 0,
    members = table.concat(members, ", "), unlock = unlock,
  })
end

return notice
