-- Rows with progress: the one the keyboard is in, one nearly done, one that failed, a helper's,
-- one with none beside them, and two in a colored tab.

local scene = require("lib.scene")

scene.build(function()
  local colored, others = scene.tab("colored", "docs site", {
    { state = "working", progress = 35, name = "Build the site", message = "Rendering pages" },
    { state = "working", progress = 80, name = "Check the links", message = "412 of 515",
      beside = 1, split = "right" },
  })
  scene.done(zeno.tab.color(colored, "blue", { await = true }), "color")
  local _, main = scene.tab("main", "checkout", {
    { state = "working", progress = 64, name = "Fix the cart total", message = "Running tests" },
    { state = "working", progress = 4, name = "Migrate the orders", message = "Copying rows",
      beside = 1, split = "right" },
    { state = "error", progress = 48, name = "Release build", message = "Signing failed",
      beside = 2, split = "down" },
    { state = "idle", name = "Review the cart API", message = "No progress to show",
      beside = 1, split = "down" },
  })
  scene.close_others({ others, main })
  scene.done(zeno.pane.focus(main[1], { await = true }), "focus")
end)
