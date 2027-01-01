# Migrating between releases

What each release of Zeno broke, and what to do about it, newest first. Zeno is before 1.0: it
changes its commands, settings, Lua API and daemon API when a better design turns up, and keeps no
compatibility code. If a script, plugin or setting stopped working after an upgrade, search this
page for the word it uses:

    zeno docs migrate | grep -n -A 12 'zeno.panes'

`zeno --version` says which release you have. Coming from an older one, read every section above it.
The guide starts at 0.40.0. For earlier releases, read their notes at
<https://github.com/amterp/zeno/releases>.

## Unreleased

### `ZENO_DAEMON_SOCKET` says which windows a command may use

**What changed:** when `ZENO_DAEMON_SOCKET` is set and `--socket` is not, a command uses only a window
attached to that daemon. Before, it used any window it found, so `zeno pane new` could make a pane in
one Zeno after looking up its type in another. When no window is attached to the daemon, the command
behaves as it does with no window open. When `ZENO_SOCKET` names a window of another daemon, the
command is refused and names both sockets.

**Who is affected:** scripts that set only `ZENO_DAEMON_SOCKET`, or change it inside a pane, and
counted on reaching a window of another Zeno. Commands run in a pane with its environment unchanged
are not affected.

**What to do:** name the window.

    # before: made the pane in whichever window was open
    ZENO_DAEMON_SOCKET=/tmp/a.sock zeno pane new

    # after
    zeno --socket "$window_socket" pane new

### `zeno.exec` waits for its turn

**What changed:** when a plugin already runs as many programs as it may, `zeno.exec` starts the next
one once there is room, oldest first. It used to return `reason = "exec_limit"` at once. That answer now
means that 256 of the plugin's programs are waiting. A program's timeout starts when it does.

**Who is affected:** plugins that relied on being refused to skip work while a program runs. This
includes a plugin with `exec_concurrency = 1`.

**What to do:** remember that you started one.

    -- before: refused while the last one ran
    zeno.every("10s", function() zeno.exec{ argv = check, on_exit = show } end)

    -- after
    local running = false
    zeno.every("10s", function()
      if running then return end
      local started = zeno.exec{ argv = check, on_exit = function(result)
        running = false
        show(result)
      end }
      running = started.ok
    end)

### Two plugins may hear the same event in either order

**What changed:** a daemon runs its plugins side by side, each on its own. Before, they ran one after
another, in a fixed order. One plugin still hears its own events in the order they happened.

**Who is affected:** plugins that count on another plugin having handled an event first.

**What to do:** have the first plugin send an event of its own when it is done, and listen for that.

    -- before, in the plugin `second`: `first` had always handled the event by now
    zeno.on("pane.opened", function(event) use_what_first_did(event.pane) end)

    -- after, in the plugin `first`
    zeno.on("pane.opened", function(event)
      prepare(event.pane)
      zeno.emit("pane", "prepared", { pane = event.pane })
    end)

    -- after, in the plugin `second`
    zeno.on("plugin.first.pane.prepared", function(event) use_what_first_did(event.value.pane) end)

### A pane says its `type` and `content`, not its `kind`

**What changed:** `kind` is gone from `zeno window --json`, from Lua's pane records and filters, and
from the daemon API. `type` is the name of the pane's type (`terminal`, `canvas`, `conversation`, or
a plugin's, such as `files.browser`), `type_source` says where that type came from, and `content`
says what the pane holds: `shell`, `rows`, `web` or `conversation`. The empty `terminal` object is
gone from `zeno window --json` too. In the API, the oneof `kind` of a `Pane` is called `body`, and
so it is in `zeno events --json`: `.pane.kind` is `.pane.body`, and in a snapshot `.panes[].kind` is
`.panes[].body`. It names the object that is there, as before, and the empty `terminal` object
stays there.

**Who is affected:** scripts that read `kind` from `zeno window --json` or `zeno events --json`,
plugins that read `pane.kind` or filter by `kind`, and API clients. A plugin gets an error that
names both new fields. A script that reads the missing key gets nothing.

**What to do:** read `content` to learn what can be done with a pane, and `type` to find panes of
one type. `kind = "terminal"` is `content = "shell"`, and `kind = "canvas"` is `content = "web"` or
`type = "canvas"`.

    # before
    zeno window --json | jq '.panes[] | select(.kind == "canvas")'

    # after
    zeno window --json | jq '.panes[] | select(.type == "canvas")'

    # before
    zeno events --json | jq 'select(.pane.kind == "canvas")'

    # after
    zeno events --json | jq 'select(.pane.body == "canvas")'

    -- before
    zeno.panes{ kind = "terminal" }

    -- after
    zeno.panes{ content = "shell" }

### An API client from before 0.18 is refused

**What changed:** the daemon API is 0.18 and serves no client that says an older version in its
Hello.

**Who is affected:** programs built from the published schema of an earlier release.

**What to do:** print the new schema with `zeno docs api --schema`, generate the client again, and
say 0.18 in its Hello. Fields that used to be listed in `features.options` and `features.fields` are
now served to every client, so code that looks for one of those entries before it uses the field
must stop looking.

