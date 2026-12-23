-- A card with a ring, on each kind of place the tour rings: the header of the pane with the
-- keyboard, the title bar over that pane, another pane's header, a row, a tab and a whole pane.

local scene = require("lib.scene")

local shown = { place = 1 }

local function places()
  local lead, other = shown.panes[1], shown.panes[2]
  local daemon = zeno.pane(lead).source.daemon
  return {
    { "The focused pane's header", { role = "pane.header", daemon = daemon, pane = lead } },
    { "The title bar", { role = "window.chrome" } },
    { "Another pane's header", { role = "pane.header", daemon = daemon, pane = other } },
    { "A row in the agent list", { role = "sidebar.row", daemon = daemon, pane = other } },
    { "A tab", { role = "tab", tab = shown.tab } },
    { "A pane's whole body", { role = "pane.body", daemon = daemon, pane = lead } },
  }
end

local function show()
  local all = places()
  local title, at = table.unpack(all[shown.place])
  local id, why = ui.overlay("sample", {
    tab = shown.tab,
    at = at,
    emphasis = "ring",
    card = {
      title = title,
      body = { markdown = "Place " .. shown.place .. " of " .. #all
        .. ". Flip the halo from the panel at the bottom right." },
      actions = { { id = "back", label = "Back" }, { id = "next", label = "Next place" } },
    },
  })
  if not id then error(why) end
end

local function step(by)
  shown.place = (shown.place - 1 + by) % #places() + 1
  show()
end

scene.build(function()
  shown.tab, shown.panes = scene.tab("main", "checkout", {
    { state = "working", name = "Fix the cart total", message = "Running the checkout tests" },
    { state = "blocked", name = "Review the cart API", message = "May I run the migration?",
      beside = 1, split = "right" },
    { state = "done", name = "Release notes", message = "Drafted 3 entries",
      beside = 2, split = "down" },
  })
  scene.close_others({ shown.panes })
  scene.done(zeno.pane.focus(shown.panes[1], { await = true }), "focus")
  show()
end)

zeno.action("next", { title = "Show the next place" }, function() step(1) end)

zeno.on("ui.feedback", function(e)
  if e.key ~= "sample" then return end
  if e.signal == "button" then
    step(e.button == "next" and 1 or -1)
  elseif e.signal == "dismissed" then
    step(1)
  end
end)
