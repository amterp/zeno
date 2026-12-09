# Canvas panes

A canvas shows one Markdown, HTML, or image document in a Muster pane. Open one to show a report,
diagram, or preview beside the work that produced it. The pane stays open when its opener closes.

```sh
muster canvas open report.md --title "Test results"
muster canvas write revised.md --title "Test results"
muster canvas read --pane otter --json
muster canvas read --pane otter --output report.md
muster pane close --pane otter
```

`open` prints the new pane's callsign. It splits the calling pane in half to the right. With a
window, a command run outside a Muster pane uses the focused pane. Use `--left`, `--right`, `--up`,
`--down`, `--tab`, `--floating`, or `--hidden` to place it elsewhere. The keyboard stays where it
was unless you pass `--focus`.
Use `--pane` to choose a pane to split. With both `--pane` and `--daemon`, the canvas goes beside that pane and runs on the
named daemon.

`open` and `write` take a file path. Omit it or pass `-` to read stdin. `--kind markdown`,
`--kind html`, or `--kind image` overrides the file extension. Input without a recognized extension
defaults to Markdown. Markdown and HTML use UTF-8. Image input can be PNG, JPEG, GIF, WebP, or SVG.
The document limit is 4 MiB. A title can be up to 256 UTF-8 bytes and contains no control characters.

Markdown colors fenced code blocks by the language named after the opening fence: `diff` (or
`patch`), `rust`, `swift`, `python`, `js`, `ts`, `go`, `json`, `toml`, `sql`, and `bash` (also
`sh`, `shell` and `zsh`). In a diff, added lines are green, removed lines red, and `@@` hunk
headers blue. The colors come from the terminal theme and stay readable on it. A block in any
other language, or with no language, is drawn as plain text. Highlighting happens when Muster
builds the page, so it needs no scripts and no network.

`write` replaces the whole document and prints its new revision. Include `--title` to give the
replacement a title. `write` and `read` use the one open canvas that the calling pane opened.
Pass `--pane` with the canvas's callsign when you opened several or are calling from elsewhere.

`read` writes the original document to stdout. Use `--output FILE` to save any kind of document
to a local file. A successful export replaces the destination with a private file containing the
original bytes. For an image, use `--output` or redirect stdout to a file or pipe. `--json` prints the kind, title, and
revision, plus `image_type` for images. Combine `--output` and `--json` to save the bytes and
print the metadata.

An HTML canvas runs the scripts in its document, so a page can sort a table, switch tabs or
redraw a chart. Scripts run under WebKit's Lockdown Mode, which has no WebAssembly, WebGL or
WebRTC, so a library that needs one of them does not work. A canvas loads nothing from the
network: a script, stylesheet, font or image at an `http:` or `https:` URL is blocked, and `open`
and `write` print a note on stderr naming a script or stylesheet the document links that way. Put
scripts and styles inline in the document, and embed images as `data:` URIs. Frames and pop-up
windows never open. Set `canvas_scripts = false` in `config.toml` to turn scripts off in every
HTML canvas. Markdown and image canvases never run scripts.

You can type into an HTML canvas's inputs, textareas and editable regions, but the typing stays
in the window. `read` returns the document as it was last written, and the next `write` replaces
what you typed. A form in the page cannot be submitted.

When no window answers, or with `--no-window`, the commands ask the local daemon. From a plain
terminal, `open` puts the canvas in a new tab unless you name a pane to split. `--tab` opens a
new tab even from inside a pane. `--focus` and `--daemon` need a window. Without a window,
`write` and `read` resolve an explicit pane or the one canvas this pane opened on the local daemon.

Canvas commands require daemon protocol 1.17 or later. If a write exits with status 4, read the
canvas to check whether it arrived before sending another.
If a directory sync fails after the daemon replaces the document file, `write` exits 1 and
prints the daemon's durability message. The daemon rereads the file and publishes the revision
it finds. Read the canvas before sending another write.
