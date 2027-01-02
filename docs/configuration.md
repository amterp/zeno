# Configuring Zeno

Everything Zeno owns lives in `~/.zeno`, and `ZENO_HOME` moves the lot. Your optional
`~/.zeno/config.toml` holds the settings. `[[daemon]]` blocks name the machines a window attaches to, `[keymap]`
rebinds any of Zeno's own actions, `[font]`, `[colors]` and `[cursor]` decide what the
window looks like, `[notifications]` decides which agents interrupt you, and the rest decides
what a keystroke becomes on its way to a pane.

On a fresh Mac install, Zeno offers setup when the first window opens. **Help ▸ Set Up Zeno…**
opens the sheet again. Setup shows optional macOS permissions, previews themes, checks local coding
agents, and lists your current shortcuts. Drag the running Zeno app into the privacy pane macOS
opens for you. The Developer Tools row opens System Settings so you can check the grant there.

The Ghostty import reads the XDG and macOS Application Support config paths and previews compatible
fonts, built-in themes, hex colors, cursor settings, terminal behavior, and keyboard shortcuts.
Partial ANSI palettes override the corresponding entries in your Zeno config or selected theme.
Zeno reports skipped shortcuts, including chords that conflict with bindings in your Zeno config.
Choose **Ask an Agent** to copy a migration prompt for skipped settings or another terminal.

One directory rather than a file in each of the XDG trees, because Zeno's surface is meant
to be discovered rather than taught - an agent that can list one directory needs no
documentation to find the whole of it. `XDG_CONFIG_HOME` and its family move nothing of
Zeno's.

The run log is the one exception: it goes to `~/Library/Logs/zeno/`, where macOS keeps app
logs, until `ZENO_HOME` is set, which moves it to `logs/` in that home with everything else.
If Zeno itself traps, libghostty captures the crash in sentry's cache instead of writing a macOS
crash report and flushes a `.ghosttycrash` dump to `~/.local/state/ghostty/crash` (or
`$XDG_STATE_HOME/ghostty/crash`) on the next launch, which names that dump on stderr and in the
run log (`app.previous_crash`).

**You can split `config.toml` across files.** Put `include` above the first table header. This
example starts with shared dotfiles, then reads machine-local settings and snippets if they exist.

```toml
include = ["~/dotfiles/zeno.toml", "?local.toml", "?conf.d/*.toml"]

[font]
size = 15
```

Relative paths start beside the file that lists them. `~/` starts at the home directory of the
person running Zeno. A `*` matches within one path component, and Zeno reads the matches
in lexicographic order. To match names beginning with a dot, start the pattern component with
a dot. A leading `?` skips an absent file or a glob with no matches. An
unreadable or invalid file still causes a refusal. Includes can nest eight levels deep and read
up to 64 included files. Zeno refuses cycles and shows the chain of paths.

Later includes override earlier ones, and the file that lists them overrides all of them. In the
example, `size = 15` wins even if another file sets it. Tables merge by key, so a shared font
family still applies. Ordinary arrays replace earlier arrays. A `[[daemon]]` or `[[schedule]]`
with the same `id` replaces the whole earlier block in place. A `[[directory]]` does the same
when its `path` matches after trimming trailing slashes. `init.lua` and the local `plugins/`
directory still live beside the main file.

Package commands find pins in included files too. `zeno pkg update` can move a pin in the
main file when that file supplies the whole effective package declaration. Bulk updates skip
other included declarations. To remove a package, remove its declaration from each include
that names it. `zeno pkg add` puts new declarations in the main file.

Saving an included file or creating a previously missing optional file triggers a reload.
If any file is invalid or the merged settings conflict, Zeno keeps the last valid config
and reports where to fix the error. `zeno config check` checks the same files.

```toml
option_as_alt = "left"         # never (the default) | always | left | right
resize_step = "20c"            # per resize chord: cells (c) or points (px). Omit for the
                               # daemon's own step. The unit is required.
scroll_multiplier = 1.5        # scales what the trackpad or wheel reported
hide_pointer_while_typing = true  # until the mouse moves; off by default, as in Ghostty
clipboard_write = "deny"       # allow (the default) | deny: may a program set the clipboard
open_urls = "deny"             # allow (the default) | deny: may programs open URLs
release_track = "nightly"      # stable (the default) | nightly: which releases an upgrade installs
canvas_policy = "offline"      # unrestricted (the default) | offline | no-scripts: an HTML canvas
name_sessions = false          # the default true: naming a pane names its agent's session
resume_agents = false          # the default true: a restart brings an agent back in its session
reopen_closed_minutes = 10     # the default 60: how long a closed pane can be reopened; 0 for never
persist_scrollback = false     # the default true: a pane's scrollback is saved to disk for a restart
human_name = "Alex"            # what messages call you beside @human; omit for your login name
sync_harnesses = true          # copy ~/.zeno/harnesses/ to each SSH machine; off by default
refresh_adapters_at_launch = true  # refresh harnesses' copies of adapters at launch; off by default
pane_padding = 2               # points between a pane's text and its edges; 0 fits the most rows
scrollback_bytes = 20000000    # history a pane keeps; omit for 50 MB, Ghostty's own default
theme = "tokyo-night"          # a shipped theme, a theme name from disk, or a TOML file path

[[daemon]]
id = "devenv"                  # Zeno's name for the machine, in the agent list and the logs
host = "devenv"                # an ssh destination; omit for a daemon on this machine
color = "#4a90d9"              # its swatch in the agent list; omit for one drawn from its id

[shell]
command = "/opt/homebrew/bin/fish"  # omit for whatever this machine thinks your shell is
mode = "login"                 # auto (the default) | login | non_login
ssh_terminfo = true            # the default: ssh gives a host the terminal's terminfo entry
ssh_env = true                 # the default: ssh tells a host the terminal's name and colors
sudo = false                   # the default: sudo keeps the terminal's terminfo; needs SETENV
command_done_after_seconds = 5 # the default: a plain pane's command this long ends done or error
ignore_commands = ["ssh-wrap"] # programs a plain pane never shows as its command; [] by default

[keymap]
core.split_right = "cmd+d"     # the default; Ghostty's, wherever Ghostty has one
core.split_left = "cmd+opt+d"  # ships unbound, as it does in Ghostty
core.zoom = "cmd+shift+return"
core.close_pane = ""           # unbound - the action stays, the shortcut goes

[text]
"shift+enter" = "\n"           # this chord sends these bytes, whatever the encoder would say

[font]
family = "Fira Code"           # omit for whatever monospace this machine would have picked
size = 13

[colors]
background = "#282c34"
foreground = "#ffffff"
cursor = "#f5e0dc"
cursor_text = "#1e1e2e"        # the character under the cursor
selection_background = "#414868"
selection_foreground = "#c0caf5"
bold = "#e5c07b"              # bold text; omit and it keeps whatever colour it already had
divider = "#4a4a4a"            # the line between two regions; omit for the platform's
focus_ring = "#bb9af7"         # which pane has the keyboard; omit to follow the macOS accent
agent_working = "#7aa2f7"      # the seven agent states, on a pane's header and its row's icon
agent_blocked = "#ff9e64"      # each optional on its own; omit for the one Zeno ships
agent_stuck = "#ff79c6"        # its program has stopped reading its input
agent_waiting = "#7c7fd8"      # idle, and waiting on work it started itself
agent_done = "#9ece6a"
agent_idle = "#565f89"
agent_unknown = "#3b4261"      # also a pane whose machine cannot be reached
context_empty = "#565f89"      # the ring beside a row, with none of the context used
context_full = "#f7768e"       # and with all of it; the ring moves between the two as it fills
palette = [                    # the ANSI sixteen, all of them or none
  "#000000", "#cc0000", "#4e9a06", "#c4a000",
  "#3465a4", "#75507b", "#06989a", "#d3d7cf",
  "#555753", "#ef2929", "#8ae234", "#fce94f",
  "#729fcf", "#ad7fa8", "#34e2e2", "#eeeeec",
]

[cursor]
style = "block"                # block | bar | underline | hollow
blink = true                   # omit to let the program in the pane decide

[notifications]
blocked = true                 # an agent waiting on you
stuck = true                   # an agent whose program has stopped reading its input
programs = true                # a program in a pane asking to notify you (OSC 9, OSC 777)
messages = true                # a message for you from an agent (`zeno docs msg`)
done = true                    # an agent that finished while nobody was looking
muted = false                  # silences all five, without forgetting which you wanted

[animation]                    # how panes open, close, move, zoom and float on macOS
style = "push"                  # "push", "bloom", or "instant"
push_ms = 200
bloom_ms = 100

[plugin_ui]                    # how much of a window plugin overlays may take
allow_spotlight = true         # false draws no spotlight, and no ring in its place
stack_gap_pt = 8               # between cards in one corner's stack, 0 to 64
max_stack_height_pct = 35      # of the container's height, before a stack folds
max_window_coverage_pct = 25   # of the window's area, across every stack in it
max_overlays_per_publisher = 8 # 1 to 64
max_card_bytes = 4096          # text in one card, 256 to 65536
max_updates_per_second = 20    # each publisher's, 1 to 1000
link_preview_delay_ms = 150    # the pointer rests this long before a plugin loads a link's card

[message_banners]              # where messages for you stand in the main window
position = "top_right"         # any of the nine an overlay's "at" takes, top_left to bottom_right
inset_pt = 8                   # from the window's edges, 0 to 64

[ssh_latency]                  # when to warn that an SSH machine is slow to answer
warn_above_ms = 500            # three answers in a row slower than this raise the warning
clear_below_ms = 300           # two in a row within this clear it
measure_every_seconds = 15     # 0 times nothing and warns of nothing

[callsigns]                    # the words a new pane is called by
add = ["milo", "pixel"]        # words of your own, drawn beside the built-in ones
exclude = ["birch"]            # built-in words never to draw

[telemetry]                    # a record of how Zeno is used, kept on your machines
enabled = true                 # false records nothing from then on
retain_days = 365              # older records are deleted, a month at a time
max_disk_mb = 256              # and the oldest first once a directory holds more than this
```

`[keymap]` is partial, so a file that names one action rebinds one action. Chords are
modifiers and a key, in any order and any case, spelled the way you would say them: `cmd`,
`opt`, `ctrl`, `shift`, and `left`, `return`, `f5`, `[`. Core actions are named `core.<binding>`
(for example `core.split_right = "cmd+d"`): `new_window`, `reopen_window`, `close_window`, `new_tab`,
`next_tab`, `previous_tab`, `split_*` for each direction, `close_pane`, `reopen_pane`, `next_pane`,
`previous_pane`, `next_in_roster`, `previous_in_roster`, `focus_*` and `resize_*` for each
direction, `numbered_chord_1` to
`numbered_chord_9`, `focus_asking`, `focus_back`, `focus_forward`, `omni_bar`, `omni_bar_actions`,
`rename_pane`, `compact_pane`, `clear_pane`, `restart_agent`, `restart_pane_type`, `start_pane_type_over`,
`mark_unread`, `hide_pane`, `quiet_pane`,
`rename_tab`, `close_tab`, `hide_tab`, `move_pane_to_new_tab`, `find`,
`find_next`, `find_previous`, `copy_mode`, `focus_overlay`, `send_message`, `close_conversation`, `zoom`, `equalize_panes`, `scroll_to_top`, `scroll_to_bottom`, `scroll_page_up`,
`scroll_page_down`, `jump_to_previous_prompt`, `jump_to_next_prompt`, `select_all`,
`clear_screen`, `reset_terminal`, `increase_font_size`, `decrease_font_size`, `reset_font_size`, `canvas_focus_url`,
`canvas_reload`, `canvas_back`, `canvas_forward`, `toggle_sidebar`,
`reload_config`, `reconnect_ssh`, `show_shortcuts`, `set_up_zeno`, `quit_and_close_sessions`, and
`upgrade_zeno`. On macOS these become menu items, which is where the
platform dispatches a key equivalent from - so a rebound action moves in the menu too, and
System Settings can move it again. A chord with `cmd` or `ctrl` works from the numeric keypad as
well, on the keypad key that types the main-row key's character; the keypad's `+` stands for
`=`, the key it is printed above, so `cmd` and the keypad's `+` is `increase_font_size`.

The keypad's Enter is Enter everywhere Zeno reads it, with any modifiers or none: in every chord of
this file and of a plugin's panes, and in Zeno's own views, where `cmd` and either Enter sends a
message. To give it something else to do, bind `NumpadEnter`, as in `"cmd+NumpadEnter"`. Wherever that
chord works, it goes before every chord on `enter`, whichever of them is in this file and which is a
pane's. A program in a terminal and a web page still get the key that was pressed when nothing is bound
to it. A shortcut in `[global_keymap]` or `[quick_terminal]` is for the one key it names.

A quoted key names an action the same way a nested one does: `"core.split_right" = "cmd+d"` and
`core.split_right = "cmd+d"` are one line written two ways. Write each action once; a file that
names one both ways has its `[keymap]` refused, since only one of the two could win.

Bind a Lua plugin action by its qualified ID in `[keymap]`, for example
`wake.snooze = "cmd+shift+s"`. The binding uses the action's defaults.

Use `[[keymap.bindings]]` to give a chord its own arguments. Each block takes the built-in
action ID (or its short name), or the plugin's qualified ID. This example binds a split on `build`
and passes a duration to a plugin:

