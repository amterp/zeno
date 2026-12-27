local t = require("zeno.test")

local function setup(options)
  options = options or {}
  t.config{ after = "2s", worked_after = "8s", escalate_after = "8s", long_block_after = "20s" }
  local pane = t.pane{ callsign = "otter", harness = "claude", owned = options.remote ~= true }
  local group = t.group{
    members = { "otter", "director", "critic" },
    owned = options.replica ~= true,
    group = options.group,
  }
  return pane, group
end

local function held(pane, group, changes, facts)
  local entry = { pane = pane, first = 4, authors = { "director" }, woken = true }
  local state, state_since_ms, unread_input, revision = "idle", t.now_ms(), nil, 1
  for key, value in pairs(changes or {}) do entry[key] = value end
  local program_status
  for key, value in pairs(facts or {}) do
    if key == "activity" then state = value
    elseif key == "state_since_ms" then state_since_ms = value
    elseif key == "unread_input" then unread_input = value
    elseif key == "revision" then revision = value
    else entry[key] = value end
  end
  if state == "gone" then state = "unknown" end
  if state == "error" then
    state = "unknown"
    program_status = { { id = "shell", state = "error", since_ms = state_since_ms } }
  end
  if unread_input then
    unread_input.number, unread_input.since_ms, unread_input.pid = 1, state_since_ms, 0
  end
  local patch = {
    state = state, state_since_ms = state_since_ms, unread_input = unread_input or t.null,
    block_since_ms = state == "blocked" and state_since_ms or t.null,
    program_status = program_status,
  }
  if state ~= "blocked" then patch.block = t.null end
  t.update_pane(pane, patch)
  entry.revision = string.format("1:%x:%x", pane.owned and 0 or 30, revision)
  t.holding(pane, group, entry)
end

local function poster(group, to)
  return t.expect_intent{ intent = "post", group = group.group, to = { to or "director" }, unless = { "out_of_reach" } }
end

local function finish(intent, outcome, reason)
  t.finish(intent, outcome or "done", reason)
end

t.case("an idle stall waits two seconds and says once what held the message", function()
  local pane, group = setup()
  held(pane, group)
  t.advance("1999ms")
  t.expect_no_intent()
  t.advance("1ms")
  local said = poster(group)
  assert(said.body:find("it was rung, and has neither read it nor gone to work", 1, true))
  finish(said)
  t.advance("30s")
  t.expect_no_intent()
end)

t.case("a missing prompt is explained at the idle stall deadline", function()
  local pane, group = setup()
  held(pane, group, {
    wake = "held", held_kind = "no_prompt",
    held_reason = "its prompt is not on its screen. The pane is 29x70 and may be too narrow to show it",
  })
  t.advance("1999ms")
  t.expect_no_intent()
  t.advance("1ms")
  local said = poster(group)
  assert(said.body:find("29x70 and may be too narrow", 1, true), said.body)
  assert(said.body:find("If you can see an empty prompt", 1, true), said.body)
  local send = "zeno pane send --pane otter --enter --confirm 'Read: zeno msg read --group "
    .. group.group .. "'"
  assert(said.body:find(send, 1, true), said.body)
  finish(said)
end)

t.case("a long group name fits the durable store and keeps its completed notice", function()
  local pane, group = setup{ group = string.rep("group", 45) }
  held(pane, group)
  t.advance("2s")
  finish(poster(group))
  t.handoff()
  t.advance("2s")
  t.expect_no_intent()
end)

t.case("a busy poster hears about an unchanged stall once free", function()
  local pane, group = setup()
  held(pane, group)
  t.advance("2s")
  local owed = poster(group)
  finish(owed, "refused", { guard = "out_of_reach" })
  t.advance("4999ms")
  t.expect_no_intent()
  t.advance("1ms")
  local retried = poster(group)
  t.eq(retried.operation, owed.operation)
  finish(retried)
end)

t.case("a person who posted hears about a stall once in reach, with or without a window", function()
  local pane, group = setup()
  t.reach(false)
  held(pane, group, { authors = { "@human" } })
  t.advance("30s")
  t.expect_no_intent()
  t.reach(true)
  local said = t.expect_intent{ intent = "post", group = group.group, to = { "@human" } }
  t.eq(said.unless, nil)
  finish(said)
  t.advance("30s")
  t.expect_no_intent()
end)

