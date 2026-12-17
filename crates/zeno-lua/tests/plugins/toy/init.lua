local util = require("lib.util")

zeno.on("daemon.started", function(ev)
  zeno.store:set("started", ev.how)
end)

-- Compacts a pane once each time its context crosses the threshold.
zeno.on("pane.facts", { name = "threshold", scope = "all" }, function(ev)
  local pane = zeno.pane(ev.pane)
  local store = pane:store()
  if not util.over(pane.facts.context_used, pane:config().compact_at) then
    store:delete("crossed")
    pane:undecorate("context")
    return
  end
  pane:decorate("context", { kind = "status", text = string.format("context %g%%", pane.facts.context_used), tone = "warn" })
  if store:get("crossed") then return end
  store:set("crossed", true)
  -- A name for each crossing: under one name a compaction that is done stays done.
  local crossing = (store:get("crossings") or 0) + 1
  store:set("crossings", crossing)
  pane:compact{
    operation = "threshold:" .. pane.pane .. ":" .. crossing,
    expect = pane:expect("session"), unless = { "pending" },
  }
end)

zeno.on("intent.ended", function(ev)
  if not ev.operation:find("^threshold:") then return end
  zeno.store:set("last_outcome", { outcome = ev.outcome, reason = ev.reason })
end)

-- Tells the person about a pane that has stayed blocked.
zeno.on("pane.state", function(ev)
  local key = util.nudge_key(ev.pane)
  if ev.to == "blocked" then
    local pane = zeno.pane(ev.pane)
    zeno.schedule{
      key = key,
      after = zeno.config.nudge_after,
      pane = ev.pane,
      data = { since_ms = pane.state_since_ms },
    }
  else
    zeno.unschedule(key)
  end
end)

zeno.on("timer", function(ev)
  local pane = zeno.pane(ev.pane)
  zeno.post{ to = "@human", track_reply = true,
    body = pane.callsign .. " has been blocked since " .. ev.data.since_ms,
    about = pane,
    operation = ev.key .. ":" .. ev.data.since_ms,
    expect = pane:expect("block"),
  }
end)

zeno.on("pane.opened", { scope = "all" }, function(ev)
  local pane = zeno.pane(ev.pane)
  pane:set_record("seen", "first", { callsign = pane.callsign, owned = pane.owned })
end)

zeno.on("plugin.other.test.ping", function(ev)
  zeno.emit("test", "pong", { n = ev.value.n })
end)

zeno.every("1m", function()
  zeno.store:set("ticks", (zeno.store:get("ticks") or 0) + 1)
end)

zeno.action("greet", {
  title = "Greet somebody",
  pane = "optional",
  args = { name = { type = "string", default = "world" } },
}, function(ctx)
  local greeting = zeno.config.greeting .. ", " .. ctx.args.name
  if ctx.pane then greeting = greeting .. " from " .. ctx.pane.callsign end
  return greeting
end)

zeno.command("toy", {
  summary = "Say what the toy plugin has counted",
  flags = { times = { type = "int", default = 1 } },
  run = function(ctx)
    return string.rep("toy\n", ctx.flags.times)
  end,
  subcommands = {
    ticks = {
      summary = "How many minutes the plugin has counted",
      run = function(ctx)
        local ticks = zeno.store:get("ticks") or 0
        return { text = ticks .. " ticks\n", json = { ticks = ticks } }
      end,
    },
    fail = {
      summary = "Fail on purpose",
      run = function() error("the toy broke", 0) end,
    },
    last = {
      summary = "How the last compaction ended",
      run = function()
        local last = zeno.store:get("last_outcome") or {}
        return (last.outcome or "none") .. " " .. (last.reason or "") .. "\n"
      end,
    },
  },
})
