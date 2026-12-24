# The UI map

A zoomable board of the states Zeno's UI can be in and the strings it shows. A person walks through it in a
browser, draws on any part of it and writes notes, and an agent reads the notes with their pictures.

The map describes Zeno as of one commit, recorded in `as-of.json`. Nobody keeps it current between uses: its
screens are left out of the normal test build, and no check compares it with the code. When somebody wants to
look at the UI again, an agent brings it up to date first ([UPDATING.md](UPDATING.md)).

    tools/ui-map/ui-map render      draw every screen into target/ui-map (minutes)
    tools/ui-map/ui-map serve       show the board at http://localhost:5757/
    tools/ui-map/ui-map notes       print the notes waiting for an answer
    tools/ui-map/ui-map --help      the rest

Notes are kept in `~/.local/share/zeno-ui-map`, outside the checkout. "Hand over notes" on the page adds a line
to `sent.log` there, which wakes an agent that watches it:

    zeno watch add --cmd 'tail -n0 -F ~/.local/share/zeno-ui-map/sent.log' --on-line

Two kinds of item sit on the board: **screens** are pictures of Zeno's real views, staged by the Swift files in
`Tests/ZenoMacTests/UIMap/`, and **copy** is strings listed in `copy/*.json`. Both are placed by `area`, then
`group`.

Each stamp keeps a hash of every picture and string, so the next one can mark what an update made new or changed.
The page tags those, and "Only the N new or changed" shows them alone. A "good" from before the change no longer
counts.

## Areas

| id | Holds |
|---|---|
| `window` | whole windows: layouts, sidebar shown or hidden, narrow, light, empty, quick terminal, floating panes |
| `sidebar` | agent list rows in every state, tabs, machines, helpers, hidden section, the needs-you strip |
| `panes` | pane headers, borders, colors, zoom, drag targets, copy mode, find bar, link hover, crashed and unreachable panes |
| `canvas` | Markdown, HTML, image and URL canvases, the address strip, script errors, load failures |
| `attention` | message banners, native notifications, overlay cards from plugins, problems and notices |
| `messaging` | group conversations, one-to-one conversations, the message box, answers |
| `palettes` | omni bar, pickers, plugin questions, the shortcuts panel |
| `dialogs` | confirmations, rename, custom color, quit, restart, upgrade |
| `setup` | first launch, the setup sheet, permissions, the built-in tour |
| `menus` | the menu bar and every right-click menu |
| `config` | what Zeno says about a mistake in `config.toml` |
| `agents` | what Zeno says to agents: wakes, nudges, session-start text, notices typed into a pane |
| `cli` | what `zeno` prints to a person: help, results, refusals |

## Copy files

`tools/ui-map/copy/<area>.json` is an array of:

```json
{
  "id": "dialogs.close-pane.title",
  "group": "Closing a pane",
  "kind": "title",
  "text": "Close {callsign}?",
  "when": "You press cmd+w on a pane whose agent is working.",
  "source": "Sources/ZenoMac/CloseQuestion.swift:18"
}
```

- `id` is unique across all files, starts with the area, and says what the string is, so that a note
  on it survives the string being reworded.
- `kind` is one of `title`, `body`, `button`, `label`, `state`, `placeholder`, `tooltip`, `menu`,
  `notification`, `error`, `hint`, `agent-message`, `cli`.
- `text` is what a person reads, exactly as the code spells it, with each interpolated value as
  `{name}`. When one string has variants (singular and plural, one per state), list each as its own
  entry, unless they differ only in the value.
- `when` is one plain sentence saying what makes it appear. Write it for someone using Zeno, not for
  someone reading its code. No em dashes.
- `source` is the file and line the string is written on. `ui-map check` compares the two.
- `"assembled": true` marks a string the code builds from pieces too small for that check to find.