for _, resolution in ipairs{ "read", "worked", "left while working" } do
  t.case("a busy poster is not told about work that " .. resolution, function()
    local pane, group = setup()
    local work = resolution == "left while working"
    held(pane, group, nil, { activity = work and "working" or "idle" })
    t.advance(work and "8s" or "2s")
    finish(poster(group), "refused", { guard = "out_of_reach" })
    if resolution == "worked" then
      held(pane, group, nil, { activity = "working" })
    else
      t.holding(pane, group, false)
    end
    t.advance("5s")
    t.expect_no_intent()
  end)
end

t.case("free and busy posters can hear separately", function()
  local pane, group = setup()
  held(pane, group, { authors = { "critic", "director" } })
  t.advance("2s")
  local free, busy = poster(group, "critic"), poster(group)
  finish(free)
  finish(busy, "refused", { guard = "out_of_reach" })
  t.advance("5s")
  finish(poster(group))
  t.advance("5s")
  t.expect_no_intent()
end)

t.case("a busy poster is still owed its notice after handoff", function()
  local pane, group = setup()
  held(pane, group)
  t.advance("2s")
  finish(poster(group), "refused", { guard = "out_of_reach" })
  t.handoff()
  t.advance("2s")
  finish(poster(group))
end)

t.case("a poster notice a handoff cut off uses the same operation after it", function()
  local pane, group = setup()
  held(pane, group)
  t.advance("2s")
  local first = poster(group)
  t.handoff()
  t.advance("2s")
  local repeat_post = poster(group)
  t.eq(repeat_post.operation, first.operation)
end)

t.case("handoff refreshes an unsent notice when the member's activity changes", function()
  local pane, group = setup{ remote = true }
  held(pane, group, nil, { activity = "working", state_since_ms = 1 })
  t.advance("8s")
  local first = poster(group)
  assert(first.body:find("working", 1, true), first.body)
  t.handoff()
  held(pane, group, nil, { activity = "idle", revision = 2 })
  t.advance("2s")
  local rest = poster(group)
  assert(rest.body:find("it was rung", 1, true), rest.body)
  t.eq(rest.operation, first.operation)
end)

t.case("an unanswered poster notice keeps its draft through a refused retry", function()
  local pane, group = setup()
  held(pane, group, nil, { activity = "working" })
  t.advance("8s")
  local first = poster(group)
  finish(first, "unknown", { reason = "no_answer" })
  t.refuse("queue_full")
  t.advance("5s")
  t.expect_no_intent()
  t.refuse(nil)
  held(pane, group, nil, { revision = 2 })
  t.advance("2s")
  t.expect_no_intent()
  t.advance("3s")
  local retry = poster(group)
  t.eq(retry.operation, first.operation)
  t.eq(retry.body, first.body)
  finish(retry)
end)

t.case("a new work timestamp starts a new clock even if the home missed the pause", function()
  local pane, group = setup{ remote = true }
  held(pane, group, nil, { activity = "working", state_since_ms = 1 })
  t.advance("7s")
  held(pane, group, nil, { activity = "working", state_since_ms = 2, revision = 2 })
  t.advance("1s")
  t.expect_no_intent()
  t.advance("7s")
  poster(group)
end)

t.case("a completed poster notice is kept after handoff", function()
  local pane, group = setup()
  held(pane, group)
  t.advance("2s")
  finish(poster(group))
  t.handoff()
  t.advance("30s")
  t.expect_no_intent()
end)

t.case("a wake that never reached the pane is retried once before telling", function()
  local pane, group = setup()
  held(pane, group, { woken = false })
  t.advance("2s")
  local waking = t.expect_intent{ intent = "ring", member = "otter", group = group.group }
  t.eq(waking.expect.holding.first, 4)
  finish(waking)
  t.advance("1999ms")
  t.expect_no_intent()
  t.advance("1ms")
  finish(poster(group))
  t.advance("30s")
  t.expect_no_intent()
end)

t.case("a re-wake in flight across a handoff is not asked for twice", function()
  local pane, group = setup()
  held(pane, group, { woken = false })
  t.advance("2s")
  t.expect_intent{ intent = "ring", member = "otter" }
  t.handoff()
  t.advance("2s")
  finish(poster(group))
  t.expect_no_intent()
end)

t.case("a pending wake or a prompt that cannot ring skips the re-wake", function()
  local pane, group = setup()
  held(pane, group, { woken = false, wake = "held" })
  t.advance("2s")
  finish(poster(group))
  held(pane, group, { first = 5, woken = false, can_ring = false })
  t.advance("2s")
  finish(poster(group))
end)

