<p align="center">
  <img src="packaging/readme-icon.png" width="160" alt="Zeno's icon">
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

- **A great terminal first.** Every pane is a real, GPU-rendered terminal powered by
  [libghostty](https://github.com/ghostty-org/ghostty), with native macOS splits, tabs, and
  shortcuts. There is no prefix key.
- **Every agent's state at a glance.** See who is working, blocked, stuck, or done, and press
  `cmd+shift+a` to jump to whoever needs you.
- **Local and remote agents in one window.** Panes on an SSH machine sit beside local ones, even in
  the same tab.
- **Sessions that outlive the app.** Quit Zeno or drop the connection, and your agents keep
  running. Every pane is there when you come back.
- **A CLI agents can drive.** An agent can open panes, start helpers, message other agents, and read
  what they print.
- **Yours to reshape.** Rebind every shortcut, change themes, and script Zeno in
  [Lua](docs/cli/plugins.md): add actions, commands, and cards, or react to what your agents do.
  Several of Zeno's own features are Lua plugins you can turn off or replace.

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