### A plugin action refuses a `duration` or `time` that is negative or has a fraction

**What changed:** an argument of the type `duration` or `time` given to a plugin's action as a
number has to be whole milliseconds, 0 or more. Any number was taken before. A number with nothing
after the point, such as `1500.0`, still is.

**Who is affected:** scripts, plugins and API clients that run a plugin's action with such a number.
The action is refused, and the message names the argument.

**What to do:** give a whole number that is not negative, or the text a person would type: `"2s"` for
a `duration`, `"17:15"` for a `time`.

### A linked machine from before this release shares nothing until it is upgraded

**What changed:** a machine whose daemon speaks a protocol older than 1.32 is shown as `too_old`.
No command reaches it. Messages still pass. Its panes and groups are not listed, unless they were
read before, from a newer daemon that an older one has since replaced. Those stay listed as they
were last known.

**Who is affected:** anybody with machines linked over SSH whose daemons were started by an older
Zeno, and clients that read those panes from the API or `zeno events --json`. Before such a client
takes a listed pane or group as current, it has to check the state of its source, which is
`SOURCE_STATE_TOO_OLD` here, or `too_old` in the JSON.

**What to do:** attach a window of this release to the machine. It installs its own daemon there,
which takes over the running panes. If two Macs attach to one machine, upgrade both.

### `pane:type` in Lua is now `pane:type_line`

**What changed:** the method that types a line at an agent's prompt once it is ready is called
`pane:type_line`. The arguments and the result are the same. `pane.type` is now the name of the
pane's type.

**Who is affected:** plugins and `init.lua` files that call `pane:type(...)`. The call fails with an
error that names the new method.

**What to do:** rename the call.

    -- before
    pane:type("/status", { operation = "status" })

    -- after
    pane:type_line("/status", { operation = "status" })

### In Lua, a pane with no directory has `directory` nil

**What changed:** a pane that runs no program, such as a canvas, has no directory, and its
`directory` is nil in Lua. It was an empty string. This holds wherever Lua has a pane: `zeno.pane`,
`zeno.panes`, `zeno.pane.reopenable`, and the `from`, `to` and `last` of events. In a plugin's tests,
`t.pane{ content = "web" }` without a `directory` has none either. A filter for `directory = "/"` no
longer matches such a pane. The API, `zeno window --json` and `zeno events --json` still say an
empty string.

**Who is affected:** plugins and `init.lua` files that compare a pane's `directory` with `""`, or use
it as text without a check. Joining nil to a string raises an error.

**What to do:** treat it as any other field that can be nil.

    -- before
    local directory = pane.directory
    if directory == "" then directory = "~" end

    -- after
    local directory = pane.directory or "~"

### File drops over SSH and `zeno cp` need `tar`

**What changed:** files dropped on an SSH pane, and `zeno cp`, are copied with `tar` by the Mac's
daemon. They used SFTP. A dropped folder now keeps its symbolic links and its folders' permissions.

**Who is affected:** anybody with an SSH machine that has no `tar`, and anybody who runs this
release's `zeno cp` while the Mac's daemon is still an older one.

**What to do:** install `tar` on the SSH machine. It no longer needs the SFTP subsystem. If
`zeno cp` says that the daemon does not know the request, open this release's Zeno, whose daemon
takes over from the older one.

### A plugin hears no `pane.closed` when the daemon stops

**What changed:** a daemon that is stopping no longer sends its plugins `pane.closed` for the panes
it runs. Its next run brings those panes back, so they were never gone. `pane.closed` still comes
for a pane that somebody closes or whose program ends.

**Who is affected:** plugins and `init.lua` files that listen for `pane.closed` to save something or
to tidy up, and relied on it also running as the daemon stopped.

**What to do:** save in `zeno.store` when the value changes, instead of when the pane closes.

    -- before
    zeno.on("pane.closed", function(event) zeno.store:set(event.pane, notes[event.pane]) end)

    -- after
    local function note(pane, text)
      notes[pane] = text
      zeno.store:set(pane, text)
    end

### An operation's name cannot look like a pane's

**What changed:** the code of a pane's type names operations too, and Zeno keeps those apart as
`view:<pane>/<name>`. A plugin's own operation can no longer have a name of that form.

**Who is affected:** plugins with an operation whose name begins with `view:` and has a `/` after it.

**What to do:** give it another name.

    -- before
    pane:compact({ operation = "view:" .. pane.id .. "/tidy" })

    -- after
    pane:compact({ operation = "tidy:" .. pane.id })

### Zeno ships a plugin named `files`

**What changed:** Zeno has a built-in plugin named `files`, with a file browser and a file viewer.

**Who is affected:** anyone with a package whose plugin is named `files`. It no longer loads, since a
package replaces a built-in plugin only when you say so. A `files` in your own `~/.zeno/plugins/` still
loads, in place of Zeno's.

**What to do:** list it under the package in `config.toml`, which turns Zeno's own off:

    [packages.widgets]
    replaces = ["files"]

## 0.40.0

### Fifteen harnesses are no longer recognized

