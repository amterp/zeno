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

Supports Antigravity, Claude Code, Codex and OpenCode.
[Add any other terminal agent yourself](docs/cli/harnesses.md#adding-a-harness-zeno-does-not-support).

## Why Zeno

- **A great terminal first.** Fast, native macOS splits and tabs, powered by
  [libghostty](https://github.com/ghostty-org/ghostty).
- **Every agent's state at a glance.** See who is working, done, or blocked, and jump
  straight to whoever needs you.
- **Local and remote agents in one window.** Panes on an SSH machine sit beside local ones.
- **Sessions that outlive the app.** Quit Zeno or lose your SSH connection, and your agents keep
  running.
- **A CLI your agents can drive.** They can open panes, start helper agents, and message each other.
- **Yours to reshape.** Change the shortcuts and themes, script Zeno in
  [Lua](docs/cli/plugins.md), or [build a pane of your own](docs/cli/pane-type-guide.md), as the
  file browser is built.

## Install

Requires Apple Silicon and macOS 26.4 or newer.

```sh
brew install --cask amterp/tap/zeno
```

Or download `Zeno-<version>-arm64.zip` from the
[latest release](https://github.com/amterp/zeno/releases/latest) and drag Zeno to Applications. It is
signed and notarized.

To build it yourself, run this in a clone or an unzipped copy of the source:

```sh
./tools/install-from-source
```

It needs Xcode, [Rust](https://rustup.rs) and about 10 GB of free disk, and names anything missing
before it builds. Building took 27 minutes on a busy 10-core Mac. It asks before installing at
`/Applications/Zeno.app`. macOS asks for Zeno's permissions again after each build, unless you have a
Developer ID to sign with.

### Upgrade

Your agents keep running through an upgrade.

- **Installed with Homebrew or from the ZIP:** choose **Upgrade Zeno** in the app menu, or run
  `zeno upgrade`. To get new versions almost daily, before they have proven stable, put
  `release_track = "nightly"` at the top of `~/.zeno/config.toml`. That needs a Zeno newer than
  0.39.2 ([how to get one](docs/configuration.md#release-tracks)).
- **Built from source:** pull, or unzip the newer source into a new folder, and run
  `./tools/install-from-source` there. The app menu's upgrade replaces your build once a release with
  a higher version is out.

## Getting started

1. **Open Zeno and follow the setup guide.** It connects your coding agents, helps you bring over
   your terminal settings, and lets you pick a theme.
2. **Take the tour.** The setup guide offers it at the end, and it stays in the Help menu.
3. **Let your agent show you the rest.** Zeno's full reference is built in. Start your agent in a
   pane and give it this:

   ```text
   Read `zeno docs`, then onboard me to Zeno. Explain the main concepts and how they
   fit together, so I understand what Zeno is and what it can do for me. Then help me
   onboard my setup to leverage Zeno.
   ```

## Contributing and license

Read [`AGENTS.md`](AGENTS.md) before contributing, [`docs/architecture.md`](docs/architecture.md)
for how it is built, and [`docs/origin.md`](docs/origin.md) for why it exists.

Licensed under the [Apache License 2.0](LICENSE).
