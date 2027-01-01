# Reading a window

`zeno window` answers what a window is showing at one moment: its daemons, its tabs, its
panes, and what the agent in each pane is doing. An agent has no eyes, so this is how it finds
out what it did.

    tab 1  t1w3r07bsd  ~/src/zeno  on screen
      ▸ 1  prairie     unknown   2h  zeno
        2  maple       working  12m  🤖 A · reading AGENTS.md  64% context  2 sub-agents  1 helper
             otter     working   5m  🤖 A1 · running the tests  (hidden, quiet)
    tab 2  t1w3r0h4kp  the build  color=blue
        3  cobalt      blocked  40m  🤖 B  color=#a42e80  (off screen)
        4  lantern     waiting   8m  🤖 C · on the full gate  31% context  (off screen)

    hidden
    tab    t1w3r0k5mq
           quokka      working   3m  🤖 worker  (quiet)

    local  connected
      this machine · started by Zeno · 4 panes in ~/src/zeno · #4a90d9
      /Users/you/.zeno/daemon/release.sock

Each pane's line starts with its callsign, the name to call it by (`zeno docs overview`). Its
label follows its state: the name somebody gave it, or else its directory and harness. After the
label come what its agent says about itself and anything else worth a glance: a program that has
stopped reading its input, `(codex has not read 2817 bytes of input)`, on any pane; how full its
context is, its sub-agents, `(cannot read the screen)` when Zeno's rules have stopped reading the
agent, `(adapter not reporting)` when the agent's harness has an adapter declaring `reports = true`
that is not installed or not running (`zeno docs harnesses`), `(bell)` for a bell nobody has looked at since, a program's
own progress, `(40% done)` or `(progress failed)`, a compaction queued and what it waits for,
`(compaction queued, waiting for its 1 sub-agent and its turn to end)`, or the prompt it was asked
to carry on with, `(follow-up queued, waiting for an empty prompt)`, `(closes after this turn)` for a
pane told to close when its agent rests (`zeno pane close --after-turn`), and `(quiet)` for a pane
that raises nothing for you. A waiting agent's second line is what it waits on. A named notice or menu
covering the prompt appears as `(prompt covered by ...)`, even while the pane reads idle or
done. `prompt_covered_by` carries that description in JSON, and is null when none is known. A
message's wake that Zeno could not ring at the prompt appears as `(a wake waits: ...)`, saying
why as `zeno msg who` does, and `wake_held` carries it in JSON. A pane whose type asks you
something reads `blocked`, whatever its agent is doing, with `(files.browser asks: Delete
notes.md?)`, and `asks` carries it in JSON. The model, its effort and the cost are in `--json`.

A machine's own block reports stale adapter copies for the machine running the command. For
example, it may say

    Codex's copy of Zeno's adapter differs from this Zeno's: zeno harness refresh codex

With `refresh_adapters_at_launch = true` in `config.toml` the Zeno app refreshes at launch the
copies you have installed or refreshed yourself from Zeno's harness directories or yours
(`docs/configuration.md`). The note still appears while a copy differs, including after a
failed refresh. For a harness directory with a `differs` helper, as Antigravity's and Codex's are,
it repeats what the helper said when `zeno harness install` or `refresh` last ran it - reading a
window never runs a helper - and says the adapter changed since its copy was checked when the
directory has changed since a check found the copy matching, as after an update. The check is
compared with the revision this machine's daemon published for the adapter it loaded, a digest of
every file in the directory, rather than with a version, since development builds share one. A
daemon older than protocol 1.21 publishes none, and the window then says nothing about copies.
Sessions already running take the new adapter when they restart. Codex asks you to trust its hooks
again only if they changed.

The tabs come first because that is what the window is: it holds an ordered list of them and
shows one. The machines follow rather than heading the list, because a tab can hold panes on more
than one - so a pane's row says which machine it is on, and only while more than one is attached.

A pane that runs no program has no state. In its place is what the pane holds: `canvas`,
`conversation`, or `rows` for one whose type draws it.

Beside each state is how long the pane has been in it, in the largest whole unit: `45s`, `12m`,
`3h`, `2d`. `▸` marks the pane the window's keyboard is on. `(off screen)` means the pane exists and the window
is not showing it, which is ordinary: a tab that is not on screen still holds its panes, and they
are still running. `(not in the sidebar)` marks a pane made with `--no-sidebar`, which this command
lists though the sidebar does not.

Hidden panes follow the window's own tabs, under `hidden`: panes somebody took out of every window
with `zeno pane hide` or made with `pane new --hidden` (`zeno docs agents`, "Out of sight").
No window holds their tabs, so they have no places and no keyboard, and every window lists the
same ones. In `--json` each is in `panes[]` with `layout` `hidden` and `window` null, and its tab
is in `hidden[]`, in the shape `other_windows[].tabs[]` takes. Every pane there says what its
agent is doing in the fields a pane in `panes[]` does - `state`, `since`, `facts`, `unread_input`
and the rest - and carries `quiet` and `parent`.

A helper an agent made with `pane new --helper` (`zeno docs agents`, "An agent's helpers") is
listed under its parent's row while it is hidden: a level in, `(hidden, quiet)` or
`(hidden)` after its label, and a level further for a helper of a helper. Its parent's row counts its helpers,
`1 helper` above. Its hidden tab is listed under `hidden` only while something else is in it. A
helper with a place in one of the window's tabs stays there, where its place and the keyboard
mean something, and so does a hidden one whose parent is not listed, closed or on a machine not
attached; each says `(helper of <parent>)`.

When the workstation has a Quick Terminal, it appears on its own line in the window report.
With `--json`, `quick_terminal` holds its `daemon`, `pane`, `callsign`, and whether the panel
is `visible`. The pane lives outside the tab and Hidden lists. Address it by ID or callsign with
`zeno pane send`, `zeno pane capture`, or `zeno pane close`. While the app is running,
`zeno action run core.toggle_quick_terminal` opens or hides the panel.

`--json` lists the workspace panes in one flat array for filtering. It holds
every pane the plain answer lists: this window's, then each other window's, then the hidden ones.

    zeno window --json | jq -r '.panes[] | select(.state == "blocked") | .pane'

Each pane's `layout` says `tiled`, `floating`, `window_float`, or `hidden`. A floating pane
reports its fractional `bounds`, `stack_index` (zero is at the back), and `minimized` in
`floating`. A minimized pane keeps its tab and has neither an on-screen rectangle nor the keyboard.
A `window_float` pane floats over the window whichever tab it shows: its `tab` is null, its bounds
are fractions of the window's content area, and the plain answer lists it under "floating over the
window".
`zeno window --layout` lists the floats separately from the tab's splits.

