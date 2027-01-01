# Canvas panes

A canvas shows one Markdown, HTML, or image document in a Zeno pane, or the web page at a URL.
Open one to show a report, diagram, or preview beside the work that produced it. The pane stays
open when its opener closes.

Press `cmd+f` in a canvas to search the page's text. Use `cmd+g` or `cmd+shift+g` to
select the next or previous match. Press Escape to close the Find bar.

Moving a canvas between open Zeno windows keeps its live page, including what you typed
into a form and where you are in the page's navigation history. Closing the window tears down its
web view, so reopening the window reloads the saved document from the top and drops unsaved form
entries and scroll position.

```sh
zeno canvas open report.md --title "Test results"
zeno canvas open http://localhost:5173/
zeno canvas write revised.md --title "Test results"
zeno canvas read --pane otter --json
zeno canvas read --pane otter --output report.md
zeno canvas scroll --pane otter --to bottom
zeno canvas screenshot --pane otter --out page.png
zeno pane close --pane otter
```

`open` prints the new pane's callsign. It splits the calling pane in half to the right. With a
window, a command run outside a Zeno pane uses the focused pane. Use `--left`, `--right`, `--up`,
`--down`, `--tab`, `--floating`, or `--hidden` to place it elsewhere. The keyboard stays where it
was unless you pass `--focus`. A page that focuses a field by itself does not move it either: the field
has the keyboard once somebody goes to the canvas.
Use `--pane` to choose a pane to split. With both `--pane` and `--daemon`, the canvas goes beside that pane and runs on the
named daemon.