```toml
[[daemon]]
id = "build"
host = "build.example.net"

[keymap]
"core.split_down" = "cmd+d"

[[keymap.bindings]]
action = "core.split_down"
chord = "cmd+shift+d"
args = { machine = "build" }

[[keymap.bindings]]
action = "wake.snooze"
chord = "cmd+shift+s"
args = { minutes = 20 }
```

The ordinary split chord still works, and the second split chord uses `build`. Only the four
built-in split actions take `machine`. The machine must be named in `[[daemon]]`. If that daemon
is disconnected when you press the chord, Zeno refuses the split. Plugin actions
receive the arguments in the block. Use a different chord for each binding, including any
`[text]` chord. When you use includes, a later `[[keymap.bindings]]` list replaces the whole
earlier list, as `[[links]]` does. `[global_keymap]` takes plain chord strings.

**Ghostty's own binding actions are here, on Ghostty's macOS chords.** Scrolling to the top
or bottom (`cmd+home`, `cmd+end`) and by a page (`cmd+pageup`, `cmd+pagedown`), jumping to the
prompt above or below (`cmd+shift+up`, `cmd+shift+down`, which needs Ghostty's shell integration
to know where prompts are) and `select_all` (`cmd+a`) happen in the pane's surface, which holds
its history. `clear_screen` (`cmd+k`) and `reset_terminal` (unbound, as in Ghostty) are carried
out by the pane's daemon, which holds its terminal: clear_screen drops the history and has a
shell at its prompt draw it again, and on the alternate screen it does what Ghostty does - hands
the key to the program. `equalize_panes` (`cmd+ctrl+=`) is Ghostty's `equalize_splits`: every pane
in the tab comes out the same size, which is what `zeno pane resize --equalize` does. Ghostty's
`text:`, `csi:` and `esc:` are `[text]` here. The rest of
Ghostty's actions are about its own windows, tabs and clipboard, and are not offered; a
`[keymap]` line naming one is refused, and names Zeno's equivalent where there is one.

**`omni_bar` is `cmd+p`, and `omni_bar_actions` is `cmd+shift+p`.** The omni bar opens over the
window and searches every pane in every window, hidden ones included, by callsign, name, agent,
directory and what it is doing; a pane whose callsign holds what you typed always comes first.
Every action in the menu comes after the panes, and starting with `>` lists actions alone, which
is what `omni_bar_actions` opens it with. Return goes to the pane or does the action, as its row
or its menu item would. `cmd+k` stays `clear_screen`, as in Ghostty and every macOS terminal.

With a pane selected and multiple daemons attached, the omni bar offers **Split Right on
<daemon>** and **Split Down on <daemon>** for each machine. The new pane opens beside the
selected pane and runs on the machine you chose.

**Both renames have a chord.** `rename_pane` is `cmd+shift+n` and `rename_tab` is
`cmd+shift+r`, R for rename. Neither is Ghostty's, and Ghostty's macOS chords leave both alone.
`rename_tab` used to ship unbound, on the theory that a tab is named once and a pane several
times an hour; tabs turned out to be renamed often enough to want one.

Ghostty has `split_left` and `split_up` as actions and
binds neither, so Zeno does the same rather than inventing a shortcut for them - they are in
the menu, one click away and one `[keymap]` line from a chord.

`new_floating_pane` (`cmd+opt+return`) opens a shell over the current tab. `toggle_floating_pane`
(`cmd+opt+shift+return`) minimizes or restores the tab's last float in stack order. The pane menu
and omni bar offer `float_pane`, `float_pane_in_window`, `tile_pane`, `minimize_floating_pane`,
`restore_floating_pane`, `raise_floating_pane`, and `lower_floating_pane`. Bind any of them in
`[keymap]`. `float_pane_in_window` floats the pane over its window, where it stays on screen
through a tab switch, and the other five act on such a pane as they do on a tab's float.

`move_pane_to_new_tab` is the third, and that one is Zeno's own call rather than Ghostty's: it
is the newest of them, and a chord invented for an action nobody has asked to reach by keyboard is a
chord taken away from whatever wants it later. It takes the pane the keyboard is on out of its
split and gives it a tab of its own, in one request - the CLI's `pane move --new-tab` is the
same act with a name for the tab.

`close_tab` is the fourth, and that one is unbound because of what it does rather than because
nobody has asked for it: it ends every pane in the tab, and a chord that destroys several panes
is one somebody reaches by accident. `cmd+w` stays on `close_pane`, where the damage is one
pane and the muscle memory is everybody's. Closing a pane that runs an agent asks first, however
it is closed from the window - the chord, the menu item, or Close Pane in a right-click menu on a
pane, a tab or an agent row - and Return confirms; a plain shell closes at once. Close Tab asks
the same way when any pane in the tab runs an agent. `zeno pane close` and `zeno tab close`
never ask.

`reopen_window` is the fifth. `cmd+shift+t` is what a browser puts on reopening what `cmd+w`
closed, which in Zeno is a pane, so the chord is `reopen_pane`'s: it brings back the pane closed
most recently, while its daemon remembers it (`reopen_closed_minutes`, below). Binding it to a
window as well would make one keystroke mean two things. The menu carries `reopen_window`, and
`zeno window reopen` is the same act from a script.

`quit_and_close_sessions` is the sixth, and it is the only one unbound for safety rather
than for parity. Quitting Zeno leaves every session running - that is the whole promise, and `cmd+q`
does it - and this is the other answer, for when you are finished for the day and want the
agents to stop too. It asks first, naming every machine and the directories its panes are in,
because it is the one thing in Zeno that ends somebody's work. Bind it if you want to, and
know that everything else here is undone by doing it again and this is not.

`reset_terminal` is the seventh, as it is in Ghostty: it throws away the pane's screen and modes,
and a chord for that is one somebody finds by losing their screen.

`compact_pane` is the eighth, and Zeno's own: Ghostty has nothing like it. It compacts the
context of the agent in the pane the keyboard is on, at its next idle, empty prompt, and its menu
item, Compact Agent, is greyed out while that pane runs no agent its daemon can compact. It
keeps nothing in particular; `zeno pane compact` is the way to say what to keep. `clear_pane`
goes with it: Clear Context empties that agent's context instead, greyed out the same way, and a
chord for it would be one somebody finds by losing a conversation (`zeno pane clear`).

`hide_pane` and `quiet_pane` are the ninth and tenth, Zeno's own for the same reason. Hide Pane
takes the pane the keyboard is on out of the window into the Hidden list, its agent still running.
Quiet Pane stops that pane raising anything for you, and is checked in the menu while it is quiet
(`zeno docs agents`, "Out of sight").

`upgrade_zeno` is the eleventh: it is reached for once a release, and a chord for it would be
taken from something used every day. Upgrade Zeno in the app menu and `zeno upgrade` are the
same act (`zeno docs overview`, "Upgrading").

`restart_agent` is the twelfth. It ends the agent in the pane the keyboard is on and resumes its
session, asking first unless the agent is idle with nothing unread, so a chord would mostly open a
question; its menu item, Restart Agent…, is
greyed out while that pane's agent has no session Zeno can resume (`zeno docs agents`,
"Restarting an agent").

`restart_pane_type` and `start_pane_type_over` start what the focused pane's type runs again, the
second without what the type had saved (`zeno docs agents`, "Restarting a pane's type"). Neither
ships with a chord. Their menu items, Restart Pane Type and Start Pane Type Over, are there only for
a pane whose type runs code of its own.

`core.mark_unread` marks the focused pane's idle agent unread. Mark as Unread ships without a
default chord. Set one under `[keymap]` to use it from the keyboard.

`hide_tab` is the fourteenth, for the reason `hide_pane` is: Hide Tab takes the tab the keyboard
is in out of the window with every pane in it, splits kept, and showing any of its panes brings it
back whole.

**The mouse's back and forward buttons go back to the pane you were on, and forward again.**
Every pane the keyboard lands on is recorded, however it got there, so a step back can change
tabs or machines, and a pane that has closed is stepped over. The buttons work wherever the
pointer is in the window, and they go to Zeno even over a program that uses the mouse.
`focus_back` and `focus_forward` are the same walk on `cmd+opt+[` and `cmd+opt+]`, beside
`cmd+[` for panes and `cmd+shift+[` for tabs.

**Closing a pane takes you back to the pane you used last in that tab**, on either machine. Hiding a
pane or moving it to another tab does the same.

**`cmd+1` to `cmd+9` go to a tab, and the press after one goes to a pane inside it.** `cmd+2`
moves you to the second tab the moment you press it. Keep `cmd` down and press `3`, and you land
on that tab's third pane. A tab's number is its place in the window's tab order, counted across
every machine, and a pane's is its place inside its tab.

**Let go of the modifier to stop at the tab.** Release `cmd` after `cmd+2` and the sequence is
over, so `cmd+2`, let go, `cmd+3` is two tab jumps rather than a tab and a pane. The sequence
lasts exactly as long as your thumb is down, so you cannot be left in a mode you have forgotten
about. Whichever modifier the nine chords are bound with is the one that ends it, so rebinding
them to `ctrl+1` moves that too.

Everything else that ends a sequence still ends it - a keystroke into a pane, another chord, a
click, `Escape`. Nothing times out. And a tab holding a single pane does not start one at all:
`cmd+2` onto it lands on the only pane it has and stops there, because there is nothing inside
to choose between.

**A window holding one tab numbers its panes.** Naming the only tab there is spends a press on
nothing, so with one tab `cmd+2` reaches the second pane in one press - with one tab, a pane's
place in the window and its place inside the tab are the same number. The moment a second tab
appears anywhere in the window - you make one, or you attach a machine that brings its own -
`cmd+2` means the second tab again, and every pane row in the agent list grows a second digit as
it happens. That the chord changes meaning under you is the real cost of this, and it is why
the chords are drawn beside the rows at all: what reaches an agent is something you read rather
than remember.

**Every row in the agent list shows the whole chord that reaches it.** A pane in the second tab
reads `2 1`, and pressing those two is how you get there - including when you are looking at
another tab entirely, which is the case this list exists for. The pane digit is the one that
varies down a group, so it is drawn brighter and the tab digit in front of it quieter. A row
nothing reaches shows nothing: a tenth pane in a tab has no second press, and its tab's digit
alone would be a keystroke that lands on that tab's first pane instead. A tab holding one pane
is the other way round - reaching the tab is the whole chord, so its pane reads `2` and `2 1`
would be the first tab.

Nothing in that moves as you type. Press `cmd+2` and the digits stay exactly where they are;
what changes is that the second digit down that tab's panes turns the accent colour, because
those are the keystrokes your hand can make while the modifier is still down. Every other row
stays grey, including the tab captions - so `cmd+2` momentarily not meaning "the second tab" is
said by where the colour is rather than by taking a digit away.

**The panes say their own numbers too.** Hold the modifier after a first press and each pane in
the tab draws its number over itself, large and half-transparent, so you pick between the panes
by looking at them rather than by reading a list at the edge of the window. They are transparent
to the mouse: clicking the number you can see focuses the pane under it, the same as clicking
anywhere else in it. With the agent list closed they are the only indicator, which is the case
the list could never cover.

They wait about a tenth of a second first, which is what keeps a tab jump you make and finish
in one motion from flashing them on the way past.

A zoomed tab is the rough edge. It still starts a sequence when it holds several panes, and you
will see one number, because only one pane is on screen to draw one.

The numbers are positions, so they move when a tab or pane before them opens or closes. That is
the cost of numbering things that churn, and it is the right way round: the order is yours to
arrange, and a number that stayed put when you moved its row would be fighting you. Past nine
they run out, and a tenth tab, or a tenth pane in a tab, is reached by `next_tab`, `next_pane`,
`next_in_roster`, a direction, or clicking its row.

The ways of moving are still different axes. `next_pane` and the four directions reach every
pane the window is **showing**; `next_tab` and `previous_tab` walk the tabs behind those,
including ones no region has on screen. `next_in_roster` and `previous_in_roster`, on
`cmd+ctrl+down` and `cmd+ctrl+up`, walk the agent list a row at a time, across tabs, and wrap:
they land on the rows the list draws, so they step over a folded tab's panes, the Hidden section
and helpers shown as pills, and land on each helper an entry lists under it. Landing on a row does
what clicking it does: a minimized floating pane is restored, and a helper's hidden tab comes back.

Use `zeno pane new --no-sidebar` or `zeno canvas open --no-sidebar` to leave a pane out of the
sidebar, including its Hidden section. In Lua, pass `show_in_sidebar = false` to
`zeno.pane.new` or `zeno.canvas.open`. Sidebar stepping skips these panes. You can still find them
in the omni bar or focus them by callsign. Zeno keeps the setting through a restart or reopen.

The nine actions are `numbered_chord_1` to `numbered_chord_9` in `[keymap]`, and Tab or Pane 1
to 9 in the Tab menu. `zeno focus --place 3` is not one of them:
it goes to the pane `zeno window` prints at place 3, counted down the whole window, because a
script reading that number has to be able to hand it back.

**`numbered_chords` is gone.** It chose between this and an older scheme, where `cmd+3` was the
third pane down the whole agent list. A file still saying `numbered_chords = "tab_then_pane"`
loads, because that is what Zeno now does, and the line can be deleted. One saying `"panes"`
is refused, and the whole file with it: silently turning `cmd+3` from the third pane into the
third tab is the one outcome worse than the refusal. The actions' older names, `focus_pane_1` to
`focus_pane_9` and before them `focus_tab_1` to `focus_tab_9`, are refused too, and the refusal
gives the new name, so `focus_pane_3` is one rename away from `numbered_chord_3`.

