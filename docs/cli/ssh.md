# SSH forwards and file copy

Run these commands on the machine running Zeno's SSH coordinator. Use the name of an SSH
machine in `config.toml`, such as `devenv`. The commands work with the app closed.

```sh
zeno forward add devenv --local 8080 --to 3000
zeno forward add devenv --remote 9000 --to 9000
zeno forward add devenv --local /path/to/private/dev.sock --to 3000
zeno forward list
zeno forward list devenv
zeno forward remove ID
```

The first command reaches the remote port 3000 at `http://127.0.0.1:8080` on this machine.
The second makes port 9000 on this machine reachable from port 9000 on the SSH machine.
`--local` and `--remote` name the side that listens. `--to` names the target on the other side.

Each endpoint takes a TCP port or an absolute Unix socket path. TCP uses IPv4 loopback
on both machines. Ask to listen on port 0 to let the OS pick a port. For a Unix listener, use a
path in an existing private directory without an extended ACL on macOS. The listener accepts
connections from the daemon's user. A file already at that path causes the command to fail.
Unix targets cannot contain a colon, backslash, percent sign, or shell-style environment
expansion, which OpenSSH can interpret in forwarding paths.

`add` prints the ID and address to use. `list` shows the address and current state.
`zeno window` also lists forwards for its SSH machines. In JSON, `forwards` appears when
there are forwards to show. Each entry gives `id`, `daemon`, `direction`, `listen`, `target`,
`state`, and `detail`. `state` is `active` or `reconnecting`. The `detail` field says why a
forward needs to reconnect.

The coordinator keeps forwards when the app quits. If SSH disconnects, Zeno hands over to a
new daemon during an upgrade, or Zeno reopens SSH on another network interface, such as
ethernet after wifi, existing connections may break. The forward reconnects
at the same address. If another process took that address on the listening machine, `list`
shows the bind error while Zeno retries it. A normal daemon restart clears the table.
Removing an SSH machine or changing its connection settings clears that machine's forwards.

Reverse forwards require a Zeno daemon that supports them on the SSH machine. Both
directions use the coordinator's existing SSH connection.

## Find out why an SSH machine is slow

```sh
zeno daemons
zeno daemons reconnect devenv
```

`zeno daemons` times the SSH connection and the daemon behind it apart (`zeno docs window`):

- **SSH is slow.** The network is, or the connection is on an interface this machine has moved
  off. Zeno moves to a better interface by itself; `reconnect` does it now.
- **The daemon adds most of it.** That machine is busy, and reconnecting changes nothing.

The app warns in the agent list once a machine stays slow, and offers Reconnect SSH where SSH is
the slow part. `[ssh_latency]` in `config.toml` says how slow that is. The `reconnect_ssh` action,
in the omni bar and the Window menu, reconnects the machine of the pane you are in, or the only
SSH machine if that pane is on this one.

## Copy a file

```sh
zeno cp ./result.json devenv:/tmp/result.json
zeno cp devenv:/tmp/result.json ./result.json
```

Name exactly one remote file with `DAEMON:/absolute/path`. If a local filename
contains a colon, use its absolute path or prefix it with `./`. Each command copies one
file. Quote arguments containing spaces for your shell.

Zeno copies into a private directory beside the destination, compares the size with the
original's, and then renames the copy into place. An existing file at that path is replaced. A copy
that fails or is canceled leaves the existing file as it was. Ctrl+C cancels. The command exits 4
if the connection ended before the last step was confirmed: check the destination before copying
again.

Run it on the coordinating machine, whose daemon does the copying. The SSH machine needs `tar`, and
does not need SFTP.

Copies have an SSH connection of their own, so typing in that machine's panes does not wait behind
them. It opens with the first copy and closes a minute after the last. Where a second login fails
or takes over 10 seconds, as on a machine that wants a security key touched each time, copies use
the panes' connection, and typing there is slower until they end.

## Open a pane's port

```sh
zeno forward open
zeno forward open --pane otter --port 3000
```

The first command finds a TCP listener in the current pane's process tree, including
background children. If several ports match, specify one with `--port`. The listener
must accept connections on IPv4 or IPv6 loopback. From inside an SSH pane, run the
command for that pane.

The window opens the port in its machine's browser using HTTP and prints the URL. For an
SSH pane, it first forwards the port to the window's machine and opens that local address.
The forward belongs to the pane: asking again from that pane reuses it, `zeno forward
list` shows it with the pane's ID, and Zeno removes it when the pane closes or when the
browser could not be opened. Run from the SSH pane, the command prints that the window
opened the port rather than a URL, since the address is on the window's machine.