t.case("an arriving agent is left alone and gets two seconds when it arrives", function()
  local pane, group = setup()
  held(pane, group, nil, { activity = "gone", agent_starting = true })
  t.advance("30s")
  t.expect_no_intent()
  held(pane, group)
  t.advance("2s")
  finish(poster(group))
end)

t.case("a turn started before the deadline resets the idle clock", function()
  local pane, group = setup()
  held(pane, group)
  t.advance("1s")
  held(pane, group, nil, { activity = "working" })
  t.advance("1s")
  held(pane, group)
  t.advance("1999ms")
  t.expect_no_intent()
  t.advance("1ms")
  finish(poster(group))
end)

t.case("a turn without reading does not repeat a notice", function()
  local pane, group = setup()
  held(pane, group)
  t.advance("2s")
  finish(poster(group))
  held(pane, group, nil, { activity = "working" })
  t.advance("3s")
  held(pane, group)
  t.advance("30s")
  t.expect_no_intent()
end)

t.case("a partial read starts a separate episode", function()
  local pane, group = setup()
  held(pane, group)
  t.advance("2s")
  finish(poster(group))
  held(pane, group, { first = 5 })
  t.advance("1999ms")
  t.expect_no_intent()
  t.advance("1ms")
  assert(poster(group).body:find("#5", 1, true))
end)

t.case("a hook read at work stops the work clock", function()
  local pane, group = setup()
  held(pane, group, nil, { activity = "working" })
  t.advance("7s")
  t.holding(pane, group, false)
  t.advance("1s")
  t.expect_no_intent()
end)

t.case("a skipped long-work notice is replaced once the member settles idle", function()
  local pane, group = setup()
  held(pane, group, nil, { activity = "working" })
  t.advance("8s")
  finish(poster(group), "refused", { guard = "out_of_reach" })
  held(pane, group)
  t.advance("2s")
  local said = poster(group)
  assert(not said.body:find("without a break", 1, true))
end)

t.case("continuous work is reported once and explains an unsent wake", function()
  local pane, group = setup()
  held(pane, group, { wake = "unsent" }, { activity = "working" })
  t.advance("7999ms")
  t.expect_no_intent()
  t.advance("1ms")
  local said = poster(group)
  assert(said.body:find("without a break", 1, true))
  assert(said.body:find("--key Enter --confirm", 1, true))
  finish(said)
  t.advance("30s")
  t.expect_no_intent()
end)

t.case("a waiting member's stall explains its unsent wake", function()
  local pane, group = setup()
  held(pane, group, { wake = "unsent" }, { activity = "waiting" })
  t.advance("2s")
  local said = poster(group)
  assert(said.body:find("typed into its prompt but has not been sent", 1, true), said.body)
end)

t.case("a break in work restarts the long-work clock", function()
  local pane, group = setup()
  held(pane, group, nil, { activity = "working" })
  t.advance("7s")
  held(pane, group)
  held(pane, group, nil, { activity = "working" })
  t.advance("7999ms")
  t.expect_no_intent()
  t.advance("1ms")
  finish(poster(group))
end)

t.case("a restart starts the clocks from its own start", function()
  local pane, group = setup()
  held(pane, group)
  t.advance("1s")
  t.restart()
  t.advance("1999ms")
  t.expect_no_intent()
  t.advance("1ms")
  finish(poster(group))
end)

t.case("the parent and the member are not told about their own stall", function()
  local pane, group = setup()
  t.post{ group = group.group, author = "@zeno", via_plugin = "stalls", to = { "otter" } }
  held(pane, group, { authors = { "director", "otter" } }, {
    activity = "blocked", parents = { "director" },
  })
  t.advance("30s")
  t.expect_no_intent()
end)

t.case("the notice identifies a stopped program and names the pane", function()
  local pane, group = setup()
  held(pane, group, nil, { activity = "stuck", unread_input = { program = "codex", bytes = 2817 } })
  t.advance("2s")
  local said = poster(group)
  assert(said.body:find("codex, has stopped reading its input and left 2817 bytes", 1, true))
  assert(said.body:find("--pane otter", 1, true))
end)