**Two things cannot hold one chord, and `[keymap]` is refused rather than one of them losing.**
Three ways that happens: two `[keymap]` actions on the same chord, a `[keymap]` action on a
chord `[text]` also sends bytes for, and a `[keymap]` action on one of the five chords every
pane uses for line editing - `cmd+left` and `cmd+right` for the ends of a line,
`cmd+backspace` to delete to the start of it, and `opt+left` and `opt+right` for word motion.
All three resolve the same way if allowed, and the refusal exists because of how: on macOS an
action is a menu item, and the menu is offered a key equivalent before the keystroke reaches
the window at all. So the shortcut wins every time and whatever it took stops working
silently - `opt+left` rebound to `focus_left` ends word motion in every shell in the window,
with nothing on screen connecting the two.

**A default gives its chord up to yours.** That refusal is about chords the file chose. When
the file gives a default's chord to `[text]` or to another action, and does not name the
default's action itself, the default gives the chord up: the action keeps its menu item without
a shortcut, and the run log says so as `config.keymap.default_given_up`. So a file that sent
bytes on `cmd+k` while `clear_screen` shipped elsewhere goes on sending them, where refusing it
would throw away everything else in the file for a collision nobody in it made. A `[keymap]`
line gives the action a chord back.

**`send_message` is `cmd+return`, and belongs to a text field rather than to the menu.** It sends
the reply written in a banner for a message, or what is written in a conversation's message box. The
banner's field or one of its answers, or a conversation, matches the chord itself while it holds the
keyboard, so it is not a menu key equivalent. While a conversation is shown, `cmd+return` sends its message box
wherever the keyboard is, an answer's button or nowhere in particular included; with neither, it
reaches the pane like any chord Zeno leaves alone. Return in either writes a new line.

**`close_conversation` is `escape`, and belongs to the conversation the same way.** It returns a
window showing a group's conversation to its panes, with the keyboard where it was. The
conversation matches the chord while it is shown, and nothing else does, so `escape` reaches the
pane whenever no conversation is. While an input method is composing in the message box,
`escape` ends the composition and leaves the conversation where it is.

**`find` is Ghostty's search, over the pane's whole history.** `cmd+f` opens a bar over the
pane with the keyboard and puts the keyboard in it, `return` and `shift+return` there or `cmd+g`
and `cmd+shift+g` anywhere walk the matches, and landing on one scrolls the pane to it and marks
it. `cmd+f` again, or `escape`, closes the bar and gives the pane the keyboard back. It searches the screen that is showing, as Ghostty does: a pane
whose program has taken the whole terminal - an agent harness, an editor, anything on the
alternate screen - is searched as that one screen, and its history is searchable again once
the program gives the terminal back. In a pane of rows with a list it searches the whole list, off
the screen too, and a match selects its item.

**`copy_mode` moves a cursor through a pane's screen and scrollback and copies text without the
mouse.** `cmd+shift+c` (or **Pane → Copy Mode**, the omni bar, or `zeno action run
core.copy_mode`) enters or leaves copy mode on the focused terminal pane or pane of rows, whether local, SSH,
floating, on the alternate screen, or running a program that captures the mouse. Inside copy
mode, `hjkl` and the arrow keys move a cell at a time, `w`/`b`/`e` move by word, `0`/`^`/`$`
jump within a line, `ctrl+u`/`ctrl+d` and `ctrl+b`/`ctrl+f` (or Page Up/Down) scroll by half and
whole pages, `g` and `G` jump to the top and bottom of scrollback, `/` opens the find bar and
returns to copy mode when closed, `v` (or Space), `V`, and `ctrl+v` toggle character, line, and
block selection, `o` swaps selection ends, `y` (or Return, or `cmd+c`) copies the selection and
exits, and `escape`, `q`, or `ctrl+c` always exits without copying. No keystroke in copy mode
reaches the pane's program, and incoming program output keeps arriving without moving what is
selected. Text delivered without a key - pasting, dictation or non-key input method commits, and
dropped files - leaves copy mode first and then goes to the pane as usual.

**`cmd`-click a link in a pane to open it**, whether it is an address on the screen or an OSC 8
hyperlink a program printed. Web links open even while a program has captured the mouse; ordinary
clicks still belong to that program. Web and mail links open on this Mac, from a devenv pane too. A path
opens only from a pane on this Mac, since from a devenv it names a file over there; and a file
that would run code when opened, or a link hiding invisible characters, is refused with a beep.
A hyperlink to another app's scheme, such as `vscode://`, asks first, because the screen shows
its text rather than where it goes. The rules are Ghostty's. The pointer turns into a hand over
a link a click would open, and the link it is over shows at the pane's bottom left, so a
hyperlink's target can be read before it is opened.

**A row in the agent list says two things, and you write the first one.** Underneath is what
the agent calls itself - Claude sets its terminal title to what it is working on, so the row
reads `chasing a flaky test` while it does - and on top is what to call the pane, which starts
out as its directory and the harness in it. `rename_pane` replaces that with anything you like,
emoji included: `🔥 payments spike`. Double-clicking a row asks the same thing, which is worth
knowing because the rows most worth naming are the ones no split is showing.

An unnamed pane's first line is already its directory and harness, so its second line carries
only what the state says and, with more than one machine attached, which machine; hover the row
for the whole path. Once a pane is named its second line ends in its directory.

**Drag a row and the pane moves with it.** Dropping one agent's row on another exchanges the
two, so the list you arrange is the window you get - and the numbers move with them, since a
chord reaches whatever sits at its place now. Drop a row on one in a different tab and the agent
joins that tab, landing directly behind the row you dropped it on.

**Every pane has a header, and a pane is dragged by it.** The header is the line across the top
of a pane: the chord that reaches it as keycaps, the state as a shape, its callsign and name, the
state's word and how long it has held, and a bar for how full its context is. A blocked or stuck
agent's header is tinted, as its row is, so a split says which agent is which without the list.
A narrow pane gives up its directory and then its context bar, and a pane under 60 points tall
draws no header at all. Panes stay flush against one another; the only border a pane has is the
ring around the one the keyboard feeds.

**Grab a pane by its header and drop it on another pane's edge.** Drag the pane over another and
the half nearest the pointer lights up: drop there and the pane goes to that side, the two sharing
the space half each - which is how a side by side pair becomes one above the other. The header is
the only way to start one, so a drag anywhere else in a pane is still a selection, or the program's
when it uses the mouse. A pane too short for a header is dragged by its row in the agent list. A
pane dropped on a row or a tab caption in the agent list does what a row does there, and a row
dragged out of the list onto a pane's edge goes to that side too.

**A header on the window's top row also moves the window.** It sits where a titlebar would, so there
the pane is dragged by its identity at the left - the keycaps, the icon, the callsign and the name,
which a pill marks while the pointer is over them - and the rest of the line moves the window as a
titlebar does. Double-clicking that part zooms the window and puts it back, or does what the
double-click setting in System Settings says, with Fill taken as Zoom. A click anywhere on it still
puts the keyboard in that pane. A header below another pane is the pane's from end to end, and a
floating pane is dragged by its whole header.

**The header's two buttons are at its right end.** The ellipsis, shown while the pointer is over
the header, opens the pane's menu, the one a right-click opens. On a zoomed pane, the zoom mark
beside it puts the tab back.

**A group's conversation takes the terminal's colors, since it replaces the panes.** Its background
and text are `[colors] background` and `foreground`, with the secondary text, the hairlines and the
accent worked out from them so that every pair keeps 4.5:1 contrast. Each author has an avatar in a color taken from who they are - the pane
id for an agent in a pane, the name for anybody else - so an agent keeps its color in every group and
window; two members can share one. Those colors appear on avatars only, never in the agent list,
where color means a state. A message to you has an accent bar and a "To you" tag, and a member shows
the keys that reach its pane.

**The message banner is drawn the same way**, over the panes: the author's avatar, who wrote it and in
which conversation, the time with seconds, the answers numbered, and a reply field with the chord that
sends on a cap. The first banner is drawn in full; the rest fold into one line, "2 more, from cactus
and lynx", and Show draws them again. A banner you are writing a reply in is never folded.

You can drop a pane on another pane's edge, a pane row, or a tab caption across machines. The
dragged pane keeps running on its own machine and moves within the layout. You can also drop a
pane on an edge in another Zeno window. Dropping on itself, on a divider, or on empty space in a
window does nothing, and `Escape` cancels.

Drop a pane outside every Zeno window, on the desktop or another app, to open it in a new window
there. Drag it by its header or by its row in the agent list; a tab caption does not do this. Past
the window's edge, what follows the pointer becomes the new window's outline. The pane keeps running,
on the machine it was on. If it is the only pane in its window, the window itself moves there, except
in full screen, where nothing happens.

An exchange rather than an insertion, because an arrangement has no "between": two panes side
by side can trade places, and there is no other reading of dragging one onto the other. Nothing
is stored to make this work - the daemon rearranges its own tree and the list is a view of it,
so the order survives quitting Zeno the way the panes themselves do.

The two lines age differently, and that is the point of having both. A name is written down by
the daemon, so it survives quitting Zeno and survives the daemon restarting; a title belongs
to the program, so a restart loses it until the agent sets one again. Naming something never
costs you the second line. Naming it nothing - an empty field - gives you the directory back.

A second line is drawn only for a pane with an agent in it, and only when the title says
something the first line does not. A plain shell sets a title too, usually the directory you
are already reading, and fifteen rows of that would be thirty lines saying fifteen things.

`option_as_alt` is the one that decides whether `opt+t` reaches an agent. macOS treats option
as a composing key, so by default it produces `†` and a program waiting for `alt+t` never
hears it. Naming a side keeps accented characters on the other hand. `[text]` is the escape
hatch beneath all of that: a chord bound there sends exactly those bytes and no encoder is
consulted. It is keyed by chord where `[keymap]` is keyed by action, because an action has
one chord and text has no name to key on.

The other root keys are small answers a terminal is expected to let you change, each one line
because each is one value. `resize_step` sets how far a resize chord moves a split divider or
changes the size of a floating pane. Omit it to use the default step.
`scroll_multiplier` scales whatever your trackpad or wheel reported, so `1` is the device's
own answer and `0.5` is half of it - a multiplier rather than a line count, because how big
one notch is belongs to the device. It scales both what the pane scrolls and what a program
that asked for the wheel is sent, so a notch moves `less` as far as it moves the scrollback.
`pane_padding` is the space between a pane's text and its edges, one number for both axes; `0`
is what fits the most rows into a window of fifteen agents. `clipboard_write` decides whether
a program may set your clipboard, which is how `tmux`, `vim` and an agent over ssh copy (OSC
52); `deny` drops those writes. Reading the clipboard is never offered to a program, since
that would hand any process in a pane whatever you copied last.

`open_urls` defaults to `"allow"`. Setting it to `"deny"` refuses `zeno open` requests, including
from attached SSH machines, and new URL documents from `zeno canvas open` or `write`. It also refuses
a plugin's `zeno.open_url` and URL canvases, and the same requests from API clients. Zeno sends the
setting to attached daemons speaking protocol 1.25 or later, which enforce it on plugins and their
public API.
A cmd-click on a custom URL rule obeys the setting because the rule builds its destination from a
template. Clicking a URL printed in the terminal opens the address you clicked. Existing URL
canvases follow `canvas_policy` when loading pages.

<a id="release-tracks"></a>`release_track` decides which releases **Upgrade Zeno** and `zeno upgrade`
install. Every release starts as a nightly, and one that holds up in use for a few days is promoted to
stable, as the same download. `"stable"`, the default, installs only promoted ones. `"nightly"`
installs the newest release, promoted or not. The next upgrade follows the saved setting, with no
relaunch. Changing back to `"stable"` installs nothing older: Zeno stays at its version until a newer
one is promoted.
Zeno 0.39.2 and earlier do not know this setting and refuse the whole file over it, so upgrade past
0.39.2 before adding it. `tools/install-release --track nightly`, from a checkout, installs a nightly
over such a version. Homebrew's cask follows stable.

`canvas_policy`
decides what an HTML canvas may do. `"unrestricted"`, the default, runs the document's scripts and
lets the page use the network like a page in a browser. `"offline"` runs its scripts under WebKit's
Lockdown Mode and blocks every load from the network. `"no-scripts"` blocks the network and the
scripts too. Saving a change reloads the HTML canvases already open. Markdown and image canvases
never run scripts and never load from the network, whatever the setting (`zeno docs canvas`).
A URL canvas, which shows a web page, loads only under `"unrestricted"`; under the other two it
shows a page saying so.
`canvas_policy` replaced `canvas_scripts`, and a file that still has `canvas_scripts` is refused:
write `"no-scripts"` where it said `false`, and `"offline"` to keep what `true` did. While the
file Zeno launched with is refused, for this or any other reason, an HTML canvas gets
`"no-scripts"`: nobody can say what a file that did not read asked for.
`hide_pointer_while_typing` hides the pointer as soon as you type into a pane and shows it again
when the mouse moves. It is Ghostty's `mouse-hide-while-typing` under Zeno's word for the
mouse's arrow, since `[cursor]` is the text cursor, and it is off unless you turn it on, as it
is in Ghostty.

