# muster-daemon-data

What `muster-daemon` gives every shell it starts, beyond the binary: Ghostty's terminfo entry and
Ghostty's shell integration for bash, zsh and fish. The daemon reads this directory from beside its
own executable, or from `--data`. Muster sends it with the daemon when it installs one on another
machine.

Everything here is copied unchanged from Ghostty, at the commit Muster pins, except `bin/ghostty`,
`bin/muster`, `bin/muster-open` and `plugins/`, which are Muster's. None of it is compiled into the
daemon.

`plugins/` holds the built-in Lua plugins, copied from the repository's `plugins/`: each one a
directory the daemon loads at start (`docs/lua-plugins.md`, section 10.1).

`bin/ghostty` is what Ghostty's shell integration calls for its `ssh-terminfo` and `ssh-env`
features, `ghostty +ssh`, which installs the terminfo entry on the host a pane sshes to. It hands
that to `muster-daemon ssh`, Muster's port of it, and passes anything else to a real `ghostty` on
the PATH if there is one. It is Muster's own file beside Ghostty's scripts, never a change to
them.

`bin/muster` runs the `muster` in Muster's own commands directory, `~/.muster/bin`, and
`bin/muster-open` runs `muster open -- "$@"` for remote panes whose `BROWSER` is `muster-open`.
The daemon turns on the integration's `path` feature, which appends `bin/` to a pane's PATH once
the login profile has run, so both commands are found in a pane whose profile set PATH outright, as
Debian's `/etc/profile` does.

| Path | License |
|---|---|
| `terminfo/` | MIT, `LICENSE-ghostty` |
| `bin/ghostty` | Apache-2.0, Muster's own |
| `bin/muster` | Apache-2.0, Muster's own |
| `bin/muster-open` | Apache-2.0, Muster's own |
| `plugins/` | Apache-2.0, Muster's own |
| `shell-integration/fish/` | MIT, `LICENSE-ghostty` |
| `shell-integration/bash/bash-preexec.sh` | MIT, as its upstream licenses it (the file carries no header): bash-preexec by Ryan Caloras, https://github.com/rcaloras/bash-preexec |
| `shell-integration/bash/ghostty.bash` | GPL-3.0-or-later, `GPL-3.0.txt`; based on kitty's bash integration |
| `shell-integration/zsh/.zshenv` | GPL-3.0-or-later, `GPL-3.0.txt`; based on kitty's zsh integration |
| `shell-integration/zsh/ghostty-integration` | GPL-3.0-or-later, `GPL-3.0.txt`; based on kitty's zsh integration |

The GPL files are their own source. Each carries its license header, and Ghostty's repository at
https://github.com/ghostty-org/ghostty holds them under `src/shell-integration/`.