`open` and `write` take a file path. Omit it or pass `-` to read stdin. `--kind markdown`,
`--kind html`, or `--kind image` overrides the file extension. Input without a recognized extension
defaults to Markdown. Markdown and HTML use UTF-8. Image input can be PNG, JPEG, GIF, WebP, or SVG.
The document limit is 12 MiB. A title can be up to 256 UTF-8 bytes and contains no control characters.
An argument that starts `http://` or `https://` is a URL rather than a file, and makes a
[URL canvas](#url-canvases); `--url URL` says the same explicitly.

A Markdown canvas is a document, so the lines of a paragraph are joined, unlike in a message. YAML
front matter is not drawn: `key: value` lines between a `---` that is the document's first line
and the next `---`. A block with a blank line outside `|` or `>` text, or with anything indented or
listed under a field that already has a value, is drawn as a section between two rules. `read` still
prints front matter.

Markdown colors fenced code blocks by the language named after the opening fence: `diff` (or
`patch`), `rust`, `swift`, `python`, `js`, `ts`, `go`, `json`, `toml`, `sql`, and `bash` (also
`sh`, `shell` and `zsh`). In a diff, added lines are green, removed lines red, and `@@` hunk
headers blue. The colors come from the terminal theme and stay readable on it. A block in any
other language, or with no language, is drawn as plain text. Highlighting happens when Zeno
builds the page, so it needs no scripts and no network.

`write` replaces the whole document and prints its new revision. Include `--title` to give the
replacement a title. `write` and `read` use the one open canvas that the calling pane opened.
Pass `--pane` with the canvas's callsign when you opened several or are calling from elsewhere.

`read` writes the original document to stdout. Use `--output FILE` to save any kind of document
to a local file. A successful export replaces the destination with a private file containing the
original bytes. For an image, use `--output` or redirect stdout to a file or pipe. `--json` prints the kind, title, and
revision, plus `image_type` for images and [`script_errors`](#script-errors) for HTML. Combine `--output` and `--json` to save the bytes and
print the metadata.

An HTML canvas is an ordinary web page unless `canvas_policy` in `config.toml` says otherwise. It
runs the scripts in its document and loads scripts, stylesheets, fonts and images from the
network, a CDN or a server on `localhost` included. Zeno blocks none of what a web view offers a
page, so `fetch`, WebSockets, WebAssembly and WebGL are available. The page is served from `zeno-canvas://<pane-id>/`, so it has
`localStorage` for as long as it is shown, and a server sees that origin on its requests and can
allow it. A frame in the page may load a web page. Right-click opens the web view's own menu, with
Copy and Inspect Element, and `alert`, `confirm`, `prompt` and file inputs work. Each dialog is a
sheet on the window. One raised within ten seconds of the last being answered has a "Stop dialogs
from this page" checkbox, and ticking it answers the rest of that document's dialogs as dismissed.

A canvas shows one document. A link opens in your browser when you click it, and anything else
that would replace the page is refused: setting `location`, or a form that submits by loading a
new page. A form handled by a script works. Pop-up windows never open, and the camera and
microphone are refused.

Two settings restrict every HTML canvas:

| `canvas_policy` | Scripts | Network | Also |
|---|---|---|---|
| `"unrestricted"` (default) | run | allowed | |
| `"offline"` | run under WebKit's Lockdown Mode | blocked | no WebAssembly, WebGL or WebRTC; no frames, dialogs, file inputs or form submission; Zeno's menu on right-click |
| `"no-scripts"` | off | blocked | as `"offline"` |

Under `"offline"` and `"no-scripts"`, put scripts and styles inline in the document and embed
images as `data:` URIs. `open` and `write` then name a script or stylesheet the document links
from the network: on stderr, or as `note` in the `--json` answer. No note is printed when the
command reaches a daemon with no window open, which does not know the setting.

Markdown and image canvases never run scripts and never load from the network, under every
setting.

Use `--no-sidebar` when opening a canvas to leave it out of the sidebar and its Hidden section.
The omni bar and commands that name the canvas still reach it.

## Script errors

`open` and `write` do not wait for the page to load, so they exit 0 for an HTML document whose
script is broken. After writing one, check with `read --json`:

```sh
zeno canvas write page.html
zeno canvas read --json
```

```json
{"kind": "html", "title": "", "revision": 2, "script_errors": [
  {"kind": "parse", "message": "SyntaxError: Unexpected token '='", "line": 12, "column": 5, "source": ""}
]}
```

`script_errors` has three states:

| `script_errors` | Means |
|---|---|
| `null` | No window has loaded this revision's page yet, or its scripts are off. Ask again in a moment. |
| `[]` | The page loaded and no script has failed so far. |
| a list | What failed, oldest first. |

An error thrown later, by a timer or a click, is added when it happens, so a list can grow
after you read it. Each error has:

- `kind`: `parse` for a script in the document that did not parse and so never ran,
  `exception` for an exception nothing caught, `rejection` for a rejected Promise nothing
  handled, or `load` for a `<script src>` that did not load: a missing file, a network error,
  or a script the canvas's policy blocks. A `load` error's `source` is the script's URL and its
  `line` is 0. A script the page added to itself that does not parse is an `exception` whose
  message starts `SyntaxError`, because the web view reports it the way it reports
  `JSON.parse` failing.
- `message`: the web view's message, cut to 1024 bytes. It is `Script error.`, with `line` 0,
  when the web view withholds the details: for a script loaded from another origin without
  CORS, and for an exception a built-in such as `JSON.parse` throws when called at a script's
  top level rather than inside a function.
- `line` and `column`: where it happened, counted from 1, or 0 when the web view did not say.
- `source`: empty when `line` is a line of the document as you wrote it, and otherwise the URL
  of the script file, cut to 2048 bytes. If the document is a fragment with no `<html>`, `<head>`
  or `<body>`, Zeno puts a head before it on line 1, so `column` is off on that line only.

The list holds the first 20 different errors. When there were more, `"script_errors_truncated":
true` is added. Not listed: an error inside a frame, a stylesheet or image that failed to
load, and anything on a URL canvas, whose page is somebody else's site.

The pane shows the same errors to the person: a red line above the page with the count and
the first message, which they can dismiss and which returns with the next document's errors.

The errors are kept in memory by the daemon that owns the canvas. After a daemon restart
`script_errors` is `null` until a window draws the page again. An error that happens while the
window cannot reach the daemon, as when an SSH connection is down, is shown in the pane and
reaches the list once the daemon is connected again. Reading them requires daemon protocol 1.23
or later.

You can type into an HTML canvas's inputs, textareas and editable regions, but the typing stays in
the open window's web view. Closing the window drops unsaved form entries and scroll position,
`read` returns the document as it was last written, and the next `write` replaces what you typed.

When no window answers, or with `--no-window`, the commands ask the local daemon. From a plain
terminal, `open` puts the canvas in a new tab unless you name a pane to split. `--tab` opens a
new tab even from inside a pane. `--focus` and `--daemon` need a window. Without a window,
`write` and `read` resolve an explicit pane or the one canvas this pane opened on the local daemon.

Canvas commands require daemon protocol 1.17 or later. If a write exits with status 4, read the
canvas to check whether it arrived before sending another.
If a directory sync fails after the daemon replaces the document file, the daemon rereads the
file and publishes the revision it finds. With daemon protocol 1.26 or later, `write` prints
the durability error and exits 4. Older daemons report this as exit 1.

## Screenshots

```sh
zeno canvas screenshot --out page.png
zeno canvas screenshot --pane otter --out page.png --json
zeno canvas screenshot --full-page --out page.png
```

`screenshot` saves a PNG of what a canvas shows: the visible part of the page, at the display's
pixel scale, so a 400 by 300 point canvas on a Retina display gives an 800 by 600 picture. It
works for every kind of canvas, a URL canvas included. Without `--pane` it pictures the one canvas
the calling pane opened, as `write` and `read` do. `--out FILE` is required, and a successful
screenshot replaces that file with a private one. Text output prints nothing; `--json` prints
`out`, `width_px`, `height_px` and `size_bytes`.

`--full-page` saves the whole page instead, however much of it is out of view, and leaves the page
where it was. A header that stays put as the page scrolls appears once. An image or section that
the page loads only when scrolled to may be missing, and a list that scrolls inside the page shows
only its part in view. A page of more than 64 million pixels is refused with its size: at 800 points
wide on a Retina display, that is one 20,000 points long. Scroll such a page and picture it a view at
a time.

The window that draws the canvas takes the picture from its web view, so it needs no Screen
Recording permission and works while Zeno is behind other windows. It does need a window: the
canvas must be shown, in a tab some window has open, and with no window the command exits saying
`canvas screenshot needs a window`. A hidden canvas, or one in a tab no window shows, is refused
until `zeno pane show` brings it back.

The window sends the PNG back with its answer, and `zeno` writes the file on the machine where
the command runs. From an SSH pane, the file lands on that machine, with nothing to copy back.

A screenshot is refused when the pane is not a canvas, when the canvas is still loading or could
not show its page, and when the window sends no picture within 10 seconds. A picture over 15 MiB
is refused rather than written.

## Scrolling

```sh
zeno canvas scroll --to bottom
zeno canvas scroll --to 1200
zeno canvas scroll --pane otter --to '#results'
zeno canvas scroll --by 1
zeno canvas scroll --by -0.5
```

`scroll` moves the page of any kind of canvas, a URL canvas included, and prints where it is then,
such as `1200 of 5020 px`. Without `--pane` it scrolls the one canvas the calling pane opened. Give
one of these:

- `--to top` or `--to bottom`
- `--to` with a number, a distance from the top in CSS pixels
- `--to` with a CSS selector, which puts the first element it matches at the top of the view
- `--by` with a number of views to move down, or up when negative; fractions work

The page moves at once, with no animation, and stops at its ends. `--json` prints `y_css_px`, where
the view starts; `height_css_px`, the page's height; and `visible_css_px`, how much of it shows at
once. A selector that matches nothing is refused, and nothing moves. A list that scrolls inside the
page is scrolled only by a selector that names something in it, and the numbers printed are the
page's own.

As for a screenshot, a window must show the canvas. With none, the command exits saying `canvas
scroll needs a window`.

## Sending events to HTML canvases

```sh
zeno canvas emit line --pane sage --data '{"text":"Build finished."}'
zeno canvas emit finished
```

Use `--pane` with the canvas's callsign or ID, or omit it to target the one canvas this pane
opened. `--data` takes a JSON value of up to 64 KiB and defaults to `null`. Use a name of 1 to
128 UTF-8 bytes. Both the app and the canvas's daemon must support protocol 1.26 canvas events.
The command refuses closed panes and panes without HTML documents.

A successful command means an attached app accepted the event. The event leaves the document
and its revision as they were. The app delivers it only to a page with `window.zeno`, under
`canvas_policy = "unrestricted"`. If no app can accept the event, the command reports a refusal.
If you ask without a window, the command resolves the canvas on the local daemon.

## URL canvases

A URL canvas shows the page at an `http://` or `https://` URL: a dev server's preview, a
dashboard, a pull request. The document it keeps is the URL, so the page comes back after a
restart, and `read` prints the URL.

```sh
zeno canvas open http://localhost:5173/ --title "Preview"
zeno canvas write https://example.com/docs      # go somewhere else
zeno canvas reload
zeno canvas back --pane otter
zeno canvas forward --pane otter
```

The URL is checked as `zeno open` checks one: `http` or `https`, at most 8192 bytes, and no
user name or password in it. `reload`, `back` and `forward` step the one URL canvas the calling
pane opened, or the one `--pane` names, and are refused for any other pane. All of these need a
window, since the window holds the settings that decide whether a URL may load. A plugin does the
same with `kind = "url"` and `zeno.canvas.reload`, `back` and `forward` (`zeno docs plugins`).

A strip above the page has Back, Forward, Reload (Stop while the page loads), the address, and
Open in Browser. Links load in the canvas. A link that asks for a new tab or window loads in the
canvas too, because a canvas has neither, and Cmd-click opens a link in your browser. A link of
any other scheme, `mailto:` included, opens nothing. Typing an
address and pressing Return goes there without changing the stored URL, so `read` still prints
what was last written; Esc puts the address back. Four actions drive the strip from the keyboard,
the Pane menu and the omni bar, and act only while a URL canvas has the keyboard. A program
can run the last three on a URL canvas it names, and `canvas_focus_url` only on the canvas that
already has the keyboard:

| Action | Default chord | Does |
|---|---|---|
| `canvas_focus_url` | `cmd+l` | puts the keyboard in the address field |
| `canvas_reload` | none | reloads the page, or stops it while it loads |
| `canvas_back` | none | goes back one page |
| `canvas_forward` | none | goes forward one page |

A pane's title is the `--title` it was given. Without one it is the page's own title, and the
URL's host until the page has one.

A URL canvas is a page beside a terminal, not a browser. It has no bookmarks, history list,
password manager, extensions or tabs, and it downloads nothing: a download, or a file the web
view cannot draw, is refused with a line under the strip that offers Open in Browser, and the
page's right-click menu has no download items. A certificate error fails the load, and nothing
offers to continue past it. An `alert`, `confirm` or `prompt` from the page is a sheet on the
window that starts with the site's host, and repeated ones can be stopped as an HTML canvas's
can, until the page goes to another document.

**What the page gets.** A URL canvas's page is somebody else's site, so it gets none of what
Zeno gives a document an agent wrote: no `window.zeno`, no `zeno-canvas://` origin, and
none of Zeno's colors or fonts. It cannot post a message or run a plugin's action.

**Website data.** URL canvases keep cookies, local storage and caches, so a site you signed in
to stays signed in. Every URL canvas of one Zeno install shares one store, and no other canvas
kind reads it. WebKit keeps the store under `~/Library/WebKit/dev.amterp.zeno/WebsiteDataStore/`,
in a directory named by an identifier derived from the install's home, so a second install with
its own `ZENO_HOME` has a store of its own. Clear Website Data, in the right-click menu of a
URL canvas's header and of its row in the agent list, removes all of it for every site and
reloads the open URL canvases. Deleting that directory while Zeno is not running does the
same.

**Settings.** A URL canvas loads only under `canvas_policy = "unrestricted"`. Under `"offline"` or
`"no-scripts"`, `open` and `write` refuse a URL, and a URL canvas already open shows a page saying
which setting refused it. `open_urls = "deny"` refuses new URL documents from `open` and `write`, and
from plugins and the public API on daemons speaking protocol 1.25 or later. Existing URL canvases can
still navigate under `canvas_policy = "unrestricted"`.

**A page on an SSH machine.** For a URL canvas whose pane is on an SSH machine, `localhost`,
`127.0.0.1` and `[::1]` mean that machine. Zeno forwards the port to the Mac and loads the
page through the forward, with "Forwarding localhost:5173…" under the strip while it is made.
The address field keeps showing the address you gave. The forward lasts until the canvas closes,
shows a page from anywhere else, or is kept from showing URLs by `canvas_policy`. When a forward
cannot be made, the line under the strip says why and Reload tries again. Only the page's own
address, and addresses it navigates to, are forwarded: a page that fetches from a second port on
that machine does not reach it, and `zeno forward` is how to forward that port yourself. A form
posted to a loopback address whose forward is not made yet is sent, with its body, once the
forward is.

**A page on another machine than its canvas.** `--machine NAME`, on `open` and `write`, says which
machine `localhost` means, by its name in `zeno window`: `zeno canvas open http://localhost:5173
--machine devenv` shows in a canvas on the Mac what a server on `devenv` serves, and `--machine
local` the other way around. Zeno keeps it with the URL, and `zeno canvas read --json` prints it as
`machine`. Addresses that are not loopback load as they always do. There `localhost` is IPv4, so
write `[::1]` for a server that listens on IPv6 alone. A plugin passes the same as `daemon`, the
identity that a file carries.

A `localhost` link you open in your browser, from a canvas of any kind on an SSH machine, is
forwarded too (`zeno docs ssh`). Its port stays reachable until the canvas closes, whatever the
canvas shows next.

## `window.zeno`: a page that reaches Zeno

An HTML canvas shown under `canvas_policy = "unrestricted"` has a `window.zeno` object, defined
before the page's own scripts run. A page uses it to tell the agent that opened it what the person
did there, run a plugin's action, or listen for events. The bridge is exclusive to HTML documents
shown under that policy.

```js
window.zeno.info
// { pane: "p1w3r07bsd", callsign: "sage", opener: "otter", title: "Review", revision: 3 }

const { group, seq } = await window.zeno.post("Approved as written.");
const { text, json } = await window.zeno.action("review.apply", { args: { choice: "ship" } });
const stop = window.zeno.on("line", data => {
  document.querySelector("pre").append(data.text + "\n");
});
```

`info` says which canvas the page is, and is frozen. `opener` is the callsign of the pane that
opened the canvas: `null` when no pane did, and that pane's id once it has closed. `title` and
`revision` are the document's when the page loaded.

`post(body, { group, delivery })` posts a message as the canvas. `body` is a string of up to
1 MiB.

- Without `group`, the post is addressed to the pane that opened the canvas, in a group that holds
  only that pane, which Zeno makes when there is none. It wakes that pane's agent at once.
  `delivery: "when_idle"` waits until the agent is idle.
- With `group`, the post goes to that group unaddressed. The group must be one the opening pane
  is in, kept on the opening pane's machine. It is delivered as the group's policy says, unless
  `delivery` is `"now"` or `"when_idle"`, and a policy that makes posts wait refuses `"now"`. It
  wakes whoever the group's policy wakes for an unaddressed post. When that includes you, the
  post raises a banner, and a reply typed there goes to the group.

The Promise resolves with the group's name and the post's number in it. The post's author is the
canvas and never `@human`: `zeno msg read` shows it as `sage (canvas)`, and `--json` gives the
post `"author_kind": "canvas"`. A canvas is a member of no group and reads nothing, so an agent
answers a page by writing the canvas (`zeno docs msg`).

`action(id, { pane, args })` runs a plugin's action. It never runs one of Zeno's own, so an id
that starts `core.` is refused.

- `args` is an object holding the action's arguments, of up to 64 KiB as JSON.
- `pane` is the pane to act on, by id, callsign or name. It must be open on the canvas's machine
  or the machine where its opener is still open. Left out, the action acts on the pane that
  opened the canvas. The daemon holding the target runs the action.
- The handler's `ctx.caller` is `canvas`, and `ctx.caller_pane` is the canvas.
- A question the handler asks with `ui.pick`, `ui.input` or `ui.confirm` is drawn over the window,
  as for an action run from the omni bar. The Promise stays pending until the action ends, whether the
  question was answered or dismissed.

The Promise resolves with `text`, what the action printed, and `json`, the data its handler
returned, or `null`.

`on(event, handler)` calls `handler(data)` for each matching event from `zeno canvas emit` or
`zeno.canvas.emit`. Call the returned function to unsubscribe. A listener that throws or returns a
rejected Promise is reported in the canvas's script errors. Other listeners still run.

Register listeners in the page's startup scripts. The app can queue up to 32 events while a view
loads the addressed revision and delivers them after the load. Events addressed to a previous
revision are discarded when a write replaces it. A page with no listening view or handler at
delivery time misses the event. An emit immediately after opening a canvas can arrive before
the app has created its view. Reconnecting and reloading never replay events.

Each canvas shares a burst of 40 calls across `post` and `action`, with room for 20 more calls per
second. Zeno rejects calls over the limit before posting a message or running an action.

A call Zeno refuses rejects its Promise with an `Error` whose `message` says why:

| `message` | When |
|---|---|
| `canvas has no opening pane` | no pane opened the canvas, as when `open` ran in a plain terminal |
| `opening pane <id> is closed` | Zeno can no longer find the pane that opened this canvas |
| `opening pane <name> is a canvas, which reads no messages` | a program opened the canvas for another canvas |
| `<group> is not a group <opener> is in` | `post` named a group the opening pane is not in, or one that does not exist |
| `<group> is kept on <machine>, where a canvas cannot post for this opener` | the group is kept away from the opening pane's machine |
| `<group> delivers its posts once idle, and does not let a canvas deliver one at once; leave delivery out` | `post` asked for `"now"` in a group whose policy makes posts wait |
| `the message is <n> bytes, over the 1048576 a message may be` | `post` with a longer body |
| `<id> is one of Zeno's own actions, and a canvas runs plugin actions only` | `action` with a `core.` id |
| `no plugin action called <id> on <machine>` | the daemon running the action has no plugin that registered that id |
| `the action's arguments are <n> bytes, over the 65536 a canvas may pass` | `action` with larger `args` |
| `no pane called <name>` | `action` named a pane that is not open |
| `pane <name> is on <machine>, outside this canvas's reach` | both the canvas and its opener are on other machines |
| `canvas bridge rate limit exceeded. Try again later.` | the canvas has used its current allowance for `post` and `action` |
| `this document is no longer the canvas's page` | the call came from a document a later `write` is replacing |

An action that fails rejects with the action's own error.

Every script the page runs can call `window.zeno`, one loaded from another site included, and
so can a frame at the page's own origin, through `parent.zeno`. A frame showing another site
cannot. Whoever wrote those scripts can therefore post to the opening pane's agent as the canvas
and run any plugin's action. Show a document you do not trust under `canvas_policy = "offline"`,
where the page has no `window.zeno`.