**`resize_step` takes a unit, and it is required**: `"20c"` is twenty cells, `"150px"` is a
hundred and fifty points. Two units because neither one is right for everybody. A cell is
about 8 by 17 points, so one number in cells moves a divider roughly twice as far up and down
as it does side to side, and four symmetric chords that travel visibly different distances is
not what a hand expects. Cells keep their own advantage: they survive a font size change,
where a distance in points does not, and `cmd+=` is a thing people press. Requiring the suffix
on both is what makes having two safe - a bare `20` meaning cells beside a suffixed `"150px"`
is a form you have to know rather than read. `c` rather than `cells` follows kitty, which
spells this same ambiguity that way.

Two consequences worth stating rather than leaving you to find. The bare `resize_step = 2`
that Zeno used to take no longer parses, and the refusal hands you back both spellings of
the number you already chose. And Ghostty's `cmd+shift+h=resize_split:left,150` becomes
`resize_step` here rather than a chord that carries its own argument, because on macOS an
action is a menu item and a menu item has one key equivalent - so a chord cannot hold a value.
Ghostty's `150` is pixels; write `"150px"` for the same distance, and `"150c"` will move a
hundred and fifty *cells*.

**A distance is exact against one divider and short against a nested one.** What the daemon
moves is a divider's share of what it divides, so Zeno turns your distance into a share of
the region the chord happened in - exact when that region holds one divider on the axis you
are resizing along, and less than you asked for when the divider you are moving splits only
part of it. The alternative is Zeno keeping its own copy of the pane tree to work out which
divider a direction refers to, which is a large thing to carry for a number that is already
close, so this is a known limit rather than an oversight.

On a focused floating pane, `core.resize_right` and `core.resize_down` grow the pane to the
right or down. `core.resize_left` and `core.resize_up` shrink it along those axes. The top-left
corner stays in place. The size stays within the window and stops shrinking at a tenth of the
available width or height. A float already smaller than that can still grow. Drag any edge or
corner when you want to resize from that side. The pointer shows which way the edge moves.

`pane_padding` stays a bare number of points, which is a decision rather than an oversight: a
unit is worth its cost only where two of them are genuinely plausible, and nobody wants
padding measured in cells.

`[font]`, `[colors]`, `[cursor]`, and `[chrome]` are optional. A terminal color you omit uses
the selected theme's value, then the renderer's default. Set all 16 ANSI colors when you set
`palette`. `divider`, `focus_ring`, the `agent_*` and the two `context_*`
sit with the pane colours even though Zeno rather than the renderer paints them, because you
pick colours all at once and which piece of code holds the brush is not something you should
have to know.

### Custom terminal links

`[[links]]` matches terminal text with an Oniguruma regular expression and builds a URL from
the match. Hold Command over a match to see the preview at the bottom left of the pane.
Cmd-click to open its URL. Zeno applies its hyperlink policy and forwards SSH loopback
addresses through the clicked pane. Under `open_urls = "deny"`, the window explains why the
URL could not open.

```toml
[[links]]
pattern = 'PROJ-([0-9]+)'
url = 'https://tracker.example/issues/$0'
preview = 'Issue $1'
```

`$0` is the whole match. `$1` through `$9` name capture groups, with an empty value for a group
that did not match. URL substitutions percent-encode the original capture bytes. A URL needs a
literal HTTP or HTTPS scheme and a literal host. Use ASCII or punycode for the host. A literal
port is allowed, and userinfo is refused.

`${1:raw}` inserts a capture into the URL path as written. Use it for nested paths with literal
slashes. A raw capture must be UTF-8 and cannot contain dot segments, encoded separators,
escaped percent signs, or characters that end the path. A preview is plain text. Zeno strips
control and invisible formatting characters from it and truncates long previews. Omit
`preview` to see the expanded URL.

If a match exceeds the expansion limit or a raw capture would leave the URL path, cmd-click
has no effect. Zeno cannot build a destination it can safely open.

An OSC 8 hyperlink wins first, then `[[links]]` rules in file order, then workstation plugin
rules, then the built-in URL matcher. An included `[[links]]` list is replaced as a whole by a
later one. Zeno accepts up to 64 custom rules across both sources and up to 4,096 bytes per
pattern. It bounds templates and expansion at 8,192 bytes. A refused edit leaves the last
accepted rules active and tells you which declaration needs fixing.

