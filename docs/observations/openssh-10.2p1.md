# ssh from a daemon with no app, at OpenSSH 10.2p1 on macOS 26.4.1

Whether a muster-daemon can hold its own ssh links to other machines, which MIP-10 stage 4 needs so
that a client such as the phone client sees every machine while Muster's app is closed. The answer on macOS
is yes: a daemon started through Launch Services gets the user's launchd ssh agent and reads
`~/.ssh` as a terminal does, and an ssh master with Muster's own arguments forwards from it. What it
cannot do is answer a prompt, and ssh's reason for a refused login reaches nothing a client reads
today.

Measured 2026-12-02 on macOS 26.4.1 / arm64 with the system's `OpenSSH_10.2p1, LibreSSL 3.3.6`,
against the owner's `winbox` (WSL2 on a Windows desktop, Linux 6.18) and a scratch sshd on
loopback. The transcripts are in `corpus/openssh-10.2p1/`, and every claim below reads off one of
them. Raised by kan `a_2q475xGWz`, which asked MIP-4's two unmeasured questions about decision 4 (b).

## 1. A Launch Services daemon reaches the agent, with or without being handed it

The app opens `MusterSessions.app` with `env -i open -n -a` and passes the daemon's environment as
`--env`. A scratch `.app` opened the same way, twice, got the same `SSH_AUTH_SOCK` both times: once
given the app's list, and once given no environment at all (`launch-services-ssh.txt`). Its parent
was launchd (pid 1) in both runs. The socket is the one launchd's `com.openssh.ssh-agent` serves,
so the variable comes from the user's launchd session rather than from `open`; that is inferred
from the second run, not read from launchd.

So the variable the app carries (`crates/muster-daemon-launch/src/environment.rs`) is not what gives
a bundled daemon its agent. The CLI's route shows it: `muster msg` from an environment that looks
like an ssh login to the Mac, where `for_daemon_from_a_shell` drops `SSH_AUTH_SOCK`, still started a
daemon holding launchd's agent socket (`daemon-environment.txt`). The owner's own daemon, opened by
the app on 2026-11-29, holds the same socket.

The agent is used, not only reachable. A passphrase key added to the launchd agent for five minutes
logged in to a loopback sshd that accepted only that key, from a scratch `.app` opened with no
environment (`agent-only-key.txt`).

On the owner's Mac the agent holds no keys. `~/.ssh/id_ed25519` has no passphrase, so ssh reads it
straight from disk, and the agent plays no part in reaching winbox.

## 2. An ssh master with Muster's arguments works from there

From the same scratch `.app`, against `workbox` (the host Muster's config names for winbox, a
Tailscale name on port 2222):

| case | result |
|---|---|
| `ssh -o BatchMode=yes -S none workbox true` | exit 0, under a second |
| a master with `master_arguments` (`-N -M -S`, `-L local:far`, BatchMode, ExitOnForwardFailure, ServerAlive 15/3, ControlPersist=no) | local socket bound within 0.5 s |
| `-O check`, then `uname -sr` over the master, then `-O exit` | all exit 0; the master exits 255, as a master told to exit does |

The owner's `~/.ssh/config` sets `ControlMaster auto` and `ControlPersist 10m` for `workbox`. The
explicit `-S` and `ControlPersist=no` override both, so the master stayed in the foreground as
`tunnel.rs` expects.

A Unix socket path over 104 bytes makes ssh refuse the control path and the `-L` specification
("ControlPath too long", "Bad local forwarding specification"). Muster's tunnel paths sit in
`$TMPDIR` and are short enough, but a daemon home chosen by a client must keep that budget.

## 3. A login that needs a human fails at once, and ssh does not say which kind

Batch mode never waits. Every case below exited 255 in under a second (`batch-mode-logins.txt`):

| the login needs | ssh's last line |
|---|---|
| a passphrase for a key the server accepts (`-v`: "Server accepts key") | `Permission denied (publickey).` |
| the same, as Muster's master | `Permission denied (publickey).` |
| a password: the server offers only password and keyboard-interactive | `Permission denied (password,keyboard-interactive).` |
| a key the server does not hold (winbox, which offers publickey only) | `Permission denied (publickey).` |
| a host key nobody has accepted, with strict checking | `Host key verification failed.` |

A key that needs a passphrase and a key the server does not hold print the same line, so the
message cannot tell the user which one to fix. Only `ssh -v` shows "Server accepts key" in the first
case. A failure line names the methods the server offered, and that is the most a client can be told
without running ssh again verbosely.

## 4. Where that message goes today

`Tunnel` spawns ssh with its stderr inherited (`crates/muster-ssh/src/tunnel.rs`, `spawn`), and the
error `wait_for_socket` returns carries only the exit status and a list of usual causes. In the app
that stderr is the app's own. In a daemon started through Launch Services it is the file `open
--stderr` names, beside the daemon's socket. Neither is in the run log or anything the API serves,
so a client today would learn that a link failed but not why. Stage 4 needs ssh's stderr piped and
its last line kept as the machine's status.

The fast failure matters to the retry loop too. A refused login fails in under a second each time
and will not clear until someone changes a key, the agent or the far machine, so retrying it on a
timer only repeats the refusal.

## 5. Linux, and winbox

The `./dev --ssh` devenv was not run for this. On Linux, `route` spawns the daemon rather than
opening it, so it gets exactly the environment it is given: from a desktop session that includes the
session's `SSH_AUTH_SOCK`, and from an ssh login `for_daemon_from_a_shell` removes it. winbox's
daemon, started over ssh by the app's install, has no `SSH_AUTH_SOCK` (`daemon-environment.txt`).
That daemon does not dial out today, and stage 4 as MIP-10 describes it has the laptop dial winbox,
so nothing on winbox needs an agent.

winbox's LAN address answered on port 22 from a pane of the owner's daemon but timed out on port
2222, where WSL's sshd listens, while winbox was awake and Tailscale reached it. So Muster's link to
winbox runs over Tailscale. Whether a connection attempt wakes winbox from sleep was not tested,
since it was awake throughout; the wake the owner relies on is a TCP connection to the LAN address,
which the current host alias does not make.

## 6. Not measured

- A Mac with nobody logged in. Launch Services needs a GUI session; the screen was locked during
  these runs, which still counts as one.
- 1Password or another agent named by `IdentityAgent`. The owner configures none.
- A key in the macOS keychain (`UseKeychain`). The agent carries such a key only after something
  loads it, so after a reboot a daemon in batch mode cannot use it until the user does.
