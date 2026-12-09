local t = require("muster.test")

local function agent(harness, facts)
  local pane = t.pane{ callsign = "otter", harness = harness, session = "s1", state = "idle" }
  if facts then t.facts(pane, facts) end
  return pane
end

local function drawn(pane)
  local shown = t.decorations(pane)
  t.eq(#shown, 1)
  t.eq(shown[1].key, "model")
  t.eq(shown[1].kind, "status")
  return shown[1]
end

t.case("a Claude model reads as its name and effort in Claude's color", function()
  local otter = agent("claude", { model = "claude-opus-5-5", effort = "xhigh" })
  local status = drawn(otter)
  t.eq(status.text, "opus·XH")
  t.eq(status.color, "#d97757")
end)

t.case("a Codex model is shortened to its name and colored as OpenAI's", function()
  local status = drawn(agent("codex", { model = "gpt-6.2-sol", effort = "high" }))
  t.eq(status.text, "sol·H")
  t.eq(status.color, "#10b981")
end)

t.case("Antigravity's effort is read from its display name", function()
  local status = drawn(agent("agy", { model = "Gemini 4 Neon (High)" }))
  t.eq(status.text, "neon·H")
  t.eq(status.color, "#38bdf8")
end)

t.case("a context note in the name is left out", function()
  local status = drawn(agent("claude", { model = "Opus 5.5 (1M context)", effort = "medium" }))
  t.eq(status.text, "opus·M")
end)

t.case("an unknown model keeps its id without the provider, colored by its harness", function()
  local status = drawn(agent("codex", { model = "acme/Foo-1", effort = "turbo" }))
  t.eq(status.text, "foo-1·turbo")
  t.eq(status.color, "#10b981")
end)

t.case("an unknown model in an unknown harness has no color", function()
  local status = drawn(agent("opencode", { model = "big-pickle" }))
  t.eq(status.text, "big-pickle")
  t.eq(status.color, nil)
end)

t.case("a long id is cut to what the shell draws, keeping the effort", function()
  local status = drawn(agent("opencode", { model = string.rep("x", 60), effort = "low" }))
  t.eq(status.text, string.rep("x", 46) .. "·L")
end)

t.case("a long id is cut between characters", function()
  local id = "example/" .. string.rep("x", 47) .. "é-v2"
  t.eq(drawn(agent("opencode", { model = id })).text, string.rep("x", 47) .. "é")
end)

t.case("a provider named like a model does not name the model", function()
  local status = drawn(agent("opencode", { model = "neon/qwen-3" }))
  t.eq(status.text, "qwen-3")
  t.eq(status.color, nil)
end)

t.case("the status goes when the model does", function()
  local otter = agent("claude", { model = "claude-haiku-5-5", effort = "high" })
  t.eq(drawn(otter).text, "haiku·H")
  t.facts(otter, { model = t.null, effort = t.null })
  t.eq(#t.decorations(otter), 0)
end)

t.case("a family's color comes from the settings", function()
  t.config{ claude_color = "magenta" }
  t.eq(drawn(agent("claude", { model = "fable", effort = "medium" })).color, "magenta")
end)

t.case("a family set to none is drawn without a color", function()
  t.config{ google_color = "none" }
  t.eq(drawn(agent("agy", { model = "Gemini 4 Flash (Low)" })).color, nil)
end)

t.case("a color the daemon refuses is drawn without one and said once", function()
  t.config{ openai_color = "orange" }
  local otter = agent("codex", { model = "gpt-6.2-terra", effort = "high" })
  local status = drawn(otter)
  t.eq(status.text, "terra·H")
  t.eq(status.color, nil)
  t.facts(otter, { effort = "low" })
  t.eq(drawn(otter).text, "terra·L")
  local warned = {}
  for _, line in ipairs(t.logged()) do
    if line.event == "plugin.models.color_refused" then table.insert(warned, line) end
  end
  t.eq(#warned, 1)
end)
