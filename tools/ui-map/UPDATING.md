# Bringing the UI map up to date

Work in a worktree at the newest `main`, or on the branch whose UI the map should show.

1. Run `tools/ui-map/ui-map changes`. It lists the files changed since the commit in `as-of.json`, with the
   screens and the number of strings that come from each, then the changed files beside those, then the commits.
2. Read the diff of each listed file. Look for a state, message, menu item or dialog that is new, reworded or gone.
   The release notes in `packaging/release-notes/` name most new features.
3. Update the strings in `copy/<area>.json`, in the format [README.md](README.md) gives. `ui-map check` finds
   entries whose words have left their source file, and screens that name a file that is gone. It finds neither a
   small rewording nor a new string.
4. Run `ui-map render`. The screens fall behind the views they draw, so expect compile errors: fix them, then add
   the new states and delete the ones Zeno no longer has. `--only sidebar,dialogs.quit` draws only the ids that
   start with one of those prefixes.
5. Look at every picture you added or whose view changed, dark and light.
6. Commit the screens and strings, then run a full `ui-map render` and `ui-map stamp`. The stamp records your
   branch's newest commit as the one the map describes, and marks each screen and string that is new or changed
   since the last stamp. It refuses if a file the pictures come from changed after that render or is not
   committed. Commit `as-of.json` on its own.
7. To correct something afterward, repeat step 6 with `ui-map stamp --again`, which adds to the marks. A plain
   `stamp` would mark only the correction.
   Six screens can differ between two renders of the same code, and may be marked for that alone:
   `canvas.diff`, `dialogs.custom-color`, `dialogs.custom-color-refused`, `dialogs.page-prompt`,
   `dialogs.rename-pane` and `sidebar.tooltip-stuck`.
8. Run `ui-map serve` and tell the person it is ready. "Only the N new or changed" on the page takes them through
   what the update changed.

The stamped commit has to reach `main` with the hash it has now. If a rebase or a squash gives it another, run
`ui-map stamp` again: it names the new commit and keeps the marks, adding to them what else changed.

When many areas changed, one agent per area can work in a worktree of its own. Notes already on the map stay with a
screen or string by its id, so keep an id when its screen is only redrawn.

## Staging a screen

- **Draw Zeno's own view** with the state the core would send, and never an imitation of it. A test in
  `Tests/ZenoMacTests/` already stands up nearly every view. `MapScene.busy` and `.quiet` fill a window, and
  `MapStage` pictures a window, a view, a panel, a sheet or a menu without showing it.
- **Leave `Sources/` alone**, except to widen access where a view cannot be reached otherwise.
- **Frame the picture on its subject**: a row with a little around it, or a dialog over a dimmed window. Draw a
  screen for each variant that deserves its own comment, and one combined screen where comparing them is the point.
- **Include the states people rarely see**: failures, empty lists, long names, crowded rows, gestures half done.
- `title` names the state. `when` says what a person does or what happens to see it, in one or two plain sentences.
  `sources` names the files the view comes from, which is what `ui-map changes` goes by.
- Names in the pictures are made up: the project is `atlas`, the home `/Users/me`, the agents otter and heron.
- Some screens repeat a little of Zeno in Swift and can drift from it: `UIMapOverlayPlacer.swift` follows the
  core's card placement in `layout.rs`, `UIMapTerminal.swift` paints terminal text, `UIMapTour.swift` splits the
  tour's Markdown, and `UIMapTourTerminal.swift` writes out what the tour's demo agent prints (`demo.lua`).