Plugins and API programs on the Mac have the same forwards: `zeno.forward` (`zeno docs plugins`) and
the `forward.` requests (`zeno docs api`).

## Open a localhost link from an SSH pane

Cmd-clicking an `http://` or `https://` link to `localhost`, `127.0.0.1` or `[::1]` in an SSH
pane opens that machine's port, not the Mac's. The window forwards the port as `zeno forward
open` does, with the same lifetime: the forward belongs to the pane, a second click reuses it,
and it closes with the pane. The browser opens the link with its path, query and fragment
unchanged. The local port is the link's own port when nothing on the Mac answers there, and a
free port otherwise. `localhost` stays `localhost`, so a server's origin checks still see the
host it expects; `[::1]` becomes `127.0.0.1`, because the forward listens on IPv4. A click is
not subject to `open_urls`, which covers programs that ask to open URLs.

A link in a canvas on an SSH machine opens the same way, and its forward closes with the canvas.
Links in messages and banners are not forwarded: `localhost` in one is the Mac.

Running `zeno open <url>` or using `BROWSER=zeno-open` from an SSH pane uses the same
forward for these loopback links. Program requests still follow `open_urls` and the browser
open rate limits. Zeno supplies `zeno-open` when the remote login environment leaves
`BROWSER` unset.

A plugin's `zeno.open_url` and an API client's `api.open_url` on an SSH machine forward these links
too. A program has no pane for the forward to close with, so it stays until the machine detaches or
you run `zeno forward remove`. Programs asking for the same port share one forward. It is separate
from a pane's forward of that port.

## Drop files or folders on a pane

Dropping files or folders from the Finder on a pane types their paths into it, each followed
by a space and escaped as Ghostty escapes them. An SSH pane gets the copied paths. Each dropped item
keeps its name inside a new private directory under `daemon.drops/`, beside `daemon.sock`.

An SSH drop copies at most 1 GiB of file contents across all items, over the connection that
`zeno cp` uses. A folder keeps its symlinks as links. A socket, pipe or device inside a folder
refuses the whole drop. What you type during the copy arrives after the paths. Escape or Ctrl+C
cancels the copy. The remote daemon deletes drops older than seven days.

A pane whose type takes files gets them instead of their paths, each still on its own machine, and the
type decides what to do. The file browser copies them into the folder under the pointer, or else into the
one it shows. A name that is taken gets a number. Other panes that draw rows take no files.

Every copy that lasts over a second shows at the foot of the agent list, or in the window's bottom left
corner while the list is hidden: those between machines, and those a pane's code makes within one. The row has the file's name, the machine, how
far the copy is, and a button that cancels it. It says `stalled` when nothing has moved for a while.
Quitting Zeno asks first when it would end a copy.

## Drag files out of a pane

Hold Cmd and drag a `file://` hyperlink (OSC 8), such as `ls --hyperlink` prints, to take its file
out of the pane. Dropped on another pane, it is treated as a file from the Finder is: its path is
typed, after a copy to that pane's machine if it is on another one. Dropped on a Finder window or
the desktop, it is copied there from any machine, and a name that is taken gets a number. A drag
copies and never moves. Without Cmd a drag still selects text, and Cmd-click still opens the link.

In a pane that draws rows, such as the file browser, drag the row of a file without Cmd. Hold Shift, or
start with a double click, to select text there instead.

Pressing on a link that is part of the selection drags every file whose link is selected and on
screen. A press on a link outside the selection drags that file alone.

A link names the host it was printed on. Zeno compares that with what each attached machine calls
itself, and refuses a link to any other host by its name. It also refuses a name that fits two of
them equally well, unless one is the pane's own machine and has exactly that name, and a name that
fits only in part while another machine does not answer. A link with no host, or `localhost`, is on
the pane's own machine. Beside the pointer is the file's real name and its machine, since a program
can show one name and link to another file.

## Trust boundary

An attached SSH machine is fully trusted. `zeno pane send` from a remote pane reaches shells on
the Mac, and `zeno open` from any process on the machine opens any `http://` or `https://` URL
in the Mac's browser unless `open_urls = "deny"` is set in `config.toml`. Installed packages are
also synced to every attached SSH machine. Attach only machines you trust at the same level as your
local account.
