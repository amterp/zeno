# Packages

A package is a git repository, or a directory of one, holding harness directories, Lua plugins and
themes. Muster fetches nothing a person did not explicitly name: only the packages you add, each
pinned in `config.toml` to a commit that only `muster pkg` moves.

    muster pkg add https://github.com/someone/muster-widgets
    muster pkg add https://github.com/someone/muster-things --path widgets
    muster pkg add ~/src/my-muster-things --name mine --branch dev
    muster pkg list
    muster pkg update widgets
    muster pkg fetch
    muster pkg remove widgets

## What a package holds

```
muster-widgets/
  muster-package.toml      name, and optionally summary and version
  harnesses/<id>/          harness directories, as in ~/.muster/harnesses/ (muster docs adapters)
  plugins/<name>/          Lua plugins, as in ~/.muster/plugins/ (muster docs plugins)
  themes/<name>.toml       themes, as in ~/.muster/themes/
```

```toml
# muster-package.toml
name = "widgets"                # a lowercase letter, then lowercase letters, digits, _ or -,
                                # with an optional namespace: "alice/widgets"
summary = "Widgets for everyone."
version = "1.2.0"
```

A package's name may start with its author's namespace and a `/`: `alice/widgets` and
`bob/widgets` are two packages, and both can be installed. Every command takes the whole name, so
`muster pkg update widgets` updates a package called `widgets` and no other; with only namespaced
ones of that name, it is refused and names them. In `config.toml` the block's name is in quotes,
`[packages."alice/widgets"]`, which `muster pkg add` writes.

One repository can hold several packages, each in a directory with its own `muster-package.toml`
and its own `harnesses/`, `plugins/` and `themes/`. `muster pkg add <source> --path <directory>`
adds the one in that directory, and installs only its files. Without `--path`, `add` takes the
package at the repository's root; a repository with none there is refused, and the refusal lists
the directories that hold one.

A package needs at least one of the three directories. Each is read the way Muster reads your own
directories, and each sits below yours: a harness directory in `~/.muster/harnesses/`, a plugin in
`~/.muster/plugins/` or a theme in `~/.muster/themes/` with the same name replaces the package's.
A package's theme replaces Muster's own of the same name. A package's harness, plugin or plugin
command replaces Muster's own harness, built-in plugin or a built-in plugin's command only when
you say so, with `replaces = ["<name>", ...]` in the package's block in `config.toml`, since those
decide how your agents are detected, installed and woken. Without it the package's copy is not
loaded and Muster's own stays in use. `muster pkg add`, `update` and `list` name what a
package would replace and whether `replaces` lets it; a changed `replaces` reaches plugins when
`config.toml` is saved, and harness detection at the next `muster pkg fetch`. `muster harness list`, `muster plugin list` and `muster theme list`
say where each one in use came from, what it replaces, and which were not loaded and why.

A package's plugin that replaces another keeps a store of its own, and the plugin it replaces
keeps its store for when it runs again. Each package keeps its own too, since a plugin is its name
and the repository and directory it came from. Once a package is gone for good, `muster plugin
forget <name>` deletes the store its plugin left.

Two packages may not offer a harness, plugin or theme of the same name: a harness by its id or any
alias, a theme ignoring letter case. `muster pkg add`, `update` and `fetch` refuse a package
that would bring one, name the installed package that already offers it, and leave what is in use
as it was.

## The commands

| Command | |
|---|---|
| `muster pkg add <source>` | Fetches the newest commit of a git URL or a local git repository, checks it, installs it, and writes `[packages.<name>]` in `config.toml` with that commit. `--path` takes the package in a directory of the repository, `--name` keeps it under another name than its manifest gives, `--branch` follows a branch other than the default, and `--auto-update` updates it each time Muster launches. |
| `muster pkg update [name]` | Fetches the newest commit on each package's branch, and when the package's files differ from the pin's, checks it, installs it, and moves the pin. Prints the old and new commits, what was added (`+`), changed (`~`) and removed (`-`) of each kind, the helper files the new commit added or changed, and the newest ten subjects of the commits that changed the package. A package in a directory keeps its pin through commits that changed only other directories. |
| `muster pkg fetch [name]` | Installs the commit `config.toml` pins each package to, without moving any pin: for a `config.toml` synced from another machine. |
| `muster pkg remove <name>` | Takes the package out of `config.toml` and deletes its files. |
| `muster pkg list` | Every package `config.toml` names or this machine has installed: its commit, source, state, contents and helpers. |

Each takes `--json`. `list` gives each package a state: `installed`, `missing` (named in
`config.toml` and not fetched here), `differs` (installed at another commit or from another
directory than the pin) or `unlisted` (installed, and not named in `config.toml`), with the command
that resolves it.

## Checked before it replaces anything

`add`, `update` and `fetch` export the commit beside what is installed and read it first: the
manifest, every harness directory as `muster harness check` reads one, a variant laid over its base
as detection would lay it, every plugin's `plugin.toml` and files, and every theme. A link inside
the package that leads out of it, or to a directory, refuses the commit too, as do more than 4096
files and directories or 64 MiB, and a file named `.muster-package`, which is the record Muster
writes beside an installed package. Nothing in a package runs while it is checked. A commit that
fails, or whose pin cannot be written to `config.toml`, leaves the installed version in use and the
pin where it was, and the command says why and exits 1.

## Fetching and credentials

Muster runs your own `git`, with your credential helpers, ssh agent and git configuration, and
keeps no credentials of its own. A source is any URL `git fetch` takes, or a path to a git
repository on this machine, which is pinned like any other source. A relative path is written to
`config.toml` as an absolute one. A source starting with `-` is refused, since git would read it
as an option: `--upload-pack=<command>` would have git run the command.

`auto_update = true` in a package's block updates it when Muster launches, through
`muster pkg update --auto`. Nothing else fetches on its own: saving `config.toml` or
reloading it fetches nothing. The launch update asks nothing, so a source that needs a password or
a passphrase not already in an agent is left as it was, and the run log says so.

## Where packages live

`~/.muster/packages/<name>` is the installed package: a link to an export of its commit, without
its git history, which is kept apart in `~/.muster/packages/.repos/`. A namespaced package's `/`
is a `.` on disk: `alice/widgets` is `~/.muster/packages/alice.widgets`. A new version is put in use
by replacing that link in one step, so Muster reads either the old version or the new one.

Packages reach the SSH machines Muster installs a daemon on without being fetched there: each
package's harness directories are copied over the same connection, into
`~/.muster/synced/packages/` on that machine, at every connect and config save. Themes stay on
the machine the app runs on, which is the only one that reads them.

The app pushes each installed package's plugins to every attached daemon alongside `init.lua` and
`~/.muster/plugins/`. Installing a package checks its plugins before putting it in place.

## Trust boundary

A package is code you run. Nothing in a package runs while it is checked, but once installed its
Lua plugins run inside your daemons and can type into agents' prompts as Muster, its harness
adapter helpers are executables that run when you run `muster harness install` or `refresh` and
never at launch, and its contents are synced to every SSH machine the window attaches. With
`auto_update = true`, Muster fetches new commits at launch and runs their plugins without you
reading them first. Install packages only from repositories you trust.

`add` and `list` name every helper a package ships, by its path in the package, and `update` names
each one the new commit added or changed, so you can read it before you next run `install` or
`refresh`. A file a helper reads, such as a script it calls, is not named: inside the helper's
harness directory it shows as a change to that directory, on the `harnesses: ~` line, and elsewhere
in the package only in the commit subjects.
