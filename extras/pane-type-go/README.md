# A file browser in Go

A pane type whose code is a program, as `zeno docs pane-programs` describes. It does what the
browser that Zeno ships (`plugins/files/panes/browser.lua`) does, and uses nothing but Go's standard
library. Start from it to write a type of your own in Go.

To try it, build it beside your `init.lua` and open a pane of its type:

```sh
go build -o ~/.zeno/pane-type-go .
mkdir -p ~/.zeno/panes
cp browser.toml ~/.zeno/panes/
zeno pane new --type user.browser
```

It reads directories through Zeno, so it browses any machine that Zeno is attached to. When a directory is
slow it says at once that the list is loading, goes on reading what Zeno tells it, and drops the
answers that the person no longer waits for. To see a file, it opens a pane of Zeno's own type `files.viewer`.

Zeno's daemon tests hold this browser, the one in Lua and one in Rust to the same recording
(`corpus/conformance/pane-program-browser.json`), where Go is installed.
