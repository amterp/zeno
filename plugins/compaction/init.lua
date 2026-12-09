-- Compacts at compact_at and reminds the agent at nudge_at. Each threshold also has a count of
-- tokens (compact_at_tokens, nudge_at_tokens), and is past once the context reaches either.
-- Forgetting a threshold's operation when the context falls below it lets the next crossing
-- start a new use.

-- A threshold is a whole percent from 1 to 100, rounded as the daemon rounds the one it shows
-- (`muster pane compaction`); under 1 is off, since a threshold of 0 would compact every context
-- as soon as it reported.
local function percent(value)
  if type(value) ~= "number" then return nil end
  local whole = math.floor(value + 0.5)
  if whole >= 1 then return math.min(whole, 100) end
end

-- A token threshold is a whole count of at least 1; anything else is off.
local function tokens(value)
  if type(value) ~= "number" then return nil end
  local whole = math.floor(value)
  if whole >= 1 then return whole end
end

-- Which of a threshold's settings the context has reached, "percent" or "tokens", or nil.
local function reached(facts, percent_at, tokens_at)
  if percent_at and facts.context_used and facts.context_used >= percent_at then
    return "percent"
  end
  if tokens_at and facts.context_tokens and facts.context_tokens >= tokens_at then
    return "tokens"
  end
end

local function nudge_body(facts, crossed, nudge, compact, takes_focus)
  -- A compaction that takes nothing to keep refuses one, so the command must not offer it.
  local keep = takes_focus and "<what to keep> " or ""
  local limits = {}
  if compact.percent then table.insert(limits, string.format("%d%%", compact.percent)) end
  if compact.tokens then table.insert(limits, string.format("%d tokens", compact.tokens)) end
  local backstop = #limits > 0
    and string.format(" Muster compacts you itself at %s.", table.concat(limits, " or "))
    or ""
  local full = crossed == "tokens"
    and string.format("Your context holds %d tokens, past the %d tokens",
      facts.context_tokens, nudge.tokens)
    or string.format("Your context is %.0f%% full, past the %d%%",
      facts.context_used, nudge.percent)
  return string.format(
    "%s this pane is set to be reminded at. If you "
      .. "have not compacted since this was sent, compact yourself at your next clean break: "
      .. "`muster pane compact %s--then <prompt to carry on>`.%s",
    full, keep, backstop)
end

local function judge(pane)
  if not pane.harness or not pane.can.compact then return end
  local episode = pane.pane .. ":" .. pane.context_generation
  local threshold, nudge_op = "threshold:" .. episode, "nudge:" .. episode
  if pane.compacting_itself then
    pane:cancel(threshold)
    pane:cancel(nudge_op)
    return
  end

  local facts = pane.facts
  if not facts.context_used and not facts.context_tokens then return end
  local cfg = pane:config()
  local compact = { percent = percent(cfg.compact_at), tokens = tokens(cfg.compact_at_tokens) }
  local nudge = { percent = percent(cfg.nudge_at), tokens = tokens(cfg.nudge_at_tokens) }
  local expect = pane:expect("context_generation", "compacting_itself")
  local past_at = reached(facts, compact.percent, compact.tokens)
  local nudged = reached(facts, nudge.percent, nudge.tokens)

  if past_at then
    pane:compact{
      operation = threshold, expect = expect, unless = { "pending" }, retry_after = false,
    }
  else
    pane:forget(threshold)
  end

  if not nudged then
    pane:forget(nudge_op)
  elseif past_at then
    pane:cancel(nudge_op)
  else
    muster.post{
      to = pane.pane, about = pane.pane, operation = nudge_op,
      expect = expect, unless = { "pending" }, retry_after = "1m",
      body = nudge_body(facts, nudged, nudge, compact, pane.can.compact_focus),
    }
  end
end

muster.watch_panes(
  { "pane.facts", "pane.session", "pane.harness", "pane.moved" },
  { owned = true },
  judge)

muster.on("intent.ended", function(ev)
  if ev.outcome == "done" and not ev.already then
    muster.log.info(ev.intent == "compact" and "compacted" or "nudged", { pane = ev.pane })
  elseif ev.intent == "post" and ev.attempt == 1 then
    muster.log.warn("nudge_not_posted", {
      pane = ev.pane, why = ev.reason or ev.outcome,
      impact = "the watch tries again in a minute if the context stays past the threshold",
      check = "whether messages reach this pane at all (`muster msg post`)",
    })
  end
end)
