# Glossary

One name per concept; docs and code use these terms. Alphabetical.

- **adapter** - the module translating the Zeno vocabulary to one concrete backend; nothing backend-shaped escapes
  it.
- **agent state** - working / blocked / stuck / waiting / idle / done / crashed / unknown / unreachable, per pane.
  Daemon-detected, except `done`: a finish the daemon holds as `finished_unseen`, which a window paints until it is
  seen; `waiting`: an idle agent whose facts, or whose screen, say what it ended its turn to wait on; `stuck`: an
  agent whose program the daemon measured has stopped reading its input (`unread_input` on the pane's record); `crashed`: a pane whose agent ended with a
  signal or a nonzero exit status Zeno did not cause (`crash` on the pane's record), until an agent starts there or
  somebody types into it; and `unreachable`: a pane whose
  daemon the window cannot reach, which keeps what it read before as `last_state`. A pane is also shown `blocked` while
  its type asks the person something (`asks` on the pane's record), which leaves its agent's own state alone. A wait for `reading` is met by any
  state but `stuck`: a pane whose program reads its input, as a stuck one does again once it recovers.
- **backend** - the daemon system that owns sessions: `zeno-daemon`, Zeno's own since it replaced herdr (MIP-3,
  Fencil: `own-daemon-replacing-herdr`).
- **backend session** - one live connection to one daemon.
- **banner** - a message for the human drawn by Zeno over the panes while Zeno is in front, in the corner
  `[message_banners]` names, with a
  reply field to answer it in place (MIP-9, Fencil: `zeno-own-message-ui`). The operating system's notification is
  only a pointer back to Zeno.
- **bridge** - the subprocess a surface runs to deliver a pane channel; output only.
- **callsign** - the word a pane's daemon drew it when it made it (`otter`), and the name to call it by: drawn in blue
  at the start of its row in the agent list, first on its line in `zeno window`, taken wherever a pane id is, and
  kept through a rename. Unique among one daemon's open panes; `otter@devenv` when two machines both have one. A
  pane reads its own from `ZENO_CALLSIGN`. The code calls it the pane's `word`.
- **canvas** - a pane body that holds one document for the shell to display in a web view. Its daemon owns the
  document and remembers which pane opened it.
- **capability** - one thing Zeno can use from a harness: its state read off its screen, its own report of it,
  a prompt the doorbell can read, hooks that fetch its messages (MIP-5, Fencil: `harness-degrades-by-capability`).
  Zeno checks a capability, never a harness's name.
- **command endpoint** - the unix socket the app answers requests on for every one of its windows, at
  `~/.zeno/state/command-<pid>.sock`. The same schema the shell/core seam carries, arriving from another process -
  which is what the CLI is. A pane reads the path of its own app's from `ZENO_SOCKET`; which window a request is
  about is `--window`, else the window holding the pane's tab, else the window in front.
- **composition** - the Zeno-owned arrangement: which daemons are attached, which tabs the window holds and in
  what order, which of them is on screen, and how each divides between the machines holding panes in it. Not an
  input method's composition, which is a different thing with the same name and lives under `input::` wherever it
  appears in the code.
- **content** - what a pane holds, for as long as it is open: a `shell`, `rows`, `web` (a document or a web page) or
  a `conversation`. Its **pane type** picks it.
- **control plane** - everything except output: events, state, intents, input. Flows through the core.
- **conversation** - a group's thread, members column and message box, drawn in a conversation pane in a tab (Fencil:
  `pane-body`, `conversation-pane-target`, `conversation-replaces-transcript-pane`; MIP-9). It marks messages read for
  the human once they have been on screen, only while it has keyboard focus in the front, focused window and its first
  page of messages has loaded
  (Fencil: `conversation-reading-and-composer-addressing`). What MIP-4 called the transcript, a pane following the
  group's log, is gone.
- **core** - the headless, OS-free view-model: mirror, dispatcher, keymap, attention, config.
- **daemon** - one running backend server instance owning PTYs and sessions, local or remote.
- **data plane** - output only: pane channels, adapter to surface, bypassing the core.
- **decoration** - a keyed badge, subtitle or status a **plugin** puts on a pane, in a tone or a color of its own,
  drawn by the shell in the agent list row and the pane header. On the pane's record; it never changes the pane's **agent state**
  (`contracts.md`, sections 3.2 and 5.8).
- **devenv container** - the repo's Linux container, running sshd and no daemon until a remote test or an attach
  installs this build's; dev sandbox and remote-path test fixture in one.
- **document** - the Markdown, HTML, or image bytes a canvas holds, with a title and, for an image, a media type.
  A canvas write replaces the whole document.
- **doorbell** - a wake typed into the pane an agent runs in, one line and a Return, only into a prompt it has
  just read as empty, and only for a harness whose manifest can read its prompt (MIP-4, Fencil:
  `doorbell-empty-prompt-guard`). The prompt is an idle agent's, or for a post delivered at once a working one's too.
- **focus history** - the panes a window's keyboard has been on, oldest first, with a cursor at the current one:
  `focus_back`, `focus_forward`, `zeno focus --back|--forward` and the mouse's back and forward buttons walk it.
  One per window, at most 50 panes, and not kept across a relaunch. A pane that closed or that another window holds
  is stepped over.
- **frame** - one message on a socket: a four-byte length, then that many bytes (`zeno-frame`).
- **group** - a set of participants and the one log of messages they share (MIP-4, Fencil:
  `messaging-shared-log-and-stale-guard`). Addressing a message decides whom it wakes, never who may read it. Kept on
  the daemon it was made on, its home; another machine with a member holds a replica, named `review@machine` there
  (MIP-4, Fencil: `messaging-across-machines`). The human reads one as its **conversation**. Nothing about groups is
  called a chat or a drawer, and "inbox" is kept for the person's Inbox: a participant's `wake_socket` is the socket it
  is woken on.
- **guard** - the daemon refusing a post while its author has unread messages from others in that group. There is
  no override: read, then post.
- **harness** - the program an agent runs in: Claude Code, Codex, OpenCode. Named by its detection manifest's id
  (`claude`, `codex`).
- **harness directory** - the self-contained directory Zeno loads for one harness, named for its id: its
  `manifest.toml`, optional `adapter.toml`, the hook or plugin files the harness runs, and optional bounded
  install/refresh helpers (Fencil: `harness-catalog`, superseding MIP-5's narrow Rust exception). Zeno's are in
  `<extras>/harnesses/`, a person's in `~/.zeno/harnesses/`. Passive data on load, not compiled Rust per harness
  and not a daemon Lua **plugin**. Older text calls it a harness adapter. `zeno docs adapters` is how to write one.
- **helper** - a pane an agent started for its own work with `pane new --helper`, recorded on the pane as its
  **parent**'s (MIP-7, Fencil: `parent-and-helper-terms`, `helper-hidden-and-quiet-default`). Made hidden and quiet,
  into the hidden tab its parent's helpers share, listed under its parent, brought forward and put away with the others
  (`pane show --helpers-of`), and telling its parent when it blocks, gets stuck or goes idle without reporting. An
  agent started as a peer is not one.
- **hidden** - a pane no window shows, in a tab its daemon holds as hidden. Listed apart, and brought back into a
  tab of its own. Not the same as **off screen**.
- **hold** - which window a tab belongs to. Every tab is held by exactly one window, open or closed, and a window
  lists only the tabs it holds; the record is `~/.zeno/state/<install>/holding/tabs.toml`, which the app keeps.
- **installed adapter** - what runs inside the harness to report to Zeno: its hooks, plugin or statusline, as the
  harness's own install command put them where it reads them, from a harness directory. Zeno never edits a
  harness's files; `zeno harness install` and `refresh` run the harness directory's commands or helpers, and
  `zeno window` says when an installed copy differs from the directory's. Not the backend's **adapter** above.
- **intent** - a requested mutation sent to a daemon (split, close, resize, zoom, input, spawn). Zeno never
  mutates; it requests. A **plugin** sends its own, each with the conditions it must still meet when the daemon
  carries it out, and hears how each try ended as an `intent.ended` **observation** (`contracts.md`, section 4).
- **listener** - a function a **plugin** registers with `zeno.on` to run on one kind of **observation**. It hears
  only subjects its own daemon owns unless it asks for `scope = "all"`.
- **message box** - the field at the foot of a conversation that the human posts from; each window keeps its own draft
  per group.
- **mirror** - the core's disposable cache of daemon structure, bootstrapped from snapshot plus events; never
  authoritative.
- **`@zeno`** - Zeno itself as the author of a message in a group, telling whoever posted what waits on a stalled
  member why it has not answered. Reserved like `@human`; never a participant, never addressed.
- **Needs you** - the queue of everything asking for the human. The code and the CLI call it the asking list
  (`asking`), and ⌘⇧A goes to its first (Fencil: `needs-you-strip`, `needs-you-strip-source`; first named in MIP-9).
- **observation** - an owned copy of one accepted change (a pane's state, a fact, a message posted), queued to the
  daemon's plugins for their **listeners**. Never pane output (`contracts.md`, section 5.2).
- **off screen** - a pane in a tab this window holds and is not showing, or behind a zoom. Ordinary, and one click
  away.
- **package** - a git repository or local directory named under `[packages]` in `config.toml` and managed with
  `zeno pkg`, pinned to a commit SHA and never auto-updated unless opted in. One package may supply any
  combination of `harnesses/`, `plugins/`, and `themes/` (Fencil: `package-fetching-and-pinning`).
- **pane** - a terminal, a canvas, a list of rows or a conversation inside a tab's tree, owned by a daemon.
- **pane channel** - the output stream feeding one surface: the program's own bytes, passed through by the daemon.
- **pane id** - what Zeno calls a pane for good: `p1w3r07bsd`, minted by Zeno rather than borrowed from the
  backend, unique across every attached machine, and never reused. What every message and log means by a pane. A pane
  reads its own from `ZENO_PANE`. The code calls it the pane's name (`zeno_core::names`), from before panes had
  the name below.
- **pane name** - the name somebody gave a pane, or else its **callsign**. Taken wherever a pane id is, after
  callsigns; a given name need not be unique, and one several panes share is refused naming each.
- **pane tree** - the split layout inside one tab; daemon truth.
- **pane type** - a named definition that picks a pane's **content** and may add fields, methods, events and keys.
  `terminal`, `canvas` and `conversation` are built in, and a **plugin** defines others in its `panes/`, such as
  `files.browser` (`pane-types.md`).
- **parent** - the pane a **helper** belongs to, by its id, kept by the helper's daemon until `zeno pane adopt`
  hands the helper to another pane. It may be on another machine, or closed. Called the helper's maker before 0.32.
- **participant** - an agent, or the human as `@human`, known by name to one daemon's messaging, with a place in
  the log of every group it has joined. Another machine's participant is `name@machine` there.
- **plugin** - a unit of standard Lua 5.4 code (built-in or user-supplied) running inside `zeno-daemon` that
  registers **listeners**, **actions**, **timers**, CLI **commands**, and custom API **records** or **events**
  (Fencil: `lua-agent-plugins`). Separate from a **harness directory**.
- **policy** - a group's rules, enforced by the group's home daemon: whom an unaddressed post wakes (`ring`), whom each
  author may address (`allow`), who may change the group (`membership`), whether it is `paused` (holding every wake but
  the human's), and when posts are delivered and who may override that (`delivery`, `may_override`; MIP-4, Fencil:
  `messaging-group-policy-as-data`, `message-delivery-names`).
- **quiet** - a pane that raises nothing for the person: no banner and no ask. Its state still shows. Its daemon
  keeps the flag.
- **region** - the window's record of one machine's part of a Zeno tab: which machine, and which of its panes the
  keyboard was last on there. Where the panes sit is the tab's one tree, which its machines keep (MIP-8, Fencil:
  `spanning-tab-replicated-tree-with-foreign-leaves`); a region's width arranges only a tab whose machines all run a
  daemon too old to keep that tree.
- **revision** - the number of a canvas document's version, starting at 1. The daemon stores it in the document
  file and announces it when the document changes.
- **roster** - every tab the window holds with its panes under it, ordered and labelled by the core, each row saying
  whether the window is showing it. Beside them, the machines - because a machine holding no panes contributes no
  tabs and would otherwise vanish - and, apart, the hidden tabs no window holds. What the view is to the screen,
  this is to the session.
- **seam** - an injected boundary the core is tested and swapped at. Two exist: backend and renderer.
- **seen-ness** - whether anybody has looked at a pane since its agent finished; distinguishes idle from done. A finish
  is seen when its pane holds the keyboard in a window holding the OS's focus, while a blocked or stuck pane is seen
  once it is on screen there. No daemon can see a window, so the window decides it and reports it to the daemon, which
  clears the finish for every window.
- **session name** - what a harness calls an agent's session: what Claude Code's and Codex's `/rename` set and
  `/resume` lists. Kept in step with what the pane is called (its label, set by `pane rename` or `--name`), both
  ways, as far as the harness allows (MIP-5, Fencil: `pane-and-session-name-sync`).
- **shell** - the per-OS native layer: windows, chrome, key capture, surfaces. Owns nothing.
- **stall** - a group held up on a member: a message by somebody else has waited unread for 2 minutes on an agent in a
  pane that is not working. The group's home logs `plugin.stalls.stalled`, then re-wakes the member or has `@zeno`
  tell the posters why, once (MIP-4, Fencil: `messaging-stuck-panes-and-zeno-author`).
- **surface** - one libghostty terminal view rendering one pane channel; disposable.
- **tab** - a named set of panes a window shows together. Zeno's own unit, and the one thing here that is not a
  daemon's: a tab holding panes on one machine is one backend tab and comes back after a daemon restart like
  everything else, and a tab somebody has grouped to hold panes on two is one backend tab on each, both carrying the
  same tab name. `docs/architecture.md`, durability, says what survives what.
- **tab name** - what Zeno calls a tab: `t1w3r07bsd`, from the same registry as a pane name and on the same terms,
  and what every message and every CLI argument means by a tab. Nothing tells a tab which tab it is, so no pane's
  environment carries one - a script reads it out of `zeno window`.
- **theme** - a shareable Zeno TOML file setting terminal `[colors]` and optional `[chrome]` surfaces (`sidebar`,
  `header`, `surface`), selected with `theme = "<name or path>"` in `config.toml`; unset chrome keys still derive
  from terminal colors via `ChromePalette` (Fencil: `chrome-colors`).
- **vocabulary** - the backend contract's nouns and verbs, owned by Zeno; the contract corpus is its executable
  form.
- **wake** - the one-line notice that messages are waiting, sent to a participant once per group until it reads;
  never the message itself. For an agent in a pane it is rung by the doorbell, or, for a harness whose manifest
  names a command and whose hooks reported the session's id, handed to the session by that command
  with nothing typed; for a Claude Code session outside one, it is a line on its wake socket; a session given the
  messaging hooks fetches its own.
- **window** - the unit that holds an ordered list of Zeno tabs and shows one of them, with an arrangement of its
  own under `~/.zeno/state/<install>/windows/`. Two windows are two arrangements rather than two views of one, and a window is
  named after its arrangement (`window-2`), so it is the same window after a quit.
- **window float** - a pane floating over its window, on screen whichever tab the window shows. Its own daemon keeps
  that it floats and over which window; the workstation's daemon keeps where (`architecture.md`, "a pane can float
  over its window").
- **workspace** - what the workstation's daemon keeps about the windows: each window with its tabs in order, the
  tab it shows, its frame and chrome, and the displays the shell last reported. The app and the daemon follow each
  other's changes to it (`architecture.md`, durability). Only the daemon on the machine the windows are on keeps
  one.