`asking[]` is who wants somebody, in the order `zeno focus --asking` takes them, and it spans every
window: a pane held by another window is in it. Each entry has `daemon`, `alert` (`blocked`, `stuck`,
`message`, `notified` or `done`), `since_ms` and `preview`, and either `pane` or `group`. A pane's entry
also has its `callsign` and `label`, and a blocked pane's `subtitle`, which is what it says it is blocked
on, so a reader does not have to find the pane under `other_windows`. Each is null where there is none.

## With no window

When no window answers, this machine's daemon does (`zeno docs overview`, "With no window"):

    no window answered; the zeno-daemon at /home/you/.zeno/daemon/release.sock holds:
    tab    t1w3r07bsd
           p1w3r07bsd  unknown    zeno
           p1w3r0ab2n  working    🤖 A · reading AGENTS.md  64% context

    devenv  connected
      this machine · already running · 2 panes in /home/you/src/zeno
      /home/you/.zeno/daemon/release.sock

The same rows, less what only a window has: no places, no `▸` and no `(off screen)`. The time in
a state is the daemon's, and a pane has none while the daemon did not see its state begin, as
after a restart (`zeno docs limits`). `done` is still a finish nobody has seen, as the daemon
records it. In `--json`, `answered_by` is `"daemon"`; `name`, `keyboard`, `showing` and every
`rect` are null, and so is `since` where the daemon has no time; no tab has a `layout` unless
`--layout` asked; every `place` is 0 and every `on_screen` false.

## Other windows

A tab belongs to exactly one window, and `tabs[]` and the rows above are this window's own. The
tabs every other open window holds come after them, under that window's name. Those rows carry no
numbers, because the numbers are that window's.

    window-2
    tab    t1w3r0mn2q  the other build
            p1w3r0pq7r  blocked  2h  🤖 C  (off screen)

    3 closed windows, 5 panes, 1 needs attention: zeno window list --closed

A closed window keeps its tabs, and its agents are still running. Closed windows add up, so they
get the one line above, which counts their panes and says how many are `blocked`, `stuck` or
`crashed`. `zeno window list --closed` lists each window with its own counts. To see the tabs
themselves, use `zeno window --layout`, which draws them under `window-3 (closed)`, or `--json`.
A closed window whose last tab closes leaves the list (`zeno docs limits`).

