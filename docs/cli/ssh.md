# SSH forwards and file copy

Run these commands on the machine running Muster's SSH coordinator. Use the name of an SSH
machine in `config.toml`, such as `devenv`. The commands work with the app closed.

```sh
muster forward add devenv --local 8080 --to 3000
muster forward add devenv --remote 9000 --to 9000
muster forward add devenv --local /path/to/private/dev.sock --to 3000
muster forward list
muster forward list devenv
muster forward remove ID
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
`muster window` also lists forwards for its SSH machines. In JSON, `forwards` appears when
there are forwards to show. Each entry gives `id`, `daemon`, `direction`, `listen`, `target`,
`state`, and `detail`. `state` is `active` or `reconnecting`. The `detail` field says why a
forward needs to reconnect.

The coordinator keeps forwards when the app quits. If SSH disconnects or Muster hands over
to a new daemon during an upgrade, existing connections may break. The forward reconnects
at the same address. If another process took that address on the listening machine, `list`
shows the bind error while Muster retries it. A normal daemon restart clears the table.
Removing an SSH machine or changing its connection settings clears that machine's forwards.

Reverse forwards require a Muster daemon that supports them on the SSH machine. Both
directions use the coordinator's existing SSH connection.

## Copy a file

```sh
muster cp ./result.json devenv:/tmp/result.json
muster cp devenv:/tmp/result.json ./result.json
```

Name exactly one remote file with `DAEMON:/absolute/path`. If a local filename
contains a colon, use its absolute path or prefix it with `./`. Each command copies one
file. Quote arguments containing spaces for your shell.

Muster stages the copy beside the destination and renames it into place when the transfer
finishes. An existing file at that path is replaced. For remote replacement, the SSH server
must support OpenSSH's atomic SFTP rename. If a disconnect prevents Muster from confirming
the final rename, check the destination before retrying. Muster reports a staging directory
that it could not remove.

File copy uses the existing master and the SSH machine's SFTP subsystem. Run it on the
coordinating machine.

## Open a pane's port

```sh
muster forward open
muster forward open --pane otter --port 3000
```

The first command finds a TCP listener in the current pane's process tree, including
background children. If several ports match, specify one with `--port`. The listener
must accept connections on IPv4 or IPv6 loopback. From inside an SSH pane, run the
command for that pane.

The window opens the port in its machine's browser using HTTP and prints the URL. For an
SSH pane, it first forwards the port to the window's machine and opens that local address.
The forward belongs to the pane: asking again from that pane reuses it, `muster forward
list` shows it with the pane's ID, and Muster removes it when the pane closes or when the
browser could not be opened. Run from the SSH pane, the command prints that the window
opened the port rather than a URL, since the address is on the window's machine.

## Trust boundary

An attached SSH machine is fully trusted. `muster pane send` from a remote pane reaches shells on
the Mac, and `muster open` from any process on the machine opens any `http://` or `https://` URL
in the Mac's browser unless `open_urls = "deny"` is set in `config.toml`. Installed packages are
also synced to every attached SSH machine. Attach only machines you trust at the same level as your
local account.