t.case("a stopped program in a pane whose name has spaces is restarted by its callsign", function()
  local pane, group = setup()
  t.update_pane(pane, { name = "Fix the login page" })
  held(pane, group, nil, { activity = "stuck", unread_input = { program = "codex", bytes = 2817 } })
  t.advance("2s")
  local said = poster(group)
  assert(said.body:find("zeno pane restart --pane otter`", 1, true), said.body)
end)

t.case("a notice left in the prompt of a pane whose name has spaces is sent by its callsign", function()
  local pane, group = setup()
  t.update_pane(pane, { name = "Fix the login page" })
  held(pane, group, { wake = "unsent" }, { activity = "working" })
  t.advance("8s")
  local said = poster(group)
  assert(said.body:find("zeno pane send --pane otter --key Enter", 1, true), said.body)
end)

t.case("the notice explains a covered prompt and the zoom hiding it", function()
  local pane, group = setup()
  local zoomed = t.pane{ callsign = "maple" }
  held(pane, group, { wake = "held", held_reason = "a menu covers its prompt", prompt = "covered" }, {
    zoomed_on = zoomed.id,
  })
  t.advance("2s")
  local said = poster(group)
  assert(said.body:find("a menu covers its prompt", 1, true))
  assert(said.body:find("its tab is zoomed on maple", 1, true))
end)

t.case("the notice names the dialog covering a blocked agent's prompt", function()
  local pane, group = setup()
  local reason = "a feedback survey covers its prompt, waiting for somebody to answer it"
  held(pane, group, { held_reason = reason }, { activity = "blocked" })
  t.advance("2s")
  local said = poster(group)
  assert(said.body:find(reason, 1, true), said.body)
end)

t.case("an undelivered wake at a startup dialog tells its poster once", function()
  local pane, group = setup()
  local posted_ms = t.now_ms()
  held(pane, group, { wake = "pending", agent_starting = true }, { activity = "gone" })
  t.advance("1ms")
  t.update_pane(pane, { turn = { number = 1, by = "unknown", since_ms = t.now_ms() } })
  held(pane, group, { wake = "pending", first_at_ms = posted_ms }, { activity = "blocked", revision = 2 })
  local said = poster(group)
  assert(said.body:find("blocked before Zeno could deliver the wake for #4", 1, true), said.body)
  assert(said.body:find("zeno pane read --pane otter", 1, true), said.body)
  finish(said)
  held(pane, group, { wake = "rung" }, { activity = "idle", revision = 3 })
  t.advance("2s")
  t.expect_no_intent()
end)

t.case("a queued startup wake at a helper dialog tells only its other poster", function()
  local pane, group = setup()
  local holding = { wake = "pending", first_at_ms = t.now_ms(), authors = { "director", "critic" } }
  t.advance("1ms")
  held(pane, group, holding, {
    activity = "blocked", parents = { "director" },
  })
  finish(poster(group, "critic"))
  t.advance("2s")
  t.expect_no_intent()
end)

t.case("posting to a pane already at a dialog uses the ordinary stall delay", function()
  local pane, group = setup()
  held(pane, group, { wake = "pending" }, { activity = "blocked" })
  t.expect_no_intent()
  t.advance("2s")
  finish(poster(group))
end)

t.case("a permission dialog during a turn keeps the ordinary stall delay", function()
  local pane, group = setup()
  local holding = { wake = "pending", first_at_ms = t.now_ms() }
  held(pane, group, holding, { activity = "working" })
  t.advance("1ms")
  held(pane, group, holding, { activity = "blocked", revision = 2 })
  t.expect_no_intent()
  t.advance("2s")
  finish(poster(group))
end)

for _, state in ipairs({ "crashed", "error" }) do
  t.case("an undelivered wake tells the poster when the pane reads " .. state, function()
    local pane, group = setup()
    t.update_pane(pane, { harness = t.null })
    held(pane, group, { wake = "pending", agent_starting = true }, { activity = state })
    local said = poster(group)
    assert(said.body:find("before Zeno could deliver the wake for #4", 1, true), said.body)
    finish(said)
    t.advance("2s")
    t.expect_no_intent()
  end)
end

t.case("a wake that has rung does not announce a startup interruption", function()
  local pane, group = setup()
  held(pane, group, { wake = "rung" }, { activity = "blocked" })
  t.expect_no_intent()
  t.holding(pane, group, false)
  t.advance("2s")
  t.expect_no_intent()
end)