**What changed:** Zeno ships four harnesses: Antigravity, Claude Code, Codex and OpenCode. It
dropped `amp`, `cline`, `copilot`, `cursor`, `devin`, `droid`, `gemini`, `grok`, `hermes`, `kilo`,
`kimi`, `kiro`, `maki`, `pi` and `qodercli`.

**Who is affected:** anybody running one of those. Its pane keeps running, but shows as a command
and has no agent state, so `zeno pane wait --until idle` and a plugin's `harness = "gemini"` no
longer find an agent there. A harness of your own that `extends` one of them does not load.

**What to do:** save its old manifest as a harness of your own. Running daemons read it within a few
seconds.

    id=gemini
    from=https://raw.githubusercontent.com/amterp/zeno/v0.39.2/crates/zeno-detect/manifests
    mkdir -p ~/.zeno/harnesses/$id
    curl -fsSL "$from/$id.toml" -o ~/.zeno/harnesses/$id/manifest.toml
    zeno harness check ~/.zeno/harnesses/$id

For Copilot, `id` is `copilot` and the file to download is `github-copilot.toml`. Zeno no longer
updates these rules, so they are yours to fix when the program changes its screen (`zeno docs
harnesses`).

### `zeno msg post --to` no longer posts to a larger group

**What changed:** without `--group`, or `group` in the daemon API's `msg.post`, a post goes to the
conversation holding exactly you and the people `--to` names, which is made if there is none. It
used to go to a larger group if that was the only one you shared.

**Who is affected:** scripts, agents and API clients that answer in a group with `--to` alone. The
others in the group no longer see the post.

**What to do:** name the group. The line that wakes an agent names it too.

    # before: read by everybody in the group `release`
    zeno msg post --to otter 'The build is green.'

    # after: wakes otter, and everybody in `release` can read it
    zeno msg post --group release --to otter 'The build is green.'

### `zeno pane close` refuses while a helper is working

**What changed:** closing a pane is refused with `active helpers must finish before closing` while
one of its helpers, or a helper of theirs, is still working. The refusal names them. `pane:close`
in Lua and the daemon API's `pane.close` do the same.

**Who is affected:** scripts, plugins and API clients that close an agent's pane without looking at
its helpers.

**What to do:** choose one of these.

- If the pane runs an agent, close it once the agent and its helpers have finished:

      zeno pane close --pane otter --after-turn

  In Lua that is `pane:close{ after_turn = true }`, with `await = true` to learn whether it was
  taken, and in the API `after_turn`. The answer says that the close is queued, so the pane may
  still be open when the next command runs. It is refused for a pane with no agent.
- Give the helpers to another pane, then close it:

      zeno pane adopt --helpers-of otter --parent heron
      zeno pane close --pane otter

- Close the helpers first, which ends their work.

### A misspelled filter in a plugin is an error

**What changed:** `zeno.panes`, `zeno.watch_panes` and `zeno.again` raise an error for a
`state` or `kind` they do not know. They used to match nothing. `state = "unknown"` also no longer
matches canvases and conversations, which have no state.

**Who is affected:** plugins with a misspelled filter, which fail with a message such as
"`finished` is not a state a pane can be in", and plugins that found canvases by
`state = "unknown"`.

**What to do:** use a word the message lists, and find canvases by kind. The error reaches the
plugin's log when that line runs (`zeno plugin logs`).

    -- before: an empty list
    zeno.panes{ state = "finished" }
    -- after
    zeno.panes{ state = "done" }

    -- before
    zeno.panes{ state = "unknown" }
    -- after
    zeno.panes{ kind = "canvas" }

### A broken pattern in `zeno.link_rule` is an error

**What changed:** a `pattern` that is not a valid regular expression raises an error naming the file
and line. The rule used to be accepted and never match.

**Who is affected:** a plugin with such a pattern.

**What to do:** run `zeno plugin check` on the plugin, and fix or remove the rule it names.

### `zeno window` counts closed windows instead of listing them

**What changed:** the text of `zeno window` has one line for all closed windows, such as `3 closed
windows, 5 panes, 1 needs attention`. It no longer lists their tabs and panes under `window-2
(closed)`.

**Who is affected:** scripts that read that text to find a pane in a closed window.

**What to do:** read `zeno window --json`, which has not changed. `zeno window list --closed` lists
the windows, and `zeno window --layout` draws their tabs.

### A closed window is forgotten once it holds no tabs

**What changed:** a closed window leaves Zeno's list when its last tab closes. It used to stay for
good, so its name kept working.

**Who is affected:** scripts that move a tab into a closed window, or reopen it, by a name they
kept. Both are refused once the window is empty.

**What to do:** open a new window and use the name it prints.

    # before
    zeno tab move t1w3r07bsd --window window-2
    # after
    zeno tab move t1w3r07bsd --window "$(zeno window new)"

### `release_track` keeps an older Zeno from reading `config.toml`

**What changed:** `config.toml` takes `release_track`. Zeno 0.39.2 and earlier do not know it, and
refuse the whole file.

**Who is affected:** anybody who sets it and shares the file with a Mac on an older Zeno, or goes
back to one.

**What to do:** upgrade every Mac that reads the file before adding the setting, and remove it
before going back.
