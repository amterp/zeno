# Re-pinning custom link rules

Patch 0005 uses Ghostty's Oniguruma matcher for custom links. When moving `deps/ghostty.pin`,
check both the input code in `Surface.zig` and the underline pass in `renderer/generic.zig`.

- `Config.default` installs the built-in URL matcher and `finalize` honors `link-url`. Verify
  that replacing or clearing custom rules keeps that behavior after cloning and conditional
  config replay.
- Check that OSC 8 wins before the regex scan. The scan must pick the first rule covering the
  pointer. In custom-enabled configurations, the underline pass and pointer events use the same
  logical-line matcher. The renderer calls the upstream `renderCellMap` for an empty rule list.
- Compare the C action layouts with `apprt/action.zig`, including the size assertion on the
  action union. A custom click must go straight to the callback. Ghostty's generic opener can
  otherwise receive the program's matched text.
- Read the upstream thread and ownership comments. Config changes and point lookups enter on
  the main thread. Matching that reads a live screen takes place under the renderer state mutex.
  Drop the Oniguruma region only after copying the captures. Callback payloads last until the
  callback returns. A lookup result belongs to its caller until `ghostty_link_match_free`.

Run the filtered Zig tests from `deps/ghostty`.

```sh
../../tools/zig build test -Demit-macos-app=false '-Dtest-filter=custom link'
```

Run the renderer tests and the GUI contract suite from the Muster checkout. The GUI suite requires
a logged-in session.

```sh
./dev -t
./dev --contract
```
