<p align="center">
  <img src="packaging/readme-icon.png" width="128" alt="">
</p>
<h1 align="center">Zeno</h1>
<p align="center">
  A macOS terminal for running several AI coding agents at once,<br>
  where every pane tells you what its agent is doing.
</p>

<p align="center">
  <img src="packaging/readme-screenshot.png" width="900" alt="A Zeno window: the agent list down the left showing working, blocked, and done agents across four tabs, beside a working agent, an agent waiting on a decision, and a shell running a dev server.">
</p>

Works with any terminal coding agent: Zeno ships adapters for Antigravity, Claude Code, Codex, and
OpenCode (hook state, context usage, session resume, and message wakes), and reads working,
blocked, and idle states off the screen for [other harnesses](docs/cli/harnesses.md) with no setup.

## Why Zeno

- **Every agent's state at a glance.** The sidebar and each pane header show whether an agent is
  working, blocked on you, waiting on its own build, stuck, done, or idle.
- **One key to whichever needs you.** `cmd+shift+a` jumps to the agent that has waited longest,
  blocked ones first, in any window. Every row also shows its numbered chord: `cmd+1` goes to the
  first tab, and pressing `2` with `cmd` still down goes to its second pane. Notifications take
  you straight to the pane that asked.
- **Local and SSH agents in one window.** Add an SSH host in `config.toml` and its panes appear
  beside your local ones, including split into the same tab.
- **Sessions that outlive the app.** A background daemon owns the terminals, so quitting Zeno,
  closing the lid, or dropping the VPN leaves your agents running. Reopen Zeno and every window
  and pane comes back.
- **A real terminal underneath.** Every pane is a
  [libghostty](https://github.com/ghostty-org/ghostty) surface with GPU rendering and native macOS
  shortcuts (`cmd+d` splits, `cmd+t` opens a tab, `cmd+f` searches). There is no prefix key.
- **A CLI agents can drive.** Every pane has `zeno` on its `PATH`, pointed at the window holding
  it, so an agent can inspect other panes, spawn helpers, exchange messages, and read back output.

## Install

Requires Apple Silicon and macOS 26.4 or newer.

```sh
brew install --cask amterp/tap/zeno
```

This installs `/Applications/Zeno.app` and puts `zeno` on your `PATH`. To upgrade later, choose
**Upgrade zeno** in the app menu or run `zeno upgrade`; your agents keep running.

## Driving Zeno from the CLI

Every action the keyboard can take has a CLI command, and agents inside a pane can run them
directly:

```sh
zeno window                                        # list tabs, panes, callsigns, and states
zeno pane new --down --run claude                  # split below and start an agent
zeno msg post --to otter "run the test suite"      # message a pane by its callsign; wakes it when idle
zeno pane wait --pane otter --until idle,blocked   # block until it finishes or needs input
zeno pane read --pane otter                        # read back its output
```

Run `zeno docs` for the built-in reference, or browse [`docs/cli/`](docs/cli/overview.md).

## Configuring

Configure Zeno in `~/.zeno/config.toml`. Every key is optional:

```toml
option_as_alt = "left"         # send opt+key to the terminal instead of typing accented characters

[[daemon]]
id = "devenv"                  # attach an SSH host alongside local panes
host = "devenv"

[notifications]
done = false                   # notify on blocked agents, not finished ones

[keymap]
core.split_right = "cmd+d"     # Ghostty defaults wherever Ghostty has one
core.close_pane = ""           # unbind a shortcut while keeping the action

[font]
family = "Fira Code"
size = 13
```

Saving applies changes live to open panes; `zeno config check` validates the file from a terminal.
See [`docs/configuration.md`](docs/configuration.md) for every setting and
[`docs/cli/harnesses.md`](docs/cli/harnesses.md) for harness adapters.

## Contributing and license

Read [`AGENTS.md`](AGENTS.md) before contributing, [`docs/architecture.md`](docs/architecture.md)
for how it is built, and [`docs/origin.md`](docs/origin.md) for why it exists.

Licensed under the [Apache License 2.0](LICENSE).
