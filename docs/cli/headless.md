# Running Zeno without showing it

`zeno --headless` runs the whole app with windows that are never shown. It puts no window, Dock
icon, menu bar, prompt or notification on the Mac it runs on, and never takes the keyboard, the
clipboard or the front app. Its windows still lay out and draw, so
`zeno window screenshot --out window.png` pictures one. Use it to try Zeno, or to check a change to
it, on a Mac somebody is working on. Several run side by side, each with a home and daemon of its
own.

The flag belongs to the app, not to this command: pass it to `Contents/MacOS/zeno` in `Zeno.app`, or
to `.build/debug/zeno` in a checkout.

## Starting one

Give it a home nothing else uses, with a short path: a socket's path may hold 103 bytes, and the
daemon's lives in the home.

```sh
export ZENO_HOME=/tmp/zeno-qa-1
/Applications/Zeno.app/Contents/MacOS/zeno --headless >/tmp/zeno-qa-1.out 2>&1 &
app=$!
zeno --socket "$ZENO_HOME/state/command-$app.sock" window
```

`--socket` is needed from a pane, where `zeno` otherwise reaches the Zeno that made the pane. Inside
the headless Zeno's own panes, `zeno` reaches it without being told. Commands that ask a daemon
rather than a window, such as `zeno msg` and `zeno ui`, refuse `--socket`. Set `ZENO_DAEMON_SOCKET`
for those, to the socket `zeno daemons` lists for the headless Zeno. To have every command reach the
headless Zeno from a pane, set both `ZENO_SOCKET`, to the socket above, and `ZENO_DAEMON_SOCKET`. A
pane already has both, naming its own Zeno, and a command refuses a pair that names two.

It exits 1 with the reason, and starts nothing, when:

- there is no `ZENO_HOME` or `--home`
- the home is `~/.zeno`, or a directory inside or around it, symlinks followed
- a Zeno with windows has used the home, or another Zeno is running in it

It ignores `ZENO_CONFIG`, `ZENO_STATE`, `ZENO_COMMANDS`, `ZENO_COMMAND_SOCKET`, `ZENO_TAB_HOLDERS`
and `ZENO_LOG_FILE`, which could point it at another Zeno's files. Settings come from `config.toml`
in its home, which may be a copy of somebody's own: each `[[daemon]]` that is an SSH machine or has
a socket outside the home is left out, because it may be the daemon their Zeno is using.

A home it has used stays headless. Zeno will not open a shown window there, and
`zeno window new` will not start the app for one.

## Ending one

Send the app `SIGTERM`. Its daemon and panes outlive it, as they do when any Zeno quits. Before
that, `zeno daemons` with the same `--socket` prints the command that ends the daemon; run it once
its panes are done with.

Upgrading the app it runs from quits it too. The installer prints its home and does not start it
again.

## Using its mouse and keyboard

`zeno input` clicks, drags, scrolls and types in a headless Zeno's window. Points are measured from
the window's top left corner, so a place in a screenshot is its pixel divided by two.

```sh
zeno input click 120 48                    # --button right|middle, --count 2, --mods cmd+shift
zeno input drag 400 40 900 500             # --steps 10
zeno input move 120 48                     # for what shows only under the pointer
zeno input scroll 600 400 --dy -300        # negative for further down
zeno input key cmd+shift+p                 # spelled as in config.toml
zeno input type 'cargo test'               # and `zeno input key enter`
zeno input menu 'Split Right'              # from the open menu, or from the menu bar
```

A drag may end outside the window, where letting go of a pane opens it in a window of its own. A
file on an SSH machine, dragged out by its link or its row, is copied to `dropped-outside/` in the
instance's home, as it would be to a Finder window. A file on this machine is not, since the Finder
would copy it by itself. What is dragged never touches a pasteboard of the Mac's, so a drag works in a
sandbox that refuses them too.

A click lands on whatever is in front there: a sheet, a card or a menu before the window under it.
One that opens a menu prints its items, a line each, and `--json` adds the class of the view that
took the click. With a menu open, choose from it by title with `zeno input menu`, by clicking the
item where a screenshot shows it, or close it with `zeno input key escape`. Until then nothing else
is taken, in any window. A path such as `'Window > Conversations'` names an item in a submenu.

Keys go to whatever has the keyboard in the window, which a click moves as it does in a shown Zeno.
While the quick terminal is open it has the keyboard: keys sent without `--window` go to it, and
keys for a window you name are refused until it is put away.
The pointer and modifiers are the instance's own: the person's mouse passing over its hidden window
does nothing.

A Zeno with windows refuses all of these, since a person has its mouse and keyboard. To type to an
agent in one, use `zeno pane send`.

## What it does instead of reaching the person

Everything a shown Zeno would have put in front of somebody is written to the run log, in `logs/`
under the home, as a `headless.swallowed` entry. `what` says which kind it was, and the other
fields hold what would have been shown:

| `what` | Would have |
|---|---|
| `notification` | posted a macOS notification, with this title and body |
| `beep`, `sound` | made a noise |
| `open_url`, `open_application` | opened this address or app |
| `activation`, `dock_attention` | come to the front, or bounced in the Dock |
| `global_hotkey` | registered this shortcut across every app |
| `daemon` | followed this daemon, which is outside its home |
| `full_screen`, `minimize`, `window_drag`, `hide` | moved or hidden its window |
| `open_panel` | asked for a file; answered as cancelled |
| `alert`, `modal_window` | stopped everything for an answer; answered as cancelled |

An alert attached to a window is not in that list. It opens over the window as a sheet, and a
screenshot shows it. Copy and paste use a clipboard of the instance's own. Web pages in canvases
play no video or sound, and `zeno upgrade` is refused.

Once a second it asks macOS whether any window of its own is on screen. If one ever is, it logs
`headless.window_shown` and ends itself with exit code 70.

**A pane's shell is an ordinary shell.** `open`, `osascript`, `say`, `pbcopy` or a program with
windows, run in a headless Zeno's pane, reaches the person's Mac as it would from any terminal.

## What it cannot tell you

These need the window server or the person, so check them in a Zeno that is shown:

- panes on an SSH machine
- coming to the front, and the keyboard moving between Zeno and other apps
- full screen, Spaces, and more than one display
- files dragged from the Finder, and what another app finds on the pasteboard of a drag
- files dropped on the page in a canvas, which gets nothing
- input methods, such as those for Chinese and Japanese, and dictation
- macOS notifications and global shortcuts
- how smooth an animation is
- translucent backgrounds, which show what is behind the window
- choosing from a web page's `<select>` or another pop-up button, whose list never opens; the run log
  says `popup_menu`
- a click or a drag on something SwiftUI draws: a card, the find bar, a conversation or the setup
  sheet. `zeno input` refuses it. Text typed into the find bar arrives, and its chords work. To
  press a card's buttons from the keyboard, open `View > Focus Overlay`, move with `tab`, and press
  `space` or `return` (or answer the card directly with `zeno ui respond`)
- menus as macOS draws them; a screenshot shows an open one as a plain list
