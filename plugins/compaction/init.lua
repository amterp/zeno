-- Compacts at compact_at and reminds the agent at nudge_at. Forgetting a threshold's operation
-- when the context falls below it lets the next crossing start a new use.

-- A threshold is a whole percent from 1 to 100, rounded as the daemon rounds the one it shows
-- (`muster pane compaction`); under 1 is off, since a threshold of 0 would compact every context
-- as soon as it reported.
local function percent(value)
  if type(value) ~= "number" then return nil end
  local whole = math.floor(value + 0.5)
  if whole >= 1 then return math.min(whole, 100) end
end

local function nudge_body(used, nudge_at, compact_at, takes_focus)
  -- A compaction that takes nothing to keep refuses one, so the command must not offer it.
  local keep = takes_focus and "<what to keep> " or ""
  local backstop = compact_at
    and string.format(" Muster compacts you itself at %d%%.", math.floor(compact_at))
    or ""
  return string.format(
    "Your context is %.0f%% full, past the %d%% this pane is set to be reminded at. If you "
      .. "have not compacted since this was sent, compact yourself at your next clean break: "
      .. "`muster pane compact %s--then <prompt to carry on>`.%s",
    used, math.floor(nudge_at), keep, backstop)
end

local function judge(pane)
  if not pane.harness or not pane.can.compact then return end
  local episode = pane.pane .. ":" .. pane.context_generation
  local threshold, nudge = "threshold:" .. episode, "nudge:" .. episode
  if pane.compacting_itself then
    pane:cancel(threshold)
    pane:cancel(nudge)
    return
  end

  local used = pane.facts.context_used
  if not used then return end
  local cfg = pane:config()
  local at, nudge_at = percent(cfg.compact_at), percent(cfg.nudge_at)
  local expect = pane:expect("context_generation", "compacting_itself")
  local past_at = at and used >= at

  if past_at then
    pane:compact{
      operation = threshold, expect = expect, unless = { "pending" }, retry_after = false,
    }
  else
    pane:forget(threshold)
  end

  if not (nudge_at and used >= nudge_at) then
    pane:forget(nudge)
  elseif past_at then
    pane:cancel(nudge)
  else
    muster.post{
      to = pane.pane, about = pane.pane, operation = nudge,
      expect = expect, unless = { "pending" }, retry_after = "1m",
      body = nudge_body(used, nudge_at, at, pane.can.compact_focus),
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
