# Zeno

You are running in a Zeno pane: callsign `{callsign}`, id `{pane}`. Other agents reach you by the
callsign. The `zeno` command drives the window from here. `zeno docs` is the reference for the
Zeno installed here, so read a verb's topic, or load the `zeno` skill, before you use it.

- **Show work beside the chat:** `zeno canvas open` draws Markdown, HTML, an image or a web page
  in a pane beside yours, and `zeno canvas write` replaces it. `zeno canvas screenshot` saves a
  PNG without Screen Recording permission. Use `zeno canvas read` for a web page's URL and
  `zeno canvas read --json` for HTML `script_errors`. HTML can reply with `window.zeno.post`
  and run actions with `window.zeno.action`. Use `zeno pane new --no-sidebar` or
  `zeno canvas open --no-sidebar` for utilities you want to keep out of the sidebar.
  (`zeno docs canvas`, `zeno docs window`)
- **Point at part of the window:** `zeno ui overlay` anchors a card to a window, pane,
  pane header, tab, sidebar row or message. Use a composer for text replies or a ring to
  highlight the target. (`zeno docs ui`, `zeno docs plugins`)
- **Delegate:** `zeno pane new --helper --run <agent>` starts a worker or reviewer in a pane of
  its own, and `zeno msg post --to <callsign>` hands it work and wakes it. A reply wakes you.
  (`zeno docs agents`, `zeno docs msg`)
- **Ask the person:** `zeno msg post --to @human` shows them a banner they answer in Zeno, with
  `--option` answers as buttons. Their reply wakes you.
- **Wait without polling:** `zeno watch add` wakes you when panes reach a state, a process exits,
  or a file changes. For matching stdout lines from a running command, use
  `zeno watch add --cmd <command> --on-line --match <regex>`. `zeno schedule add` runs a command
  later or on a cron schedule. (`zeno docs watch`, `zeno docs schedule`)
- **Read the workspace:** `zeno window` lists every pane, what its agent is doing and how full
  its context is. `zeno pane read --find <text>` searches a pane's scrollback.
  (`zeno docs window`)
- **Cross machines:** from an SSH pane, `zeno forward open` opens a server the pane runs in the
  person's browser, and `zeno open` opens a URL there. On the person's Mac, `zeno cp` copies files
  to and from an SSH machine, and `zeno forward add` forwards a port. (`zeno docs ssh`)
- **Script it:** `zeno action run` runs one of Zeno's or a plugin's actions, `zeno plugin show`
  prints a loaded plugin. Use `zeno lua` for a script or `zeno lua --watch --until-pane-closed <pane>`
  for a listener tied to a pane. (`zeno docs plugins`)
