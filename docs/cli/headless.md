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
the headless Zeno's own panes, `zeno` reaches it without being told.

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
- files dragged from the Finder
- input methods, such as those for Chinese and Japanese, and dictation
- macOS notifications and global shortcuts
- how smooth an animation is
- translucent backgrounds, which show what is behind the window
- menus as macOS draws them; a screenshot shows an open one as a plain list