A tab's name works from any window: a request naming one is answered by the window that holds it,
and `zeno tab focus` on a closed window's tab reopens that window onto it, as `zeno window
reopen window-3` does. `zeno tab move --window` takes a window's name, open or closed.

Under `--json`, `name` is this window's own name, and `other_windows[]` carries `window` (its
name), `pid` (null once it has closed; every open window shares the app's) and its `tabs[]`, each
with `tab`, `daemons`, `label`, `given_name` and `panes[]` of `pane`, `daemon`, `label`, `parent`
and `state`. The same panes are in `panes[]` too, each with `window` naming the window that holds
it, so `.panes[]` alone reads across every window.

## Which window answers

Every window of an app answers on one socket, `$ZENO_SOCKET`, so the socket says which Zeno
and not which window. The window is, in order:

- the one `--window` names: `zeno --window window-2 pane new --down`;
- inside a pane, the window holding that pane's tab, even when the tab has moved to another window
  since the pane was made;
- outside every pane, the window in front.

With `$ZENO_DAEMON_SOCKET` set and no `--socket`, a window counts only if it is attached to the daemon
that names.

A request naming a pane or a tab is answered by the window holding it, whichever window it reached.
`--window` naming a window the app has not got is refused. Naming a closed one is refused too, with
how to reopen it, for everything but two commands: `zeno window close`, which has nothing to do
and succeeds, and `zeno window` itself, which answers for a window showing nothing - its tabs are
in the `--json` and `--layout` answers of any window that is open.

## More than one Zeno

Two installs under one home - a development build beside the release - are two apps, each with a
socket of its own. Outside every pane, with both listening, this answers for both: naming none is
what "what is everything doing" means, and a question has nothing to be ambiguous about.

Each answer is then headed by the window that answered, with the socket path beside it for
`--socket`, and lists that app's other windows as above. Under `--json` the answer becomes
`{"windows": [...]}`, each entry carrying its `socket` and the ordinary fields below - so
`.windows[].panes[] | select(.state == "blocked")` reads across every app.

With one app listening, both shapes are exactly what they are above. `--socket PATH` narrows to one
at any time.

## Listing windows

`zeno window list` is a row per open window, under every app this home has listening: its name,
how many panes and tabs it holds, and `▸` beside the window this command is running in.
`--closed` lists the closed windows instead, which is where the name `zeno window reopen NAME`
takes is found. A closed window's row also says how many of its panes are `blocked`, `stuck` or
`crashed`.

    ▸ window-1  4 panes, 2 tabs
      window-2  1 panes, 1 tabs

Under `--json` it is `{"windows": [...]}`, each with `window`, `open`, `here`, `socket`, `panes`,
`tabs`, and `keyboard` for the window that answered.

## Opening and closing windows

`zeno window new` opens another window and prints its name. A window asked for holds nothing of
another window's, so it asks the workstation for a new tab. Use `--daemon ID` to put the first tab
on another attached machine, by the ID in `daemons[]`. Use `--tab TAB` to move an existing tab
into the new window. Taking the only tab of an open window is refused. With the app off, the
workstation daemon can record the new window and its tab. The next app attach shows it.

`zeno window close NAME` closes a window as its close button does: it keeps its tabs, its agents
keep running, and `--closed` lists it. It prints the name once the window has closed. With no name
it is the window this command is about, as `--window` would name it. Closing a window already
closed changes nothing and succeeds. The last window open is refused rather than closed, because
closing it is a quit; `cmd+q` quits, and every window comes back on the next launch. A window with
a modal sheet up in it refuses the workspace close. Once the sheet is answered, the close can be
asked again.

`zeno window focus NAME` brings that window forward, reopening it if closed. `zeno tab focus
TAB` also selects its tab. Both can record their selection while the app is off and show it
on the next attach. `window focus` and `window set-frame` use the workstation's daemon socket.
Set `ZENO_DAEMON_SOCKET` to select a different one.

`zeno window set-frame NAME --x X --y Y --width W --height H` records a window's position and
size in logical points from the primary display's top left. Add `--display ID` to record its
display. The app fits the window onto a reachable display when needed and keeps the recorded
rectangle. A window is never smaller than 480 by 300 points, so one recorded smaller opens at that
size. macOS supports recording a frame headlessly. Platforms that cannot position windows
refuse the request.

## Saving a picture

```sh
zeno window screenshot --out window.png
zeno window screenshot --window window-2 --out window.png --json
```

`zeno window screenshot` saves a PNG of a whole window: its title bar, sidebar and headers, its
terminals and canvases, and the omni bar, cards and sheets over it. `--window` names the window, and
without it the usual rules choose one ("Which window answers", above). `--out FILE` is required, and a
successful screenshot replaces that file with a private one. Text output prints nothing. `--json`
prints `out`, `width_px`, `height_px`, `width_points`, `height_points` and `size_bytes`. Divide a
place in the picture by `width_px / width_points` to get its place in the window in points.

The window draws the picture from its own views, so it needs no Screen Recording permission and
works while other windows cover it. `zeno` writes the file on the machine where the command runs,
which from an SSH pane is that machine.

The picture leaves out tooltips, the pointer and the window's shadow, and it is no evidence of how an
animation looks. A web page that gives no picture within 3 seconds is drawn as a gray box saying so.
A closed or minimized window is refused, as is a picture over 15 MiB. With no window the command
exits saying `window screenshot needs a window`.

## panes[]

One entry per pane every followed daemon holds, on screen or not, whichever window holds it.

- `pane` - its id, which `--pane` takes and which is never reused, so the one to keep.
- `callsign` - the word its daemon drew it (`otter`), which is what to call it: `--pane` and `msg
  post --to` take it, renamed or not. Unique on its machine; `otter@daemon` says which when two
  machines each have one. Absent when the daemon has no callsign for it.
- `name` - the name somebody gave the pane, also accepted by `--pane` and `msg post --to`.
  Absent when the pane is unnamed.
- `window` - the name of the window holding its tab, open or closed. Null for a hidden pane,
  which no window holds, and in a daemon's answer. A pane in another window has `place` 0,
  `on_screen` and `keyboard` false, and `rect` null.
- `place` - its number among the window's top-level pane rows. `zeno focus --place` takes
  this number. A helper listed under its parent has place 0, even when its pane is on screen.
- `daemon` - which machine holds it.
- `tab` - the name of the tab it is in, and what to pass to `zeno tab`. A name rather than a
  place, so that one read is enough to act on: this is how a pane finds its own tab, since
  nothing in its environment says which one holds it.
- `label` - what to call it to somebody who did not open it: the name somebody gave it, or
  failing that its callsign, then its directory and the harness detected in it. A pane that runs
  no agent has the title its type gives it in place of the directory.
- `color` - the pane's assigned palette hue or lowercase `#rrggbb`, or `null` when unset.
- `parent` - the id of the pane that made it as its helper (`zeno docs agents`, "An agent's
  helpers"). Absent for a pane nobody made as one. The parent may be on another machine, or
  closed. `.panes[] | select(.parent == env.ZENO_PANE)` is a pane's own helpers, wherever each
  is held.
- `type` - the name of the pane's type: `terminal`, `canvas` or `conversation`, or a plugin's name
  and the type's, such as `files.browser`. `type_source` says where the type came from: `builtin`,
  `local`, `user`, or `package:` and the package's repository. `type_title` is what the type calls
  the pane, or `null`. It is in `label` too, unless somebody named the pane or an agent runs in it.
- `content` - what the pane holds: `shell`, a program on the terminal grid; `rows`, drawn by the
  pane's type; `web`, a document or a page; or `conversation`. It is `null` when Zeno does not know,
  and such a pane refuses terminal commands. Read `content` to learn whether you can type into a
  pane, and `type` to find the panes of one type. `zeno docs pane-types` says how to use one.
- `canvas` - a canvas pane's document metadata, with `kind`, `title`, and `revision`. Use
  `zeno canvas read` to get its document. Before the first write to a pane whose type holds a page,
  `revision` is 0 and `kind` is null.
- `subtitle` - what its agent is working on, empty when there is nothing worth a second line.
- `state` - `working`, `blocked`, `stuck`, `waiting`, `idle`, `done`, `crashed`, `unknown`, or
  `unreachable`. On a recognized agent pane, `zeno pane wait --until` follows this detector state.
  It is `blocked` while the pane has `asks`.
- `state_source` - where the state came from, `hook`, `screen`, `process`, `osc7501`, or `link`.
- `display_state` and `display_state_source` - what the pane shows, which may come from
  `osc7501`, or from its shell's command as `osc133` or `process`, and include `error`. On a
  plain pane with no recognized agent, `zeno pane wait --until` follows this state. `display_program_status_id` identifies the selected record
  when OSC decides the display. The empty id selects the root.
- `program_status` - the pane's current OSC 7501 records, oldest write first, and the command
  its shell is running under the id `@command`. Each carries
  its `id`, `state`, `source`, and `since_ms`, plus any `kind`, `progress_percent`, `app`,
  `title`, and `message` the program reported. An unset `app` inherits its nearest ancestor's.
- `last_state` - what the pane read before its machine stopped answering, while `state` is
  `unreachable`; `null` otherwise. Such a pane leaves out `subtitle`, `facts`, `progress`,
  `unread_input`, `asks`, `rest`, `block`, `wait`, `rang`, `reported` and `last_input_at_ms`. Its
  `state_source` is `link`, `in_reach` is false, and `pending` is empty.
- `turn`, `work`, `rest`, `block`, `wait` and `orphan` - episodes from the pane's daemon,
  each with a `number` and a `since_ms` in milliseconds since the epoch. `rest` covers an idle or
  done agent, or a shell with nothing in the foreground. `wait.reason` says what the agent waits
  on, and `wait.ran_out` remains true until its next turn when a wait reaches its limit.
  `wait.deadline_ms` is when a wait declared with `report --until-time` ends.
- `crash` - how the pane's agent ended, while `state` is `crashed`; `null` otherwise. It has a
  `number`, a `since_ms`, the `exit_status`, the `signal`'s name (`SIGSEGV`, empty when the agent
  exited by itself), the `harness` that crashed, and `resumes`, which says whether
  `zeno pane restart` can bring its session back. `report_path` holds the path to the macOS crash
  report or Linux systemd core dump if Zeno found one. `report_pending` is true while Zeno
  is still looking for a file, and `report_path` stays empty until it finds one.
  `orphan.parent_closing` identifies the parent's closing and `orphan.kept` says whether someone
  took over the helper. See the pane contract in `docs/contracts.md` for the episode fields.
