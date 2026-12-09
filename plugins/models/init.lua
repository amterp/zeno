-- Draws an agent's model and effort as a status, `opus·XH`, which the agent list puts under the
-- context bar and the header beside the state. The color says the model's family.

local KEY = "model"
-- The longest status the shell draws.
local LONGEST = 48

local EFFORTS = {
  minimal = "min", min = "min", low = "L", medium = "M", med = "M", high = "H",
  xhigh = "XH", extra_high = "XH", ["extra high"] = "XH", max = "Max",
}

-- Each family's model names, matched as whole words in the model's id or display name.
local FAMILIES = {
  { family = "claude", names = { "fable", "opus", "sonnet", "haiku" } },
  { family = "openai", names = { "astra", "sol", "terra", "luna" } },
  { family = "google", names = { "neon", "carbon", "hydrogen", "argon", "flash" } },
}

-- The family a model's own name did not give, from the harness running it.
local HARNESS_FAMILIES = { claude = "claude", codex = "openai", agy = "google", gemini = "google" }

local function known(lower)
  for _, entry in ipairs(FAMILIES) do
    for _, name in ipairs(entry.names) do
      if lower:find("%f[%w]" .. name .. "%f[%W]") then return name, entry.family end
    end
  end
end

-- The first `chars` characters of `text`, cut between characters rather than inside one.
local function cut(text, chars)
  local stop = utf8.offset(text, chars + 1)
  return stop and text:sub(1, stop - 1) or text
end

-- The model and effort as the status says them, and the model's family, or nil for no model.
local function describe(model, effort, harness)
  if type(model) ~= "string" or model == "" then return nil end
  local clean = model:gsub("%s*%([^)]*context[^)]*%)", ""):gsub("^%s+", ""):gsub("%s+$", "")
  -- Antigravity puts the effort in the display name, as "Gemini 4 Neon (High)".
  if type(effort) ~= "string" or effort == "" then
    local base, said = clean:match("^(.-)%s*%(([^)]+)%)%s*$")
    if base and EFFORTS[said:lower()] then
      clean, effort = base, said
    end
  end
  -- A provider's name, as OpenCode's `neon/qwen-3`, says nothing about the model.
  local lower = clean:lower():gsub("^[^/]+/", "")
  local name, family = known(lower)
  name = name or lower
  family = family or HARNESS_FAMILIES[harness]
  if type(effort) ~= "string" or effort == "" then
    return cut(name, LONGEST), family
  end
  local short = cut(EFFORTS[effort:lower()] or effort, 8)
  local room = LONGEST - 1 - (utf8.len(short) or #short)
  return cut(name, room) .. "·" .. short, family
end

-- A configured color the daemon refused, logged once each, so a typo is said once.
local refused = {}

local function decorate(pane)
  local text, family = describe(pane.facts.model, pane.facts.effort, pane.harness)
  if not text then
    pane:undecorate(KEY)
    return
  end
  local color = family and pane:config()[family .. "_color"] or nil
  if color == "none" or color == "" then color = nil end
  local spec = { kind = "status", text = text, color = color }
  local ok = pcall(pane.decorate, pane, KEY, spec)
  if not ok and color then
    if not refused[color] then
      refused[color] = true
      muster.log.warn("color_refused", {
        color = color, setting = family .. "_color",
        why = "Models in this family are drawn without a color until it is fixed. Set "
          .. "[plugins.models] " .. family .. "_color to red, green, yellow, blue, magenta, "
          .. "cyan, #rrggbb or none.",
      })
    end
    spec.color = nil
    ok = pcall(pane.decorate, pane, KEY, spec)
  end
  if not ok then pane:undecorate(KEY) end
end

muster.watch_panes(
  { "pane.facts", "pane.session", "pane.harness", "pane.moved" }, { owned = true }, decorate)