t.case("a close by one waiting poster still tells the others", function()
  local pane, group = setup()
  held(pane, group, {
    authors = { "director", "critic" }, closed = { by = { "director" }, at_ms = t.now_ms() },
  }, { activity = "gone" })
  t.advance("2s")
  finish(poster(group, "critic"))
  t.expect_no_intent()
end)

t.case("a member in a closed pane is named by the callsign it had", function()
  local pane, group = setup()
  local id = pane.id
  t.forget(pane)
  t.holding(id, group, {
    pane = id, first = 4, authors = { "director" }, revision = "1:0:1",
    closed = { by = { "@human" }, at_ms = t.now_ms(), callsign = "otter" },
  })
  t.advance("2s")
  local said = poster(group)
  assert(said.body:find("otter (" .. id .. ") has not read #4", 1, true), said.body)
  finish(said)
end)

t.case("a stall in a paused group is put down to the pause", function()
  local pane = t.pane{ callsign = "otter", harness = "claude" }
  t.config{ after = "2s" }
  local group = t.group{ members = { "otter", "director" }, paused = true }
  held(pane, group, { woken = false })
  t.advance("2s")
  t.finish(t.expect_intent{ intent = "ring", group = group.group }, "refused", "nothing_held")
  t.advance("2s")
  local said = poster(group)
  assert(said.body:find("the group is paused; resuming it wakes the agent", 1, true), said.body)
end)

t.case("a working agent's stall in a paused group is put down to the pause", function()
  local pane = t.pane{ callsign = "otter", harness = "claude" }
  t.config{ after = "2s", worked_after = "3s" }
  local group = t.group{ members = { "otter", "director" }, paused = true }
  held(pane, group, { woken = false }, { activity = "working" })
  t.advance("3s")
  local said = poster(group).body
  assert(said:find("it has read as working for 3s without a break", 1, true), said)
  assert(said:find("the group is paused; resuming it wakes the agent", 1, true), said)
  assert(not said:find("--now", 1, true), said)
end)

t.case("a close first seen after the retention period is not a stall", function()
  local pane, group = setup()
  local at_ms = t.now_ms()
  t.advance("1h")
  t.advance("1s")
  held(pane, group, { closed = { by = { "@human" }, at_ms = at_ms } }, { activity = "gone" })
  t.advance("30s")
  t.expect_no_intent()
end)

t.case("a pane closed long before a restart is not a stall once its daemon has restored", function()
  local pane, group = setup()
  local closed = { by = { "@human" }, at_ms = t.now_ms() }
  t.advance("48h")
  held(pane, group, { closed = closed }, { activity = "gone" })
  t.advance("30s")
  t.expect_no_intent()
  t.restart()
  held(pane, group, { closed = closed }, { activity = "gone", agent_starting = true, revision = 2 })
  t.advance("30s")
  t.expect_no_intent()
  held(pane, group, { closed = closed }, { activity = "gone", revision = 3 })
  t.advance("5m")
  t.expect_no_intent()
end)

t.case("a stall told once is not told again after a restart a day later", function()
  local pane, group = setup()
  held(pane, group)
  t.advance("2s")
  finish(poster(group))
  t.restart("25h")
  -- A resync is when the runtime drops endings a day old, unless their pane is still known.
  t.drop_observations(1)
  held(pane, group, nil, { revision = 2 })
  t.advance("5m")
  t.expect_no_intent()
end)

t.case("only the group's home judges a linked member", function()
  local pane, group = setup{ remote = true }
  held(pane, group)
  t.advance("2s")
  local said = poster(group)
  t.eq(said.expect.holding.revision, "1:1e:1")
end)

t.case("the home cannot judge an older member daemon's incomplete holding facts", function()
  local pane, group = setup{ remote = true }
  t.holding(pane, group, { pane = pane, first = 4, authors = { "director" }, woken = true })
  t.advance("30s")
  t.expect_no_intent()
end)

t.case("the member daemon does not judge a group's replica", function()
  local pane, group = setup{ replica = true }
  held(pane, group)
  t.advance("30s")
  t.expect_no_intent()
end)

t.case("a stale view says only that the remote member is unreachable", function()
  local pane, group = setup{ remote = true }
  held(pane, group, { stale = true, woken = false }, { activity = "blocked" })
  t.advance("2s")
  local said = poster(group)
  t.eq(said.expect.holding.stale, true)
  assert(said.body:find("its machine cannot be reached", 1, true))
  finish(said)
  t.advance("30s")
  t.expect_no_intent()
end)