Workstation plugins declare rules with `zeno.link_rule`. One list applies to local and SSH
panes. See [Terminal link rules in the Lua contract](contracts.md#516-terminal-link-rules).

### Themes

Set `theme` at the top level of `config.toml`. Zeno ships `tokyo-night`, `onedark-pro`,
`catppuccin-mocha`, `gruvbox-dark`, `rose-pine`, and `catppuccin-latte`. Tokyo Night is the default.

A name looks in `~/.zeno/themes/<name>.toml`, then in each installed package's
`themes/<name>.toml`, then among the built-in themes, so a package's theme replaces a built-in one
of the same name and yours replaces both. If two installed packages supply the same name and you
have none by it, choose the file explicitly. `zeno theme list` names every theme, where the one
in use comes from, and what it replaces. A path can be absolute, start with `~/`, or be relative
to the config file that sets `theme`. For example, `theme = "./themes/my-theme.toml"` looks in
`themes/` beside that file. Saving the selected theme triggers a reload. If a new config or
theme is invalid, Zeno keeps the previous settings.

Share a theme as one Zeno TOML file. `[colors]` accepts the same keys and hex colors as
`config.toml`. The optional `[meta]` table describes the theme with `name` and `author` strings
and an `appearance` of `"dark"` or `"light"`, which sets how macOS draws the window controls,
menus and sheets. When the theme omits `appearance` or the config supplies its own background
under `[colors]` or `[chrome.sidebar]`, Zeno chooses the appearance from the sidebar background.

```toml
[meta]
name = "Evening"
appearance = "dark"

[colors]
background = "#171c28"
foreground = "#e8ebf5"

[chrome.sidebar]
background = "#121620"
raised = "#212a3d"
accent = "#a6bbff"
```

`[chrome.sidebar]` colors the agent list and supplies the default background for pane headers.
`[chrome.header]` overrides pane header colors. `[chrome.surface]` colors the pane area, including
conversations and banners. Each surface accepts `background`, `raised`, `text`, `dim_text`, and
`accent`. When `[chrome.header]` sets `raised`, the pane with keyboard focus uses it. Set the same
keys in `config.toml` to override a theme one key at a time. A `palette` override replaces all 16
colors together. Zeno derives omitted chrome colors and adjusts them where needed to keep text
at 4.5:1 contrast.

The built-in palettes draw on [OneDark Pro](https://github.com/Binaryify/OneDark-Pro),
[Tokyo Night](https://github.com/folke/tokyonight.nvim), [Catppuccin](https://github.com/catppuccin/ghostty), [Gruvbox](https://github.com/morhetz/gruvbox), and [Rosé Pine](https://rosepinetheme.com/).

The tab and pane colors you assign are stored by the daemon. A named hue follows the terminal
palette when you change it. An explicit hex value keeps the same RGB. See
`zeno docs overview` for the commands and accepted values.

**`bold` is the one appearance setting that changes how readable an agent is.** A terminal
paints bold text in whatever colour the text already had, and a harness writes `**bold**` with
nothing else distinguishing it - so a Claude pane reads flat until you give bold a colour of its
own. Omitting it is the behaviour every terminal has by default.

**The colours Zeno invented are yours too, and only in the window.** `agent_working` and its
six siblings are what a pane's header and its row's state icon are painted in; `focus_ring` is the ring
around the pane the keyboard feeds. Each is optional on its own - fixing the one row
you cannot see is not adopting a theme - and leaving one out gives you the colour Zeno ships.

`context_empty` and `context_full` are the two ends of the short bar on an agent's row, which
fills as the agent's context does. Its colour moves from one end to the other as it fills, slowly at
first and most of the way by 80%, so a glance says how close the agent is to compacting rather than
only whether it has passed a line. What ships is the grey of the row's other quiet marks and the
platform's red - red because no agent state is red, so a full bar is never read as an agent
waiting on you.

The default theme sets `focus_ring`. Where neither the theme nor your config does, it follows the
macOS accent, which is a decision rather than a shortfall: the accent is the platform's own answer to which thing has focus, and it already tracks a choice
you made in System Settings. Nothing else on a pane's edge is a color, so whatever your accent
is, focus still reads as focus.

**`zeno window` keeps its own sixteen and honours none of this.** A terminal has sixteen
colours and a hex triple is not one of them, so the alternative was mapping your colour onto the
nearest slot - a judgement that would be wrong for somebody, and Zeno would no longer know what
the legend was. Instead the CLI paints the default legend on everybody's machine, which for an
agent reading it is a feature. `docs/cli/window.md` says the same thing from the other side.

**A `family` this machine does not have is reported rather than ignored.** Leaving `family` out
asks for the renderer's own font and is the design; naming one that is not installed is a
different thing, and it used to look identical - a family name is a string, so `Fira Cod` and
`Fira Code` both paint on a machine with neither. It now appears at the foot of the agent list,
naming the font and saying that panes are using the renderer's default instead. A family that
*is* installed but is not monospaced is reported the same way and for the same reason: the
columns stop lining up, which reads as a Zeno bug rather than a font one. Both are warnings
rather than refusals - a font is wrong only on the machine that lacks it, so refusing the file
would mean one config could not be shared between a laptop and a devenv.

Use Zeno's TOML format for theme files and put font and cursor behavior in `config.toml`.

### Packages

A package is a git repository, or a directory of one, holding harness directories, Lua plugins and
themes, that you name with `zeno pkg add`, which writes a block like this one. Zeno fetches nothing a person did not
explicitly name, and moves a pin only when `zeno pkg update` asks it to.

```toml
[packages.widgets]
source = "https://github.com/someone/zeno-widgets"  # a git URL, or a git repository's path
path = "widgets"               # optional: the directory of the repository the package is in
commit = "0123456789abcdef0123456789abcdef01234567"    # the whole commit id it is pinned to
branch = "main"                # optional: what `update` follows; the source's default otherwise
auto_update = true             # optional, off by default: update it each time Zeno launches
replaces = ["codex"]           # optional: Zeno's own harnesses and plugins it may replace
```

A package whose name has its author's namespace is one block with the name in quotes,
`[packages."alice/widgets"]`; TOML would read `[packages.alice.widgets]` as two tables, and
Zeno refuses it.

A package may add harnesses, plugins and plugin commands of new names freely. Taking the name of
one of Zeno's own harnesses, built-in plugins or a built-in plugin's commands changes how every
agent of that harness is detected and woken, so it needs that name in `replaces`; without it, the
package's copy is not loaded and `zeno pkg list` says what to add. A changed `replaces`
reaches plugins when the file is saved and harness detection at the next `zeno pkg fetch`,
which writes it beside the installed package where every daemon reads it.

A `config.toml` synced from another machine can name a package this one never fetched:
`zeno pkg list` says so, and `zeno pkg fetch` installs it at its pin. `zeno docs
packages` has the commands, what a package holds, and how each layer of its content sits below
yours.

**`[notifications]` is what interrupts you, and all three states are on.** `blocked` is an agent
waiting on you; `done` is an agent that finished while nobody was looking, which is what
Zeno's `done` already means - the state and the notification are asking the same question.
`stuck` is an agent whose program has stopped reading its input, which only somebody can free:
it has its own key so that turning it off leaves `blocked` alone.
Activating one takes you to the pane that raised it, including a pane no split is showing.

A pane you are already looking at never notifies. That is what its header is for, and a
banner about something on your screen is the fastest way to learn that banners are noise.

`programs` is a program in a pane asking to notify you, with OSC 9 or OSC 777, as a build or
a test runner can. Its banner carries the program's own words, since it has said why it wants
you, and it stands until you look at the pane. Notifying again before then raises nothing more,
so a program that notifies in a loop costs one banner. It is on because a program that asks has
decided it is worth it; `programs = false` is for a tool that decides that too often.

`messages` is a message for you from an agent: posted to `@human`, or to a group whose policy
rings you (`zeno docs msg`). While Zeno is in front it draws a banner of its own over the
panes, showing the message with a field to reply in; while it is not, or while it is in front
with no window to draw that banner in, the operating system's banner names the group and who
wrote, and choosing it brings Zeno forward to the group. Either is one per group, replaced by
each new message. It is on because an agent addressing you has
chosen to interrupt you. `messages = false`, or a mute, takes both away and leaves the group
asking, so ⌘⇧A still reaches it; a banner you were writing a reply in stays.

A pane running an agent Zeno recognizes never raises one, whatever this says. Every pane tells
its programs it is Ghostty, and agents that see that notify at the moments their state already
asks about: Claude Code writes "Claude is waiting for your input" once it has sat idle for a
minute, and "Claude needs your permission to use ..." at every permission prompt. Codex can
write one too, as its `notification_method` setting allows. So `done` and `blocked` ask for an
agent, once each, and `done = false` means no banner when an agent finishes. Once the agent
leaves the pane, what its shell runs notifies again.

A bell is never a banner, whatever this says: shells ring for a completion that found nothing,
so a bell marks the pane's row until you look, and bounces the Dock once if Zeno is behind
another app.

`muted = true` is the quiet path for somebody running fifteen agents, and it is a key of its own
rather than setting the others to `false` so that going quiet for an afternoon does not cost you
the answers underneath it. Saving the file is enough: what a mute silences comes
off your screen at the moment you write it. Switching one back on does not bring back what it
silenced, which is deliberate - a notification is about the moment an agent started waiting,
and one that has been waiting ten minutes is already on its row.

Zeno asks for permission once, on the launch after you first install it, and macOS
remembers the answer - System Settings > Notifications > Zeno is where to change it. A
Zeno run as a bare binary out of `.build` has no bundle identifier to be granted permission
against and notifies nothing; it says so in the run log, and `./dev --bundle` is the fix.

`[animation]` sets how panes open, close, resize from the keyboard, move, zoom and float on macOS.
`push` slides pane edges and carries the text with each pane's top-left corner. A zoomed pane grows
over its neighbors and shrinks back over them, a moved pane slides over the others to its new place,
and a new floating pane comes out from its left edge. `bloom` applies the layout immediately and
fades the pane in or out while scaling between 96% and full size. `instant` applies the change
immediately.

`push_ms` and `bloom_ms` take whole milliseconds from 0 to 4,294,967,295. A zero duration makes
that style immediate. Saving the file applies the settings without restarting. With macOS
Reduce Motion on, all changes are immediate. Divider drags, window resizes, tab switches,
minimizing a floating pane, changes made with the `zeno` command, and initial placement are immediate
in every style.

`[plugin_ui]` limits the overlays plugins, `zeno ui overlay` and API clients put over a window.
Cards inside a window or pane share a stack per corner or edge. A stack taller than
`max_stack_height_pct` of its container folds the rest into a count with a Show button, and so does
any card that would take the window's stacked cards past `max_window_coverage_pct` of its area. The
card whose editor has the keyboard never folds. `max_overlays_per_publisher`, `max_card_bytes` and
`max_updates_per_second` bound what each publisher sends; a daemon refuses anything past them and
keeps the last version it accepted. Removing an overlay is never refused. Saving the file is enough.
`link_preview_delay_ms`, 0 to 5000, is how long the pointer rests on a link before a plugin's
function runs to load the link's card.
A plugin keeps a spotlight only while it answers a person: in an action somebody ran from a window,
or in its handler for a button, an answer or an observed change on one of its cards. Any other
spotlight, and every one from `zeno ui overlay` or an API client, is drawn as a ring.

`core.focus_overlay` moves the keyboard to the next card showing in the window, then to each
folded stack's Show button, where Space or Return presses it. Escape gives the keyboard back to
whatever had it. It ships without a chord and is in the View menu and the omni bar.

A card that asks has up to six answers, at most one marked recommended and none picked for you, a
field for a note, or both. The send chord sends what you picked and wrote. Tab and Shift-Tab move
between the field and the answers, Space or Return picks one, and a digit is only ever text. What
you write stays in the app with that card and is never handed to a card that replaces it. A send
that was refused or may not have arrived keeps your words and a Retry button. A card that goes
away while it holds words you did not send stays where it was, with Copy and Discard.

`[message_banners]` puts the banners for messages to you in the main window's stack at
`position`, `inset_pt` points from the window's edges. `position` is one of the nine an overlay's
`"at"` takes (`zeno docs ui`): `top_left`, `top_center`, `top_right`, `center_left`, `center`,
`center_right`, `bottom_left`, `bottom_center` or `bottom_right`. A plugin card in the same corner
stands past them. The `[plugin_ui]` budgets do not apply to banners, which fold only when the
window runs out of room. Saving the file moves them.

`[ssh_latency]` decides when the agent list warns that an SSH machine is slow. The app times one
small request to each SSH machine's daemon every `measure_every_seconds`, over the connection it
already has. An answer that never comes counts as slow, and one slow answer raises nothing. The
warning says how much of the delay is SSH and how much is the daemon, with a Reconnect SSH button
where that could help. Raise both limits for a machine that is always far away. `clear_below_ms`
cannot be above `warn_above_ms`, and a file that lowers only `warn_above_ms` below 300 lowers both.
Saving the file is enough.

`[telemetry]` decides whether Zeno records how it is used, and how much of that it keeps. The
records are lines of JSON on the machine that made them. The app also copies those of each SSH
machine it is attached to, and Zeno sends them nowhere else:

| Written by | File | What its records hold |
|---|---|---|
| the app | `~/.zeno/state/<install>/telemetry/app-YYYY-MM.jsonl` | each action you pick, and whether by chord, menu or omni bar; each of Zeno's own actions a program runs through the app; each config reload that was refused; each time an SSH machine stopped answering; and which version of Zeno it is and how the app is set up: `canvas_policy`, `open_urls`, whether the theme is one of your own, and how many included files, changed chords, `[[schedule]]` blocks and `[[daemon]]` blocks there are |
| each daemon | `~/.zeno/daemon/<install>.telemetry/daemon-YYYY-MM.jsonl`, on its own machine | each action a program or a plugin asks it for, and each plugin command; what happens to each pane, such as created, closed, hidden, crashed, compacted, or a harness seen in it, with the name of its type when Zeno ships that type and `other` when it does not; each plugin, scheduled run, canvas or handoff that failed; and which version of Zeno it is, and the names of the plugins that are on, the plugins that are off, and the harnesses it detects |
| each `zeno` command | `cli-YYYY-MM.jsonl` in that machine's daemon's directory | the command (`pane new`), the names of the flags it was given, its exit code, how long it took, the id of the pane it ran in, and whether an agent ran it, when `$AI_AGENT` says so |

How Zeno is set up is recorded when the app or a daemon starts and again when that changes. The
mouse's back and forward buttons are not recorded, and neither is a chord that a text box or a
conversation handles itself, so an action missing from the records may still be one you use. A
`zeno` command stopped with Ctrl-C leaves no record.

The plugins and harnesses named include your own, and so do the plugin actions, commands and flags.
A record never holds what you typed, the value of a flag, a pane's text, a message, an error's text,
a path, a URL, or the name of a theme, pane, tab or machine. A pane is recorded by the id Zeno
gave it. `enabled = false`
stops the app and every daemon it is attached to, and keeps the files already written. `zeno
telemetry summary` adds the records up and `zeno telemetry clear` deletes them (`zeno docs
telemetry`). The copies from an SSH machine are in `remote/<id>/` beside the app's own records, where
the id is one Zeno drew for that machine's daemon, and they are made when the machine connects and
every 15 minutes. `retain_days` and `max_disk_mb` apply to each directory separately, except that
copies are kept to `retain_days` alone, and both must be whole numbers of at least 1. Files are deleted a whole month at a time, and the current
month's goes too if it alone is over `max_disk_mb`. Saving the file is enough. If the config file is
refused when Zeno starts, the app records nothing until a save fixes it, since the file may be the
one that says not to. A daemon records nothing until the app has first sent it these settings, and
then keeps the last ones sent.

`name_sessions` decides whether naming a pane - the chord, the menu, `zeno pane rename` or `pane
new --name` - also names the session of the agent running in it, which Zeno does by typing the
harness's own rename, `/rename <name>`, at the agent's prompt once it is idle (`zeno docs
harnesses`). It is on because a pane and its session going by one name is the point of naming
either; `false` keeps the pane's name in Zeno, for anyone who would rather nothing were typed
into their agents unasked. It stops only that direction: a session renamed in its harness still
renames the pane, since nothing is typed for that. A pane's callsign
(`otter`, `zeno docs overview`) is never typed into a session either way: a session keeps
its own name until a person names the pane. The daemon is the one that types, so it is handed the
answer as a setting, as `scrollback_bytes` is below.

**Compaction is the `compaction` plugin, and `[plugins.compaction]` holds its thresholds.**
The plugin is Lua that ships with the daemon (`plugins/compaction/`, `zeno docs plugins`): it
reads the thresholds that apply to each pane and decides when to compact and when to nudge, and
the daemon types what it asks for.

```toml
[plugins.compaction]
nudge_at = 60                  # tell an agent to compact itself once its context is this full
compact_at = 85                # compact an agent once its context is this full
```

`compact_at` is how full, in percent, an agent's context gets before Zeno compacts it unasked,
by typing the harness's compact command at its prompt once it is idle and the prompt is empty, as
`zeno pane compact` does (`zeno docs agents`). Once per crossing: an agent compacted at 85%
is not compacted again on its next report at 86%, only after its context has fallen below the
line and crossed it again. It acts on the context the harness's adapter reports, so an agent whose
harness reports none is never compacted by it. Off unless the file says so, because it types into
somebody's agent unasked.

`nudge_at` is how full an agent's context gets before Zeno tells it to compact itself, in a
message from `@zeno` that says how full the context is and gives the command, `zeno pane
compact <what to keep> --then <prompt to carry on>`, without `<what to keep>` for a harness whose
compaction takes none, as Codex's does. An agent chooses a better moment and a better summary than
a threshold does, and agents forget to compact even when their own instructions tell them to, so
the two keys work together: the nudge at a lower percent, `compact_at` above it for the agent
that ignored the nudge. Once per crossing, like `compact_at`. No nudge is sent while a compaction
`compact_at` asked for is waiting to be typed, to an agent whose harness gives Zeno no compact
command (today OpenCode), or when the nudge's percent is not below the `compact_at` that applies
to the same pane, since it would arrive with the compaction. `zeno pane compaction` says which
of these holds for a pane. The plugin judges a pane again whenever the thresholds that apply to it
change, so lowering one under a context already reported acts at once rather than at the agent's
next report.

A percent is of the model's whole context window, for every harness (`zeno docs window`, `facts`),
so it reads lower than Claude Code's own display, which counts against the smaller window Claude
Code compacts at by itself. A threshold above about 60% may never fire for Claude Code: lower it,
or set it in tokens.

`compact_at_tokens` and `nudge_at_tokens` set the same two thresholds as a count of tokens in the
context, for an agent whose adapter reports one (`context_tokens`). A threshold fires on its
percent or its count, whichever the context reaches first, and each key is resolved on its own, so
a directory that turns off `compact_at` leaves a root `compact_at_tokens` in force: set both to
`"none"` to turn the compaction off there. A nudge is withheld for coming too late only when each
of its keys is at or above the compaction's key in the same unit, since a percent and a count
cannot be compared without the window.

```toml
[plugins.compaction]
nudge_at_tokens = 300000
compact_at_tokens = 400000
```

All four keys can be set for one harness and for one directory, as any plugin's settings can, and
a value is a percent, rounded to a whole one, or for the `_tokens` keys a whole count, or
`"none"`, which turns the key off there, as a percent under 1 does:

```toml
[plugins.compaction]
nudge_at = 60
compact_at = 85

[harness.claude]               # by the name Zeno detects a harness under: claude, codex, ...
plugins.compaction.nudge_at = 55

[harness.codex]
plugins.compaction.nudge_at = "none"
plugins.compaction.compact_at = "none"

[[directory]]
path = "~/src/zeno"          # absolute, or under ~
plugins.compaction.nudge_at = 50
```

Before Zeno 0.31 the two were root keys called `compact_at` and `compact_nudge_at`, and the same
keys inside `[harness.<name>]` and `[[directory]]`. A file that still has them is refused, saying
what to write instead.

**`[plugins.conversation]` sets the policy for new groups.** Each setting is optional:

```toml
[plugins.conversation]
delivery = "when_idle"         # or "now", the daemon's own default
may_override = ["@human"]
ring = ["*", "@human"]
allow = ["*"]
membership = ["*"]
```

`delivery` says whether a post reaches an agent at once or once it is idle. `may_override` names
who can override delivery, and `membership` names who can join. `ring` names who a post can wake,
and `allow` names who it can address. Each of those two lists supplies the wildcard sender rule
(`*`). For rules keyed by sender, use `zeno.group_defaults` in Lua.

Omitted fields use the daemon's defaults unless another plugin supplies them. Changes apply to
groups created after the next config reload. Use `zeno msg group set` to change an existing group's
policy.

**`[plugins.models]` colors each agent's model by family.** The `models` plugin shows an agent's
model and effort, such as `opus·XH`, under the context bar in the agent list and in its header,
in its family's color:

```toml
[plugins.models]
claude_color = "#d97757"       # the defaults; a hue by name, #rrggbb, or "none"
openai_color = "#10b981"
google_color = "#38bdf8"
```

A family is read from the model's name (Fable, Opus, Sonnet and Haiku are Claude's; Astra, Sol,
Terra and Luna OpenAI's; Neon, Carbon, Hydrogen, Argon and Flash Google's), or else from the
harness running it. A color the shell can name follows the theme as a tab's does. The list and
header move any color toward the text until it reads on the row, and `"none"` draws the family
in the ordinary text color. `enabled = false` hides the models.

**`[plugins.<name>]` holds a Lua plugin's settings, and the `init.lua` beside this file is a
plugin of your own** (`zeno docs plugins`). Each table takes the keys its plugin's `plugin.toml`
declares, with a value of the type it declares, and every plugin takes `enabled`.
`plugins.<name>.<key>` inside a `[harness.<name>]` or a `[[directory]]` sets a key for that
harness's or that directory's panes. For each pane, and for each key on its own, the most specific
place that sets the key decides it:

1. the pane itself, set with `zeno plugin set` (`zeno docs plugins`), or for compaction with
   `zeno pane compaction` (`zeno docs agents`);
2. each `[[directory]]` whose `path` is the pane's directory or holds it, longest path first;
3. the `[harness.<name>]` block of the pane's agent;
4. `[plugins.<name>]`;
5. the default the plugin's `plugin.toml` gives.

A place that leaves a key out passes the question down the list, so the `~/src/zeno` block above
changes the nudge there and leaves `compact_at` to the harness and the root. `"none"` answers it:
a Codex agent above is neither nudged nor compacted, in any directory that does not say otherwise.
A directory holds a pane by whole path components, so `~/src/zeno` does not hold
`~/src/zeno-4`, and `~` is the home of whoever runs the pane's daemon, which on an SSH machine
is that machine's. Two blocks with the same `path` are refused. Blocks for harnesses and a list of
blocks for directories, because each is a subject with several answers; a directory is a block
with a `path` rather than a table named for it, as `[[daemon]]` is, because a path would have to
be quoted to be a TOML key.

```toml
[[directory]]
path = "~/src/zeno"
plugins.compaction.enabled = false   # init.lua compacts these panes its own way
```

`enabled = false` at the root, in `[plugins.<name>]`, keeps the plugin from loading anywhere; inside
a block it turns the plugin off for that block's panes. `init.lua` is the plugin named `user`, so
`[plugins.user]` holds its settings and takes any key, and it can `require` any other `.lua` file
beside this file by its name, which is pushed with it. A plugin directory in the `plugins/` beside
this file, holding a `plugin.toml`, is pushed too, and replaces a built-in plugin of the same name.
Zeno sends all of it to every daemon it attaches when it reads this file, and again when this
file, a `.lua` file beside it, a test in `tests/`, or a `.lua` or `.toml` file in `panes/` or a
plugin is saved, in their folders too. Any other file of a plugin's that an editor writes in place
waits for `zeno reload`. A daemon keeps the last push, so one that restarts with no window attached
runs it. A daemon from before Zeno 0.31 is sent none, and no compaction thresholds either: it goes
on with whatever thresholds it already held, and `zeno window` says so of its machine. A key the
plugin's `plugin.toml` does not declare, a value not of the type it declares, or a table for a
plugin that is not installed, refuses the file as any key nobody reads does. `zeno-daemon
--no-scripts`, or `ZENO_NO_SCRIPTS=1` in its environment, runs the built-in plugins only, for an
`init.lua` that broke.

The built-in `helpers` plugin waits 10 seconds before it tells a parent about a blocked, stuck or
unreported helper. It tells the parent about a declared wait after 10 minutes, or about one given a
deadline (`report --until-time`) only if it still stands 10 seconds past it. A blocked helper
gets a notice to the person after 30 minutes if the dialog still holds. An orphaned helper closes
after 10 seconds at rest. A helper whose agent crashed is told to its parent once, 10 seconds
after the crash, with the exit status, the signal, and the command that resumes its session.
The notice includes the path to a macOS crash report or a systemd core dump when Zeno finds one.
`notify_crash = false` under `[plugins.helpers]`, or in a harness or directory block, turns that notice
off. Disabling the plugin stops these notices and leaves orphaned helpers open.
`zeno plugin status helpers` reports its state.

`[lua]` sets the budgets every plugin runs under, on every daemon it is pushed to:

```toml
[lua]
memory_mib = 16                # the memory one plugin's Lua may hold, 1 to 1024; 16 if omitted
pane_memory_mib = 16           # the same for the Lua of each pane whose type runs code
handler_instructions = 10000000  # Lua instructions one handler may run, 1,000,000 to 1,000,000,000
```

A plugin past `memory_mib` is stopped, and one handler past `handler_instructions` is interrupted
and counted as a failure (`zeno docs plugins`). Both are for every plugin at once, not one of
them: a plugin that needs more than the default is worth hearing about. A change to either loads
every plugin again, with its store.

`[plugins].max_spawns` limits active `zeno.spawn` children per plugin on each daemon. The
default is 32. Zero refuses all new spawns. Changing this limit reloads plugins and stops their
old spawns. An ordinary settings edit keeps a plugin's children running.

`[plugins].threads` is how many plugins each daemon runs at once, from 1 to 64. The default is half the
machine's cores, at least 2 and at most 4. A plugin that waits on a disk or a window does not count, so
few people need to change this. A change applies at once and loads no plugin again.

`[plugins].pane_lists_mib` is how much memory the lists that a plugin's pane shows may take together,
from 1 to 1024 MiB. The default is 64. Adding more to a list than fits is an error in the plugin, which
names this setting, and leaves the list as it was. A change loads every plugin again.

Two more keys of `[plugins]` limit the panes whose type a plugin defines (`zeno docs plugins`):

```toml
[plugins]
pane_fields_kib = 64           # what the fields of one pane may take, 1 to 1024; 64 if omitted
max_typed_panes = 100          # how many panes whose type runs code each daemon makes, 0 to 1000
```

A new pane past `max_typed_panes` is refused, and those that are there stay. A change to either, or to
`pane_memory_mib`, loads every plugin again.

The built-in `watch` plugin reads its settings at the root of `[plugins.watch]`.
`zeno docs watch` describes the command. Set `enabled = false` in that table to disable it.

| Key | Default | What it controls |
|---|---|---|
| `max_per_pane` | `8` | Active watches owned by one pane. |
| `max_total` | `32` | Active watches on one daemon, including detached watches. |
| `file_poll_interval_ms` | `2000` | Time between file checks. All active file watches on one daemon share a timer. |
| `stream_min_interval_ms` | `5000` | Minimum time between wakes from one stream. `--throttle` overrides it for that watch. |
| `stream_buffer_lines` | `200` | Number of matching lines held while a stream waits to send its next wake. |
| `stream_max_bytes` | `8192` | Bytes held in the same buffer, including line breaks. |
| `unreachable_fail_after` | `"5m"` | How long a watched linked pane may be unreachable before the watch fails. `"0s"` waits indefinitely. |

Edits apply live. Caps affect admission of new watches. Active watches use the new file poll
interval, stream limits and pacing, and lost-link deadline.

The built-in `stalls` plugin reads these durations at the root, under `[plugins.stalls]`. The
group's home uses them for every member, including members on linked daemons.

| Key | Default | When it applies |
|---|---|---|
| `after` | `"2m"` | Before checking an agent with an unread message, and after a second wake before telling the posters. |
| `worked_after` | `"30m"` | Before telling the posters an agent has worked continuously while their message waited. |
| `escalate_after` | `"30m"` | Before telling the person about a stall they can free. |
| `closed_within` | `"1h"` | How recently a pane must have closed to begin a stall notice about it. |

`long_block_after` defaults to `"2h"` and resolves per pane on the pane's daemon. It measures how
long a dialog can stand before the person hears about it when no message is waiting on the pane.
`enabled = false` under `[plugins.stalls]` stops both watches on the daemon. In a harness or
directory block it stops that pane's long-dialog watch. A group can still be held up by an unread
message on that pane. `zeno plugin status stalls` reports the plugin's state.

`long_wait_after` defaults to `"2h"` and resolves per pane the same way. It measures how long an
agent can wait on work it started (`report --waiting`) before the person hears about it, for a
pane nobody made: a helper's long wait goes to its parent, from the `helpers` plugin. The person
is told once for each wait, with what the agent waits on and when its deadline ends the wait, if
it gave one (`report --until-time`). A wait the screen shows, or one that runs out after 10
minutes, never reaches it. `notify_long_wait = false` turns the notice off, for every pane under
`[plugins.stalls]` or for the panes of one harness or directory block.

A pane nobody made whose agent crashed is told to the person once, in Zeno's banner, with the
same facts a helper's parent gets (`zeno docs window` says what counts as a crash). The notice
waits `crash_settle`, `"10s"` by default, so that a pane somebody types into or starts an agent in
straight away raises none, and then up to a minute for a crash report or core dump if Zeno is
looking for one.
Nothing restarts the agent unasked: when its session can be resumed, the notice offers a Restart
it button, which restarts it only while the pane is still crashed, and names Restart Agent and
`zeno pane restart` as well.
`notify_crash = false` turns it off, per pane as `notify_long_wait` is.

`resume_agents` decides what a pane comes back as after its daemon restarts - an upgrade it could
not hand over, a crash, a reboot. A pane always comes back, in its tab and its directory; with
this on, a pane whose agent had reported its session comes back running that session again, as
its harness resumes one (`claude --resume <id>`), with the flags the agent was started with:
`claude --model opus --effort high` comes back as `claude --model opus --effort high --resume
<id>`. The flags are read off the agent's own process when its session is reported, so an agent
started through a wrapper script comes back with what the wrapper passed it, though not through
the wrapper unless the wrapper names its own resume with `ZENO_RESUME`, below. What would start
a session of its own is left out - a first prompt, `-p`, another `--resume` - and when a word in
the flags could be a prompt as easily as a flag's value, only the model and effort go along,
rather than send that prompt again. The daemon's log says, in `daemon.state.resumed`, every pane it
resumed, its program and the names of the flags that went along, never their values, and
`zeno window --json` gives each pane's whole command as `resume`. When the agent exits, or its
session cannot be resumed, the pane drops back to its shell.

An agent that leaves its pane keeps its saved resume for thirty seconds more, though its pane's
record drops `resume` at once. A machine shutting down ends the agents first and the daemon a moment
later, and to the daemon each of them looks like an agent somebody quit; one that dies within the
thirty seconds brings its panes back in their sessions. So a daemon restarted that soon after you
quit an agent yourself resumes the session you quit. Another agent starting in the pane ends the
wait at once. The daemon's log says `session.resume.kept` when the wait starts and
`session.resume.dropped`, with the reason, when a pane stops coming back in a session.

It is on because an agent's work is the point of the pane. Turn it off with `false` and such a pane
comes back as a shell, as every pane did before: a resumed agent runs unattended with the flags it
had, a permission mode that skips prompts among them. A resumed agent is an agent like any other,
so messages that arrived for it while its daemon was down may ring it as soon as it is back.
Claude Code, Codex and OpenCode say how to resume them (`zeno docs harnesses`), and each needs
its adapter, which reports the session. The daemon does the restarting, so it is handed the
answer as a setting, as `name_sessions` is.

Programs can also register a resume command using the
[OSC 7577 Program Resume Protocol](https://www.superlogical.com/rex/docs/build/program-resume).
Zeno requires a signed report from the pane's PTY and a matching `[[rules]]` entry in
`resume.toml`. A recognized harness whose manifest declares how to resume takes precedence.

Put the rules in `resume.toml` beside `config.toml` on the machine that owns the pane
(`~/.zeno/resume.toml`, or `$ZENO_HOME/resume.toml` if set). The daemon does not read resume
rules from `config.toml`; `resume.toml` is the one local file a daemon reads itself, so a
revocation applies when a daemon restores before any window attaches, including on a remote
machine. The daemon validates `resume.toml` at startup, when it accepts a report, and again before
it runs the saved command. Delete or tighten a rule to withdraw permission for a saved report. By
default there are no rules. If `resume.toml` exists and is malformed or unreadable, the daemon logs
a warning (`daemon.program_resume.invalid_rules`) and denies every OSC 7577 resume until the file
is fixed.

```toml
[[rules]]
command = "pi"
executable = "/opt/homebrew/bin/pi"
directory = "/Users/me/src/project"

[rules.flags]
"--session" = { action = "keep", value = true }
"--verbose" = { action = "drop", value = false }
"--unsafe" = { action = "refuse", value = false }
```

The first rule matching the reported command exactly and the resume directory applies. A
directory also matches its descendants. A bare name requires an absolute `executable`. The
program runs only if that name resolves to the configured executable on the launch shell's
`PATH`, skipping relative entries. An absolute `command` can omit `executable`. The daemon uses
the directory in the signed report, the owner's working directory, or the new shell's default
directory, in that order. If the chosen directory is gone, the pane comes back as a shell.

Each flag declares whether it takes a value. `keep` passes the flag and its value unchanged,
`drop` removes both, and `refuse` denies the whole resume. Long flags can put their value after
`=`. A separate value must not start with `-`. Unlisted flags, positional arguments, and short
flag bundles deny the resume. Allow only flags whose values you trust the program to use in an
unattended launch.

`resume_agents` also governs OSC resume on daemon restart. Explicit pane reopen uses the current
trust rules. The launch shell reads its startup files, then a daemon helper checks the rules and
passes the allowed arguments as data. The pane returns to an interactive shell when the program
exits. A successful launch keeps the resume record attached to the new process until it exits or
replaces or clears the record. Look for `daemon.program_resume.denied` at debug level for a policy refusal at
registration, and `daemon.program_resume.skipped` when a saved report fails the launch checks.

`reopen_closed_minutes` is how long a pane somebody closed can be brought back, by
`reopen_pane`, `zeno pane reopen` or the API (`zeno docs agents`). Its daemon remembers the pane
that long, through a restart of the daemon too, and forgets it once it is reopened. An hour by
default: what a closed pane's record holds is small, and a longer window forgives more. `0`
remembers none. A change applies to panes closed after it. The daemon does the remembering, so it
is handed the minutes as a setting, as `resume_agents` is.

`persist_scrollback` decides whether a pane's scrollback outlives its daemon. On, which is the
default, a daemon saves each terminal pane's history to a file, and a pane that comes back after a
restart, or is reopened after being closed, has that history above its new shell. The screen itself
starts blank, as after `clear`. What is saved is the text with its colors and links; a full-screen
program's display, the title and anything printed in the few seconds before a crash are not.

The files are in a directory named after the daemon's socket with `.scrollback` added, one per
pane, on the machine the daemon runs on. Only your user can read them (the directory is `0700`,
each file `0600`), they are compressed, and they are **not encrypted**: a file holds whatever its
pane printed, including a secret a command echoed. On a Mac the directory is marked to be left out
of Time Machine backups. A pane's file is deleted when the pane closes for good, which for a pane
somebody closed is once `reopen_closed_minutes` has passed.

`persist_scrollback = false` stops the saving and deletes every file the daemon had saved, as soon
as the daemon hears of it, so it is also how you take history off the disk. Panes keep the history
they hold in memory. Turning it back on saves each pane again at its next quiet moment. The daemon
does the saving, so it is handed the answer as a setting, and keeps it through a restart with no
window attached.

`human_name` is what messages between agents call you where they show you: `zeno msg who`, and
the framing of `read` and `log`, which a transcript is. It goes beside your address rather than
in place of it - `Alex (@human)` - because an agent reading the transcript has to know what to
put in `--to`, and the address stays `@human`. Omit it and you are called by your login name.
It is one line of at most 64 bytes. The daemon answers the messaging commands, so it is handed
the name as a setting too, every daemon this window attaches included, since the human a devenv
shows is you.

`[callsigns]` changes the words a daemon draws a new pane's callsign from (`zeno docs overview`,
"Pane names"). Zeno ships 400 built-in words; `exclude` takes some out, such as one that is also
your company's or a tool's name, and `add` puts words of your own in. Each word is 3 to 16
lowercase letters, a to z, so that none reads as an address or a numbered repeat such as
`otter-2`. Built-in words never share their first three letters, so three keystrokes pick one,
but a word you add may: `otterly` beside `otter` is fine. `add` cannot hold a word Zeno uses for
itself, such as an agent state (`idle`, `stuck`), `human` or `pane`, nor one shaped like a pane
id, `p` and nine more letters, and a daemon never draws a word that is a live pane's id, since
an address naming an id reaches that pane before any callsign. A word listed twice counts
once. A file that lists a word in both `add` and `exclude`, or that excludes every built-in word
and adds none, is refused. A word in `exclude` that is not built in is ignored, so a file keeps
working when an upgrade drops a word it excluded. Saving the file reaches every daemon the window
is attached to, SSH machines included, and changes only the panes made afterwards; an open pane
keeps its callsign. A daemon from before Zeno 0.37 ignores the table and goes on drawing its
built-in words, and the app logs `daemon.callsigns.not_pushed` for it.

`[shell]` and `scrollback_bytes` are the two Zeno does not act on at all. What a pane runs
and how much of it you can scroll back through belong to the daemon that makes the pane - so
Zeno hands them to the daemon as settings over its own connection. `scrollback_bytes` goes to
the renderer as well, since the surface drawing a pane keeps a history of its own and the two
should hold the same amount. Zeno hands the daemon these as it hands `[font]` and
`[colors]` to the renderer, and sends them again whenever the file changes or the daemon
reconnects. No daemon reads `config.toml` or a general config file of its own; the one exception is
`resume.toml` beside `config.toml` for OSC 7577 trust rules, which a daemon must check locally on
restore before any window attaches. When Zeno ran herdr, you had to learn
that herdr existed and find its config file, and a `default_shell` set for your own terminal
quietly decided what every Zeno pane ran.

When an SSH daemon cannot find the configured shell, new and reopened panes use that machine's
default shell. The daemon records the missing command in its run log once for each configuration.

`ssh_terminfo`, `ssh_env` and `sudo` are Ghostty's shell integration features of the same
names, which every pane's shell gets, and they answer one problem: a program on another machine,
or running as root, that has never heard of `xterm-ghostty`. `ssh_terminfo` has a pane's `ssh`
install the entry in the host's `~/.terminfo` the first time it reaches that host, over a
connection of its own, and remember the host; `ssh_env` sends `TERM` and the terminal's name and
colors along. Both are on, where Ghostty ships them off, because a Zeno pane on a devenv is the
case Zeno exists for, and a host without the entry draws a broken screen. They leave alone any
ssh that opens no terminal on the host, such as `ssh -N` for a tunnel or `ssh -G`. `sudo` wraps
`sudo` to keep `TERMINFO`, pointed at your `~/.terminfo`, where Zeno then puts the entry, so a
root shell finds it. It is off because keeping `TERMINFO` needs a sudoers rule that allows it -
`SETENV`, or `ALL` - and under a rule that names its commands without that, sudo refuses the
command outright. Turn it on where your sudoers rules allow it. With it off, `sudo vim` in a local
pane cannot find `xterm-ghostty` and draws as a terminal it does not know, as in Ghostty with the
feature off: sudo drops the variable that points at Zeno's copy of the entry, and macOS's own
database has none.

Your own `~/.terminfo` wins over the entry Zeno carries, because the terminal database is read
from there first. On a machine where an older Ghostty or Zeno installed `xterm-ghostty`, a pane
uses that one.

`command_done_after_seconds` is how long a command in a pane with no agent has to run before its
end shows `done` or `error` and asks for you, as an agent's finished turn does. A quicker one
leaves nothing behind, so `ls` or a mistyped command never notifies you; `0` counts every command.
Exit 130 and other nonzero exits within two seconds of Ctrl-C also leave no status. The daemon
times the command, and changes to this setting apply to panes already open
(`zeno docs window`, Program status).

`ignore_commands` lists programs a pane with no agent does not show as its command at all, for
the ones that are somebody at a prompt rather than work running. An ssh wrapper to a host without
shell integration is the usual case: it reads `working` for the whole session, and leaving it
reads as a finished job that asks for you. A command is matched by its first word without its
directory, so `ssh-wrap` covers `/opt/bin/ssh-wrap devenv`, whether the shell's integration named
it or the daemon read it from the foreground process. An entry is a program's name, never a path.
Nothing is ignored unless named, since Zeno cannot tell an interactive client from a long job
by its name. A program's own OSC 7501 report and an agent's state are unaffected, and a change
reaches panes already open, including a command running there now.

`scrollback_bytes` is bytes because that is what the buffer is measured in; a line has no
fixed size, so a count of them would be a number that did not mean what it said. Zero is a
real answer - a pane that keeps only what is on screen. Omitted, a pane keeps 50 MB, which is
Ghostty's default.

The limit counts history uncompressed, and a quiet pane costs much less than its limit. The
daemon compresses a pane's history once the pane has written nothing for a quarter of a second,
as the surface does its own. Ghostty puts text-heavy history at a tenth to a third of its size
once compressed, and a full 50 MB of code-like lines measured 3 MB. Reading or replaying history - `zeno pane read`, a window
attaching - restores the part it touches, and the daemon compresses it again once the pane is
quiet.

**Detection rules travel with the app, and `~/.zeno/agent-detection/` is where you correct
them yourself.** A manifest is data describing how somebody else's agent looks on screen, and
those agents change on their own schedule. When Zeno ran herdr, Claude Code moved its busy
spinner from a Braille character to a half-circle while the one rule that could produce
`working` still matched Braille, and eleven agent transitions over a day on two machines never
once said `working`. So a fix to a manifest has to reach a daemon that is already running. The
daemon reads the manifests it was installed with, the app sends its own when it connects, and a file
here beats both. Zeno fetches nothing a person did not explicitly name: a package you added
(`zeno docs packages`) is the only manifest that comes from a network, and only when you ask. A file is one agent's manifest in herdr's format,
named for the agent - `claude.toml` replaces the claude Zeno ships, and a new name adds an agent
Zeno never knew. A file named for a different agent than its `id`, or needing a newer
detection engine than the daemon has, is ignored, and `zeno harness list` and the daemon's log
say why; `zeno harness check <file>` says it before you save the file. A harness directory in
`~/.zeno/harnesses/<id>/` adds a harness the same way, with an adapter beside its manifest, and a
file here beats it (`zeno docs adapters`). The daemon reads
the directory when it starts, looks at it every couple of seconds while it runs, and reads it again
when the app sends manifests on connecting, so a file saved here applies within a few seconds and
ends nothing; only panes running an agent whose manifest changed start their detection over, so
neither an edit nor a reconnect makes a working agent flash idle.

The manifest's keys, the regions a manifest can define (detection engine 21), a variant that
extends another harness's manifest (engine 23), and `ZENO_AGENT`, which names the agent a
wrapper starts, are in `zeno docs adapters`.

**`ZENO_RESUME` names the command that resumes a wrapper's agent.** A wrapper that sets up what
its agent needs - a settings file it deletes once the agent has read it, a proxy in the
environment - loses all of it when the agent is resumed after a restart with only the flags it
passed, so it exports its own way back, with `{session}` where the session's id goes:

    export ZENO_RESUME="mywrapper --resume {session}"
    exec claude --settings "$settings" "$@"

The daemon reads it off the agent's process, as it reads `ZENO_AGENT` (`zeno docs adapters`),
when the agent reports its session, and runs it in place of the manifest's resume. It is words
separated by spaces, with no quoting, so a wrapper whose path holds a space is named through `PATH`;
`{session}` is a word of its own, exactly once, and `{args}`, if it is there, takes the flags that
would have gone along. One that breaks those rules is set aside for the manifest's resume, and the
daemon's log says why in `session.resume.named_unusable`. It applies to an agent whose manifest says
how to resume it, which is Claude Code so far. Without it, a resume leaves out a `--settings` or
`--mcp-config` whose file has gone, so the agent at least comes back, without what the file set up;
the log says which in `session.resume.file_gone`.

`refresh_adapters_at_launch = true` has the app run `zeno harness refresh --auto` once each
time it launches, after any package update has finished, so that a harness which keeps its own copy
of Zeno's adapter, as Antigravity and Codex do, gets this Zeno's after an update. It refreshes
only adapters you have installed or refreshed yourself from the harness directory now in use, and
never a package's or one synced from another machine (`zeno docs harnesses`, What runs a
helper). It is off by default because a refresh runs
programs a harness directory ships and changes the harness's own files without being asked; with
it off, `zeno window` says when a copy differs and `zeno harness refresh <harness>` brings it
up to date (`zeno docs harnesses`). It is about this machine, so the key is read on the one the
app runs on, and nothing refreshes a devenv's copies unasked. The run log says what each launch's
refresh did under `adapter.refresh.finished` or `adapter.refresh.failed`.

**Both work on a devenv too**, where the daemon reads that machine's own
`~/.zeno/agent-detection/` and `~/.zeno/harnesses/`. `sync_harnesses = true` also copies this
machine's `~/.zeno/harnesses/` to every devenv whose daemon Zeno installs, into a directory
there that its daemon reads below the devenv's own harness directories (`zeno docs harnesses`).
Edits under `~/.zeno/harnesses/` sync automatically after the directory stops changing for a few
seconds.
It is off by default because it sends your files to another machine. A `[[daemon]]` with a `host`
starts the daemon of this Zeno's version over there, `~/.zeno/daemon/<version>/zeno-daemon` with its data beside it, or reuses
one still running from last time, agents and all. One left running by an older Zeno is asked to
hand its panes to the new daemon, which keeps every agent running; the same happens on this
machine. Older means a lower version number, and 0.10.1 is the first release whose daemon is
zeno-daemon, so the first handoff between releases is from 0.10.1 to 0.11.0. The first
time, or when that directory holds another build, Zeno copies its own daemon there over the same
ssh connection; nothing is downloaded. Linux on x86_64 or aarch64 and macOS on Apple silicon are the
machines it carries a daemon for, and the run log says so for any other. A daemon Zeno would
start this way that stops answering - a devenv that rebooted, a daemon that was killed - is started
again by the open window, and its panes come back from what it saved. The window needs daemon
protocol 1.20 or later to learn what each pane holds. A managed daemon that speaks an earlier
protocol hands its panes over before the window attaches. When a `[[daemon]]` block names a
`socket`, you manage that daemon yourself. Update it if the window reports an earlier protocol.

**A machine that is slow or away does not hold the window closed.** Zeno waits a second for the
daemons the file names, opens the window without any that have not answered by then, and their
panes arrive when they do. A daemon that cannot be reached is tried again, on the same backoff as a
dropped connection, for as long as Zeno runs; the window says which one is missing and why from
the first failed attempt, and takes that back when it answers, so there is no need to relaunch.
The exception is a daemon that can never start, such as one whose binary is not there: another
attempt would fail the same way, so it is reported once, as an error naming what to change, and
not tried again until Zeno is relaunched.

**Each machine has a color, and its rows in the agent list carry a swatch of it** while the
window is attached to more than one, so a laptop pane and a devenv pane can be told apart
without reading their labels. The color is drawn from the machine's `id`, so the same machine
has the same color in every window and after every launch, from six chosen to stay clear of the
agent-state colors. Six go round quickly, and two machines can land on one: a `color` in either
one's `[[daemon]]` block settles it. Hovering a row names the machine too. A machine's heading,
drawn when it is unreachable or holds no panes, carries the same swatch.

**Saving the file is enough.** Zeno watches it and reads it again, and `cmd+shift+,` or
Reload Configuration asks for the same thing when you would rather say so yourself - the
watcher dispatches that action rather than being a second way in. Colours, fonts, the cursor,
the keymap, `[text]`, `option_as_alt`, `resize_step`, `scroll_multiplier`, `hide_pointer_while_typing`, `clipboard_write`, `open_urls`, `canvas_policy`, `release_track`,
`[notifications]`, `[telemetry]`, `sync_harnesses`, `name_sessions`, `[plugins]`, `[lua]`, `[harness.<name>]`, `[[directory]]`, `resume_agents`, `reopen_closed_minutes`, `persist_scrollback`, `human_name` and a `[[daemon]]` block's `color` all take effect where they are, including in panes that were already open; a shell at its prompt keeps the cursor style its shell
integration started with until a new pane is opened, because shell integration reads its cursor
feature at shell startup. `pane_padding`
reaches panes opened afterwards, because that is as far as the renderer takes it. `[shell]`
reaches panes opened afterwards too, and for the same shape of reason: the daemon takes it when
it builds a pane, so a pane you are already typing in keeps the shell it was made with.
`scrollback_bytes` is split. The daemon applies it to every pane at once, and a lower limit drops
the history past it at once. The surface already drawing a pane keeps the limit it was made
with, and gets the new one when Zeno next makes it a surface, as a relaunch does.
`refresh_adapters_at_launch` is read
only at launch, so a change to it applies at the next one.

For an SSH daemon, use an \`id\` of up to 64 ASCII letters, digits, dots, underscores or hyphens.
If you give it a \`socket\`, use an absolute path on the far machine.

New daemon blocks attach as soon as the file is saved. Editing or removing an SSH block takes
effect on save. Its existing sessions keep running on the far machine. The local daemon keeps
the new SSH configuration, so closing Zeno's app leaves the remaining links up. Save the config
again after fixing a refused login or host key.

Removing or changing an attached local daemon takes effect when Zeno is relaunched. A warning
at the foot of the agent list names the blocks still waiting. Correcting a local block whose
daemon has never attached takes effect on save. A file that will not parse changes nothing at all,
which means an editor that saves halfway through a thought cannot leave you running half a config.
At launch, Zeno opens on this machine's daemon with its default settings, and says at the foot of
the agent list what is wrong with the file until you fix it.

**In a standalone config, either `[keymap]` or `[text]` can be refused alone.** A line Zeno
cannot use refuses that block and the rest of the file still applies, including `[[daemon]]`.
At launch a refused block takes its defaults. On save Zeno keeps both running blocks, since it
checks the file's `[text]` and `[keymap]` for conflicting chords together. The refusal appears
at the foot of the agent list and names the block. When the config uses includes, a refusal in
either block rejects the whole edit.

**`zeno config check` reads the file the way the window does**, without a window: it prints what
would be refused and exits 1, or exits 0 when every setting would apply. `--file <path>` checks a
file other than this install's `config.toml`, and `--json` answers in JSON. Plugin settings are
checked against the plugins this install has; a `zeno` with no daemon beside it cannot see the
built-in plugins, and says it did not check plugin settings.

**A refused file says so at the foot of the agent list**, in the words the refusal itself used,
naming the value and what to write instead. The list opens itself if you had it closed, and
closes again when the last problem clears - a window too narrow for the list at all puts
`· 1 problem` in its title instead. Waving the box away leaves a count rather than silence:
what is outstanding is a fact about your file and not a message you have read, so it goes when
the file parses and not when you dismiss it. That disappearance is how you know a save was
accepted.

Opening a list you closed is the one liberty Zeno takes with your window, and this is what it
buys. Before it, a refused config went to the run log and nowhere else: you could break your
keymap at six in the evening, work all night on default bindings, and never be told - not when
it broke, and not when a later save fixed it.

**A pane that never becomes typeable appears in the same place, and that one is not your
fault.** Your keystrokes reach a pane through a bridge Zeno starts and waits to hear from,
and until it does the pane renders, paints, and throws away everything you type. Five seconds
of that is a problem naming the pane and where to look, so you are told rather than left to
discover it by typing into something that stopped listening. It clears itself if the bridge
turns up late, and it goes with the pane if you close it.

`~/.zeno/state/` is Zeno's to write, and nothing in it should be edited by hand. Arrangements
live under `<install>/windows/` - `release/windows/` for the app you installed - one file per
window rather than one for the machine, and each is rewritten
whenever that window settles: which tabs it was showing, in what order, at what widths; under
`[window]`, whether the agent list was open, how wide, which of its tabs and whether its Hidden
caption and Needs you strip were folded, and how big the window itself was; and one `[[pane]]` row for each pane whose text somebody sized. Delete the
directory and the next launch opens fresh. Nothing about a session is in any of them - what a tab
holds is the daemon's answer, asked again on every launch.

**Drag the agent list's edge to make it wider or narrower**, anywhere from 140 to 480 points.
The width is the window's, written down with the rest of `[window]`, so it comes back on the next
launch and a new window starts at 200. A window too small to give the list its width gives it half
the window instead, and a window narrower than 400 points still puts the list away altogether.

**The agent list's Hidden caption starts folded over the hidden panes.** Click it to open it,
and again to fold it. Folded, it shows how many panes are under it, their helpers included, and
a dot in the most urgent state among them - blocked, then stuck, then done, then working - so a
hidden agent waiting on you still shows. The fold is the window's, kept under `[window]` with
the width.

**A strip under the agent list says who wants you.** One card for each agent that is blocked, stuck,
or finished and not yet looked at, for a program's notification, and for each group holding a
message for you, in the order `cmd+shift+a` walks them: the first card is where that chord goes. A
blocked or stuck agent keeps its card until it no longer is. Once you have looked at it, its card
goes below the ones you have not, and the chord steps from it to the next. A card has the agent's
icon and callsign, what it wants and for how long, the keys that reach it and, for a blocked agent,
the subtitle its row has; a group's has its name and the start of its latest message. Click a card
to go to its agent or open its conversation. A group keeps its card while its conversation is open
with messages below the visible part, and the chord then goes on to the next card. The agent keeps
its row above, so the list does not reorder. The strip is not there while nothing asks, and the
chevron in its header folds it to one line of icons; that fold is kept under `[window]` too. A quiet
pane and anything on a machine that cannot be reached are not in it.

**Each tab in the agent list has a caption and an outline around its panes.** A tab color fills
its caption and colors the outline. An uncolored tab has a plain caption and a neutral outline.
A pane's own color appears as a small chip behind its callsign in the list and in its pane header.
The pane's tint and edge still show its state. Named colors follow the terminal's palette.

A helpers-only tab listed under its parent has no caption or tab color in the sidebar.
If it has a saved color, `zeno window` prints the tab ID and color.

Right-click a tab caption or an agent row and open **Color**. Pick a named hue, choose **None** to
clear the color, or pick **Custom Color…** and click **Apply** to save a specific color.

**Fold any tab in the agent list with the chevron on its caption.** A folded tab keeps its caption
and draws its agents' state icons at the caption's end, in the order the tab lists them. If they
do not all fit, the most urgent keep their icons and a count says how many more there are.
Hovering the caption names each agent and its state. Clicking the caption still shows the tab, and
folding is not hiding: the chords still reach a folded tab's agents, and moving the keyboard into
one unfolds its tab. Each window folds on its own, and the folds are kept under `[window]`; a tab
moved to another window arrives open.

**A window opens at the size and position it was left, and full-screen if that is how you left
it.** The rectangle is written down as the window settles rather than at quit, because quitting
is not how this is usually lost: a crash, a reboot or a stray `kill` costs the same thing, and
the tabs already survive all three. The four numbers are always the size the window goes back to
on the way out of full-screen rather than the display it filled, so leaving full-screen returns
you to the window you had.

The display it was measured on may be smaller now, or unplugged, or arranged somewhere else, so
the rectangle is checked the way a saved tab is. A window whose title bar still lands on some
screen opens exactly where it was, including one deliberately dragged half off the side. One
whose title bar does not - a window saved on a desk monitor and reopened on a laptop alone - is
brought onto the screen it has most in common with, clamped to fit and centred. Nothing on
screen gets you out of a window you cannot grab, which is why that case is worth the move.

Text size is the one appearance setting that is also an action. `cmd+=`, `cmd+-` and `cmd+0`
size the pane you are in and leave the rest alone, and the size you land on is remembered for
that pane under `[[pane]]` and comes back on the next launch. `cmd+0` is the way back to
whatever `[font] size` says, for that pane; `[font] size` itself is what moves all of them. A
pane you sized keeps its difference from it: two points larger stays two points larger.

**One pane, because the panes are not doing the same job.** The claim is a grid you read at a
glance, and a grid with ragged cell sizes is harder to read - so this sized the whole window
for a while, on the argument that the raggedness was the cost. It is the other way round: the
grid is fifteen agents, one of which you are reading closely while the rest you are watching
for a colour, and being able to say which is worth more than the tidiness. A pane a split makes
opens at the size of the pane it was split from, so growing one and splitting it gives you two
you can read.

`libghostty.conf` is `[font]`, `[colors]` and `[cursor]` restated in the renderer's own
format, because libghostty has no way to be handed a value except as a file. Rewritten every
launch, so editing it changes nothing - but reading it answers "what did Zeno actually tell
the renderer", which is the first question when a colour does not take.

The daemon has no such file: what it is told arrives over its connection, and nothing is
downloaded, so Zeno keeps no cache directory either.

## Global Shortcuts on macOS

`[global_keymap]` binds Zeno and Lua plugin actions from any app while Zeno is running. Use the same
action IDs and chord syntax as `[keymap]`, with at least one of `cmd`, `ctrl`, or `opt`.

```toml
[global_keymap]
notepad.toggle = "ctrl+opt+n"              # requires the notepad plugin
"core.split_right" = "ctrl+opt+r"
```

Zeno runs the action in its frontmost window, or the last focused Zeno window if you are in another
app. It brings that window forward before running the action. `core.toggle_quick_terminal` shows
or hides its own panel without bringing the workspace forward. Plugin actions use their default
arguments and must be available in the target window when pressed.

Saving the file updates global shortcuts immediately. Remove a binding or set it to `""` to release
it. When Zeno has focus, global shortcuts take precedence over the same chords in `[keymap]` or
`[text]`. A chord shared by two global bindings, including `[quick_terminal] global_hotkey`, causes
Zeno to reject the edit and keep the running config. If macOS refuses a chord, for example because
another app holds it, Zeno lists the action and chord in Problems. The other global shortcuts still
work.

## Quick Terminal

**Toggle Quick Terminal** in the View menu or omni bar opens a shell in a panel on the display
under the pointer. Press the shortcut again to hide the panel. Zeno keeps the shell running
while the panel is hidden or the app is closed. Exiting the shell closes the pane, and the next
show starts a new shell. The workstation has one Quick Terminal with a single pane. Splits and
SSH Quick Terminals are unavailable.

```toml
[quick_terminal]
global_hotkey = "ctrl+shift+space"
height_fraction = 0.5
hide_on_focus_loss = true
show_in_sidebar = false
```

Zeno ships with `global_hotkey` unset. Set a chord with Command, Control, or Option using the
same syntax as `[keymap]`. The shortcut works from other apps while Zeno is running. If macOS
refuses a new shortcut, Zeno reports it in Problems and keeps the previous shortcut active.
Remove `global_hotkey` to release it. You can also bind `core.toggle_quick_terminal` under
`[global_keymap]` or use `[keymap]` for a foreground shortcut. Assign a system-wide chord in one
table at a time.

`height_fraction` sets the share of the display's usable height, greater than zero and at most
one. The panel takes the usable width. `hide_on_focus_loss` hides the panel when you click away.
Set `show_in_sidebar = true` to show an unnumbered row once the pane exists. Click the row to
open the panel. All four settings reload when you save the file.

Run `zeno action run core.toggle_quick_terminal` to toggle the same panel from the CLI.

## Schedules

Use `[[schedule]]` for a recurring command you want to keep in config. You can put the blocks in
`config.toml` or load them with `include = ["?schedules.toml"]`.

```toml
[[schedule]]
id = "nightly-backup"
cron = "0 3 * * *"
command = ["make", "backup"]
cwd = "~/src/site"
catch_up = "6h"
daemons = ["local", "devenv"]
enabled = true
```

`id` follows the same rules as `zeno schedule add --id`. `cron` takes five fields and reads
the target daemon's time zone. Each string in `command` is one argument. The command runs
directly. Use an absolute `cwd` or start it with `~/`, which expands on the daemon's machine.
Omitting `cwd` uses that machine's home directory. `catch_up` defaults to `"0s"`.

Use `daemon` for one target or `daemons` for a list. Omit both to use `local`. Other targets
are the IDs of `[[daemon]]` blocks in the merged config. When the config names several local
daemons, `local` uses the one named `local` or the first local daemon in the file.

Zeno sends the merged declarations when a daemon connects and when you save the config or
an included file. To disable an inherited schedule, replace its block with the same `id`,
`cron`, and `command` and set `enabled = false`. To remove a declaration, remove it from the
files that name it. A running command can finish after its schedule is edited or removed.

A daemon keeps its last accepted declarations on disk. When no window is open, `zeno reload`
reads the config and sends plugins and schedules to the local daemon. Use `zeno reload --all`
to also reach configured SSH daemons whose links are up. A disconnected daemon uses its cached
definitions until it can receive an update. Disable its jobs and reload while it is reachable
before removing the machine from the config.

`tools/run-checkout` sets `ZENO_DISABLE_CONFIG_SCHEDULES=1` so a checkout using a linked
config skips schedule pushes. Pass `--with-schedules` as its first argument to publish that
checkout's declarations. A daemon keeps any declarations it has already
accepted from that checkout until the checkout sends an update.