- `in_reach` - whether the agent can receive a message now, including at work while its hook
  is live. Absent for a pane with no agent.
- `compacting_itself` - whether the agent is compacting its own context.
- `last_input_at_ms` - when the pane last accepted interactive or programmatic input (keyboard, paste,
  `pane send`, or doorbell wake), in milliseconds since the Unix epoch by its daemon's clock; `null`
  until input is accepted. An attached window gets the latest value with the next pane change. A
  fresh daemon snapshot reads the current value.
- `reported` - whether the state is the agent's own report rather than what Zeno read off its
  screen.
- `unreadable` - whether Zeno's rules have stopped reading this agent's screen. Its state is
  then only what the agent reports, and `unknown` while it has reported nothing: said rather than
  guessed.
- `facts` - what the agent says about itself, `null` while it has said nothing: `context_used`
  (how full the context is, as a percent from 0 to 100 of the model's whole context window),
  `context_tokens` (raw context size in tokens, where the harness reports one),
  `context_window_tokens` (the size of the model's whole context window in tokens, where the
  harness reports one), `subagents`, `model`, `effort` (the reasoning effort its model runs at, as
  its harness names it: `high`), `cost_usd` and `other`, its own keys. `context_used` is the same
  measure for every harness: where both counts are known it is `context_tokens` as a percent of
  `context_window_tokens`, so it reads lower than a harness's own display that counts against the
  smaller window it compacts at. `context_used`, `context_tokens`, `context_window_tokens`,
  `model`, `effort` and `cost_usd` are `null` until the agent says them, since an agent that never reported its context has not used none of it;
  `subagents` is `0` and `other` is `{}` until then.
- `progress` - what a program in the pane says of its progress, `{"state", "percent"}`, or `null`.
  `state` is `running`, `error`, `indeterminate` or `paused`; `percent` is `null` when the program
  gave none.
- `rang` - whether a program in the pane rang the bell and nobody has looked at the pane since.
- `adapter` - whether the agent reports itself through its harness's adapter: `reporting` once it
  has reported its state, its session or its sub-agents, which a statusline alone does not;
  `silent` once it has ended a turn without reporting, for a harness Zeno ships an adapter for,
  which `zeno harness install` installs; `none`, the same for a harness it has none for.
  `null` until there is something to say: no agent, or one that has not yet ended a turn - Codex
  reports nothing until it is first prompted, so a fresh agent is not called silent. An agent
  that changes or leaves takes it with it.
- `unread_input` - the pane's program has stopped reading its input. It gives a lower bound on
  unread `bytes`, its episode `number`, the time Zeno saw it stop in `since_ms` (milliseconds
  since 1970), and the `program` and `pid` holding the terminal. It is `null` while the program reads. When an agent's
  program stops reading, its state is `stuck`.
- `asks` - what the code of the pane's type asks you, while a window shows the question: the type
  in `type`, the question's `title`, and in `agent_state` what `state` would be without it.
  Messages, compaction and `--after-turn` go by `agent_state`. `null` while it asks nothing.
- `session` - the id the agent's adapter reported for its session, which the harness's own
  commands take (`claude --resume <id>`). Absent until the agent reports one and once it leaves.
  Kept through `zeno pane restart`, with `resume`, though the resumed agent has reported nothing
  yet: Codex reports its session only at its first prompt.
- `resume` - what the pane's daemon runs, in the pane's directory, to start that session again
  when a restart brings the pane back: `{"command", "uncarried"}`, the program and its arguments
  as one word each, and why the arguments the agent was started with did not all go along, `null`
  when they did. `null` while there is no session or no way to resume it. Both stay on an
  `unreachable` pane, where they say what to resume once its machine is back.
- `can` - what the harness lets Zeno do with this pane. `compact`, `compact_focus`, `clear`,
  and `type` say what its manifest supports.
- `markable_unread` - whether it can be marked unread (`zeno pane unread`): true for an agent
  that reads `idle`.
- `pending` - what the daemon has queued to type: `compaction`, `follow_up`, or `line`.
  An empty list means no queued input.
- `closes_after_turn` - whether the pane closes once its agent rests, as
  `zeno pane close --after-turn` asked. False on a daemon from before Zeno 0.41.
- `compact_at`, `nudge_at` - the percent of its context at which the pane's agent is
  compacted unasked, and at which it is told to compact itself: the `compaction` plugin's
  `compact_at` and `nudge_at` as they apply to the pane (`zeno docs agents`):
  `{"percent", "source", "from"}`. `percent` is `null` when it is off. `source` is what decided
  it, `pane`, `directory`, `harness`, `root`, or `unset` when nothing sets it, and `from` is the
  directory's path or the harness's name for those two sources. `nudge_at` also has
  `withheld` when a percent is set and no nudge will be sent: `at_or_above_compact_at` or
  `harness_cannot_compact`. Both keys are absent for a pane on a daemon from before Zeno 0.25.
- `compact_at_tokens`, `nudge_at_tokens` - the same two thresholds as a count of tokens in the
  context, `{"tokens", "source", "from"}`, with `tokens` `null` when it is off. Each threshold
  fires on its percent or its count, whichever the context reaches first.
- `state_since_ms` - when the agent last changed state, in integer milliseconds since 1970.
  Looking at a `done` pane keeps the time its agent finished. If the daemon missed the beginning,
  a window gives the time it first saw the pane. An answer with no window gives `null`.
- `context_generation` - the number the pane's daemon raises each time the agent starts with a
  fresh context, including a compaction, a clear, or a restart.
- `on_screen` - whether the window is showing it right now.
- `keyboard` - whether the window's keyboard is on it.
- `rect` - where it sits, as fractions of the window: `x` and `y` from the top left, `width` and
  `height` of it. `null` for a pane the window is not drawing, which is every pane in a background
  tab and every pane a zoom is covering. Fractions and not points, because the answer is the same
  at any window size and there is nothing to convert; every machine's part of the tab is measured
  in the same space, so two panes that came from two daemons can still be compared. Two panes
  share a row if their `y` and `height` cover the same band - the same arithmetic `zeno focus
  --left` is decided by.

`rect` is how a script checks an arrangement instead of trusting it:

    zeno window --json | jq -r '.panes[] | select(.rect) | "\(.pane) \(.rect.width)"'

## tabs[], showing and keyboard

`tabs[]` are the tabs this window holds, and carry `tab`, `daemons`, `place`, `label`,
`given_name`, `color` and `on_screen`.

- `tab` - its name, and what to pass to `zeno tab focus`, `zeno tab rename --tab`,
  `zeno tab move --tab` and `zeno pane move --tab`. Zeno's own name, unique across every
  machine and every window, so it needs nothing beside it - from any window.
- `daemons` - the machines it holds panes on, in the order their parts sit on screen. One for
  almost every tab; two for one somebody has grouped with `zeno pane move --tab`. Plural because
  a tab does not belong to a machine - which machine holds a pane is on the pane.
- `place` - where it sits in the window's tab order, counting from one. What `next_tab` walks. The
  number ⌘1 to ⌘9 name, once the window holds more than one tab. A relaunch puts each tab back
  where it was, whichever machine answers first and a tab on two machines included.
  Run `zeno tab move --tab TAB --before ANCHOR` or `--after ANCHOR` to change the order. Both
  tabs must belong to the same window.
- `label` - what to call it to somebody who did not open it. `given_name` is what somebody typed,
  empty when nobody has.
- `color` - the tab's assigned palette hue or lowercase `#rrggbb`, or `null` when unset. For a
  tab spanning machines, the window reports its newest color.
- `on_screen` - whether this is the tab the window is showing. Exactly one carries it. Not the
  same question as its panes being on screen: a zoomed tab is on screen while all but one of its
  panes are not.

`showing` at the top level is the name of the tab the window is on, or `null` when it is showing
none. `keyboard` is the name of the pane the window's keyboard is on, or `null` when no pane has
it.

Each conversation pane reports its group's home daemon identity and the group's name there in
`conversation`, for example `{"daemon": "d2s10kcnn3", "group": "review"}`. The top-level
`conversation` repeats that value for the pane with the keyboard, even when the window has yet to
find a messaging route. It is `null` when the keyboard is elsewhere.
Conversation panes appear in the tab's layout and count as on screen under the same rules as its
terminal and canvas panes.

## tabs[].layout

How the tab on screen is arranged: every pane in it, whatever machine runs each, as one tree. The
tab on screen always has it, and with `--layout` every tab does. JSON only. A person reading the
plain output has the window in front of them; a script arranging one has neither that nor any
other way to tell where each pane sits.

- `layout` - the tab's tree. A leaf is `{"pane": "p1w3r07bsd", "daemon": "devenv"}`, `daemon`
  being the machine running the pane; a divider is `{"axis": "columns"|"rows", "ratio": 0.5,
  "first": …, "second": …}`, where `columns` puts its children side by side and `rows` stacks
  them - so a row of panes is a `columns` split. `ratio` is the first child's share of what the
  divider divides. This is the whole tree, including any tiles covered by zoom. `null` while
  no machine has said how the tab is arranged, which is different from a tab holding no panes.
  A leaf with `"unreachable": true` is a pane on a machine this window has not reached since it
  opened, kept in its place until that machine answers; it has no row in `panes[]`.
- `zoomed` - the pane filling a single-pane zoom, or `null`. For every tab, `zoomed_pane_ids`
  names the tiles in the zoom, `zoomed_count` gives their count, and `tab_tile_count` counts
  all the tab's tiles. Panes covered by a zoom read
  `on_screen: false` exactly like the panes of a tab in the background.

`rect` on a pane and `layout` answer different halves of the same question. `rect` is where
everything ended up, which is what checks a resize; `layout` is the shape that put it there, which
is what names the divider somebody would move.

This used to be `regions[]`, one entry per machine holding panes in the tab on screen, side by
side. A list of machines cannot describe a tab whose machines' panes interleave, so it went
(`docs/mip/0008-panes-across-machines.md`, question D).

## The layout

`zeno window --layout` draws every tab this window holds as boxes, one per pane, where the
window puts them and in proportion, whether or not the tab is on screen:

    tab 1  t1w3r07bsd  ~/src/zeno  on screen
    ┌───────────────────────────────────┬──────────────────────────────────┐
    │ ▸ p1w3r07bsd                      │ p1w3r0ab2n                       │
    │ ~/src/zeno                      │ 🤖 A                             │
    │ unknown · 118x40                  │ working · 119x19                 │
    │                                   │                                  │
    │                                   │                                  │
    │                                   ├──────────────────────────────────┤
    │                                   │ p1w3r0cd4x                       │
    │                                   │ 🤖 B                             │
    │                                   │ blocked · 119x20                 │
    │                                   │                                  │
    └───────────────────────────────────┴──────────────────────────────────┘

Each box names its pane and says its label, what its agent is doing and how big its terminal is,
in columns by rows; with more than one machine attached, which one it is on. `▸` is the pane the
keyboard is on. A zoomed tab names the panes in the zoom and draws their part of the split tree,
filling the tab. The panes behind the zoom, other machines' panes among them, are named on a
line under it, `behind the zoom:
p1w3r0ab2n`. A pane on a machine the window has not reached since it opened is drawn in its place
by its id, saying `unreachable` and which machine it is on; `zeno pane remove --pane <id>` takes
it out of its tab, as its right-click menu's Remove from Tab does, leaving it running on its
machine, and it comes back in a tab of its own if that machine answers again. The drawing is as wide as the terminal, and boxes too small for their text
are cut rather than dropped, so every pane is named even where a ratio cannot be drawn exactly.

A pane's size is the one its program last saw, as its daemon holds it: what it is drawn at, or
for a pane in a tab behind the one on screen, the size it was last drawn at, which is still what
wraps its output. A daemon too old to say leaves the size out, and the box gives the pane's
share of the tab instead, `50% x 70%`. Sizes in points are not offered, because only the app
knows them and they would change with the font.

`--layout` asks every daemon for its panes' sizes. With `--json` it includes:

- `tabs[].layout` and `tabs[].zoomed` - as [above](#tabslayout), for every tab rather than only
  the one on screen. On a zoomed tab `frame` and `cells` describe different things: `frame` is
  each pane's place in the whole tree. `cells` is what its program sees, or the pane's last size
  if the zoom covers it.
- `panes[].frame` - where the pane sits in its tab's arrangement, as fractions of the tab, in
  `rect`'s terms, whether or not the tab is on screen.
- `panes[].cells` - `{"cols", "rows"}`, or `null` when its daemon could not say.

Every other window's tabs are drawn too, under its heading, and its panes in
`other_windows[].tabs[].panes[]` carry `frame` and `cells` the same way: a frame is a place in
the pane's own tab, whichever window holds it. A closed window's tabs are drawn as it would show
them if it reopened, with each machine's part in the order and at the width its record keeps.

Without `--layout` these keys are absent rather than null, so a size nobody asked for is never
read as one nobody knows. With no window answering, the daemon's tabs are drawn from its own
trees, one part each the whole width, and each `frame` is the pane's place in that tree.

    zeno window --layout --json | jq -r '.panes[] | "\(.pane) \(.cells.cols)x\(.cells.rows)"'

`zeno window --watch --layout` keeps the drawing current: it draws the layout, then draws it
again each time the arrangement changes, until it is stopped. The arrangement is which window
holds which tabs and in what order, which tab is on screen, every split in each tab and its
ratio, a zoom, and each pane's size. An agent changing state, a rename or
the keyboard moving draws nothing on its own; a drawing shows them as they are when it is made.
On a terminal each drawing replaces the last; piped, each follows the last after a blank line.
With `--json`, each drawing is one line holding what `--layout --json` prints.

The window cannot say when a drawing changed, only when it might have, so each time it might
the layout is read again and compared. A pane's size follows its arrangement by a moment and
announces nothing, so after a drawing changes it is read once more half a second later. With no
window answering, the daemon's tabs are watched the same way.

## Agent states

`working`, `blocked`, `idle` and `done` come from the harness running in the pane. `waiting` is an
idle agent that said it ended its turn to wait on work it started itself, a gate or a build: it
has not finished and nobody is holding it up, and `facts.waiting` says on what. It lasts until
the agent ends a later turn without saying it again, or somebody prompts it. `unknown` is
the ordinary answer for a pane running a plain shell or an agent still in its startup grace.
If the agent's manifest has an idle rule, it stays unknown after that grace until a state rule
recognizes its screen, however long that takes. Its own valid state reports still count during
that time. Without an adapter, a matching state rule is the only signal. A harness version whose
screen matches no rule stays unknown, so `pane wait --until idle` keeps waiting. This deliberately
avoids calling an undrawn or unreadable harness idle. Once a rule has recognized the agent,
unmatched screens can read idle as before.

A visible dialog takes precedence over a declared wait. If the harness reports idle as the
dialog opens, Zeno gives the screen time to settle before showing the pane as `blocked`.
Messages posted during the dialog wait for somebody to answer it.

A manifest with no idle rule leaves idle to the unmatched-screen fallback. Those harnesses keep
that fallback after the startup grace, since no match is their normal idle screen.

`stuck` is an agent that was reading and has left typed input unread for 5 seconds without reading
more of it. Keys, pastes and doorbell rings count as typed input. Pointer reports can wait unread
while the agent is idle. The agent's screen may still look as it did before it stopped.
`unread_input` names the program and gives a lower bound on the unread typed bytes. The state clears
when the program reads again. Interrupting it or resuming the session with `zeno pane restart`
can free it. An agent that is still starting has to read input before Zeno can call it stuck.
While a pane is stuck, Zeno drops clicks and wheel turns. On Linux, queued pointer reports can
hide unread keys (see `zeno docs limits`).

`crashed` is a pane whose agent ended with a signal or a nonzero exit status that Zeno did not
cause: a segmentation fault, a kill from outside, an error exit. The row says how, as
`crashed · exit 139 (SIGSEGV)`. Quitting an agent, Ctrl-C (exit 130), Ctrl-Z and
`zeno pane restart` are not crashes. An agent that dies within seconds of starting reads `crashed`
if its harness had reported a session. Zeno learns the status from the command a pane was made to run (`pane new --run`)
and from a shell with Ghostty's shell integration, so an agent typed at a shell without it reads
`unknown` when it dies, as before. Nothing restarts a crashed agent unasked. The state lasts
until an agent starts in the pane, somebody types into it, or `zeno pane restart` resumes the
session the agent had reported. It survives a daemon restart, which does not resume that session
either. On macOS, a death by a signal that leaves a crash report (`SIGSEGV`, `SIGBUS`, `SIGABRT`
and the like) has Zeno look in `~/Library/Logs/DiagnosticReports` for a minute for the report
naming the agent's process. On Linux, when the kernel pipes dumps to systemd-coredump, Zeno can
report a matching, readable core dump saved in `/var/lib/systemd/coredump` on the agent's machine.

`unreachable` is a pane on a machine the window cannot reach: a dropped VPN, or a devenv that
rebooted and took its agents with it. What its daemon last said is a guess about the present, so
it is kept apart, in `last_state`, where `select(.state == "blocked")`, `pane wait --until idle`
and `pane wait --context-at-least` do not find it, and `--json` leaves out what the agent last said
about itself. `since` is when the machine stopped answering. The row says `(was blocked)` and
drops its title and other notes, and the pane asks for nobody until its machine answers again.

`done` is an agent that finished while nobody was looking. The daemon keeps the finish, so a
window opened later still says `done`, and it lasts until a window that has the keyboard shows
the pane - which clears it for every window - or until the agent works, waits on somebody, or
says it is waiting on its own work. A daemon that restarts forgets it, so a script should not expect a `done` to outlive one.

The state column is coloured: `working` cyan, `blocked` yellow, `stuck` magenta, `done` green,
`waiting` blue, and `crashed` and program-reported `error` red. `idle`,
`unknown` and `unreachable` are dimmed, because the first two are the resting answer, the third is no answer the
window can vouch for, and the row already prints the word. It is the same legend the window itself paints, where `blocked` is orange - the sixteen
colours a terminal has hold no orange, and yellow is the nearest slot.

**These are fixed, and the window's are not.** `[colors] agent_*` repaints the window; this
answer keeps the terminal's sixteen whatever that file says, so `zeno window` reads the same on
anybody's machine. What it names is a slot rather than a pixel, so repainting `[colors] palette`
does move what you see here - that is your terminal's own vocabulary, which every program in it
shares.

## Program status

Programs can use the [OSC 7501 Program Status Protocol](https://www.superlogical.com/rex/docs/build/program-status)
to show activity and a message in a pane header and sidebar. A record's `progress_percent` fills
the pane's row from the left and draws a line along the bottom of its header. A plugin's status
from `pane:decorate` with a percentage outranks it, and it outranks OSC 9;4 progress. A pane that
shows its agent's state rather than a record takes the newest working or blocked record that gave a
percentage. Hover the pane's row to read its individual records. A row whose state came from a program carries a speech-bubble mark, so a
question a script printed is not mistaken for one Zeno detected. A shell pane shows blocked work first, then working, errors, finished work,
and idle, with the last write breaking ties. A recognized harness can opt in to displaying its
root report when neither a hook nor a screen rule supplies its state.

A shell prompt or observed foreground command exit clears active records and keeps `done` and
`error`. In a plain shell pane, focusing the pane, typing in it (including while a program
is still running), or starting the next command clears those finished records. A full terminal
reset clears all records. Live records carry over when a new daemon takes over the pane.
`pane wait` uses detection state, as does automation that sends input to agents.
Shell integration supplies the command boundaries for jobs that finish before the daemon samples
their foreground process group. In a shell without integration, a program can send `clear`,
`done`, or `error` before it exits to make its final state explicit.

A shell pane with no agent also shows the command it is running, with no help from the program.
Shell integration's OSC 133 marks say when a command starts, with its command line, and when it
ends, with its exit status. In a shell without integration, the daemon reads the terminal's
foreground process instead. The command shows `working` while it runs. If it ran at least
`[shell] command_done_after_seconds` (five by default), its end shows `done` on exit 0 or `error`
on any other, with the exit status as its message, and notifies you as a finished agent does.
A quicker command, exit 130, or another nonzero exit within two seconds of Ctrl-C leaves the
pane in its previous state. For a pane with no other report, `pane wait` sees `unknown`.
Focusing the pane, typing in it, or starting the next command clears a finished one. A command
that switches to the alternate screen, such as `vim` or `less`, is interactive and never shows,
and nor does a program named in `[shell] ignore_commands`, matched by the first word of the
command without its directory.
A shell's startup files are not commands: nothing in the foreground counts until the shell sends
its first mark or somebody types. A pane made to run a command of its own counts from when its
shell starts that command, after the login profile, so macOS's `path_helper` never shows.

The command is the record with id `@command`, and its `source` is `osc133` or `process`. A
program's active OSC 7501 report outranks it. Otherwise a running command comes first, and
between a finished command and a program's finished report the newer shows. A pane running an
agent never shows its command.

A prompt that arrives while a command runs, from `ssh` reaching a shell with integration or from a
nested shell, withdraws the command rather than finishing it, and the commands at that prompt
show instead. Without integration the daemon sees no exit status, so a command there ends `done`
and never `error`, and `ssh` to a host without integration, or a nested shell, reads `working`
until it exits. A program detection has not yet recognized as an agent can show as a command for
a moment after it starts.

## Watching instead of reading

`zeno window --watch` keeps answering. It prints a line for every pane as it stands, then a line
each time a pane's agent changes state, its prompt cover changes or a pane closes, and runs
until it is stopped:

    p1w3r07bsd  unknown  ~/src/zeno
    p1w3r0ab2n  working  🤖 A
    p1w3r0ab2n  blocked  🤖 A
    p1w3r0ab2n  idle  (prompt covered by its /model menu)  🤖 A
    p1w3r0cd4x  closed

Pane name first, so `grep --line-buffered p1w3r0ab2n` follows one agent, and its label last, as
`zeno window` prints it, so a person watching need not look each pane up. Every pane is watched,
including panes made after the watch began. A line is printed when a pane's state, its
`state_since_ms` or its prompt cover changes. A watch pairs the daemon's published state with
its timestamp. An agent reporting the state it is already in prints nothing. A cover appearing
or clearing is announced even when the state stays idle.

A daemon gets a line when it stops answering and another when it is back, with its name where a
pane's would be:

    devenv  stale
    devenv  connected

Nothing about its panes arrives between the two. A daemon that is not `connected` when the watch
starts gets its line first, ahead of every pane, because what the window holds for its panes is a
guess. A watch on a window whose daemons are all answering prints only panes.

Under `--json` a state change is an object with `pane`, `daemon`, `state`, `state_since_ms` and
`label` as in `panes[]`. The `label` key is absent when the pane has no label. A covering
screen adds `prompt_covered_by`, and a question of the pane's type `asks`, as in `panes[]`. A pane
that went prints
`{"pane", "daemon", "closed": true}`, and
`{"daemon", "state", "detail"}` for a daemon, as in `daemons[]` - the one line with no `pane`.
`zeno pane wait --context` adds `context_used` to its line, the percent the agent last said.

The watch holds one connection to one Zeno, so outside every pane with two installs listening
it refuses until `--socket` names one. It ends with exit 3 if the app quits under it.
`zeno pane wait` is the same watch narrowed to named panes and ended by a state or by how full an
agent's context is, or with exit 4 when one of their daemons stops answering; `zeno docs agents`
has both.

With `--layout` the watch draws the layout instead, and again each time the arrangement changes
("The layout" above).

For full whole-pane snapshots and updates (including facts, token counts, idle and input
timestamps, and linked-machine sources) rather than state transitions alone, use
`zeno events --json` (`zeno docs api`).

## daemons[]

One entry per machine this window is attached to. A machine the config names that is still being
attached has none yet, and with nothing attached at all the plain answer says so.

- `daemon` is the machine's name, the `id` of its `[[daemon]]` block or `local`.

- `state` is `connected`, `stale` or `disconnected`, and `detail` says why for the two that are
  not `connected`. Read this before acting on the rest: everything above comes from Zeno's
  picture of each daemon, and an hour-old picture looks exactly like a current one without it.
  A `connected` daemon that restarted while this window was attached says so in `detail` -
  `restarted: 3 panes started again, 1 lost, 2 agents stopped` - because every process in its
  panes is new, though nothing about the connection is wrong. The window's problem list says the
  same in full, naming the panes and agents. A daemon from before Zeno 0.31 says in `detail`
  that it is sent no Lua plugins and no compaction thresholds, so it goes on with whatever
  thresholds it already held, and `zeno reload` says the same of it.
- `host` is where it runs, empty for this machine.
- `socket` is the path this window reaches it on. Over SSH that is the near end of the forward
  rather than the path over there, because it is the one you could dial from here.
- `started_by_zeno` says whether this window started the daemon or attached to one that was
  already answering. A daemon Zeno manages that stops answering is started again by the
  window, and is then `true`. The second is ordinary and is the one worth knowing: a Zeno launched
  today adopts a daemon started yesterday if it is still answering, so what is in it may
  predate the window.
- `panes` and `directories` say how much it holds and where.
- `adapter_copies` maps harness IDs to `"differs"` for stale installed copies on the machine
  running this command. For example, `{"codex": "differs"}`. It is null when there are no
  stale copies to report.
- `color` is the color of the machine's swatch in the agent list, `#rrggbb`: its `[[daemon]]`
  block's `color`, or the one Zeno draws from its name. The plain answer prints it at the end
  of the machine's second line, as text rather than painted, since the colors the CLI paints are
  the terminal's sixteen. Null when no window answered, because only a window paints a swatch.
- `round_trip_ms` is how long the daemon on an SSH machine last took to answer the app, SSH
  included. The plain answer says `answered in 24 ms` on the machine's second line. The app asks
  every 15 seconds unless `[ssh_latency]` says otherwise (`docs/configuration.md`). Null for a
  daemon on this machine, before the first answer, and when the last one never came. `zeno
  daemons` times SSH and the daemon apart.

The `started_by_zeno`, `panes` and `directories` fields are here so that ending a daemon is a decision about what it holds rather than about
its age. Age picks the wrong process: of twenty daemons measured on one machine, when Zeno ran
herdr, the one holding somebody's live agent was neither the oldest nor the youngest.

# The daemons on this machine

`zeno window` is about one window. It cannot say which daemons are on this machine that no
window is attached to, and those are the ones that accumulate: measured on one machine when
Zeno ran herdr, twenty daemons alive, nineteen holding nothing, and one holding somebody's live
agent.

    zeno daemons

    answering · 0.17.0 · 3 panes in ~/src/zeno, ~/src/rad · this window
      /Users/you/.zeno/daemon/release.sock
    answering · 0.17.0 · holding nothing
      /Users/you/.zeno/daemon/dev-3f9a0c41be27.sock

    End one with: kill $(lsof -t <socket>.lock)

A daemon that answers while the app that started it is gone has one line more, since macOS may then
refuse its panes external drives and protected folders without asking (`zeno docs limits`):

      macOS may refuse its panes external drives and protected folders, with no prompt: ...

`--json` does not carry it.

Every row is a daemon **Zeno started**, checked by dialing its socket rather than believed
from the file. A daemon Zeno adopted is somebody else's to account for; `zeno window` names
it while this window is using it, and Zeno has no standing to tell you what it holds after
that.

- `socket` is the path the daemon listens on, the one its row prints.
- `state` is `answering`, `silent`, `gone` or `herdr`. `answering` replied when it was dialed.
  `silent` has a socket file nothing answers on, which is a daemon that ended without tidying up.
  `gone` has no socket file left, and it is the one case Zeno cannot resolve for you: a daemon
  whose socket path was deleted out from under it is still running and unreachable, and looks
  identical to one that ended. `herdr` is the daemon a Zeno from before it had one of its own
  started, still listening: its panes run on, no window of this Zeno shows them, and it is not
  asked what it holds. Its row says how to end it, with `kill $(lsof -t <socket>)`, because it
  keeps no `.lock` file.
- `panes` and `directories` say what an answering daemon holds. This is the row that decides
  anything - a count of zero is a daemon you can end and lose nothing.
- `holdings_unknown` is why `panes` and `directories` are not an answer, and null when they are.
  A daemon can answer its handshake and then fail to say what it holds: a second connection that
  would not open, no snapshot within 5 seconds, or an answer that was not a snapshot. Then `panes`
  and `directories` are null, never 0, and the plain answer says "holds an unknown number of
  panes" with the reason. That daemon may hold live agents; ask again before ending it. A daemon
  that did not answer was not asked, and its `state` is the whole story.
- `version` is the build an answering daemon says it is, and empty for the rest. It is what
  decides whether a Zeno replacing this one takes its panes over: only a newer version does,
  comparing the numbers and ignoring anything after a `-` or a `+`.
- `attached_here` says whether the Zeno answering is using it; every window of an app follows
  the same daemons. An app can only speak for itself, so `false` means "not this Zeno" rather
  than "nothing". With two installs listening, pass `--socket` to hear one's answer; `zeno docs
  limits` says why. It is null when `answered_without_window` is true.
- `started` is when Zeno started it. It is there to be recognised, not sorted by: age is
  exactly what picks the wrong process.

**With no window answering, the CLI answers itself.** A window that has quit, hung or run out of
memory does not stop `zeno daemons`, which is when it is most useful. The CLI reads the same
records and dials the same sockets, so it lists the same daemons, and says so first: `No window
answered, so this is every daemon recorded on this machine`. What it cannot say is which of them a
window is using: `answered_without_window` is true in `--json` and `attached_here` is null on every
row. `--no-window` asks for this answer even when a window is up. When a window did not answer,
stderr names it, or the answer's `note` with `--json`, as `zeno window` does.

**SSH machines come last, timed as you ask:**

    SSH machines
    devenv · connected · on en0, where en8 would be used now
      SSH round trip 24 ms, worst 310 ms of 5 · its daemon adds 2 ms

    Reopen a connection with: zeno daemons reconnect <machine>

The first number is five lines echoed over the SSH connection, so it is the network and that
machine's scheduler. The second is what Zeno's daemon there adds to it. Each has 3 seconds to
answer. A machine that is not connected shows its state and why. It has times only where SSH had
connected before, which tells a daemon that has gone from a network that has. The interface is
named where Zeno can read it, which is on macOS and not through a `ProxyJump` or
`ProxyCommand`.

In `--json` they are `ssh_machines`, one entry each: `daemon`, `host`, `state`, `detail`,
`interface`, `preferred_interface`, `ssh_round_trip_ms` and `daemon_round_trip_ms` (medians),
`ssh_round_trip_worst_ms`, and `daemon_adds_ms`. `ssh_problem` and `daemon_problem` say why a time
is null.

The daemon on this machine holds the SSH connections, so this works with no window open. Run
inside a pane on an SSH machine, it lists none. It is also left out when several Zeno apps
answer, each with its own daemons; `--socket` picks one.

`zeno daemons reconnect MACHINE` opens a new SSH connection in place of the one there is, or
at once where Zeno was waiting to try again or a login was refused. Panes on that machine pause
until it is up, with their agents running. Port forwards keep their addresses, though connections
open through them break, as does a `zeno cp` under way. It returns once the reconnect has begun,
and `zeno daemons` shows how it went.

**Nothing here ends a daemon, and nothing ever will.** A process holding somebody's live agent
is the wrong thing to reap on a schedule, in a tool whose promise is that agents outlive the
app. The census exists so that ending one is deliberate.

`remembered` in the `--json` answer is `false` when Zeno has nowhere to write records, and
then the empty list means nothing was written down rather than that the machine is clean.
