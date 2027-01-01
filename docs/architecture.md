# Architecture

How Zeno is shaped, and why. This document constrains the load-bearing structure: layers, seams, ownership of
truth, and how traffic flows. It deliberately does not choose module layouts, type names, wire framings, or
concurrency mechanisms - implementing agents research those at build time and will make better local decisions than
this document could. When a decision here proves wrong in practice, change it: update this document in the same
change, and put the why in the commit.

The desiderata in `AGENTS.md` are the requirements. `origin.md` holds the founding history and `glossary.md` the
terms; decisions are read and recorded with Fencil in `.fencil/` (`fencil search`, `fencil show`), while `mip/` holds
MIP-1 to MIP-10 as a closed historical record and full rationale for the early architecture (their active decisions have
been migrated to Fencil); routine rationale lives in commit messages, and open questions live on the kan board. This
document is the bridge between the desiderata and code.

## The shape

    ┌─ native shell (per-OS; macOS first) ────────────────────────────────┐
    │  windows · split chrome · key capture · sidebar · notifications     │
    │  renderer surfaces (libghostty), one per pane                       │
    └──────┬───────────────────────────────────────────────▲──────────────┘
           │ key/mouse/scroll/resize events, actions       │ pane output
    ┌──────▼───────────────────────────────┐               │ (data plane:
    │  core (headless view-model)          │               │  output only,
    │  mirror · dispatcher · keymap ·      │               │  one stream
    │  attention · config                  │               │  per pane)
    └──────┬───────────────────────────────┘               │
           │ Zeno vocabulary (control plane:             │
           │ events, state, intents, input)                │
    ┌──────▼───────────────────────────────────────────────┴──────────────┐
    │  backend adapter (zeno-daemon-client)                             │
    └──────▲──────────────────────────────▲───────────────────────────────┘
           │                              │
     zeno-daemon (local)         zeno-daemon (remote, SSH)

Three layers, two seams.

**Native shell** (per-OS; macOS first). Windows, split chrome, key capture, sidebar, notifications,
and a terminal, canvas, or conversation view for each visible pane. The shell wires OS events into the
core and renders what the core says. Its failure modes should be wiring failures, which a small
smoke layer can test (see `testing.md`).

The macOS shell is AppKit. SwiftUI draws the find bar ported from Ghostty, Zeno's banners, and
a group's conversation. **Either toolkit is a fair choice for a given piece of the window.** This
layer exists to feel like the platform, and both toolkits are native. A second toolkit in one window does cost integration work, and the find bar is the record of what it cost:
its layer background is forced clear because a GPU surface sits underneath it, and it puts the keyboard in its own text
field through AppKit, by finding the field among the hosting view's subviews, because `@FocusState` did not reliably
take the keyboard from a pane's surface. The banners and the conversation pay the same, and the conversation's message
box is an AppKit text view inside SwiftUI, since a SwiftUI one on macOS 14 cannot say where its cursor is. Weigh that
bill when adding the next SwiftUI view. It is a cost, not a line nobody may cross.

**Core** (headless, OS-free, Rust). The view-model and the only place decisions live: the mirror of each daemon's
state, the action dispatcher, keymap policy, attention routing, configuration. The core never touches an OS API, a
real clock, or a socket directly - those arrive through injected edges.

Rust rather than the shell's language (Fencil: `shell-core-language-split`; history and full rationale in
`mip/0001-portable-core.md`). The short version: a boundary between shell and core has to exist the moment a second
platform appears, because a Linux or Windows shell will not be Swift either. Putting a portable core on one side of it
means macOS pays a well-supported FFI direction and every other platform pays nothing.

**Backend adapter** (`zeno-daemon-client`). Translates the Zeno vocabulary to zeno-daemon's protocol, and is the
one place the core's requests become that protocol; the core never sees it. The daemon has been Zeno's own since
MIP-3 replaced herdr (Fencil: `own-daemon-replacing-herdr`), so its protocol is part of Zeno's contract, and a second
backend would be a second adapter. Starting this machine's daemon is `zeno-daemon-launch`, which the adapter
re-exports. It is a crate of its own so the `zeno` CLI can start a daemon too without linking what the app needs to
install one on another machine.

**Zeno ships its daemon and runs it, and talks to no other.** It is what makes the rest of this document mean
anything. The suite runs against the daemon built from the same commit, so a Zeno attached to some other daemon is a
Zeno whose every behavior is unverified. So the app finds its daemon beside its own executable rather than on PATH,
and it listens on a socket named for the install, `~/.zeno/daemon/<install>.sock`: a development build never adopts
the release daemon, two checkouts never adopt each other's, and tests start one on a socket of their own. A release
does adopt the release daemon an earlier version started, if it speaks that daemon's protocol, which is what keeps an
upgrade from ending every agent (MIP-3, Fencil: `daemon-protocol-and-versioning`). A stranger is then not something to
detect; it is something that cannot arise. The one thing a socket per install cannot prevent is a build of the wrong
install put in the installed one's place, which starts an empty daemon beside the one holding every agent; a window
that finds another install's daemon in its home holding panes raises an error naming it.

**How it runs it is a permissions decision rather than a packaging one.** In a bundle the daemon is a helper
application of its own, `Contents/Library/ZenoDaemon.app`, and Zeno starts it through Launch Services rather
than spawning it. macOS charges a pane's protected request to the *responsible* process; a spawned child inherits its
spawner's, and only a process Launch Services started is its own. Spawned, the daemon is charged to Zeno until
Zeno exits and to nothing nameable after that, so a permission behaves one way before the first relaunch and
another way after it. Opened, it is its own for as long as it lives, which, since it is never stopped, is across every
relaunch. Measured with the arrangements side by side in `observations/macos-26.4.1.md`. A plain `swift build` stages a
bare binary and keeps the spawn, which is also what every test uses, so both paths have to stay correct rather than one
replacing the other.

**The daemon then makes itself Zeno's, so that a person turns on Zeno and never hears of a daemon.** macOS judges
the helper's panes as Zeno for Screen Recording and as the helper, Zeno Daemon, for Accessibility and Input Monitoring.
So the bundle holds the same daemon twice: in the helper, and as `Contents/MacOS/zeno-daemon-main`, signed with the
app's identifier. Each time it starts, the helper's replaces itself in place with the second, by a private call that
makes a process its own app, and macOS judges its panes as Zeno for both (`observations/macos-27.2.1.md`, section 6;
`own_app.rs`). Three things follow:

- Everything goes on naming the helper: the app, the CLI, the installers, `$ZENO_DAEMON`, the data directory, and what a
  replacement or a schedule runs. Every version of Zeno has a daemon at that path, so an update and a rollback both find
  one.
- The helper's `--version` runs the second daemon's and fails unless both say the same version and install. Whoever starts
  a daemon asks that first and allows it a minute, so macOS's slow check of a new file is over before a handoff, whose
  steps allow ten seconds, and a damaged copy is refused while the old daemon still has every pane. The helper gives the
  second daemon 40 seconds of that minute.
- Where macOS lacks the call, or the second daemon is damaged, the helper serves as itself and logs
  `daemon.own_app.refused`. Accessibility then has to be granted to Zeno Daemon.

The helper is still what Launch Services opens, for two reasons. Spawned, the second daemon would keep its caller's low
priority, and `zeno msg` can start one from a background job. And with the app's identifier, the helper itself would
count as Zeno running after Zeno had quit.

**A daemon taking over another's panes makes itself its own app too.** It is started by the daemon it replaces and
inherits that one's app, which by then is an old copy an update has moved. macOS judges that copy wherever it went:
Screen Recording granted to Zeno does not reach its panes if the copy's name no longer ends in `.app`, and once it is
deleted each program is judged by its own path, and may be refused without asking (`observations/macos-27.2.1.md`).
Zeno cannot tell where the copy is now, because macOS reports only the path the app had when the first daemon started.
So a daemon in an app always replaces itself in place, as its own app, before it takes a pane (`own_app.rs`; Fencil:
`daemon-takes-its-own-app`). The pid, the parent and the handoff's socket stay, so the daemon handing over sees
nothing of it. If macOS will not start it as its own app, it takes the panes anyway, still charged to the old one, and
logs `daemon.own_app.refused`. Panes already running cannot be changed from outside. When the app they are charged to
is gone, the person is told once which ones they are, and a daemon of the app's own version is asked to hand over for
that too, once for as long as the app runs.

Started, never stopped, because sessions outliving the app is the point. Naming a `socket` in Zeno's config file is
the way to ask for a particular daemon on purpose; nothing in the environment chooses one, so the
`ZENO_DAEMON_SOCKET` every pane carries cannot quietly redirect a window opened from inside a pane.

**The daemon's environment is built, not inherited, and that follows from it being started and never stopped.**
Whatever shell launched Zeno is a moment; the daemon is not, and every pane's program is its child - so anything
carried in at birth becomes state handed to every agent, on a process that outlives the app that carried it. An
allowlist rather than a denylist, because a denylist is wrong until somebody notices, and the way you notice here is
an agent behaving strangely for reasons nothing on screen explains. It stays short because a pane runs a shell and a
shell rebuilds its own world from the user's files: what has to survive is only what a shell cannot work out for
itself - where home is, what to run, the machine's locale, and the person's own ssh agent. The launch says in the run
log what it carried and what it dropped, by name and never by value.

Not hypothetical. Launching Zeno from inside a coding-agent session put that session's markers and its messaging
credentials into the daemon and from there into every pane, where a fresh agent read them, believed it was a child of
another session, and stopped saving its transcript - and it persisted after that Zeno had quit.

**An allowlist can only carry what exists, so a little is supplied.** Zeno is meant to be launched from the Dock,
and launchd hands a GUI process `HOME`, `PATH`, `SHELL`, `USER`, `LOGNAME`, `TMPDIR`, `SSH_AUTH_SOCK` and little
else - no locale at all, which is the exact absence `LANG` is on the list to prevent. Nothing looks broken today, and
the reason is a loan rather than an answer: building the renderer derives a locale from the platform and puts it in
the whole process, so the environment Zeno reads a moment later has a `LANG` in it that no shell set. That is the
same borrowing as the fonts and colours Zeno used to take from a Ghostty config file, and less visible - it depends
on the renderer being built before the daemon is started, and the day a renderer changes, every pane drops to the C
locale in silence. So Zeno answers it: the shell reports what the platform says, because only it can ask macOS, and
the core decides whether a daemon gets it - only when nothing in the environment named a locale, since one half
inherited and one half supplied is the split the allowlist already refuses to create. The run log names supplied
variables as a third list beside carried and dropped, so "where did this come from" has an answer.

`TERM` is not one of them, and its absence is the more useful fact. The daemon sets `TERM`, `COLORTERM` and
`TERM_PROGRAM` on every terminal pane itself, because it uses Ghostty whatever launched the app, so no pane has
ever seen the daemon's. Dropping it also gives the daemon the same environment whether Zeno was started from a
terminal or from the Dock, which never hands it one. When Zeno ran herdr, the daemon's `TERM` also fed herdr's
host-terminal detection, and a Zeno launched from Ghostty had its daemon posting notifications as Ghostty, to a
terminal that was not there.

**The daemon's settings are Zeno's, and travel over its protocol rather than in a file.** A daemon of Zeno's own
that took its settings from a stranger's config file would not be a daemon of Zeno's own: when Zeno ran herdr, a
`default_shell` somebody set for their own terminal decided what every Zeno pane ran. So the shell a pane runs, how
much scrollback it keeps, its palette, its cursor, whether a program may write the clipboard, and how far a wheel
notch scrolls are read from Zeno's file and sent as requests on the control connection - each one when it changes,
and all of them on every connect (MIP-3, Fencil: `daemon-protocol-and-versioning`). No daemon reads `config.toml` or a
general config file, so there is nothing for a pane to inherit and nothing to hand back. The one exception is
`resume.toml` beside `config.toml` for OSC 7577 trust rules, which the owning daemon reads directly so revocations apply
on restore before any window attaches. The daemon saves what it was sent with its tabs, so one that restarts with no
window attached starts panes the way a window last asked (MIP-3, Fencil: `daemon-state-file-persistence`).

**The guarantee reaches the far machine too, by putting the daemon there.** For a while a remote daemon was
whatever somebody had installed, and a window's two halves could run different versions with nothing saying so. On
attach the local daemon asks the far machine what it is with `uname -sm`, and sends it the daemon the app
carries for it over the SSH master, to `~/.zeno/daemon/<version>/`: a static Linux build for x86_64 or aarch64 from
`Contents/Resources/daemons/`, or for a remote Mac the app's own daemon, which links libghostty-vt statically too. The daemon
and its data directory travel as one archive, and a SHA-256 of that archive stays beside them, so a machine holding
any other build - two development builds share a version - gets this one instead. Then the same sequence as here
follows: adopt a daemon already answering, and otherwise start this one, in a session of its own.

**Nothing is downloaded, by either machine.** A devenv is often a container or a build box with no route out, and
the app already holds every daemon it can install: two stripped static builds of 5 and 6 MB, where bundling
the four herdr assets a download once fetched would have cost 72 MB. So there is no pin and no checksum file, and an
app and the daemon it installs are one tested unit - which a pin could not make them, since a daemon built from this
repository has no checksum until the commit that would record it is built.

One consequence worth stating: a `socket` named in the config file still attaches whatever is listening there, on
either machine - that is the deliberate way out of the whole arrangement, and it
would be no escape hatch if a remote one behaved differently from a local one.

**Reaching a remote daemon is a transport concern and stops there.** A remote zeno-daemon speaks the same socket
protocol a local one does, so an SSH master forwards that socket onto a path on this machine and the adapter is handed
a path like any other - the control connection, the input connection and every pane's stream are unchanged. The data
plane rides the same forward: a bridge dials the forwarded socket and asks for its pane's stream, so a remote pane
costs no ssh exec of its own and a remote bridge restarts as cheaply as a local one (MIP-3, Fencil:
`daemon-stream-flow-control`). A tunnel that drops is reopened onto the same path, so recovery is the adapter's
ordinary reconnect rather than a mechanism of its own.

The master is opened before the daemon exists, which is what lets everything after it ask "does it answer" through
the forwarded path rather than through a second mechanism. Measured against the devenv: ssh binds the near end when
it connects and reaches the far one per connection, so a remote socket that is not there yet costs nothing until
something dials it.

**The local daemon owns each configured SSH link.** The first time it sends SSH configuration,
the app chooses the first local daemon in the file, or Zeno's default local daemon if the file
names none. The app remembers that socket across relaunches so reordering the file leaves one owner.
Removing every SSH entry releases that choice once the daemon accepts the empty list. The daemon saves the list before applying it, opens one master per entry, and dials the far daemon
through it.
Every app attached to that local daemon uses the same forwards. Closing an app leaves the links up,
and a restart or handoff restores the saved list. Removing an SSH entry takes effect on config reload.
The far daemon and the processes it holds keep running.
When the user quits and asks to end sessions, the local daemon stops the far daemon through the
forward and saves that it should stay stopped until the app sends configuration again.

A link that fails before the remote daemon answers still has an entry in the API's machine status, by
its configured name. OpenSSH runs in batch mode. Zeno keeps its last error line and distinguishes
authentication and host key refusals, which wait for a config reload, from reachability failures, which
retry on the reconnect backoff.

**Reopening it is a connection that answered, not a process that started**, and the difference is the whole of
what made a plugged-in laptop unusable. Spawning ssh succeeds whenever ssh is on the PATH, so a host that is
unreachable, a key that wants a passphrase, and a forward something else is holding all come back as success with a
process about to die - and calling that a reopen produced 97 of them in two minutes while nothing reconnected
(kan a_2IRdZK6Un). A reopen is announced when the forwarded socket is bound *and* a command has come back over the
master's own control path, which is transport proving itself and needs no vocabulary from any daemon. The retry
interval escalates on the same rule the bridge policy uses - a run of failures ends when a connection has held for
half a minute, not when one came up - so nothing about a process existing can reset it
(`crates/zeno-core/src/reconnect.rs`). It reports and keeps trying rather than giving up, which is where it
deliberately differs: a bridge that gives up costs one pane, and a tunnel that gave up costs every pane on that
machine until the app is relaunched, which is the failure this whole arrangement exists to prevent. The one
exception is a daemon that can never start - its binary is not there, or nothing says where home is - which is
said once as an error and not tried again, since the same attempt would fail the same way. Everything less certain
keeps trying: a host that does not resolve is also a laptop whose VPN is down.

**The supervisor checks the control path and probes the forward if the child has exited.** `ControlPersist=no`
keeps ssh in the foreground unless a config sets `ForkAfterAuthentication`. If ssh forks, the original child exits and the background process can
still carry the forward (kan a_2J1KZ9FbM). If a different master takes over the control path after the child
exits, `ssh -O check` can still succeed while every pane's connection is refused (kan a_32xp8grzh). The supervisor
then probes the local socket without waiting for a connection. A missing socket, a path that is not a socket,
or a connection refused twice a quarter second apart sends the tunnel through its usual retry; twice, because
macOS also refuses a live listener whose accept queue is full. The probe works before the remote daemon starts because ssh owns the local
listener.

Zeno sends `ssh -O exit -S <path>` on reopen and on drop. This ends whichever master owns that path, including
a background process or a replacement. Killing the child is the fallback if the master fails to answer
(kan a_2J1KYPWhZ).

**A check that times out is asked again before the master is ended.** `-O check` is answered on this machine and never
touches the network, and a master whose connection dies exits once `ServerAlive` gives up (`ServerAliveInterval=15` and
`ServerAliveCountMax=3`, about a minute on a silent blackhole, long enough that 30-40 s Wi-Fi stalls still recover),
after which the check fails at once. So a check that fails at once ends the master, and one that times out is a slow or
wedged master, or a checking ssh slow to start on a loaded machine: it is logged as `tunnel.slow` and asked again on the
next poll, and only a second timeout ends it. Ending on the first cost seven panes their bridges on a master that was
working (kan a_2YQCqiInL).

**A wake from sleep or a route change probes the master before waiting out `ServerAlive`.** The supervisor compares a
monotonic clock that counts sleep (`CLOCK_MONOTONIC_RAW` on macOS, `CLOCK_BOOTTIME` on Linux) against one that pauses
during sleep (`CLOCK_UPTIME_RAW` on macOS, `CLOCK_MONOTONIC` on Linux). When their difference jumps by at least two
seconds - or when a direct host's preferred interface switches, or returns after dropping - the supervisor runs one
bounded SSH-layer probe (`true` over the existing master via `-S`, 5 s limit, never touching the remote daemon socket
so a slow daemon cannot trigger a recycle; Fencil `ssh-latency-split`). While a direct host has no route, pending
probes wait for a route to return rather than probing into a missing route and ending a master that could outlive a
brief Wi-Fi drop. Wake detection runs for every host, including `ProxyJump` and `ProxyCommand` hosts (which skip
route-change triggers because their only observable sockets are forwards). If the probe succeeds, the master stays
(`tunnel.probed`); if it fails, the supervisor logs `tunnel.probe_failed` and reopens the master immediately
(`crates/zeno-ssh/src/wake.rs`, `crates/zeno-ssh/src/tunnel.rs`).

**A working master is moved when its host is reached by another interface.** An operating system keeps a connection on
the interface it was opened on, so a laptop docked after the master opened left it on wifi, and every remote pane froze
whenever the wifi channel was busy (kan a_2qVkK9qfJ). Each second the supervisor compares the interface the master's
connection is on with the one a new connection to the same address would use. When the same other interface has been
preferred for five polls, it logs in to the host beside the master, since the credential the master was opened with may
have expired, and only then ends the master and opens another, logged as `tunnel.rerouted`. Panes on that machine pause
while it does, and a copy in flight fails, so it moves at most once a minute, and a master still on the old interface
afterwards, as a `BindAddress` keeps it, is left there until the interfaces change. A login that fails is logged as
`tunnel.not_rerouted` and tried again at doubling waits. It reads the master's connection from the kernel by process id
on macOS (`proc_pidfdinfo`) and Linux (`/proc/<pid>/fd` and `/proc/<pid>/net/tcp{,6}`), and leaves alone a master that
goes through a `ProxyJump` or `ProxyCommand`, whose only connections are ones it forwards, and one that reached its host
at a link-local IPv6 address (`crates/zeno-ssh/src/route.rs`).

**A slow link is told from a slow daemon by timing each over the same master.** SSH alone is a few lines echoed by a
`cat` on the far machine. The daemon's share is what a request that changes nothing takes over the forwarded socket,
less that. Neither needs anything new over there, so both work with a daemon of any age
(`crates/zeno-ssh/src/latency.rs`, Fencil `ssh-latency-split`). `zeno daemons` takes both when asked. The app takes
only the daemon's, on the connection it follows it with, and both once a machine has stayed slow, to word the warning
(`crates/zeno-core/src/link_latency.rs`). Reconnecting by hand replaces the machine's link in the coordinator, so it
also covers one waiting to retry and one whose login was refused.

**User forwards belong to the SSH coordinator.** The listening daemon binds an IPv4 loopback
port or a Unix socket in a private directory. The master carries traffic over a separate Unix
socket for each forward. A reverse listener follows its control connection to the coordinator.
The desired forwards survive reconnects and daemon handoff. See `docs/cli/ssh.md` for their lifetime.

**Files travel on a second SSH connection to the machine.** Everything on one connection shares a TCP stream, so on a
2 MB/s link a key typed during a copy waited over a second. `MachineLinks::lease` gives whoever moves a lot of bytes the
machine's second connection, opened when first asked for and closed a minute after its last user
(`crates/zeno-ssh/src/traffic.rs`). Where a second login fails or takes over 10 s, the lease is on the panes' connection
and says so.

**The coordinator runs every copy between machines**, whether a Finder drop, `zeno cp`, a program or a pane's code
(`zeno.fs.copy`) asked for it (`crates/zeno-daemon/src/copies.rs`, Fencil: `ssh-file-copy`). It is the daemon that holds the SSH connections, and a
copy between two SSH machines passes through it, since they may not reach each other. `tar` at the source writes to
`tar` at the target (`crates/zeno-ssh/src/copy.rs`). The target unpacks into a private directory, compares the size and
number of files with the source's, and then moves the copy into place. The daemon holds back the last 64 KiB until the
source has ended well, so a copy that was canceled or cut arrives short and the target discards it.

A pane's code can also copy within one SSH machine. That machine's daemon runs such a copy, so the bytes do not cross
the link twice. The app hears of the copies of every daemon it attends, shows them together, and cancels each at
the daemon that runs it.

**Linked daemons work on each other's files and run programs for each other** (`crates/zeno-daemon/src/work/`,
Fencil: `linked-daemon-work`). They use one connection of its own kind between the two daemons, over the machine's second
SSH connection, and over the panes' where there is no second. Whichever daemon has the links dials it when it is first
needed, and either then opens streams on it, one for each call, program or list. Each stream may send only what the other
end has said it has room for, so a program whose output nobody takes waits on its pipe rather than filling memory.

- **What happened stays known when the connection is lost.** A daemon begins nothing before the whole request has
  arrived. A call cut off before that is `unreachable`, and nothing happened. A write or a program cut off after it is
  `unknown`, since it may have run, and is never repeated. A read is asked for again.
- **A program that goes on outlives the connection.** Its output is numbered by the byte, so the next connection
  continues where the last one stopped, and each daemon names the programs it still wants when it connects. The other
  ends the rest at once, and all of them after 60 seconds with no connection. A replaced daemon's programs end with it.
- **A list stays where its files are.** That daemon reads, sorts and filters, and sends the page that is shown. After a
  lost connection the list is opened again and says whether its lines are still the same ones.
- **Each daemon bounds what the other may have it do** at one time: calls, programs, lists and the memory they take.

**Zeno's SSH clients leave the control path to the master.** Every ssh that runs a command over a master pins
`ControlMaster=no` and `ControlPersist=no`, because under a personal config's `ControlMaster auto` a client that finds
nothing answering its `-S` path becomes the master for it, with no forward, and `-O check` then calls a tunnel healthy
while every request is refused (kan a_2NnC4pyPm). The bridges run no ssh at all; they dial the forwarded socket.

**A link's master belongs to the daemon holding the link, and the next holder ends a stale one.** The local daemon
keeps its masters when an app quits, as above. Before opening a link it takes that link's lock file, and if the
link's control path is still there - left by a holder that crashed or was replaced - it asks whatever master holds
it to exit first, so a stale master cannot keep an old socket answering on the far machine (kan a_2YAdjRtMB).

## The vocabulary

The backend contract speaks Zeno's terms, not any backend's. Nouns: backend session (one daemon connection), tab
(the unit that owns one pane tree), layout (a tab's tree, as proportions rather than cells), pane, pane channel (the
output stream feeding a surface), agent state.

**A layout is proportions, never geometry.** The daemon holds each tab's tree as splits with an axis and a ratio, and
sends it as a tree. What crosses the seam is the tree and its ratios; the shell lays that out at whatever size it has,
and the pane's own geometry follows from the controller as below. The rule predates zeno-daemon: herdr sized panes
for a fixed 54x23 viewport of its own whether a client was attached or not (`observations/herdr-0.8.0.md` section 13),
so the cell rectangles it published described nobody's window. Verbs, as intents: attach, split, close, focus, resize,
send input, spawn. Small on purpose - everything the view needs, nothing any particular backend happens to offer. The
contract corpus at this seam is the executable form of this vocabulary and the definition any replacement backend
(fork or wholesale) must satisfy.

**Find is not one of them.** Find in a window is a view action, performed by Ghostty's search in the pane's
surface, so the marks on screen and the count in the bar come from one matcher. It reaches what the surface holds:
the history its bridge was replayed on attaching, and everything since, on whichever screen is showing - so behind a
full-screen program it reaches that program's screen and none of the history under it. A pane's text read by the CLI
or an agent comes from the daemon instead, and has a reach of its own (`cli/limits.md`). A list in a pane of rows is
the exception: the surface has only the rows on screen, so the pane's daemon counts the matches among the list's items
and moves the list (`FindInList`), and the surface only marks what shows.

Agent states are working / blocked / stuck / waiting / idle / done / crashed / **unknown** / unreachable - nine; unknown
renders as itself, never as success. State is daemon truth, but three of the nine are presented by the window from
facts the daemon holds, and one from the window's own connection to it, so the vocabulary has to carry those facts.
`waiting` is an idle agent that ended its turn to wait on work it started itself: it said so, through the daemon's
`report --waiting`, or its screen says so, as Claude Code's done line does while background shells it started still
run. It has not finished and nobody is holding it up,
so it is neither idle nor done, and a caller waiting for `idle` is not answered by it. A wait the screen shows lasts
until the screen stops showing it, or 10 minutes at most, after which the turn it held back is finished; it never
replaces one the agent said. A wait the agent said ends with its next turn that does not say it again, and a turn
Zeno typed, a wake for a message or a compaction, does not count: it is not the agent's work waking it. That turn
is all that ends it only where the agent's own finished jobs start one, which its manifest says
(`wakes_when_jobs_end`, Claude Code's); anywhere else, and once carried through a turn Zeno typed, where the job may
have woken the agent inside that turn, it lasts 10 minutes at most, as the screen's does. One said with
`--until-exits <pid>` has no limit: it ends when that process exits, turns or no turns, and the agent is told in a
message from `@zeno`, which wakes it as any message does. The daemon's doorbell thread keeps both clocks, looking
for the process once a second while one is waited on (`messages/waits.rs`).

A wait said with `--until-time <duration>` has a deadline in place of the 10 minute limit. The daemon stores it as a
time of day (`AgentFacts.waiting_deadline_ms`), so it holds through a handoff and a restart, and the doorbell thread
ends the wait when it passes and tells the agent, as it does for a process that exited. The deadline does not keep a
wait alive: alone, it ends with the wait at the agent's next turn; beside `--until-exits` or `--until-message-from` it
lasts as long as they hold the wait. It is how an agent puts a stop time on work that can hang, such as subagents of
its own that nothing reports on.

A wait declared with `--until-message-from <pane>` also has no expiry: a message delivered from
that sender ends it. It may name several senders, any one of whose messages ends it; a sender
whose pane closes leaves the list, and the wait ends when none is left. Unrelated messages, compactions, and turn boundaries leave it standing.
The daemon resolves the sender when declared, as a post's `--to` resolves a name, and keeps a local
pane id, the participant a linked machine names, or `@human`, so renaming the pane does not change
who ends the wait. A message from the person ends a wait on `@human` whichever machine they posted
from. Delivery includes a typed wake, a wake on its wake socket, and messages fetched by hooks. Posting a
message that cannot yet reach the agent does not end it. A replacement or explicit clearing still
does.
It also ends when that sender's pane closes on the daemon holding the waiting pane, silently: the
agent may long since have reported, and a wake would start a turn for nothing. A sender on a linked
machine closing is not seen. A wait declared on a sender whose message the agent was already given
since its last turn ended is not held at all, since its answer has come: the daemon notes the
senders it delivered to each agent (`Pane::heard_from`), forgets one when the agent posts to it
again, and clears them as a turn ends.

A helper's declared wait also has a notice clock: after ten minutes its parent hears what it is
waiting on and how to inspect it, once per declaration. The wait remains active. This covers
unlimited waits, live process waits, sender waits, and waits carried through unrelated turns.
The declaration time and whether the parent was told survive daemon takeover; a wake or compaction
does not restart the clock. A limited wait that expires uses its existing expiry notice, without
another notice for an expiry already preceded by a long-wait notice. A busy parent on this machine
hears it once free, only if the wait still holds. A parent on another machine gets the notice
without that hold, as it gets the other helper notices. The notice gives the observation time in
UTC and describes how long the helper had waited then, since its wait may end before the message
is read.

`stuck` is an agent whose program has stopped reading its input (GitHub issue #1). The program's screen keeps what it
painted before it stopped, so detection reads on as if nothing had happened; what gives it away is input left in its
terminal. The daemon counts that with `FIONREAD` on the terminal's slave, opened for a moment by name and closed
again, since a slave held open would keep the master from reading EOF when the pane's program ends. It looks only
while input was written in the last few seconds or something waits, at most once a second, so a quiet pane costs no
system calls. A program is called stopped once input has waited 5 s with nothing read, and only if it has been seen
reading since it took the terminal: a count that went down, or nothing left of input written since the last look.
An agent still starting has read nothing yet, and input sent as it was launched waits for it legitimately. The daemon
puts `unread_input` on the pane's record, with the program and what it left, and the core lays `stuck` over whatever
state an agent pane has while that holds. A pane running no agent gets the fact and no state.

`crashed` is a pane whose agent died rather than was quit: a lead agent that segfaulted read `unknown`, like any pane
with no agent, and a run sat dead for four hours. Detection sees an agent leave and cannot say why, so the daemon
needs the exit status, which belongs to the agent's parent. Two parents report it. The script a pane's command runs
under writes a private OSC 7579 with `$?` when the command ends, and a shell with Ghostty's integration ends every
command with OSC 133 D and its status. When detection sees the agent gone and a status at most 15 seconds old is
nonzero, is not 130 and does not mean Ctrl-Z stopped the agent, and Zeno's own restart did not end the agent, the
daemon puts `crash` on the pane's record: the status, the signal's name when it is 128 plus a signal, and the harness.
On a busy machine detection can see the agent gone before its shell has reported the status, so the pane waits up to 5
seconds for it, where the command line runs nothing but the agent. An agent can also report its session and die before
detection finds it. The status said within 15 seconds of that report is taken as that agent's. An agent typed at a
shell without the integration has nobody reporting its status and reads `unknown`, since guessing a crash from a
screen would call every quit one. Only for a signal that leaves a crash report or a core dump, such as SIGSEGV or
SIGABRT, does the daemon look for one. On macOS it looks in `~/Library/Logs/DiagnosticReports` for
a crash report whose PID matches the agent's. The report of the crash that prompted this arrived 19
seconds after it, so the daemon looks for up to 60 seconds. On Linux, when the kernel pipes dumps to
systemd-coredump, the daemon looks in `/var/lib/systemd/coredump` for a readable core dump matching
the agent's PID, user and crash time. The crash clears when an agent starts in the pane or somebody types into it. Nothing restarts
the agent unasked: the daemon keeps the resume the agent left, saves it with the pane, never runs it when it
restarts, and types it when Restart Agent is asked for. Who is told is the built-in plugins' to decide.

`unreachable` is a pane whose daemon the window cannot reach, laid over every pane on that daemon from the moment it
stops answering until it answers again. What the daemon last said stays, as `last_state` beside the state rather
than as it. A devenv that rebooted showed its fifteen agents as `idle`, `done` and blocked on the person for two days,
with only the machine's line saying `stale` (kan a_2cJ6cgiLw); a flag beside the old state would have left every
filter on `blocked` and every wait for `idle` finding them. While it lasts nothing on that daemon asks for anybody,
and what it raised before is kept rather than withdrawn, so a dropped VPN that comes straight back posts no banner
twice.

`done` is an agent that finished while nobody looked, and its two halves have different owners. **The daemon holds the
finish; the window decides the look.** zeno-daemon reports four states and never `done`, and marks a pane's record
`finished_unseen` when an agent that was working or blocked goes idle or leaves the pane. It keeps that for as long as
it runs, so a window opened after an agent finished still paints it `done` - quitting and coming back is the ordinary
case, and agents finish in between. A turn that is only a chore, such as Zeno compacting the agent's context, is not
new work and leaves that finish standing, so a look during the compaction counts. Only a window can see its own focus,
so the shell reports that focus across the seam. A finished pane counts as seen when it has the keyboard in the
focused window. The window then tells the pane's daemon with `PaneRequest.Seen`
(MIP-3, Fencil: `daemon-agent-detection-and-reports`), which
clears the fact for every window. herdr, the daemon Zeno ran before its own, derived `done` itself from whether the
foreground client's window had focus, which its JSON API had no way to report (`observations/herdr-0.8.0.md` section 3);
so it answered for a window it could not see.

A finish on a seen pane is `idle` at once. Elsewhere it stays `done` until the keyboard reaches it. The window
paints a pane it has just reported as `idle` before the daemon
answers, so its header never contradicts somebody reading the pane for a round trip. Looking away does not un-see what
was already seen. A daemon that reconnects may never have heard a report, so the window takes its reports to that
daemon back. It reports the pane with focus again. Other panes read `done` until they receive focus. A report the daemon
refuses, as it refuses every change partway through a handoff, is taken back the same way, and the pane reads `done`
until the next look reports it again. It is not sent again at once, since a daemon still handing over would refuse
that too.

**Marking a pane unread is the one way a person sets seen-ness**, as an email's "mark as unread" does: an idle agent
is given the finish back, with `PaneRequest.Unseen`, and reads `done` everywhere until somebody sees it. The window
takes the finish first, so the daemon's echo raises no banner, and the pane asks without one. What counts as seeing it
again is the one rule that changes: a pane is marked from its row, which is usually the pane in front, so a pane marked
while seen stays unread until the keyboard leaves the pane or its window. Returning the keyboard to the pane clears
the mark. A daemon that refuses the mark has it taken back.

**One legend, and the window holds it.** working cyan, blocked orange, stuck purple, waiting indigo, done green, idle
grey, and unknown a fainter grey rather than a hue of its own, which unreachable shares: neither is an answer the
window can vouch for. The window's palette is canonical because that is where attention lives: a person reads
headers and icons all day and reads `zeno window` when something has already gone strangely, so the surface with
the smaller audience is the one that moves. The two did disagree once, working and done inverted between them,
and what it cost was not a wrong pixel - it was somebody learning that the colours could not be trusted, in the one
vocabulary this product is about.

**Working is cyan because two separate arguments landed on moving it off blue.** It collided with the focus ring,
which follows the macOS accent and is blue on the default one; and plain ANSI blue is the least legible of the sixteen
on a dark background, which costs more on this row than any other because working is the state a window spends most of
its time in. Cyan is legible in both mediums, distinct from green and orange at a glance, and calm - which is what the
busy-but-not-waiting state should be while blocked is the loud one.

**A row says its state by shape as well as color.** In the agent list each state is an icon of its own: a solid
circle with an exclamation mark for blocked, a solid octagon for stuck and a solid circle with a check for done - the
three that want somebody - and an open ring for working, which turns once every four seconds unless macOS is set to
reduce motion, an hourglass for waiting and a plain ring for
idle; unknown is a dashed ring and unreachable a slashed one. Crashed is a solid circle with a cross cut out of it,
in the red a program's `error` is drawn in, and has no color setting of its own. A blocked or stuck row is also tinted with its state's
color mixed into the list's background and carries a colored left edge. The state's word and how long it has held
come before the directory on a pane's entry for blocked, stuck and done, and what a waiting agent waits on for
waiting. The colors are the ones below; the shapes are what let the legend be read without them.

**A pane's entry in the list is up to four lines, so the list reads at 200 points.** The first is the state's icon,
the pane's callsign and its machine's tag, with the chord that reaches it as keycaps at the far edge. The task line
is the name somebody gave the pane, or else its harness's title, with the small marks and the context bar at its far
edge. Then the state and the directory's last part. Last, a pill for each of the pane's hidden helpers and theirs,
in the roster's order: tall for blocked or stuck, short for done, between for the calm states, and solid, outlined
or dashed as the icons are. A click on the pills lists the helpers under the entry, a line each. An entry with no
name and no title has no task line and draws its marks at the end of the state line, and one with no helpers has no
pills line.

**Who wants you is a strip under the list, and the core says who.** The Needs you strip has a card for each agent or
group asking for the person - blocked, stuck, finished and unseen, a program's notification, or messages for them - in
exactly the order `focus --asking` walks (`Attention::asking`), so the strip, the chord and the banners cannot disagree
about who is waiting first. The shell never reorders it. A look ends a finish's ask or a program's, but a blocked or
stuck agent asks until its state ends, behind everything nobody has looked at yet. A pane's name travels in its entry,
and so does what a blocked pane says it is blocked on, since the list spans every window and a window's roster holds only its own tabs, so a rename
or a new title on a blocked pane sends the list again; the state comes from the agents and the chord from the roster, so
a pane another window holds has a name and no chord. An agent in the strip keeps its
row above, which is what stops the list from reordering under somebody reading it. It is absent while nothing asks,
folds to one line of icons, and is held to under half of the agent list so that a long line of askers cannot push the
agents off screen.

**Waiting is indigo because it is the calmest thing that is not resting.** An agent waiting on its own gate needs
nobody, so it must not read as blocked; it has not finished, so it must not read as idle grey or done green; and it is
not working either. Indigo sits apart from all three and from the accent ring's blue by weight. The CLI spells it
blue, the nearest of the sixteen, and blue's poor legibility matters less on a row nobody has to find.

**Stuck is purple because red is taken.** A stuck agent needs somebody as much as a blocked one, so it has to be loud,
and red would be loudest; but red is the full end of the context ring, kept off every state so that a nearly full
ring never reads as an agent asking for something. Stuck was pink until a stuck row beside an 83% ring read as one
color: at a row's size the two are close for anybody, and closer for protanopia and deuteranopia, which keep only the
blue-yellow axis. Purple reads as blue there, and red as a dark olive. Its nearest neighbor is now waiting's indigo,
which is darker and has a shape of its own. The CLI spells purple magenta, the nearest of the sixteen. Crashed does
take red: its pane has no agent, so its row has no context ring to be read against.

**A pane says its state in a header, and its edge says only where the keyboard is.** Each pane has a 24 point header
across its top - a pane under 60 points tall has none - carrying what its row carries: the chord as keycaps, the
state's icon, the callsign and name, the state's word and how long it has held, and how full the agent's context is.
A blocked or stuck header is tinted and has a colored left edge, as its row does. Panes stay flush, with the divider
between them and no gaps. The only border a pane has is the focus ring, two points in the accent, and that is the
reason the state border went: the ring follows `controlAccentColor`, which a person chooses in System Settings and
Zeno cannot know, so *any* fixed state palette collides with somebody's accent - green with done, orange with
blocked. A state drawn on the pane's edge could only be told from focus by weight and a gap; a state drawn in a header
is told from it by being somewhere else. You drag a pane by its header, which shares the sidebar's
background by default. The pane header marks a zoomed pane.

On macOS, the sidebar and panes extend to the top of the window. With the sidebar open, its top strip
holds the native window buttons and doubles as a window drag area. With the sidebar closed, the buttons
and drag area sit at the left end of the top-left pane header. Fullscreen gives that space back to the
header (Fencil `merged-window-chrome`).

**Alignment is hue for hue where both surfaces paint a hue, and no further.** The ANSI sixteen have no orange, so the
CLI spells blocked yellow - the medium's limit rather than a second opinion, and what it names is a slot, so a user
who repaints their palette repaints the legend. Idle and unknown it leaves uncoloured: no colour at all is the
resting rendering of a list of words, the row already prints the state, and the sidebar needs two greys only because
a dot has to be some colour in order to exist.

**The legend is a default, and the window's half of it is a person's to change.** `[colors]`
carries the seven agent states and the focus ring (`configuration.md`), and only the window
honours them: the CLI keeps the terminal's fixed sixteen. That answers the question a
configurable legend raises, which is what "one legend" can still mean once anybody can repaint
it. `zeno window` reads the same on every machine - which for an agent parsing it is a feature
- and nothing has to map a hex triple onto the nearest of sixteen, a judgement that would be
wrong for somebody and would leave Zeno no longer knowing what the legend was.

**What crosses the seam is a value somebody wrote, never a legend.** `a_2HPHq3Zck` rejected a hue
table in `zeno-core` on the grounds that a hue never crosses, and half of that survives. A
configured colour does cross - it arrives in the file the core parses, and rides the same
`Appearance` message `divider` already does - but the core gains seven optional strings and no
opinion: it paints nothing, holds no table mapping a state to a hue, and could not say which of
them is the default. The defaults stay in the shell because the window is the canonical surface.
So the core learns what a person chose and still never learns what a state means.

**The values live in two files, and nothing checks one against the other.** `PaneAppearance.borderColor` in
`Sources/ZenoMac/PaneChrome.swift` and `agent_style` in `crates/zeno-cli/src/render.rs`, each citing this section
and the other, each with a test that fails if its own row moves. The Swift side pins its
*defaults*, which is exactly what the CLI is fixed against, so configurability costs the tripwire
nothing. A tripwire rather than a mechanism: six rows that
change almost never do not earn a generator, and a lint reading both files across the language line is a regex worth
reaching for the first time a tripwire fails to fire.

## Control plane, data plane

Two kinds of traffic, opposite needs, different paths. The split is between *output* and *everything else* - not
between "bytes" and "control":

- **Terminal output rides the data plane.** Each terminal pane reads its stream straight from the daemon. The bridge
  attaches, receives a replay of the pane's history, and then gets every chunk the program writes. The surface builds
  its own scrollback from that replay. Hidden panes stay attached, which costs the daemon a socket write per chunk and
  the surface a parse, the same as a background tab in Ghostty (Fencil: `daemon-stream-flow-control`; history in
  `mip/0003-own-daemon.md`, section 4). The core never sits in this path; per-byte work in the core is a defect
  (desiderata: fast is a feature).
- **Everything else rides the control plane, through the core** - daemon events (structure, agent states,
  titles, a program's clipboard write), intents, configuration, and *input*. The daemon holds each terminal pane's
  terminal, so it knows the program's modes (kitty keyboard, bracketed paste, application cursor keys, mouse
  tracking) and encodes against them. The shell reports key, mouse, wheel and text events with full fidelity, the
  core's keymap takes what is Zeno's, and the rest goes to the pane's daemon to be encoded with libghostty-vt.
  The surface is handed the same keys the program gets, for what Ghostty does on a keystroke - scroll to the
  bottom, clear a selection - and whatever it writes to its PTY in return is discarded by the bridge, so the
  daemon is the only writer to a pane.
- **The control plane is not one connection.** A window holds two per daemon: one for requests, their answers
  and the daemon's events, in order, and one for input alone, so typing never queues behind a request.
- **Other programs get a connection of their own: the API** (MIP-10, Fencil: `public-api-own-schema-and-version`). Its
  Hello names `api` and the API's own version, and the daemon reads it before anything about the internal protocol, so a
  program is never judged by a version it does not speak. Its schema is `proto/zeno_api.proto`, versioned and changed
  apart from the internal one, which changes with the app; every request it serves runs the daemon code a windowless CLI
  request reaches, so it is a third door into the one action path rather than a second implementation. `zeno docs api`
  is the client author's guide, and its rules are in the schema's header.
- **One daemon's API answers for every machine linked to it, through each other's API** (MIP-10, Fencil:
  `public-api-local-socket-and-cluster-relay`). Over the local daemon's link, each daemon opens a channel to the other
  (`PeerFrame.api`, `api/over_link.rs`), says the API's Hello, subscribes to the other's panes and groups and sends it
  pane requests, as any program would. The side asked serves the channel as an API connection of its own over a socket
  pair, which hears only its own machine, so nothing is sent back where it came from and no machine is shown a third,
  and which reads messages and is refused every `msg.*` request that writes, so a channel is no way around the name
  checks the link applies to messages. The channel answers to the daemon protocol's version rule and not the API's:
  neither side judges the API version the other says, a daemon from before pane types (protocol 1.32) is shown as
  `too_old` and shares nothing, and `crates/zeno-api/tests/feed.rs` holds the API messages the channel feeds to the
  baseline with no break excused (`docs/contracts.md`, section 6.5). So the API's rules hold across machines by
  construction: the far daemon numbers its events and answers after them on the one channel, and remembers the operation
  ids it carries out, kept apart per client because the near daemon prefixes each with the client's name. The near
  daemon keeps each linked machine's panes (`api/linked.rs`) and publishes their changes under that machine's source;
  one link at a time feeds a machine, and whatever an ended feed still delivers is dropped, so an older link never
  doubles an event. A link that drops leaves the machine and its panes unreachable with their last state until another
  catches them up, and a request carried meanwhile is not sent, or unknown when the link went after it was sent
  (`api/carrying.rs`).
- **A group kept on another machine is followed, not copied** (MIP-10, Fencil: `public-api-reads-every-linked-group`).
  The near daemon keeps each linked machine's groups as that machine last described them, in the near daemon's names
  (`api/followed.rs`), and passes their events on; it holds none of their posts, and carries `msg.history` to the
  machine keeping them. So however long a link was down, coming back costs one snapshot: groups made meanwhile arrive
  with how far they have got, and a client pages what it lacks from the daemon that has it. The alternative, a copy of
  every group on every machine, would have the near daemon fetch and store a day's posts nobody may read. A group
  somebody on the near machine joined is already held there as a replica, which the messages topic shows; the followed
  copy steps aside for it, decided under the messages lock, which is taken before the linked machines' lock.
- **The app is never napped.** It hosts the command socket agents drive the window through and the reader of
  every daemon's answers, and agents drive it hardest while nobody is looking - which is when macOS naps an app
  and runs every thread at the background priority, below a niced build. So the app holds a user-initiated
  activity for as long as it runs, which still lets the Mac sleep when idle. Napped beside three gates, a pane
  read once took 13 s, nearly all of it a whole-history answer waiting in the socket for the app to read it. A
  read that names a count now asks the daemon for only those rows, and twenty rows fit in a socket's buffer where
  a whole history does not. Unnapped, a hidden window would draw its panes at full rate for nobody, so each
  window tells its surfaces when it cannot be seen, as Ghostty's does, and libghostty stops drawing them.
- **The wheel goes to both.** The surface scrolls its own scrollback, by `scroll_multiplier`. The same event goes
  to the daemon for the pane under the pointer, which scales it by the same multiplier after rounding a notch up to
  one, as Ghostty does, and gives it to the program only where a terminal would: as a
  mouse report when the program tracks the mouse, as arrow keys when it is on the alternate screen, and otherwise
  not at all. Clicks and drags take the same path, and a shift-click is reported only to a program that asked for
  shift with XTSHIFTESCAPE; otherwise it selects, as it does in Ghostty. The daemon decides that, since it is the one
  holding the program's modes.
- **A right-click opens a menu only when the program does not want it.** The surface is offered the click first,
  and consumes it when the program tracks the mouse, so the program gets the click and no menu opens. Every surface
  is configured with `right-click-action = context-menu`, the one action under which libghostty leaves any click
  to the host; it selects the word under the pointer first, as in Ghostty. Shift gets past
  that on the same terms as a shift-drag. Otherwise AppKit asks the surface for a menu, and so does a ctrl-click
  unless the program has captured the mouse. That is Ghostty's rule. A menu on a pane, a tab caption or an agent row
  sends the requests the keyboard sends, naming the pane or tab that was right-clicked rather than the one with the
  keyboard (`ContextMenus.swift`). So its items show no chords, which act on the keyboard's pane, and the run log
  records a pick as `source: "context_menu"` with what was right-clicked.
- **A pane is dragged only by its handle.** A small view at the top middle of each pane, Ghostty's, takes the press
  there before the terminal sees it, and nowhere else in a pane starts a move - a modifier that did would be one more
  key no program in a pane could have, and a plain drag is a selection or a report to a program tracking the mouse.
  Dropped on another pane's side it sends `ArrangePane` with that side, the request `zeno pane move --onto X
  --down` sends (`PaneDrag.swift`).
- **The mouse's back and forward buttons are the window's, never the program's.** The window takes them before
  any view sees them, wherever the pointer is, and walks the core's focus history with them, the same walk as
  `focus_back` and `focus_forward`. No program in a pane would hear them anyway, because a terminal reports only
  three buttons, so taking them even from a program that tracks the mouse costs that program nothing.

## The shell/core seam

The shell and the core are different languages in one process, so the boundary between them is real and has to be
narrow. It is one C ABI symbol - `zeno_dispatch(request_bytes) -> response_bytes` - carrying protobuf-encoded
messages in the vocabulary above, plus a callback the shell registers so the core can wake it unasked (an agent
changed state, a notification is due). `include/zeno.h` is the whole contract and is hand-written, because a shell
on another platform implements against it and should be able to read it without building anything (Fencil:
`shell-core-seam`; history and alternatives in `mip/0001-portable-core.md`).

Two properties keep this from being a bottleneck or a maintenance tax. **It carries events, never bytes**: the data
plane runs adapter to surface and never enters the core, so this seam sees keystrokes and daemon events, not output.
And **the schema is generated on both sides** from `proto/zeno.proto` and committed on neither, so a shell and a
core that disagree is not a state the repo can hold.

The core answers every request, including the ones it refuses. A shell cannot otherwise tell "the core said no" from
"the core is gone", and those want opposite reactions - so a refusal is a `Failure` carrying prose written for
whoever finds it in a log, not an error code to branch on.

One answer is neither a success nor a refusal: `Unanswered`, a change the core passed to a daemon that never said
what came of it. The request reached the daemon, so the change may well have happened, and a caller that reads this
as a refusal sends it again - which is how a delivered message arrived twice (kan a_2LOHfLmsL). It is a payload of its
own rather than a kind of `Failure` because that difference is the one a caller has to act on, and the CLI exits 4
for it. A wait on a pane whose daemon stops answering ends with one too: waiting again repeats nothing, but the window
still cannot say whether the pane got there. A pane an unanswered request may have made is kept as a warning in the
roster, and the pane it split is not split again, until the daemon shows the pane, the window lets go of the daemon,
or three patiences pass (`zeno_core::unconfirmed`, kan a_3B5ssvGi0). A reconnect's description that leaves the
pane out settles nothing, since the daemon places a pane only once its process is running.

Backpressure has no design yet, and the starting answer is a property of this architecture rather than a mechanism:
because view = f(daemon state), a queued update can be **coalesced** rather than dropped or blocked on. That is what
lets this seam afford a bounded queue when there is finally state worth queueing.

The same schema is the CLI and the agent-facing API. "One action path" stops being a discipline and becomes
codegen - a surface that cannot express an action is a missing message, visible at build time.

## Ownership of truth

- **Daemons own structure**: tabs, pane trees, panes, scrollback, agent states, process lifetimes. View = f(daemon
  state). Owning the scrollback buffer is not the same as deciding how deep it goes: that answer, and what a pane
  runs, are Zeno's, sent onward as settings the daemon keeps (the shape, above). A daemon compresses a pane's
  history once the pane has been quiet for a quarter of a second, as a Ghostty surface does its own. Reading or
  replaying history restores the pages it touches, and they are compressed again at the next quiet moment
  (`crates/zeno-daemon/src/scrollback_compression.rs`). It also saves each terminal pane's history to a file of its
  own beside its socket, so that a restart or a reopen brings it back (durability, below).
- **The core owns a mirror**: a derived, disposable cache of daemon structure, bootstrapped from an authoritative
  snapshot plus event subscription, rebuilt after any gap, never patched across one.
- **A daemon's events say what changed, and its answer says when.** Every event is numbered, and the events a request
  produced are delivered before its answer, which names the last of them (MIP-3, Fencil:
  `daemon-protocol-and-versioning`). So the mirror applies events and nothing else, and a request waits on its answer
  only to learn that its change is already there: by the time a submit returns, the mirror shows it. Zeno never writes
  anything it was not told. When Zeno ran herdr, an answer arrived about a hundred milliseconds before the broadcast
  of the same change, and the mirror applied answers and then recognized each broadcast as one it had seen
  (`observations/herdr-0.8.0.md`, section 14); with answers after their events there is nothing to reconcile.
- **The core owns composition**: which daemons are attached, which tabs the window holds and in what order, and which
  of them is on screen. A tab's arrangement is one tree over every machine holding panes in it, and that tree is daemon
  truth: each machine holding part of a tab keeps a copy of the whole tree, the other machines' panes in it as leaves
  it never runs, and the window merges the copies, draws the result and writes every change it makes back to every part
  (MIP-8, Fencil: `spanning-tab-replicated-tree-with-foreign-leaves`, `spanning-tab-merge-and-window-writes`;
  `crates/zeno-core/src/spanning.rs`). Zeno keeps no tree of its own over panes - that would make it a multiplexer
  (non-goal) - and a pane can never move between daemons: the process lives where it lives, and grouping moves which tab
  it is in rather than the process.
- **One session per process, and a composition per window.** The core follows each daemon once - one mirror, one ssh
  master - and keeps a composition, chrome and arrangement for every window the process shows. A request names its
  window in `Request.window` and an event names the window it is for in `Event.window`, both empty where the answer is
  the window in front (MIP-6, Fencil: `window-routing-in-protobuf-and-one-socket`). Which agents have been seen and
  which pane has the keyboard stay one answer for the process, fed from the window in front, because only one window is.
  The shell opens every window of the app in this one process, so a quit ends them all - which is why quitting is not
  closing: every window open at a quit or a crash is opened again by the next launch, and only a window somebody closes
  stays closed.
- **Composition is resolved against the mirror, never patched by events.** It names daemon things - a tab, a
  pane - and those go away without asking: a tab closed from another client, a pane whose program exited. Every
  such way ends in a window that ignores the keyboard and cannot say why, so composition is brought back into line
  with a daemon's mirror whenever that daemon's structure moves. A region whose tab is gone closes; view-local
  focus falls to a pane that exists.
- **Zeno names its own panes.** A name is `p` and nine characters - `p1w3r07bsd` - minted by Zeno, and it is what
  every message in the schema means by a pane id. The reason is not tidiness: Zeno has to be able to tell a pane
  which pane it is, so the name has to exist before the pane does. A name Zeno mints
  (`crates/zeno-core/src/names.rs`) goes into the request that creates the pane, reaches it as `ZENO_PANE`, and is
  what the daemon knows the pane by from then on. herdr forced that order on Zeno by assigning its `w1:p3` only in
  its *answer* to `pane.split`, after the new pane's environment had been sent; zeno-daemon has no id of its own to
  assign (MIP-3, section 2). A name is unique across every attached machine, which is what makes it an answer on its
  own: a caller naming a pane on the devenv has no way to know and no reason to say which machine holds it. So a
  request that names a pane and no daemon finds the daemon from the pane. The empty pane means "the one this window's
  keyboard is on", which is what a keybinding means and what every menu item sends. The one daemon detail the shell is
  handed is `ViewMachine`'s `daemon_socket`, for the bridge, which streams a pane from the daemon directly.
- **A pane also has a name to type**, because nobody remembers `p1w3r07bsd`: the name somebody gave it, or else a
  word its daemon drew as it made the pane (`otter`, from `crates/zeno-core/src/words.rs`). The daemon draws, and
  not the window, because it knows which words its open panes hold and has to name a pane no window asked for; it
  refuses to give two open panes one name. So a name is unique on one machine and not across machines, and
  `otter@devenv` says which. The id stays the address everything is kept by - the daemon's requests, the logs, the
  message log - and a name is read into an id where a person or an agent types one: by the window over every mirror
  it holds, before anything else reads the request, or by the CLI over its daemon's panes when no window answers
  (`crates/zeno-core/src/pane_address.rs`). A drawn word is never typed into an agent's session, as a given name
  is.
- **Zeno names its own tabs too, for the other half of the reason.** `t1w3r07bsd`, minted by the same registry
  (`crates/zeno-core/src/names.rs`) and passed in the request that makes the tab (`proto/zeno_daemon.proto`), as a
  pane's name is. Nothing has to tell a tab which tab it is, so there is no `ZENO_TAB` in any pane's environment.
  What the name buys is uniqueness: a request that names a tab and no daemon finds the daemon from the tab, exactly as
  a pane request does, and `zeno tab focus` and `zeno tab rename` are sayable. It also lets a tab hold a laptop
  pane beside a devenv one: each machine's part of the tab carries the same name and its copy of the tab's layout
  (MIP-8, Fencil: `spanning-tab-replicated-tree-with-foreign-leaves`), saved in each daemon's state file (MIP-3,
  Fencil: `daemon-state-file-persistence`), so the two daemons record between them that they are one tab without
  either knowing the other exists.
- **Health is per connection, and so is what a window says about it.** A laptop and a devenv have two answers and one
  title bar. The unhappiest is what shows, named - reporting one state for the window would let a dropped VPN read as
  though every session had gone. A change is announced to the windows open at the time, so a window is told each
  daemon's health as it stands when it opens.
- **Where the keyboard is belongs to the window.** zeno-daemon keeps no focus of its own, so which pane Zeno's
  keyboard feeds is view-local and nothing another window does can move it. Rendering follows the same rule: the
  daemon records which pane of a tab is zoomed, but a window fills a zoomed tab with the pane its own keyboard is on,
  on whichever machine that pane runs, and uses the daemon's zoomed pane only when its keyboard is on none
  (`composition/view.rs`). Following the daemon there would let another window decide what this one paints, and would
  leave ⌘2 inside a zoomed tab typing into a pane nobody can see.
- **A hidden tab is its daemon's, and no window holds it.** Hiding a pane moves it into a tab of its own that its
  daemon holds as hidden (`zeno docs agents`, "Out of sight"), so every pane is still in exactly one tab and
  nothing the daemon restores or hands over changes. No window takes a hidden tab or opens a region onto one
  (`Composition::reconcile`); the roster lists hidden tabs apart, the same in every window. Showing a pane shows the
  whole hidden tab holding it, which the asking window takes before it asks, so no pane moves between tabs; a
  helpers' tab is held to open just after its parent's tab (`Composition::hold_after`). Every part of a tab is
  made hidden or not alike, so a pane split from a hidden one onto another machine is hidden there too. A helper's
  parent is the same kind of fact, kept on the helper's record (MIP-7, Fencil: `helper-relation-explicit-on-pane`,
  `helpers-shared-hidden-tab`), and the daemon puts a parent's hidden helpers in one hidden tab as each is placed.
  Handing a helper to another parent (`zeno pane adopt`) is a change to that record on the helper's own daemon, which
  moves it into the new parent's helpers' tab there. Whoever asks for it checks across every machine that the new parent
  is none of the helpers' own, since each daemon sees only its own panes: the window for a person, and the workstation's
  daemon for a plugin or an API client.
- **A pane is shown once a tree places it.** The daemon announces a pane as opened before the change to the tab that
  places it, so for a moment a pane belongs to no tab. The mirror holds it aside rather than showing it, and adds it
  when a tree names it (`mirror/state.rs`), because everything that draws or lists a pane does so by its tab.
- **Geometry follows the window.** Pane cell dimensions are daemon truth. The shell converts pixels to cells, and a
  pane's bridge reports its surface's grid to the daemon on every resize, so the pane's PTY is sized to what the window
  draws (history in MIP-3, section 4). A pane is drawn by one bridge at a time, so no two windows contest its size, and
  a pane keeps its last size when its bridge detaches. When Zeno ran herdr, it handed every pane back to herdr's own
  layout on quit, because herdr kept a PTY at the size its last client set and published no other; zeno-daemon has no
  layout of its own to hand back to, so nothing is handed back.
- **The shell owns nothing.** Surfaces are disposable renders of a pane channel. A surface attaching to a live pane
  starts with a full repaint and never assumes it saw the start of the stream. Closing a window destroys surfaces
  and touches no session.

## Event model

State changes only by applying events and intents in one place, in one order per daemon connection; rendering reads
the result. Pane content is not state in this sense - it is a stream the surface renders. The daemon's events are built
for this (MIP-3, Fencil: `daemon-protocol-and-versioning`):

- **Application is convergent.** Every event carries a whole record - a pane as it is now, a tab with its tree and its
  zoom - never a delta, so applying one twice is applying it once, and snapshot-plus-events converges.
- **Events arrive in order, and a gap is a resubscribe.** Subscribing answers with a snapshot and the number it is
  current to, then every later event in order, with nothing replayed from before it. A client that sees a number
  skipped subscribes again, and the fresh snapshot is the whole repair: the mirror reports only what differs from what
  it held (`zeno-daemon-client`'s `follow`). A reconnect, a daemon that restarted and one replaced by a handoff are
  the same case.
- **One event removes a pane**, whether a request closed it or its program ended.
- **Agent state travels with the pane.** It is a field of the pane's record, on the one stream every other change
  uses, so an overview of N panes costs no connection of its own.
- **Cross-daemon order is core order.** Streams from different daemons have no mutual order. Composition and
  attention are ordered by the core's own application sequence, and nothing may depend on cross-daemon event order
  for correctness.

The API's events (MIP-10, Fencil: `public-api-subscription-events-and-budgets`) keep these rules and add what a program
that is not Zeno needs:

- **Numbers belong to the subscription.** Each subscription has an epoch of its own and numbers its events from 1, and
  a topic it did not ask for takes no numbers, so a gap means exactly that this client missed something. The snapshot
  says the number it is current to, and events published while it was gathered are held and numbered after its
  answer, so it joins the stream without a gap.
- **An event says who caused it, to the one who did.** An event a request caused carries the request's correlation
  id on the connection that sent it and on no other, and arrives before the request's answer, whose `through` names
  the last event the connection was sent. The publisher passes the cause in from under the lock the event is
  published under, so a cause can never be read by a publisher holding another lock.
- **A slow reader costs only itself.** Each subscription's budget is in bytes as well as messages, 32 MiB beside
  4096, since a post's body can be a megabyte, and events held while a subscription joins count against it. A client
  past it is ended with the number it had reached, and resumes by subscribing again.
- **Every event names its source** by a daemon identity fixed when its install first started and an instance that
  changes each time it starts, so events from two machines are never confused, and have no order between them.

What herdr's events forced on the mirror - rejecting replayed events, remembering removals, a subscription per pane
for agent state - is recorded in `observations/herdr-0.8.0.md` sections 10 and 11, and went with it.

Rendering is driven by diffs scoped to what changed: an agent-state change costs that change, not a walk of every
pane (desiderata: fast is a feature, the per-event half).

## Attention routing

Attention is computed in the core from control-plane events - agent-state transitions and a program's bells,
notifications and progress all arrive there, so the data-plane bypass costs nothing here. The core owns the unread and urgency
ordering; the shell only delivers notifications and renders indicators. `focus_asking` (⌘⇧A) is that ordering's head
as an action: it goes where clicking the most urgent banner would, and its menu item is greyed out while nothing
asks. In a split tab, each press clears the finish on the pane it focuses. The core tells the shell whether anything
asks (`AskingChanged`) only when that answer flips, app-wide, rather
than having every publish carry it or the menu ask on every look: the check is two emptiness tests where attention
changes, and a publish happens on every event. Activating a notification dispatches an
ordinary focus intent through the one action path - which may change composition first, because the pane that asked
may not be visible in any window. Surfacing the hidden is part of the feature, and the core owns it.

**Three states ask.** Two ask the same question from opposite ends: `blocked` is an agent that has stopped and wants
an answer, and `done` is an agent that has stopped and nobody has noticed. `stuck` is an agent that cannot go on until
somebody frees its program, and asks after `blocked`, whose answer is a keystroke. So all three notify by default,
each can be switched off on its own, and one key silences them all without forgetting which you wanted
(`configuration.md`, `[notifications]`). A quiet path is in the first version rather than a later one because
everything notifying is the same as nothing notifying, and somebody running fifteen agents finds that out on their
first afternoon.

**A program in a pane can ask too, and a bell never does.** A program's own notification (OSC 9, OSC 777) asks with
its own words, which is the notification saying why; it stands until somebody looks, the program's later notifications
raise nothing until then, and a blocked agent outranks it.
A pane running an agent Zeno recognizes is the exception: an agent notifies when it has sat idle or wants permission,
the moments `done` and `blocked` already ask about, so its own notification raises nothing and its state asks instead.
A bell only marks the pane until somebody looks, because shells ring for trivia. Progress (OSC 9;4) asks nothing and
is shown with the pane's agent. None of the three is in a daemon's snapshot, so a window that reconnects holds a
program's progress no longer: it cannot know the work is still running.

**A message for the human asks too, and no pane asks it** (MIP-4, Fencil: `messaging-human-participant-and-home`). The
daemon on the machine the app runs on, the human's home, tells each window that attends it what waits for the human in
each group, as state in its snapshot and events, and the core asks by that group. It comes after a blocked agent and
before a program's notification, because addressing the human is the one interruption an agent chooses to make. Every
message that waits announces again, one banner per group replaced each time, and a group met at launch announces where
a pane does not: a message to the human waits for the next window rather than being history. Going to it shows the
group's conversation (below), as `zeno msg open` does. When the conversation pane has keyboard focus in the front,
focused window and its first page of messages has loaded, Zeno tells the daemon the human has read the group as far
as they have had on screen (Fencil: `conversation-reading-and-composer-addressing`). What is still below asks from the
list alone, with no banner over the conversation that holds it. The banner comes down when the daemon says nothing waits. A
pane running `zeno msg log --follow` is an ordinary pane, and reads nothing for the human.

**While Zeno is in front, a message is answered where it is read** (MIP-9, Fencil: `zeno-own-message-ui`). Zeno draws
its own banner rather than posting the operating system's: the message's first lines, its Markdown parsed in the core
(`markdown.rs`) into blocks every shell draws alike, its line breaks kept unless a paragraph was wrapped by hand, and a
reply field addressed to its author. Each banner is a card in the main window's overlay stack, placed by the same core
layout as plugin cards in the corner `[message_banners]` names, top right by default. The core keeps the banners
(`banners.rs`), one per group, newest on top, three at most. It fetches the message the daemon's notice numbers from the
group's log as the human, and posts a reply as the human with the request `zeno msg post` sends. A banner holds the
message it shows, so a reply goes to that author whatever arrives meanwhile, and a banner the human is writing in is not
replaced: the newer message waits behind it, named. A question's answers are buttons in its banner; a pick holds the
banner as writing does and goes with the reply, whose body the core composes (`posting.rs`), as `zeno msg post --answer`
does. A reply the daemon kept takes the banner down at once and acknowledges the group through the banner's message
(`msg.ack`) when no older message still waits, leaving anything newer unread; dismissing a banner still reads nothing
(Fencil: `banner-reply-reads`, superseding MIP-9's earlier rule). A post has four outcomes - pending, posted, refused,
unknown - and an unknown one is never sent again: the core asks the group's log once whether it was kept (Fencil:
`human-window-send-four-outcomes`). While a reply is on its way the banner cannot be dismissed, since it is where the
outcome shows. While Zeno is not in front, or is in front with no window on screen to draw the banner, the operating
system's notification is the pointer back, with no reply in it.

**The banner and the conversation share their messaging.** Both read a group's log through the daemon client's
`convert::messaging`, where the daemon's wire types become the core's entries, and both post as the human through the
seam's `session/posting.rs`: one request, one way of settling an unanswered post from the log, one answer per outcome.
Both name a participant by one rule (`posting::shown`): "you", "Zeno", an agent in a pane by its callsign from the
daemon's answers, anybody else by name.

**A conversation is a pane in the daemon's tab tree.** Opening a group focuses its existing pane or makes one
beside the focused pane. The pane can be moved to a different tab, resized, hidden, closed, and reopened. Other
panes in the tab remain visible and count toward attention as usual. The core keeps one copy of each shown group's log, fetched newest first a page at a time as the human and followed
on a connection of its own, since a follow holds its connection until an entry arrives. It builds the thread from it
(`conversation/`): folded runs between agents, merged membership rows, the unread line, a long body cut at 40 lines, and
the message box's draft and whom it addresses. A question's row carries its answers, and who answered it once somebody
has; the draft keeps an answer picked from one, whole, by the question's number and the answer's words, and a post of it
is the answer with the words as a note, carrying `answering`. The shell reports the newest message
whose first line has been on screen, and whether the thread's end is (`ConversationSeen`). While the conversation pane
has the keyboard in the focused window and its first page has arrived, the core reads that far for the human (`msg.ack`).
At the end it also reads the next message as it arrives, since the thread scrolls to that one's start; another behind it
waits until the shell has reported it. The pages fetched on opening reach back to the first message waiting, so that
reading a later one never passes over one the thread does not hold. A box the human has not touched opens afresh each time the conversation is shown,
addressed to whoever last wrote to them, since that can change while it is not shown. Its header and rows, its members column and its
message box travel as three events, because they change at different paces and typing must never send the thread again:
a draft edit is answered with the draft instead, and a member's agent state is its pane's own event. The shell marks the
sidebar rows of the members' panes from the members column's event.

The app saves drafts by pane ID in `tabs.toml.drafts.toml` beside the tab-holding record. A pane
keeps its draft and any pending post when it moves to another window, including one that is closed.
Reopening a closed pane brings back its own draft. A new pane for a group starts from a copy of the draft in the
pane that last showed it, which the app keeps in memory once that pane can no longer come back.

**A quiet pane asks for nobody.** Quiet is a flag on the pane that its daemon keeps, set when the pane is made or
later (`zeno docs agents`, "Out of sight"), for an agent's helpers that the agent watches over messaging. Such a
pane takes no part in the unread set: no banner, and nothing for the chord to whatever asks to go to. That is more
than a mute does, which keeps panes asking without banners; a person who made a pane quiet has said it is somebody
else's to watch. Its state still paints, `done` included, because seen-ness is untouched. Made quiet, a pane takes
down a banner it had; let ask again, it asks silently for the state it is in, as a pane met at launch does. A message
its agent addresses to the human still notifies, since that banner is the group's and addressing the human was the
agent's choice. A quiet helper is not left unheard: its daemon tells its parent, from `@zeno`, when it blocks, stops
reading its input, or goes idle without having reported to it (MIP-7, Fencil: `helper-notices-to-parent-and-escalation`).
Once its parent's pane closes, the daemon makes it ask again and tells the person so once, since nobody is left to hear
from it.

**A pane with the keyboard in the focused window raises nothing.** The window reports a finish there as seen.
A blocked or stuck pane that is visible in the focused window already shows its state in its border.
A new finish in another visible split asks silently until that split receives the keyboard.
On macOS, the shell waits 400 ms before posting a completion notification. If the agent starts a queued
prompt or the pane stops asking during that interval, the shell cancels the post and its sound.

**Notifying and seen-ness are two sets, deliberately.** Seen-ness decides what a pane *is* and is not a person's to
configure, beyond marking one unread; the unread set decides what Zeno does about it and is. A muted window still paints `done` on its
borders, still lists it in the roster, and still prints it from `zeno window` - what mute takes away is the
interruption. Folded together, a preference about banners would quietly change the state vocabulary the product is
built on.

**A request is withdrawn as well as raised**, and the event carrying it says which. An agent that goes back to work,
a pane somebody looks at, a pane that closes, and a state switched off in the file are all moments the core already
computes, and a banner outliving any of them is a keystroke that lands somebody on an agent which stopped needing
them - the exact failure notifying exists to prevent, arriving one step later. A pane that was already `done` when
the window attached raises nothing at all: Zeno witnessed no transition there, so a banner would be Zeno
announcing history at launch.

**The daemon keeps what waits on the human too, with or without a window** (MIP-10, Fencil:
`public-api-subscription-events-and-budgets`). The window's attention decides what interrupts a person in front of
Zeno; a program reading the daemon, such as a phone tool deciding whether to push, needs the same facts while Zeno
is closed. So the daemon keeps them as state, in its snapshot and as events: every group where a message waits for the
human, which it already kept, and every pane asking for them. A pane asks while its agent is blocked or stuck and it is
not quiet, and a quiet helper asks anyway while its parent cannot hear it, because the parent's pane holds no agent.
These are the window's rules, kept once in the core (`Alert::asked_by`, `AgentState::of_pane`,
`helpers::quiet_in_effect`) and read by both. The two still differ where only a window can know: `done` and a program's
own notification ask only in a window, the daemon has no idea what is on screen, and a daemon cannot see whether a
parent on another machine holds an agent, so in the daemon its helpers ask until panes travel over the link (MIP-10,
stage 3).

**Beside it, the human's presence, which only the app can report.** A window attending a daemon reports whether Zeno
is in front and when somebody last used it: the last keystroke, paste, scroll or click the shell sent the core, never
input through the command socket. It reports every 15 seconds, and at once when Zeno comes forward or goes behind or
somebody uses it after the daemon last heard of no use for 15 seconds. Each report lasts 45 seconds unless it says
otherwise, never more than ten minutes, and ends when its connection closes. So a quit or crashed app reads as unknown
at once and a hung one within 45 seconds, while one report delayed on a loaded machine never reads as the person gone,
since three heartbeats fit in a report. That answers MIP-10's open question on how long a report lasts. With no window
there is no presence, and what waits keeps accumulating. When the app shows a banner or posts a notification, it tells
the daemon holding what asked, which passes it on as an event; nothing depends on it.

**Programs read all of it through the API** (`proto/zeno_api.proto`): the attention topic carries the panes asking,
the messages waiting and the presence, and the messages topic every group's metadata, each entry of its log as an event,
and `msg.history` for pages of it. The human's place in a group and what waits for them there are one event, sent once
to a subscription hearing either topic, and a subscription gathers its snapshot one lock at a time, everything kept
under the session's lock in one acquisition and everything under the messages lock in another, so the two topics never
disagree about what the human has read. Programs act on messages through it too, through the requests `zeno msg`
sends: `msg.post` posts as the human, with the program's name kept beside the author, and `msg.ack` moves the human's
place only as far as the message the program showed, so whatever arrived since stays unread at the desk.

**Everything the daemons hold is published as well as everything on screen.** A window shows what fits in it, and the
pane most likely to have finished unnoticed is the one the window is not showing - so a roster travels beside the view:
every pane every attached daemon holds, ordered and named for a reader, each row saying whether anything is showing
it. Order and label are decisions and live in the core, so the sidebar, the CLI and an agent all get the same answer.
Structure only, like the view: what an agent is doing keeps its own per-pane message, because a roster is stable and
a state blinks.

**A pane is named twice over, and the two age differently.** A name somebody typed is durable identity - the daemon
writes it down, so it survives a daemon restart - and it wins over anything derived, because it is the only line
written for that pane rather than worked out from where it sits. Under it, when there is something to say, goes what
the agent calls itself: volatile status, lost on a restart because the process that would set it again is new (MIP-3,
Fencil: `daemon-state-file-persistence`). An entry's task line shows the name when there is one and the title otherwise,
and the other of the two is in its hover text.

A title is passed on only for a pane with a detected harness whose title says something its label does not,
and that rule is the core's on the same terms as the ordering. A plain shell titles itself too - usually with the
path the row already shows - so "draw it when it exists" would give every shell a task line to repeat it, and
suppressing that by matching shell prompt conventions would be a guess about somebody's dotfiles where a detected
harness is a fact the daemon reports. An entry's height follows which lines it has and never how long they are: a
height that varied with the length of what an agent wrote would move the rows below it while somebody was reading
them.

Naming is an ordinary intent through the one action path, so a chord, a menu item, the CLI and an agent all reach it,
and nothing is rendered optimistically - a rename is applied from the daemon's event, the way a split is, so a rename
made in another window arrives by the same route. Clearing a name, a pane's or a tab's, leaves it called after what it
is again: its directory, or its place.

**The roster is a tree, because a tab is what a person navigates between.** Tab, then pane: a flat list of panes
cannot say which of them sit side by side, and a window shows one tab at a time, so "where has that agent got to" is
a question about tabs. A tab also says whether the window is showing it, which is not the same question as its panes
being on screen: a zoomed tab is on screen while all but one of its panes are not.

**The machine is not a level of it, and that is the change stage three of MIP-2 made** (Fencil:
`sidebar-machine-footer`). A tab may hold panes on two machines, so a heading over it would be wrong for some of its
panes and the list would stop describing the window beside it. Which machine holds a pane is on the pane's row, drawn
only while more than one is attached - on one machine the answer is the same on every row and says nothing. It is drawn
as a swatch in the machine's color, which the core decides - the config file's choice, or one drawn from the machine's
id - so every window agrees about it. Beside the tabs, the roster carries the machines themselves, for the two states no
pane row can hold: a machine that is unreachable, and a machine holding no panes at all. Without them a machine you
asked to see would vanish from the window entirely the moment you closed its last pane, which is the state kan
a_2HpkpfIfq was about.

Naming is the core's, on the same terms as the ordering: a tab nobody named is captioned by its place in the window's
count. Each row carries the tab's Zeno name beside its place, so reading the roster and acting on what it says are
the same vocabulary.

**The order of tabs is the window's, and so is the numbering over it.** Which tabs a window holds, and in what order,
is its composition (above), so the list walks tabs in that order, and one number runs across every attached daemon -
which no daemon could produce, because no daemon knows the others exist.

**A chord names a tab, and the press after it names a pane in that tab.** Every tab carries a place in one count
across every attached daemon, and every pane a place within its tab. ⌘1 to ⌘9 name a tab, and the next press, made
with the modifier still held, names a pane inside it. The core holds the half-typed chord, because on macOS a chord
is a menu item and the round trip into the core is the only place both presses meet; anything that changes something
takes it back - apart from moving the pointer with no button held and a key coming up, which nobody chooses - and so does the shell reporting
that the modifier came up. A window of one tab numbers its panes
instead, because there a first press carries no information. Each row carries the whole chord that reaches it, built
from the same functions that resolve a press, so the digits drawn and the keys pressed cannot disagree.

Panes also keep a place in the whole window's order, which is what `zeno window` prints and `zeno focus --place`
takes. A script needs a number that means one thing, and a chord means one thing or another depending on the press
before it, so the two are separate requests.

This replaced an earlier scheme where ⌘1 to ⌘9 named panes down the whole window in one press. Both were driven side
by side, and amterp chose this one (kan a_2A6T9c2r4).

The numbers are positional and they move when a tab or pane before them closes. That is the cost of numbering the thing that
churns, and it is the right trade once the order is the user's to arrange: a stable number would keep its value when
you moved the row, which is the opposite of what the gesture asked for. What it does not fix is a number going stale
between reading it and pressing it, and the answer to that is elsewhere - a notification names the agent, not the
chord.

**Arranging the list is arranging the window, and Zeno stores no order of its own.** Dragging a row is an ordinary
intent through the one action path: the daemon rearranges its own tree and the list is a view of that, so
`view = f(daemon state)` holds and the order survives a restart the way the panes do. The alternative - a
presentation order in a window's saved arrangement beside tab order and widths - buys free-form insertion at the price of a list
that no longer says where a pane is on screen, and of Zeno owning an ordering the daemon has never heard of.

One gesture, two requests, and the choice is the core's. Two panes in one tab exchange places; a pane dropped on a
row in another tab moves into that tab behind it. The shell knows only which two rows were involved, so it sends
both and the core picks the verb from where the panes are - a shell that chose would be a second place that rule
lives, and it would have to read the tree to do it. An exchange rather than an insertion because an arrangement has
no "between".

A side is the other answer, for the gesture that can say one. A pane dropped on another pane's edge names the side
it goes to, so `ArrangePane` carries that side and the core sends a move whichever tab either pane is in: the pane
leaves its place and shares the target's, half each. That is how a split changes direction, and the daemon has
always been able to do it - what was missing was a request that could say which side.

**A drop may cross machines.** A pane is a PTY its daemon owns, so it never changes machine; what a drop changes is
where it sits, and a tab is one tree over every machine it spans, so beside another machine's pane is a place like any
other. The core works it out on the tab's whole tree (MIP-8, Fencil: `spanning-tab-merge-and-window-writes`). A pane
already in the tab is a rearrangement, written to every part that answers, so panes move around an unreachable machine's
panes too. A pane arriving, made there or moved in from another tab, needs its own machine to act: that machine places
it with the tree as it leaves the tab, and only once it has are the other parts written, so no copy names a pane that
was never placed. A tab with an answering machine on a daemon older than this refuses a drop beside another machine's
pane, naming the daemon, and a pane made on such a machine joins the tab as that machine's own part, beside the others.

**A drop onto a tab caption names no pane**, so nothing says where in the tab the pane goes: it lands as a column at
the right of the tab's tree, where a second machine's part went before a tab was one tree. A tab on the pane's own
machine alone takes it beside its last pane, as its daemon always has. `zeno pane move --tab` is the same request
from a script.

**Moving the keyboard comes in two axes, and the second is what makes the first a guarantee at all.** Panes and
tabs are different questions: the *relative* pane moves reach everything the window is *showing*, and the tab moves
reach what is behind it. Without the second, a pane in a tab the window is not showing would be reachable only by
clicking its row - and the list can be put away, which would leave those panes with no door. The numbered chords are
the third route and cut across both, because a chord reaches a pane whether or not anything is showing it. Tab moves have no
geometry, because tabs are a list and nothing is to the left of a tab; both directions wrap.

**Within the panes on screen, moving comes in two kinds.** Next and previous walk the reading order of the tab's
tree, which crosses machines, and wrap, so between them they reach every pane - that is the guarantee. The four
directions are geometric: the core lays the tab's one tree out from the ratios it already publishes, and picks the
pane actually in that direction, requiring it to overlap the source across the direction of travel. They do not wrap, because reachability
is already covered and predictability is worth more. Asking the daemon was rejected: `BackendChannel::submit` is
write-only by design, and every future backend would owe us a read to answer a question about an arrangement Zeno
already holds. A tree walk was rejected too - on a perpendicular split it has to pick a child by position in the tree
rather than by where it is, so in any asymmetric arrangement it lands somewhere the user did not point at.

**A divider between two machines' panes is a split like any other.** A tab spanning machines is one tree, so the
line between a laptop pane and a devenv pane is a ratio in it, and dragging it, a resize chord and equalize are each
worked out on the whole tree and written to every part as one `SetTree`, one generation up: a part holding another
machine's panes refuses a change asked of it alone, since it would race the window's next write (MIP-8, Fencil:
`spanning-tab-merge-and-window-writes`). The shell names a divider by the turns down the tree it drew and no machine,
and the core finds what it divides. A tab whose machines are all too old to hold that tree keeps the arrangement it had
before: its parts side by side at weights the window keeps, the line between two parts moving those weights, clamped so
a part dragged to nothing still leaves a divider to grab (MIP-8, section 9).

**Each machine's copy of a spanning tab is written by a worker of its own.** Written in turn on the thread that
asked, one machine whose SSH link stalled made every other wait out its timeout: a divider between a laptop pane and a
devenv pane stayed put for ten seconds, and the laptop's own events waited behind a catch-up write to the devenv (kan
a_3B5sx5Bnh). So a change is answered as soon as one part takes it, and a catch-up is owed rather than sent: the
worker works the write out again from the copies as they are when it goes, so it is never staler than that moment, and
a burst of changes to one tab costs one write per machine. Of two writes worked out from the same generation of a
machine's copy, that machine is sent only the first: another may already have taken it, and two copies at one
generation with different trees would lose one to the merge. A write a connected machine does not answer is asked again.

**A focus request surfaces the pane it names.** Naming a pane the window is not showing brings its tab on screen
rather than being refused - a list of panes that cannot be reached is a display, not routing. The tab it left keeps
the pane its keyboard was on, so switching away and back lands where it was left; and switching costs no bridge, because a surface belongs to its pane and is parked rather than torn down.

**A tab can hold panes outside its split tree.** Its layout has an optional tiled root and a
back-to-front list of floating panes. Bounds are fractions of the tab content area. The daemon
persists the two collections together and counts members of both, including minimized floats.
Local float requests edit a pane under the session lock. Complete writes to a spanning tab carry
both collections, the usual layout generation, and the local floating revision the window read.
If a local edit intervened, the daemon rejects the stale write. Copies also carry the edits they
include, so a merge preserves the local change if another daemon accepted that spanning write.

The core draws missing foreign floats in place while their machine reconnects. The macOS shell
reuses the same pane view in the split tree and above it, and parks it while minimized. Dragging
previews bounds in that window and commits the final position through the core.

**A pane can float over its window instead, and then two daemons each keep one fact about it** (Fencil:
`floating-pane-placement`, `local-daemon-workspace-state`). It stays on screen whichever tab the window shows. The
pane's own daemon keeps that the pane floats, over which window and for which workstation: the pane sits alone in a
hidden tab there, carrying a `WindowFloat` mark, and reads as not hidden to the API, plugins and telemetry. The
workstation's daemon keeps where it floats: an entry in that window's `floating` list in the workspace, with bounds as
fractions of the window's content area, whether it is minimized, and its place in the stack. For the usual case, a
pane on the workstation's own daemon, one daemon holds both.

Both facts carry a `rev` that counts decisions about whether the pane floats, and never moves or resizes. The
workstation's daemon mints it when it writes the entry, one above any it or the asker has seen, and the pane's daemon
raises its own by one when the pane stops floating there: tiled, hidden, moved or closed. Floating a pane writes the
entry first and marks the pane second. Anybody who finds the first without the second can finish it, since marking
is idempotent.

The two can disagree after a request reached one daemon and not the other, or after one of them changed while the
other was away. One pure function settles it, `zeno_core::window_float::reconcile`, and answers plain data: what
to ask the pane's daemon, and whether to drop the entry.

| The pane's daemon says | The workstation's daemon says | What happens |
|---|---|---|
| the pane is gone | an entry | the entry is dropped |
| it floats over this window | an entry in this window | nothing; the revs are not compared |
| it floats over this window | no entry, or the window is gone or closed | the pane is hidden |
| it floats over another window | an entry with a higher rev | the pane takes the entry's window and rev |
| it floats over another window | an entry with the same or a lower rev | the entry is dropped |
| it does not float | an entry with a higher rev | the pane is floated (a float half done) |
| it does not float | an entry with the same or a lower rev | the entry is dropped |
| it floats for another workstation | an entry here | the entry here is dropped, the pane left alone |
| nothing heard | an entry | nothing, until the daemon is heard |

A workstation's daemon applies the table to its own panes after every change to the workspace or to a pane's
placement, and once at start, which covers a lost `workspace.json`. Between two machines the app applies it, since
it hears both daemons (`zeno-seam/src/session/window_floats.rs`). It does so only from what each daemon has said
since it last connected and finished restoring. A mirror kept while a machine is away is a guess, and acting on one
would hide a pane that is only unreachable. With no app attached, a disagreement between two machines waits
(`docs/cli/limits.md`).

A pane's own daemon writes saved-state format 9 only while one of its panes floats over a window. An older daemon
starting cold on such a file leaves it alone and starts empty, and a live handoff to an older daemon is refused, so
the running daemon keeps its panes.

In the app, creating such a float waits for the pane's daemon, as a tab's float does, and a move, resize, minimize or
restack shows at once and is sent after. A float is drawn only once its pane's daemon says it floats over that
window and has taken it out of its tab, so a pane is never drawn both as a tile and as a float. The daemon marks the
pane before moving it, and until the workspace says where it goes the window lists it as minimized, because the shell
ends the bridge of a pane no roster names. While the keyboard is on such a pane, a request that
names no pane means it, and one about "the tab the keyboard is in" means the tab on screen. Going to another tab or
making a pane that takes the keyboard moves the keyboard off the float and leaves it drawn; focusing it again changes
no tab. The macOS shell draws these panes in a second layer of the view that draws the tab, in front of the tab's own
floats, and the agent list gives each a row under no tab.

## Input precedence

A keystroke resolves in fixed order: first the Zeno keymap - if the chord is bound to an action, dispatch it and
stop; then the keys the focused pane's type declares; otherwise it is reported, with full fidelity, toward the focused
pane via the control plane. The wheel is the exception: it goes to the surface and to the daemon both (see data
plane). The keymap is data in the config file, not code.

**The core compares a key with a type's keys, so a key nobody declared costs one lookup and no message.** The daemon
puts the chords in the pane's record, and again when the type's code loads anew. A chord's letter is the key the
person's layout marks with it, as Dvorak's `cmd+j` is where a US keyboard has `c`. A layout that types no such
character, as Cyrillic does, falls back to the key's position. The shell asks before the input method sees the key,
since `opt+e` would otherwise begin an accent, and asks nothing while text is being composed.

A declared key is the type's from its press to its release, through repeats, a move of the keyboard and a reload. The
daemon hands the chord to the type's code and nothing to the pane's program, also when that code has failed. A chord
pressed while a handoff has the code stopped waits, and whichever daemon starts the code next hands it over. Only
when no plugin provides the type does the pane declare no keys, and they reach the program again. `zeno pane send`, a
paste, composed text and the line that wakes an agent are not keys a person pressed, and pass the type by.

### Clipboard images

**The pane's daemon stores an image on its own machine.** Ctrl+V with an image is intercepted only for a
remote composer whose harness's manifest opts into image paste. Existing prompt readers, foreground
process detection, and unreadability determine that readiness. A bound chord, input composition, dialog,
editor, unsupported harness, or local pane keeps its normal Ctrl+V. Cmd+V takes text first, or an image when
there is no text, for local and remote panes alike.

`PrepareImagePaste` captures the destination, starts holding input, and returns an operation id before the
shell converts TIFF to PNG off the UI thread. PNG bytes pass through unchanged. `PasteImage` completes that
operation with PNG bytes or a conversion error. Moving focus leaves the destination fixed; canceled ids
cannot complete a later operation.
The upload uses a short-lived answered control connection through the same SSH socket forward, leaving the
daemon's shared control and input connections free. `StoreImage` needs daemon protocol 1.11. A PNG is at most
15 MiB within the daemon's 16 MiB frame, which the external command socket shares.
Admission allows two images app-wide, reserving 15 MiB of encoded PNG per image against a 32 MiB budget.
Native source, decoder, and framing allocations are additional.

`ImageInput` wraps the shared input sink, so keyboard input and scripted sends follow the same ordering.
Only the destination pane's keys, text, and pastes wait, bounded at 64 KiB and 512 events; pointer, wheel, and
focus events pass through. Success pastes the safely quoted absolute path before releasing held input.
Failure shows a dismissible error and releases input without a path, including a held Return. Esc or Ctrl+C
cancels immediately; exceeding either hold bound cancels the image and releases typing. Closing or restarting
the pane discards its old hold. A daemon that replaces processes blocks its new input until the asynchronous
cancellation callback has finished, independently of whether a restart warning is needed. A live handoff
keeps its processes and does not cancel on that account. An upload's own connection can reach a restarted daemon
before that callback runs, so the operation remembers which run of the daemon it began on. An upload that reaches
another run asks it for a snapshot first. If that run began with a restart, the image is not stored and the hold
is discarded. When the daemon closes only the input connection, as one that has handed over panes of plugins' types
does, the window sends what it had queued there, opens another, and asks the same of a different run. After a restart,
or with no answer, it reconnects in full, so the callback runs before any input.

The pane shows `Pasting image…` while input is held. Conversion has ten seconds to finish; each upload write
has ten seconds without progress. After the last upload write, Zeno waits up to 120 seconds for the daemon's
response because SSH may still hold bytes that the local socket has accepted. Cancellation closes that socket,
and operation ids reject late results.

The daemon writes outside its session and terminal-encoding locks into `<socket stem>.images` beside its
socket. The cache must be an owned, private directory at 0700; exclusively created files are 0600. A writer
mutex and file lock serialize cleanup and quota checks across a live handoff. Each upload removes images
older than seven days, then refuses work past 1 GiB rather than deleting younger files a draft may still
reference. Partial writes are removed. Completed images survive pane close, reopen, and daemon handoff.

## One action path

Every operation - keybinding, menu, CLI, socket API - dispatches the same action into the same core dispatcher;
invocation surfaces carry no logic of their own (desiderata: parity by construction). The Zeno CLI talks to the
running app over a local IPC endpoint, and it covers everything Zeno does - panes and tabs as well as focus and
arrangement.

**The endpoint is the same schema on a different transport, not a second path.** A window binds
`~/.zeno/state/command-<pid>.sock` and answers a length-prefixed `Request` through the same `dispatch` the C ABI
calls, one request per connection, a thread each so a request waiting on a slow daemon does not hold up a
caller asking what the window looks like. Nothing there decides anything; a second entry point that made its own
decisions would be a second Zeno.

**One request is answered more than once.** A `WatchPanes` keeps its connection open and is sent each change to a
pane's agent as the window hears it - the same changes the shell is sent as events - until the watch ends or the
caller hangs up. The one-answer rule was about a caller that runs one command and exits; a caller waiting for an
agent to finish is the one that does not, and polling `ReadWindow` for it was late by the interval and blind to a
finish and a new turn between two polls (kan a_2M9T8O6dL). The endpoint routes a watch away from `dispatch`, which has
one answer to give, and checks once a second whether a quiet watch's caller is still there, so an interrupted `zeno
pane wait` does not hold a thread. A watch is also told when a daemon it follows stops answering and when it is back,
because nothing about that daemon's panes reaches the window in between (kan a_2P5njTPcm).

**A request about another window's tab is answered by that window.** A tab belongs to exactly one window, and any
verb works from any window. Every window of an install is a window of one app, so the core finds the window holding
the tab a request names, or the tab of the pane it names, and answers there; a request that names neither is about the
window it names in `Request.window` (`zeno --window`), else the window holding the tab of the pane it came from, else
the window in front (MIP-6, Fencil: `window-routing-in-protobuf-and-one-socket`).

**A program's `core.` action comes to the app from the daemon.** A program asks a daemon's API, and only a window
can run a core action, so the app subscribes to each daemon it follows as running them. The daemon sends one such
app, the attending one first, a `RunCoreAction` on that app's control connection alone, and waits for the
`CoreActionRan` that answers it. The app runs it on a thread of its own as the request `zeno action run` sends from
outside any pane, so the window holding the pane answers, and says what came of it on the same connection.

**One app per install per home, and a pid in the socket name.** The first launch takes a lock, `state/app-<install>.lock`,
for as long as it runs, and writes its socket into it; a second launch - `open -n`, Finder, an older `zeno` - finds it
held, sends the running app what it was launched to do, and exits (MIP-6, Fencil: `one-process-for-all-windows`). The
lock is an `flock`, so the kernel lets go when the process ends however it ends. Two installs are two apps with a socket
each, which is why the socket still carries a pid: a caller has to be able to reach the one it means. Which app a pane
belongs to is settled when the pane is made: Zeno puts `ZENO_SOCKET` in the environment of that request, beside the
`ZENO_PANE` that says which pane it is, and between them a program inside a pane can drive the window it is drawn in
without being configured. The pane outlives that process, so a pane whose app has quit asks the sockets beside its own
that share its name up to the pid - the app running now - and every request the CLI sends from a pane says which pane it
came from, so the app answers from the window holding that pane's tab. Before any request the CLI asks each window it
would try what it is showing: that answer lists every tab the app holds, so of several apps answering, the request goes
to the one holding the pane, and a pane whose `ZENO_SOCKET` is gone or unset is still reached. A name kept per
arrangement was the other way, and
would have left every pane already running unreachable after the relaunch that brought it in.

**A devenv pane is told a path on the devenv, which the local daemon's SSH master carries back.** A Unix socket
path means nothing on another machine, so each app asks the master to forward its command socket back to
`window-<install>-<name>.sock` beside the daemon's own socket over there, and that is what the pane is told. Beside the
daemon's socket because that directory is Zeno's however the daemon was configured; with the install, the daemon
socket's own name, because a development build and the release can both forward there and a pane asking its quit
window's neighbours must meet only its own Zeno's; and with a name minted the way a pane's is, because two laptops
can attach one devenv and a pid is unique only on its own machine. Asked of the master
through its control path rather than given at its start: the master exits on any forward it cannot make, and a far
sshd that refuses this one should cost a program over there its window, not every pane on that machine. Made again
at the same path whenever the master reconnects, so a pane told it before a dropped VPN reaches the window after, and
taken off the devenv when the window closes. Full trust in both directions is the default, and the socket sshd makes
is readable only by the devenv's own user.

**The command has to be findable, or the surface is taught rather than discovered.** Zeno keeps `~/.zeno/bin`,
points a link in it at the CLI the running app shipped, and gives the directory to every daemon it starts as the
front of that daemon's `PATH`. A pane is a child of its daemon, so that is every pane. The link is refreshed at each
launch rather than installed once, because the app it points at moves.

An install now puts a second `zeno` on the `PATH` outside Zeno, and what keeps that from mattering is
`$ZENO_SOCKET` rather than the prepend. Prepending is best effort and measurably so: a login shell rebuilds `PATH`
from a profile after the daemon has handed one over, and on the machine this was measured on `~/.zeno/bin` came
49th while Homebrew's directory came 20th. It costs nothing, because a pane's window is named by the environment and
not by which binary answers - either CLI drives the window it is sitting in, and the only difference left is which
build does the driving, which is a question only across versions. Wanting the prepend to hold would mean Zeno
rewriting a person's `PATH` after their own profile had, which is not a thing a terminal should do.

A profile can also drop the directory altogether: Debian's `/etc/profile` sets `PATH` outright for every login shell,
which is what every devenv pane is. What Zeno does after the profile is what Ghostty does, append and never reorder:
the daemon turns on the shell integration's `path` feature, which appends the `bin/` of its data directory when it is
missing, and writes the same line into the script a pane's command runs in, which has no integration. That directory
holds a `zeno` which runs the one in `~/.zeno/bin`, so the CLI that answers is the one the prepend would have
found.

The one thing an install does owe the link is cleanup: uninstall deletes the bundle the link points into, and the
app that would have repaired it is the one that just left.

**It is not a view-layer CLI beside the backend's own.** That was the earlier plan, on the reasoning that herdr had a
good CLI already and Zeno should not reimplement it, and three things sank it. A window can be attached to more
than one daemon, and a backend CLI inside a pane reaches that pane's daemon and no other - so it cannot put a pane on
the devenv, and cannot answer what the window is showing, because no single daemon knows. Making a pane and landing
on it is one intent to whoever asked, and splitting it across two CLIs makes the second half unsayable: an
arrangement made behind Zeno's back appears, because view = f(daemon state), but nothing focuses or zooms it and
the caller has no way to ask. And a documented backend-shaped surface becomes the contract whatever this document
says, because every script and skill written against it is what a replacement would have to provide - which is the
one thing "we never let one own our contract" rules out.

So Zeno's CLI is the agent surface, and the daemon offers no other: `zeno-daemon` has no verbs for panes or tabs,
only `report`, for a harness in a pane to say what its agent is doing, `replace`, which hands a running daemon's
panes to a successor, and `ssh`, Zeno's port of `ghostty +ssh`, which Ghostty's shell integration calls when a
pane runs `ssh`.

What that CLI is *not* is a verb-per-backend-verb translation. It is shaped to intents, one call each, because that is
where the knowledge lives: `zeno pane new --run` puts the command in the request that makes the pane, so the daemon
starts it before anything could be typed, and nobody scripting "make a pane and run this in it" has to find out that
typing it into a fresh pane races the shell's first prompt.

Reads are half of it. A person driving the GUI can see which panes are on screen and where the keyboard is; an agent
has to ask, and a CLI that only writes leaves one arranging a window it cannot look at. `ReadWindow` answers the
view, the roster, every pane's agent state and each daemon's health as one message, built by the same builders that
produce the events a shell is sent - so a read cannot contradict what is on screen. Health is in the answer because
the rest of it is a mirror, and a mirror nobody has heard from in an hour looks exactly like a current one.

On macOS a keybinding *is* a menu item, because that is where the platform dispatches a key equivalent. Matching
chords before the pane sees them would take shortcuts the user rebound in System Settings and make them mean
something else, and would hide from every menu what the app can do. So the menu is where Zeno's own actions live,
and each item does nothing but dispatch.

The menu is therefore also where a press is written down. A chord Zeno consumes never reaches a pane, so
`input.key` has nothing to record and the action's own effect is the only trace it leaves. Eight `pane.font_size`
records 100 ms apart read as a replay bug for an evening; they were one person holding ⌘+. So a dispatch writes
`input.bound.action` before it dispatches: the action's name, the chord as it was actually pressed, whether the key
repeated, and whether it arrived as a shortcut or as a menu somebody picked. A reader then has the cause in front of
the effect rather than inferring it from the spacing.

**The intent is parameterized; the action is not.** `CreateTab { tab, cwd, run, name }` takes arguments, and
`new_tab` is
a parameterless name that dispatches it with defaults. That split falls out of the menu: an item has exactly one key
equivalent, and that is also the handle System Settings needs to rebind it, so an action name has nowhere to put an
argument and `[keymap]` stays keyed by action. Ghostty's chord-keyed form - `cmd+shift+h=resize_split:left,150` -
lets a config name two chords for one action, or a binding with no action name at all, and neither is something the
menu can represent or the platform can rebind.

What that costs is paid in the config file rather than in the vocabulary: an amount a chord would have carried
becomes a root key, which is what `resize_step` and `scroll_multiplier` are. Where an action genuinely has a small
closed set of arguments, it becomes that many actions - `numbered_chord_1` through `numbered_chord_9` are nine names
the config file and the menu can both say, over one `Action::NumberedChord(u8)` in the core. Nine menu items need nine
actions; the core still holds one intent.

The CLI does not inherit any of this. It names intents directly and passes arguments, because nothing about it is a
menu - which is the whole point of separating the two, and why the constraint stops at the keymap.

Something the app notices on its own is a *trigger* for an action, never a second way of doing it. The config-file
watcher is the worked example: saving the file dispatches `reload_config`, the same action a chord, a menu item and
a CLI dispatch. That is what keeps "one action path" true of things nobody pressed - the alternative is a second
implementation that drifts from the first, and a bug report where the answer depends on how the reload was asked
for.

**A failure the person caused is reported to the person, as a condition rather than a message.** The core holds a
list of problems keyed by what is wrong (`problems.rs`), publishes it whole, and the roster draws it at its foot;
raising the same condition twice is one problem, and it clears when the condition does. Keyed and whole because both
alternatives break the same way: a stream of messages lets a window go on showing a config refusal after the file
was fixed, and an add-and-remove protocol lets it disagree about how many there are. The disappearance is also the
only acknowledgement a fix ever gets.

**A refused action is answered when it is refused, not listed.** A problem is a condition that clears once it stops
being true, and a new tab the daemon would not make is a moment with nothing left to clear, so it never enters the
list. The window answers the action itself: the Mac's beep, and a sheet headed with what did not happen over the
core's reason, for anything that makes, moves or ends a pane or a tab. A chord that steps or adjusts - focus,
resize, zoom, font size - only beeps, since it is held down and repeated and a sheet per refused repeat would stack
up. An unanswered request is neither, because the change may have happened.

The run log is not that surface, and mistaking it for one cost a whole evening: a `resize_step` written without its
unit refused a config file at 18:55, every setting in it went inert, and the window said nothing until somebody
opened a JSON file the next morning. So a run log entry answers "what happened here" for whoever is debugging, and a
problem answers "what do I do now" for whoever is typing - the same fact, twice, because the two readers arrive by
different doors. The log does hold what the person was told: every raise is a `problem.raised` record carrying its
sentence, and every clear a `problem.cleared` record saying why it went, because a problem going away is not always
the thing it was about being fixed. Severity exists to decide interruption and nothing else: an error opens a roster
somebody closed, a warning waits to be found.

**The list also carries failures nobody caused, and a pane that never becomes typeable is the first of them.** A
pane's output reaches its surface through a bridge that dials a socket the core bound for it, and until that
connection arrives the pane shows what it last drew and nothing typed into it appears. Three separate bugs ended in
exactly that
state - the bridge failed to dial, the socket path had moved, the channel could not be opened - and every one of them
was found by somebody typing. Both ends of the wait were already known to the core, which binds the socket and runs
the callback the accept fires, so what was missing was a deadline between them: five seconds, one problem per pane,
cleared by a bridge that arrives late and by the pane closing. **What keeps the accusation about something is that
both ends are scoped to what the window is drawing**: a socket is bound for the panes the tab on screen shows rather
than for every pane it holds, and the wait is counted only while one is being shown. A pane nothing draws renders
nothing, so it cannot be swallowing anything - and one drawn again waits a whole deadline from the moment it is
drawn rather than carrying forward a silence nobody was in a position to notice. A zoomed tab is where that was
found: a window opening onto one accused the three panes the zoom covered, every launch, as a notification each.
An error rather than a warning, even though nobody
misconfigured anything, because severity is about interruption and a warning waiting to be found would be found the
old way - by typing into a pane that had stopped drawing. The decision is a fold in `typeable.rs` and the clock is
a single parked thread in the seam, so an idle window costs no wakeups and the rules are answerable by a case.

**And it says which of those it is, because the pane looks the same in all of them and the remedy does not.** A
pane whose bridge lost its connection recovers on its own once the machine is reachable; one whose attach was
refused is taken over by a reattach; one another bridge took over is being shown in another window and wants nothing
done unless it is wanted back here. Until the bridge reported how it ended, all three raised one sentence pointing at
a log file - true, useless, and asking the person to open the one surface this list exists to replace. The endings arrive
on the pane's own control socket, and the sentence for each is a case in `corpus/conformance/typeable.json`, where
prose somebody reads under pressure can be reviewed as prose.

**A problem can offer its remedy as a button, and only where clicking it without reading is safe.** The remedy is a
request with its pane already named, carried on the problem and sent back by the shell exactly as it arrived, so the
shell decides nothing about it. A remedy one click away and wrong is worse than a sentence, because the sentence is
read first, so the line is drawn at things Zeno would do on its own, that touch only what this window owns, or that
another window can undo the same way: a reattach for a pane no bridge ever dialed, for one whose connection went, for
one that stopped painting, and for one another window took over, which that window takes back with its own Reattach.
That last one was a sentence once, and a pane with an error and no way out read as dead, so somebody closed a live
session over it (kan a_3B5srHrMw); it is a warning now, since nothing is broken. A refused pane gets none, because
nothing displaced this window there and a reattach takes the pane from whatever already held it, which may be a window
somebody is looking at (kan a_2IQsToWVW). Neither does a refused config, since Zeno has no request that opens a
file, nor a machine that is away, where the remedy is the network rather than anything Zeno can do.

**The same watch asks for another bridge, timed from when the shell started the last one.** The shell builds a bridge
when the number a view carries for a pane moves, and reports `BridgeStarted` once it has acted on it. A pane whose
started bridge has not dialed three deadlines later is asked for again. Timed from Zeno's own ask instead, a loaded
machine whose shell ran minutes behind was asked nine times in two minutes and had bridges replaced that were only slow
to spawn (kan a_2YBZU4Ujx), so Zeno also asks nothing more on its own for a pane whose last ask has not been
started. A person's `zeno pane reattach` always asks, since it is the way back for a shell that never started one,
and so does a replacement for a bridge that ended.

**And a daemon that answers again gets bridges for its dark panes at once.** Bridges started while a devenv's tunnel
was down fail to attach, and the watch would not ask again for fifteen seconds. So the moment the daemon answers,
every pane of its that nothing has dialed is asked for, and its wait starts over, so a pane still dark says nothing
has dialed rather than telling the person to check a connection that is back (kan a_2YQD5xCFq).

Nothing renders an intent optimistically. A split, a close, a focus and a divider drag are all requests, and what
came of them arrives as the next published view - so a window can never show an arrangement no daemon agreed to. The
one thing an intent may settle locally is where Zeno's own keyboard lands, because that is Zeno's state and not
the daemon's: a split hands back the pane it made, and that pane takes the keyboard, because that is what pressing
the key meant.

**Requests that can wait on a daemon belong off the main thread.** A group deletion can wait on
another machine, and a split, a close or a rename can wait ten seconds on a daemon that has
stalled. The shell builds and addresses each such request on the main thread, captures the
dispatcher there, sends from a background queue, and receives the completion back on the main
thread. Refusals reach the original window's sheet or beep after the answer arrives. An
unanswered request is logged and never retried.

**Each window sends its pane and tab requests in the order they were made** (`WindowLane`). One
request is out at a time, so a Close Pane pressed after a split waits for the split. The lane
holds New Tab, Split and floating panes; pane rename, color, compact, clear, hide, show, quiet,
close, restart and reopen; helper visibility; tab rename, color, close, hide and move; resize,
zoom and equalize; arrangements and Move Pane to New Tab; the upgrade; a machine's remedy; and
opening, leaving and going to a conversation. All of the lane's state lives on the main actor.

**A request for "the keyboard's" pane or tab names that pane or tab before it leaves the main
thread.** The core resolves an empty target when the request reaches it, and a request that
waited behind a slow daemon reaches it after whatever the person clicked meanwhile: a queued
Close Pane once ended the pane selected afterwards. So the shell reads where the keyboard is
(`ReadWindow`, which waits on no daemon) and writes those ids into the request:

- at the press, when no request that can move the keyboard is ahead of it in the lane;
- when it reaches the head of the lane, when one is. Split then Close Pane closes the pane the
  split made, as it does when nothing is slow.

The second case cannot tell what the person meant if they moved the keyboard by hand while
waiting. The lane counts those moves per window, and a request whose count changed between its
press and its turn is not sent: the person gets the usual refusal sheet saying why, and the run
log gets `action.dropped`. A request made while the keyboard is on no pane is dropped the same
way. The window's own pane and tab actions that name their target before sending - Close Pane,
Close Tab, Rename Pane, Rename Tab, Restart Agent and the floating pane items - ask the lane where
the keyboard is in their turn, before any sheet that names it, instead of reading the pane the
window last drew. A
window that closes takes its waiting requests with it. Creation is the exception: a split or new tab keeps its empty target for the core to resolve, because a
split that lands beside the pane clicked meanwhile destroys nothing.

**A slow answer never takes the keyboard back.** Show Pane and Reopen are sent with `take_focus`
off, and restoring a minimized float focuses it the same way. When the answer arrives, the shell
focuses the pane in the same main-thread step that checks whether the keyboard moved, and skips the
focus if the person moved it since the press or the answer to a request sent later has moved it: a
reopen answered after a later split leaves the keyboard on the split's pane, and a pane shown after
a reopen takes it whichever answers first. A click on a pane counts for every window, because the
core focuses a named pane in whichever window holds it.

Split, New Tab, floating panes, Go to What Is Asking, Open Conversation and Show Helpers keep
`take_focus`, because the keyboard following is what makes a split join a zoomed tab's zoom and a
new tab come on screen. The core moves the keyboard as their answer lands, before the shell hears
it, so the check is the core's: the core counts every request that moves a keyboard by hand (a
click, a chord, a script's focus), the shell reads that count at the press (`ReadKeyboardMoves`,
which waits on no daemon) and sends it as `keyboard_unless_moved_since`, and the core makes the move
only if the count is unchanged, in the same hold of its session. These requests do not add to the
count, so two quick splits still end on the second. The focus Show Pane and Reopen send from their
completion carries the count from their press too. A guarded request that brings another window
forward or asks for a closed one back hands the count on in `RaiseWindow` or `ReopenWindow`, and the
shell checks it again as the event reaches the main thread, since a click can land between the
core's check and that. An outdated raise is skipped; an outdated reopen is answered `NotReopened`,
so the core can ask for that window again at once.

**Navigation stays synchronous**, because typed input after a navigation must reach the pane
navigated to. Chord steps, tab and roster steps, focus history, numbered presses, Focus Tab, a click
on a terminal and focusing any pane are sent inline, as are Clear Screen and Reset Terminal. None
waits on a daemon, with the exceptions below. Focusing a pane and stepping the agent list are sent
`without_waiting`: when its daemon must bring its hidden tab back, restore it from minimized or
raise it above another float first, the core moves nothing and answers `FocusWaits` with the count
of moves by hand that includes it, and the shell sends the focus again through the lane, guarded by
that count. A roster step pressed while one waits there joins the lane behind it, since the row it
steps from is the one the first lands on. Numbered chords are cancelled by the core, which disarms
on any request that changes something, and that holds only while requests enter the core in the
order they were made. A lane request no longer enters at its press, so the shell sends the chord's
end inline before it queues one.

Restart Agent and Reopen take their turn in the lane and then stop holding it: the request after
a restart is sent without waiting for the program to exit, so the core can hear the two in either
order. A reopen still holds back a later request for "the keyboard's" pane, which is the pane it
brings back.

Conversation paging, pause and posts, including banner replies, use a separate serial queue so
a post cannot pass an earlier pause. A queued conversation post keeps its message box pending,
preserving its draft and preventing a second send until it returns. Queued banner replies
similarly protect their picked answer, note and dismissal until completion, keyed by daemon,
group and message so an older completion cannot release a newer reply. Other messaging requests
run independently, so a carried group request cannot hold a tab request behind it.

**Divider drags and moving or resizing a window also leave the main thread, and coalesce.** They
produce about a hundred events a second, so waiting synchronously spent the whole gesture in
round trips with no time to draw. `LatestRequestSender` keeps one request in flight and remembers
only the latest; when the answer arrives, that remembered request goes next. The final position
is always sent. Discrete operations such as New Tab keep every request instead.

**Keystrokes, clicks and pastes never wait for the daemon.** They queue for the input connection's writer thread.
If its queue fills, it drops events so the window keeps responding. Since daemon protocol 1.25, the window also
queues immediate `pane send` requests on that connection, in order with keyboard input and pasted image paths.
Only the command's caller waits for the daemon's answer.

## Messages between agents

Agents post to each other through the daemon on their own machine, not through a window (MIP-4, Fencil:
`zeno-msg-in-daemon-crate`, `messaging-shared-log-and-stale-guard`). The rules - participants, groups, each group's
log and policy, every participant's place in it, the guard, and who is due a wake - are `zeno-msg`, a crate that knows
a pane only as a name and knows nothing of protobuf or files, so they are tested as conformance cases
(`corpus/conformance/messaging.json`) with no daemon running. `zeno-daemon` hosts it behind the `msg` requests, under
a lock of its own so that a post never waits behind the pane tree, keeps each group's log in `<install>.msg/` beside its
socket, synced before a post is answered, and delivers wakes after releasing that lock, because a wake is a connection
to another process that may be slow or gone.

**An agent in a pane is woken through the pane, and whether it is there is the pane's agent state.** Each request reads
every pane's agent and state with the session held, lets it go, and only then takes the messaging lock, so the two are
never held together. The wake is typed in only when, just before the write, the pane's screen reads as its agent at an
empty prompt: detection's winning rule for the screen carries a `prompt` pattern, and only text drawn faint follows it.
So only a harness whose manifest has such a rule is ever rung, which today is Claude Code and Codex. A wake for a post
delivered at once may also be typed into a working agent's prompt box, read the same way by a working rule, since Claude
Code and Codex take a line queued there into the turn they are running. A wake that cannot be rung yet waits in the
daemon for a thread of its own, woken by posts and agent state changes and otherwise by the next deadline - a quiet
period ending, a Return due again, or five seconds while a prompt holds a draft (MIP-4, Fencil:
`messaging-push-wakes-and-coalescing`, `doorbell-empty-prompt-guard`).

**An agent whose hooks read in the last five minutes is not rung while it works.** Claude Code's, Codex's, OpenCode's
and Antigravity's adapters call `zeno-daemon report --read-messages at-work` (after tool calls in Claude Code, Codex
and OpenCode, and before each model call in Antigravity), which reads, on the same connection, the agent's messages
from each group holding one delivered at once, and hands them to the model. The read moves nothing; the report moves
the agent's place only once it has printed them, so a hook that gave up or failed leaves them unread. The daemon notes
the pane each such read comes from: while a pane's hooks read in the last five minutes and its agent is not idle,
waiting or blocked, a post marks it woken silently and types nothing; once the agent becomes idle, waiting or blocked,
or five minutes pass without a hook read while it works, the daemon queues a new doorbell wake for each group its hooks
were left to read that still holds an unread wake. The read looks its caller up and never registers it, so a session in
no group pays one lookup per tool call (Fencil: `message-hook-delivery-design`).

**A group is kept on the daemon it was made on, and other machines hold replicas of it** (MIP-4, Fencil:
`messaging-across-machines`). The local daemon opens a peer connection through each configured SSH forward. The two
daemons call each other over that connection (`messages/peer.rs`), including while every window is closed. A daemon
sends its members' joins, leaves and posts in a group kept elsewhere to the group's home, which numbers the entry,
checks the guard against the cursor the post brought, and sends the entry on to every other machine with a member. Each
daemon wakes only its own members. Each machine writes its own members bare and another's as `name@machine`, and
whatever crosses the link is turned into the receiver's names on arrival. That happens in `zeno-msg`, so the rules are
tested with two services and no daemon (`crates/zeno-msg/tests/msg/across.rs`). While a link is down, a change to a
group kept elsewhere is refused at once, naming the machine. Replicas are not kept on disk, so a daemon that starts
holds each group a cursor names as an empty replica until a link comes up and refetches it, a page of at most 8 MiB of
bodies at a time, since a link carries 16 MiB in a frame and a log is never cut short. Every name a peer sends is
checked before it is turned into this machine's, so a far daemon cannot act as this machine's participants or write into
a group kept here.

**A group's policy binds at its home, whichever machine a request came from.** A forwarded post runs through the
same `post_as` as a local one, so the home checks whom its author may address and whether the group is paused, and
a forwarded join or leave is checked against the group's membership. Every batch of entries the home sends carries
the policy, so a replica wakes its members as the home would, and a pause or resume there pauses or wakes the
replica's members too. A policy, its members and its pause are changed only at the home; on a replica those verbs
are refused, naming the home. The human is homed on the machine the app runs on, and a policy's `@human` means that
person on any machine, so the human on the laptop is rung in a group kept on the devenv as in one kept on the
laptop. The local daemon declares itself the human's home in its introduction. A person's shell on a
daemon that accepts this declaration is the laptop's human, which may post in and change a group kept there but reads
and waits only at home, and an agent's `@human` there means the laptop's. A window takes what waits for the human
only from the daemon on its own machine, and the guard never holds the human's post on either machine.

**A stuck agent is not rung, and a group held up on a member is said so, once.** A wake for an agent whose program
has stopped reading waits until it reads, and a ring it stopped before taking ends rather than being counted woken.
The `stalls` plugin runs the group watch on the group's home. A message that has waited unread for 2 minutes on an
agent that is not working holds up its group. The home records the group as it stood (`plugin.stalls.stalled`),
then wakes the member once more if its last wake never landed, and otherwise tells whoever posted what waits why,
once, in a message from `@zeno`. That name is reserved like `@human`, is never addressed, and its messages never
count toward a stall, so nothing rings in a loop. Members waiting on each other with everything read are not watched:
that is also what a finished group looks like (MIP-4, Fencil: `messaging-stuck-panes-and-zeno-author`).

**Messaging is one of two request paths that do not run through the core.** Messaging has to work with no window
open, and the core lives in the app, so `zeno msg` dials the daemon itself: `$ZENO_DAEMON_SOCKET`, which every pane has,
or else this install's daemon. A window that shows messages will send the same requests, which is parity by the same
construction the core gives everything else. The command, its namespace and its verbs are spelled once, in
`zeno-daemon-proto`'s `messaging` module, which the CLI's grammar, the daemon's wake text and every refusal naming
the next command all read - so a rename is one edit.

**The other is a window's questions about panes when no window answers.** `zeno window` and the pane verbs whose
answer the daemon holds - reading, typing into, waiting on and compacting a pane, and making, naming, hiding, showing,
quieting and closing one on this machine, as `docs/cli/overview.md` lists them - ask the same daemon when `$ZENO_SOCKET` names a window that is not there, or none is listening: on
an SSH devenv nothing forwards a window to, or in a pane whose window has quit with no other window of that Zeno
open. A window that takes the connection and does not answer what it is showing within two seconds (ten for a verb
the daemon cannot answer instead) counts as not there, because a devenv's forward of a sleeping laptop does exactly that; nothing but that question was sent to it,
so passing it over cannot send a request twice. The CLI builds the window's own
answers from the daemon's records, so one renderer prints both. It stays a second path in transport only: the rules
the window applies on the way - paging to a pane's newest rows (`zeno-daemon-proto`'s `pane_text`), counting rows
and confirming a send (`zeno-core`'s `pane_text`), and which states end a wait (`AgentState::counts_as`) - are
the same functions on both paths rather than copies of them.

## The renderer seam

The renderer gets the same treatment as the backend: a narrow contract in Zeno's terms - create a surface in a
region, run a pane channel into it, resize it, search it, read its grid (the test oracle) - and nothing
libghostty-shaped escapes the seam.

**Find is the renderer's own.** A surface parses the program's own bytes and keeps its own scrollback (the data plane,
above), so libghostty's search covers everything the surface holds: the shell hands it a needle, and libghostty
searches, marks and counts on a thread of its own. What the renderer refuses comes back rather than throwing, on the
same terms as sizing text: a renderer that cannot search costs the marks and nothing else, and that is a line for the
log.

Today the only way to feed an embedded ghostty surface is the command it spawns; the embedding header has no byte-feed
API. The pane channel is therefore delivered by a bridge subprocess the surface runs. That is a fact about current
libghostty, not a choice - re-verify on upgrades, and revisit if upstream grows a direct feed.

**A surface belongs to its pane, not to the tab showing it.** One per pane per window, held by the shell for as long
as the pane's daemon holds the pane, and lent to the tab while it shows it. It follows from the line above:
a bridge is a surface's command, so a surface torn down when its tab went off screen took the bridge with it, and
every switch back paid for a new attach and its replay. When Zeno ran herdr a remote bridge was also an `ssh` exec,
measured at 444-561ms a switch against 29-59ms for a local pane. The rule also keeps a pane drawn twice from
becoming two bridges dialing one pane, which the daemon allows only as a takeover. What it costs is one bridge and one
stream per pane rather than per pane on screen; the roster is what says a pane has closed, and that is when its
surface goes.

**Appearance crosses this seam in Zeno's words, and reads no file belonging to another application.** Zeno
called `ghostty_config_load_default_files` until 2026-08-16, so a Ghostty config on disk decided what a pane looked
like - which left the renderer the one dependency not behind the contract, since a replacement would have had
nothing to read. What replaced it is `[font]`, `[colors]` and `[cursor]` in `~/.zeno/config.toml`, parsed and
refused by the core, published on one `Appearance` read, and translated by the shell for whichever renderer is
behind the seam. One function in `ZenoRenderer` knows a ghostty config key exists, and no ghostty spelling
appears in `crates/`, in the schema, or in the corpus - `hollow` is Zeno's word and `block_hollow` is the
translation's problem.

The vocabulary names what a person may change, and nothing else: every value is optional, and absent means the
renderer's own default rather than one Zeno invented. That is deliberate and it is a stated limit rather than a
gap. Zeno has no opinion about which monospace font a machine has, and a sixteen-entry default palette written
into the core would be a transcription of somebody else's rather than a decision - so a replacement renderer
supplies its own defaults for anything unnamed.

How the values get there is a fact about libghostty rather than a choice, and the same shape as the bridge: the C
API has no setter, so the shell writes a derived config file and hands over its path
(`docs/observations/libghostty-9f9b8d1d.md` section 9). A synthesized argv works too and needs nothing on disk, but
`ghostty_init` assigns process-global state and so can only be done once - a file serves both the first launch and
every reload after it, and one mechanism cannot disagree with itself. The derived file is state, lives in
`~/.zeno/state/` beside the saved arrangements, and is rewritten every launch; it is also the answer to "what did Zeno actually tell the
renderer", which is the first question when a colour does not take.

The backend seam needs no such file, because zeno-daemon takes its settings as requests on its control connection
(the shape, above).

## Pane bodies

A daemon's tab tree holds terminal, canvas, rows, and conversation panes. A terminal has a PTY,
program, and output stream. A conversation pane stores the identity of the daemon keeping the
group's log and the group's name on that daemon. The daemon that owns the pane saves its target and
placement together for restart, handoff, and reopen.
The group log stays with the messaging service, and the shell renders its conversation inside the
pane. See the [conversation target decision](../.fencil/decisions/conversation-pane-target.toml).

A canvas holds one Markdown, HTML, or image document, or a URL, with a title and revision. A canvas stays
open when the pane that opened it
closes. The daemon remembers the opener so that pane can update the canvas without naming it.
The person can select and copy from the page. The CLI replaces the document.
See the [canvas lifetime](../.fencil/decisions/canvas-lifetime.toml) and
[editing](../.fencil/decisions/canvas-person-editing.toml) decisions.

When a canvas revision changes, the daemon announces its metadata on the control connection.
The shell asks the core for a page, and one daemon read returns the original bytes and their
revision together. The core releases the session lock before that read. It renders the document
as HTML and returns the page, revision, and policy. A web view handles the diagrams and tables an
agent can express in HTML. Each platform's shell enforces the core's policy with its own web
view. See the [canvas web view decision](../.fencil/decisions/canvas-web-view.toml).

The policy is a set of permissions the core derives from the document's kind and `canvas_policy`
(`CanvasPolicy::for_document`): whether scripts run, whether the page may use the network, whether
it must run under the platform's strictest web content mode, whether it gets `window.zeno`,
whether it may navigate, and whether its storage persists. Only an HTML document gets anything:
scripts, the network and the bridge under `unrestricted`, scripts in the strict mode under
`offline`, nothing under `no-scripts`. A Markdown or image page gets nothing under any setting,
because Zeno builds it, often from a file nobody vetted. A page kept off the network may load
only from `zeno-canvas:`, `about:`, `blob:`, and `data:`.

A URL document is the one kind whose page Zeno does not build. Under `unrestricted` the core
returns the URL in place of a page, with scripts, the network, navigation and persistent storage
allowed and the bridge refused; under any other setting it returns a page of its own saying which
setting refused the URL, with a Markdown page's policy. The shell loads the URL in the same web
view with none of what it installs for a local page: no scheme handler, no user script, no
message handler, no content rules. Website data goes to one `WKWebsiteDataStore` per install,
identified by a UUID derived from the Zeno home. The four navigation actions are core actions
that end as a `CanvasStepRequested` event to the window drawing the pane, so a chord, the menu,
the strip's buttons and `zeno canvas reload` take one path. For a canvas on an SSH machine the
shell asks the core, with `CanvasForward`, to forward the port of each loopback address the main
frame goes to. The coordinator tags the forward with the canvas's pane and frees it when the
pane closes, as it does for a link clicked in a terminal. `CanvasForward` is refused from the
command socket, and a URL from that socket is refused while `open_urls` is `deny`. No URL is
written to the run log or to telemetry: `canvas_url.requested` carries the scheme, host and
origin, as `open_url.requested` does.

The macOS shell serves each page from `zeno-canvas://<pane-id>/` through a URL scheme handler,
which gives the page an origin of its own. For a page kept off the network it installs the
resource rules before loading and runs scripts only under WebKit's Lockdown Mode; for a page
allowed the network it installs no rules and lets frames load. Under every policy it cancels a
navigation that would replace the page and hands a permitted link clicked by the person to the
system. The shell keeps a web view for the life of its pane,
including time off screen, keeps one read in flight per view, and drops replies older than the
latest known revision. The WebKit observations for
[macOS 26.4.1](observations/webkit-21624.1.16.11.4.md) and
[macOS 27.2.1](observations/webkit-22625.2.8.11.9.md) explain the policy's constraints.

A page whose policy gives it the bridge has `window.zeno`, through which it posts a message as
its canvas and runs a plugin's action (`docs/cli/canvas.md`). The page is a document a model
wrote, which may load scripts and frames from anywhere, so each of the three layers a call
crosses checks it without trusting the one before:

- **The shell** defines `window.zeno` with a user script in the main frame, and registers the
  message handler behind it, only for a page with the bridge. `WKCanvasBrowser.admit` takes a
  message as a call only from the main frame of its own web view, at the origin
  `zeno-canvas://<this pane>`, carrying a token the script was given for the document shown
  now. WebKit lets every frame reach a handler in the page's world, so the frame and origin
  checks are what stop a document the page embeds from acting as the canvas.
- **The core** takes the request `CanvasBridgeCall` from a window and refuses it from the command
  socket, which every pane can reach. It reads the canvas from its mirror and works the policy
  out again, so a pane that is not an HTML canvas under `unrestricted` has no bridge whatever the
  shell sent. It resolves the pane an action names within the canvas's own daemon.
- **The daemon** takes a post as `PostFromCanvas` and an action as `RunPluginAction` with the
  caller `PLUGIN_CALLER_CANVAS`, and checks again that the pane is an HTML canvas it holds. It
  refuses a `core.` action and arguments over 64 KiB, because its socket is a door of its own.

A canvas's post is appended as a non-member's, the way Zeno's own posts are. The canvas joins
no group: a member that never reads would hold its group up and invite replies nothing would
see. The post carries `author_kind = canvas`, and a post addressed to a canvas is refused at
every door. An action run for a canvas counts as started by a person at a window, so its handler
may ask a question, which the window's plugin prompt overlay draws; the page's Promise settles
with how the action ended. See the
[canvas web view decision](../.fencil/decisions/canvas-web-view.toml).

An HTML page's script errors travel the same three steps, and need no bridge: they are collected
under every policy in which the page's scripts run. A user script in Zeno's own content world
listens in the main frame for a script that did not parse, an uncaught exception, an
unhandled rejection and a `<script src>` that did not load, and `WKCanvasBrowser.admitScriptError` applies the bridge's checks of
frame, origin and token. The canvas view draws a banner of its own above the page and sends
every error so far as `ReportCanvasScriptErrors`, first when the page has loaded, with an empty
list for a clean page. The core refuses that request from the command socket and checks in its
mirror that the pane is an HTML canvas. The daemon keeps the newest report in memory beside the
canvas, tagged with the document's revision, and `ReadCanvas` returns it only for that revision,
so a write needs no step that clears it. Nothing saves it or hands it to a replacement daemon,
because the shell reports again whenever it draws the page. An error's text is the page's own
words: all three hold it to 20 errors of 1024 bytes each, it is drawn only as plain text, and it
is written to neither the run log nor telemetry.

### Types

Every pane has a type: a name, and the source the name came from. A type picks what the pane holds
and may add code (`docs/pane-types.md`). A shell has the type `terminal`, a document or web page
`canvas`, and a group's messages `conversation`. These three are built in and have no code. The `files`
plugin has two types that hold rows, a file browser and a file viewer.

The daemon owns a pane's arguments, saved fields and focus (`crates/zeno-daemon/src/pane_view.rs`).
The type's code runs beside it: Lua on the plugins' threads, with a state for each pane, and a
program as a process of its own. The daemon queues what happened for it: the pane
opened, took a new size, was sent a key its type declares, or is closing. The code answers when it
likes, with everything the pane should now hold, and nothing in the daemon waits for it. Each start
of the code has a number, and the daemon drops what an earlier start sends, so code that never
returns can be left behind.

When the code is missing or fails, the pane keeps its rows and its fields, and says why: at its
bottom when it holds rows, and in its header when it holds anything else. The code can put a
notice of its own in the same place, which goes at the next key. A pane remembers its type's source
as well as its name. A type of the same name from another source does not run for it, since that
code would not know the fields.

The code is Lua, or a program of the person's own in any language (`docs/cli/pane-programs.md`). The
daemon starts one process for each open pane and the two write JSON lines to each other.
`crates/zeno-pane-program` turns what happened into messages and the program's lines into what the
pane should hold. It has no process, thread or clock, so its tests need none.
`crates/zeno-daemon/src/pane_program/` runs the process and does what it asks for, such as a command
or a file on another machine. Code in Lua and a program answer with the same `Update`, so the rest of
the daemon cannot tell them apart. The daemon reads the program's stdout whether or not the program
reads its stdin, so neither can block the other.

A pane that holds rows has libghostty's screen and a bridge, as a terminal does, and no PTY. The
daemon draws the rows on the alternate screen, cuts each to the pane's width, and sends only those
that changed, as one synchronized frame. libghostty's own table measures the text, so the daemon and
the renderer agree where a row ends.

## Degradation

Health is per-connection *and* per-channel, and it is state, not an error path:

- **connected**: live control plane, live pane channels.
- **stale**: the control plane is silent or wedged (SSH up, daemon unresponsive), or a pane channel dropped. Render
  the last mirror and last frames, marked stale; while the control plane is down, every pane's state reads
  `unreachable` with its last one kept beside it. Pane-channel recovery is a forced full repaint; control-plane
  recovery is a fresh snapshot. The two recover independently.
- **disconnected**: render the labeled last mirror; reconnect resyncs everything.

The window restarts its managed local daemon if it stops answering. The local daemon restarts the
managed daemons on its SSH hosts, even while the window is closed. Each attempt asks first: a daemon that
answers is adopted, and one that holds its socket without answering is wedged rather than gone and is never started
over, which is the case "stale" above describes. A socket named in the config is somebody's own daemon and is only
ever dialed. The started daemon restores its panes from its saved state, and the restart is reported as any other.

A daemon that has not answered by the time the window opens is the same case from the other end. The window waits
one second for the daemons its config names, each attached on a thread of its own, and opens without the rest; a
daemon that arrives later is reconciled into the open window like any first snapshot, and one that cannot be reached
is tried again on the reconnect backoff until it answers. Its part of the saved arrangement waits for it: the file
keeps that part while the daemon is on its way, and when it answers its tabs and halves of tabs go back where they
were, with their widths, without taking the keyboard from whoever is typing by then. Waiting on every daemon before showing anything made one
slow devenv a window that did not appear for a minute and a half.

Liveness needs an active probe - the control plane is legitimately silent when nothing happens - and how it probes
is an implementation choice. Version skew between Zeno and a daemon is detected at attach and surfaced plainly.
Sessions survive anything Zeno does: a broken Zeno must never strand a session (see also geometry, above).

**A fourth state, and the one that is easy to get wrong: the daemon answered, and the session it describes is not the
one we knew.** A daemon that restarts brings back every tab, name and directory from its saved state, with a new shell
in each pane - or the pane's agent resumed in its session, where its harness reported one and says how - and none of
the old processes, and says in a `restored` event what it could not bring back; a daemon whose saved state it could not
read starts empty (MIP-3, Fencil: `daemon-state-file-persistence`, `daemon-restart-resumes-agents`). Every test for
"connected" passes in each case, and rendering an empty session as though the user closed everything is the worst
available answer. It belongs to Zeno because no daemon can know what a window was showing.

So the mirror keeps which run of the daemon it holds (`instance`), and a snapshot from a different run is compared with
the panes it held: a pane back under its name was started again if that run brought its panes back from its file
(`restored_from_file`, which a run keeps for its whole life so a window that reconnects late still learns it), and one
missing was lost. A handover is a new run too, with every process still running, and says nothing. A run still
restoring is judged once it says it has finished, or every pane not back yet would read as lost
(`crates/zeno-core/src/mirror/restart.rs`). What it cost - how many panes started again, which were lost, which
agents the daemon resumed in their sessions and which stopped - is the machine's `detail` in `zeno window` for the rest of the run, once per restart rather than on
every reconnect, and the connection itself stays `connected`, because it is. A resumed agent is told apart by its pane coming back
with the resume as its command, which a restored pane otherwise never has. While the restart still needs somebody it
is also a warning in the window's problem list and a row for the machine in the agent list, whose tooltip says what it
cost: while a pane whose agent it stopped is still open without one, or while a daemon that came back with none of
what it held holds nothing. An agent found again, the pane closed, or a pane made on the empty machine takes both
down. Panes that did not come back hold nothing up - the window has no row for them to act on - and nor do shells that
only started again, so a restart that stopped no agent raises no warning at all. Rebuilding is
the daemon's file and `resume_agents` already doing it; Zeno says what they could not bring back rather than keeping
a second copy to restore from.

**A connection dropping costs a pane its bridge, and the bridge is what has to come back.** The row below saying a
dropped connection loses nothing is about the daemon, which keeps running with the agent in it; the near side gives
up, because a remote bridge's stream rides the ssh forward and ends with the route. So a bridge that ended is replaced
while its daemon still holds its pane, and the interval between one ending and the next tells a connection that
blinked from a pane nothing will fix - three replacements inside half a minute and Zeno stops and says why
(`crates/zeno-core/src/respawn.rs`). Two things make that harder than it sounds. The exits arrive before the tunnel
is reported down rather than after, so nothing may key on the reopen. And the far machine refuses the replacement: a
pane has one bridge at a time, and the stream from before the drop stays open over there until its ssh notices, so a
replacement re-attaches with `--takeover`, which a first bridge never does, because the pane it would take could be
one another window is showing.

**A bridge whose stream the daemon dropped attaches again on its own, once, before any of that.** The daemon hangs up
on a bridge whose stream write makes no progress for 30 seconds, and a bridge stops reading its stream whenever its
surface stops reading the pty - which every surface in a window does while the window's main thread is paging, because
libghostty's readers wait on a mailbox only that thread drains. Nothing is wrong with that bridge or its surface, and
exiting would cost a new surface for each, so the bridge attaches again and the replay redraws what was missed
(`crates/zeno-bridge/src/daemon.rs`). A stream lost again within ten seconds, or an attach that fails, ends the
bridge as before, saying the loss rather than the refusal, so the replacement policy above still judges a bridge that
keeps losing its stream.

**A pane can also stop painting while every layer below reports health: a pane that was asked for something and
painted nothing.** A wedged bridge, a transport that dropped without closing, a daemon still answering requests while
one of its terminals went quiet - each leaves the same picture and nothing to read it by (kan a_2LMRCug0P). The
trigger is an intent that actually reached the pane rather than silence itself, because an idle agent paints nothing
all afternoon and is perfectly healthy: what makes quiet wrong is that somebody typed text, pressed Return or pasted.
Esc, an arrow or a chord can rightly change nothing on screen, so none of those counts. Neither process knows both
halves, which is why this is joined above the seam - the app is the sender, and the bridge is the only thing that sees
output reach its surface, so it says it painted on the control socket it already holds, at most four times a second
and not at all while nothing is arriving. Output inside that quarter second is reported when it ends rather than by
the next arrival, because the echo of the last keystroke before a pause has nothing after it, and waiting for more
accused a healthy pane on every pause (kan a_2PeXwg4fA). Two guards keep the sentence true: only while the window is
drawing the pane, and only while its daemon is answering. The first guard is about raising, not keeping: a warning
already raised stays when its pane leaves the screen, and goes only when the pane paints, closes, or its machine goes
away - so a warning that went away means one of those happened, not that somebody looked elsewhere (kan a_2LWqtPd8E).
It is a warning rather than an error - it may clear by itself, and a program that turned echo off for a password looks
exactly like this until it paints again. When the pane's daemon says its program has stopped reading, the warning
names that program and offers no reattach, since the pane and its bridge are fine; a warning raised before the daemon
knew is said again in those words.

**How the app finds out a bridge has died is Zeno's own business, not the renderer's.** libghostty offers a
`close_surface` callback and it does not arrive: a dead pane sits on libghostty's own "Process exited. Press any
key" screen, which is the surface being held open rather than the host being asked to close it, so for two releases
the replacement policy above was written, covered by the corpus, and reachable from nothing (kan a_2IRcMjFs0). What
Zeno watches instead is the socket it bound for the pane and the bridge dialed back on
(`crates/zeno-seam/src/bridge_link.rs`). That connection ends when the process does, whether it exited, was killed,
or lost the machine it was running on, and it needs no cooperation from the renderer or the daemon. The bridge writes
one sentence there before it goes, saying which ending this was, because the answer differs: a refused attach is worth
taking the pane over for, a pane another bridge took over is not, and a pane the daemon says no longer exists -
which is what a bridge hears when its pane is closed under it - is worth no bridge at all. The renderer's callback is still wired, as a
second source rather than the one that matters, and a pane whose bridge is already known gone ignores the second
arrival.

**Every answer says what happened, and a decline is never dressed as a success.** zeno-daemon answers each change
with one of four outcomes: done, already so, refused because the thing named does not exist, or refused for a stated
reason (`proto/zeno_daemon.proto`, `Outcome`; history in MIP-3, section 9). The adapter reads the first two as
success and the others as Zeno's own `Refusal`, one decision serving the keyboard and the CLI, because both reach the
adapter by the same route. Already so is a success because the state the caller asked for holds - a resize against a
pane already at its limit, say - while a change that did not happen is a refusal, and answering it with a success would
tell the caller something untrue. When Zeno ran herdr, this took reading a reason herdr put beside an ordinary
answer, since herdr answered a zoom, swap, move or resize it had considered and not performed as a success, and the one
symptom was a window that did not move.

## Durability

What survives what. Written down because "sessions outlive everything" reads as one guarantee and is really four,
and because the layer that can honestly answer each is different.

| | what is lost | who can help |
|---|---|---|
| Zeno quits or crashes | nothing | nobody needs to; the daemon owns the PTYs, and holds the panes' permissions with them |
| the connection drops (VPN, lid, SSH) | nothing; the view goes stale and resyncs | the degradation model above |
| the daemon restarts | every process; titles; whatever a pane printed since its history was last saved | the daemon restores its tabs, names and directories, and each pane's saved scrollback above its new shell; the window says what was lost |
| the machine reboots | the same, plus the daemon must come back | the window starts a daemon it manages again once it stops answering; then as above |
| the machine is gone | local work only | remote daemons keep running |

**A tab that spans two machines is written down on both, so no tab depends on a file of Zeno's.** A tab holding a
laptop pane beside a devenv pane is a part on each daemon, and each part carries the tab's one Zeno name, so each
daemon restores its part under that name (MIP-3, Fencil: `daemon-state-file-persistence`). Each part also keeps the
tab's whole tree, the other machines' panes in it as leaves it carries through every save, restore and handoff, so the
tab comes back the shape it was (MIP-8, Fencil: `spanning-tab-replicated-tree-with-foreign-leaves`). Only the order of a
tab's parts is Zeno's, in the window's arrangement, and their widths for a tab whose machines are too old to keep the
tree. That closed the weaker tier MIP-2 accepted, where the grouping lived in `~/.zeno/state/names.toml` and nowhere
else.

Two states it answers either way. **A daemon restarts:** it returns every tab, each pane's name and each pane's
directory, not the processes - an agent whose harness reported its session comes back in it (Fencil:
`daemon-restart-resumes-agents`) - and a grouped tab is whole again as soon as both daemons have spoken. **One of a
tab's machines is unreachable:** the tab opens showing the panes it can reach rather than refusing to open, which is the
rule the mirror already follows for a stale daemon applied to a tab, with a placeholder in the place of each pane it
cannot, so nothing moves when that machine answers (MIP-8, Fencil: `spanning-tab-unreachable-machine`). A placeholder
offers Remove from Tab, which `zeno pane remove` also does, and a machine taken out of the config leaves every tab at
the next launch; a part removed either way comes back as a tab of its own if its machine answers again (MIP-8, Fencil:
`spanning-tab-departed-machine`).

**The first row used to have an exception, and what closed it is the daemon being a helper application.** macOS
charges a protected request - a folder, the camera, AppleScript, the local network - to the *responsible* process.
For a pane's program that used to be the Zeno which started its daemon, and only while that Zeno was alive:
every surviving pane became its own responsible process the moment the app exited, a later Zeno could not adopt
them, and a permission therefore behaved one way before the first relaunch and another way after it, under two
names and with no prompt saying which case you were in. Starting the daemon through Launch Services makes it its own
responsible process from its first instant, so every pane it ever makes is charged to one subject that outlives every
launch (`observations/macos-26.4.1.md`, section 8).

A handoff keeps that subject, unless its app has since been deleted, and then the daemon taking over becomes one of its
own.

Two things it does not fix, and both are worth knowing before reading the row as absolute. A daemon restart is row
three and takes the permissions with the processes, because the new daemon is a new subject. And a build whose
signature changes is a new subject too, which is why an ad-hoc `./dev --bundle` still re-prompts and a Developer ID
does not.

Two things follow.

**Persist intent, never observation.** The mirror is an observation - these panes exist, this agent is blocked,
focus is here - and it is explicitly disposable. A restore description is an intent: make a right-split with these
two directories. Writing down observations would tempt a restore to reinstate things that are meaningless after a
restart (agent status and scroll offsets), so the mirror is deliberately **not** serializable and gains no
persistence hooks. What gets written down is what someone would ask for again.

This also resolves an apparent gap in "view = f(daemon state)": restoring looks like it needs an inverse, and does
not. The daemon writes down what someone would ask for again - tabs, trees, names, colors, directories,
settings - and never an observation such as a title or an agent's state, then rebuilds from the file when it starts
(MIP-3, Fencil: `daemon-state-file-persistence`). A window reads the result like any other daemon state.

**Scrollback is the one observation that is kept.** Nobody can ask for it again: what a program printed is gone
with the process that printed it. So a daemon saves each terminal pane's history, as the text of its primary screen
with styles and links, to `<socket>.scrollback/<pane>`: five seconds after the pane goes quiet, at least once a
minute while it never does, when the daemon stops, and when a pane closes that can still be reopened. A restored or
reopened pane is fed that text before its new shell is read, then scrolled until its screen is blank, so the history
sits above a clean screen and nothing reads a stale agent interface as the new program's. The text carries no modes,
no alternate screen, no keyboard protocol state and no title. A file that is missing or cannot be read costs that
pane its history and nothing else, and says so in the log (`daemon.scrollback.unreadable`). A pane's file is deleted
once the pane can no longer come back. Replacing a daemon while its panes run needs none of this, since the
processes and their screens are handed over. `persist_scrollback = false` turns it off and deletes the files
(`docs/configuration.md`; `crates/zeno-daemon/src/scrollback.rs`).

Session transcript provenance is a live observation. A handoff can carry it with the session.
A cold restart can resume the saved session, and its transcript provenance comes from a fresh
harness report.

The daemon keeps each pane's color with its name, including in the record used to reopen it. Each
daemon holding part of a tab keeps its color and a generation independent of the name. Clearing a
color advances that generation so a lagging part cannot restore an older color. When a part is added
or comes back online, the window sends it the newest color if it missed that change.

A canvas document is saved in one file per pane. For a daemon listening at `daemon.sock`, the
files live in the neighboring `daemon.sock.canvases` directory. A replacement writes the title,
kind, revision, and original bytes together by renaming the new file into place. The daemon saves
the canvas pane in its layout and reads the document file to restore it after a daemon restart, or
to reopen it for as long as the daemon remembers the closed pane: `reopen_closed_minutes`, an hour
unless configured, or sooner once 64 later closes have pushed it out, at which point the file is
deleted. A
live handoff also transfers canvas panes and uses the same document files. Each of these paths
keeps the revision the file holds. If a document cannot be read, the daemon reports that
failure. Reopening it does not start a terminal.

A pane's saved record names its type, arguments, fields and focus when the type is not built in. A
restart or a reopen starts the type's code again and gives it those. So does a handoff, which stops
the code before the daemon takes its final copy, and starts it again if the handoff fails. Rows are
not saved: the code draws them again. The daemon writes state format 11 only while an open or
reopenable pane needs it, and an older daemon leaves such a file alone. The daemon refuses to hand
over to one from before protocol 1.32 while it holds or can reopen such a pane, and names the panes.

A pane remembers each group entry that began its work. The daemon appends each addition or
retraction to a file beside its state file. State format 6 records how many bytes are committed
with the saved work episode. The daemon syncs the history before replacing the state file. After a
crash, both the work episode and the history come from the same successful save.

A reopen keeps the pane's history. A live handoff adopts its log and carries the pending changes
and the posts a correction to the current turn can retract. It also carries the exact set so the
next daemon can start a new log if the old one is unavailable. A restart reads the committed prefix.
If a log cannot be read, the daemon restores the panes and reports which pane lost its history.
It keeps the original state as a recovery copy before replacing it. If it cannot make the copy,
it leaves the original file in place. A post counted before the loss can begin work again.

The daemon keeps its logs in the `.work-posts` directory next to its state file. The size of an
ordinary save depends on the pane state and the changes since the last save. Memory grows with the
entries still remembered, and the logs grow with additions and retractions. The daemon checks for
unused logs on its first save, when the set of referenced logs changes, and at shutdown. A log
stays while a live or reopenable pane or a kept recovery copy names it. A reopen in progress keeps
its log until it finishes, even after its time to reopen has passed. An unreadable recovery copy
prevents collection until it is removed or repaired.

**A request a program asks again after losing its answer is carried out once.** A request through the API that makes
something carries an operation id the program chooses (MIP-10, Fencil: `public-api-outcomes-idempotency-and-ack`), and
the daemon that carries it out keeps a record of it for 24 hours, which settles the period the MIP left open. It is a
time rather than a count because a program can plan its retries around a time, while a count would make the window
depend on other programs' traffic. The records are saved in the state file, so they ride a handoff with the tabs, and
they are read before a restarted daemon answers anything rather than with the tabs it brings back. A repeat of a done
operation gets the first answer's result. One whose command started and whose result was then lost is answered unknown
every time, never run again. A new pane whose type opens it on another machine is recorded by both daemons: the one that
was asked keeps where it sent the request, since the type's code can change before the program asks again and would
then name another machine. A daemon holding 4096 records refuses new operations rather than forget one early. A daemon
that is killed may forget its last second, since the file is written about a second after a change. A post is kept more
strictly: it is a verb, whose use the daemon asked writes to its journal before it posts (`docs/contracts.md`, section
4.4), with no cap. The group's home writes the use's id into the post's own log entry, and into what a deleted group's
log leaves behind, so it never posts one use twice. A daemon that sends a post to another machine's home writes down
where it sent it, synced through a power loss before the post leaves, so asking again goes to the same home.

**Zeno's own durable state is composition, plus what the window looks like.** Composition is which daemons are
attached, which tabs the window holds and in what order, which of them is on screen, and how each divides between the
machines holding panes in it. Beside it, in the same file and under a table of its own, is the window's own chrome: whether the roster is open and how wide, how far the text is sized from what the
config asked for, how big the window is, and whether it is full-screen. Everything else Zeno holds is derived.
That is a few hundred bytes, and its smallness is the point: the shell owns nothing, so there is nearly nothing to
save.

The two are kept apart because they answer different questions. A tab is a wish about a session that may have moved
on, checked against what the daemons turn out to hold - a machine that no longer holds its half loses that region,
and a tab that loses every region is not restored; a chrome setting has nobody to check with, so it comes back as it
went in. The window's frame is the one thing in either half that is checked against neither: the display
it was measured on may be gone, so the shell reports the screens it has and the core answers where the window should
open. That split is the same one `locale` draws - only a shell can ask the platform, only the core decides what to
do about the answer - and it is what keeps a rule about displays somewhere a test can reach.

Written as it settles rather than at quit, on both halves, because quitting is not how this is usually lost: the
whole durability table above is about crashes, reboots and dropped connections. What follows from that is a rule
easy to break in one line - **nothing writes the file before the window has opened**. A composition nobody has
opened is empty, and a shell reports its frame the moment the window exists, which is before it asks the core to
open anything.

**One arrangement per window.** They live under `~/.zeno/state/<install>/windows/`, one file each. Every window
of an install is a window of one app, which holds `state/app-<install>.lock` for as long as it runs, so no other
process can be writing an arrangement this app has not opened. A window that is not asked for by name takes the most
recently written arrangement no window of the app has open - the window Zeno comes back to, and the one closed last
when another is open. `zeno window new` and ⌘N take an arrangement nothing has ever held. Reopening a closed window,
by name or by going to one of its tabs, names its arrangement outright.

One background writer replaces these files. The core captures each open window's arrangement as
it publishes and the writer keeps the latest pending version per file. A window reopened in the
same process can use its latest capture while the file is being written. Quitting drains the
writer before the app exits. An abrupt app exit can leave the previous complete file if a newer
capture was still queued. The daemon's own workspace save has separate durability rules.

**The workstation's daemon keeps this state too, and the app and the daemon follow each other.** The decision is that
composition belongs to the daemon on the machine the windows are on, so that a plugin, an API client and another
shell read and arrange windows through one owner (Fencil: `local-daemon-workspace-state`). That daemon now holds a
`WorkspaceState`: every window with its tabs in order, the tab it shows, its chrome and its floating panes, the
window the keyboard is in, the attached daemons, and each pane's text size. Its rules live in the store, where no
caller can break them: a tab is in at most one window, a window's shown tab is one it holds, and `workspace_rev`
rises by one with each change and not at all for a request that changed nothing.

A daemon keeps a workspace when it holds a saved list of SSH machines, which is what the app's `SetMachineLinks`
leaves in `<install>.links.json`. The app sends that to exactly one daemon, the one on its own machine, and sends it
with no machines too, so a workstation that uses no SSH still has an owner. A daemon reached over SSH is never sent
one, so it keeps none: it refuses every workspace request and its snapshot carries no workspace.

The state is written to `<install>.workspace.json` beside the daemon's socket before a change is answered, so a
killed daemon comes back with the last change it acknowledged. The exception is a write that failed, on a full disk
say: the change is answered and kept in memory, the daemon logs it, and the next change, a handoff or a stop writes
again. A daemon that starts from an older or a damaged file can therefore report a lower `workspace_rev` than a
client last saw, which is why a client takes the snapshot of each new connection as the state. A live handoff carries it in the handoff itself, with
the screens the shell last reported, which are never written to the file because they describe hardware that may be
gone at the next start. A file from a newer Zeno is left alone and the store refuses requests; one that does not
parse is moved aside with `corrupt` in its name and the daemon starts with no windows.

The core keeps each window's composition as the copy a person works on, and follows the daemon's workspace in both
directions (`crates/zeno-seam/src/session/workspace_sync.rs`). A chord, a click or a tab switch changes the
composition at once and waits for no daemon (Fencil: `window-action-order`). Each time the arrangements are saved
the core compares them with what the daemon was last sent and queues one narrow request per difference: show this
tab, move this tab, set this frame. A background thread sends them one at a time. A newer request about the same
window or tab replaces one not yet sent, and a frame waits 200 ms for a drag to end, so a drag is one write of the
daemon's file. No request carries a revision to check against: each names exactly what it changes, and the daemon
refuses one whose tab or window is gone.

Before the core runs a plugin's action it waits, up to ten seconds, for the daemon to take what the windows have
changed so far. The action runs at the daemon, where it would otherwise see the windows as they were, and a tab
switch made before it would arrive after it and take the keyboard from whatever it focused.

The daemon's workspace arrives in every event and every answer, and the core applies it to the windows only while
nothing is queued and no request is unanswered. A daemon sends the event a request caused before it answers the
request, so that one rule does three things. The echo of a person's own change is never applied over a later
change of theirs. A change made at the daemon by anything else, a plugin or an API client, reaches the windows as
soon as the queue is empty. And a request the daemon refused is undone by the workspace its answer carries. A
change applied this way moves the keyboard only when it names focus itself, the tab a window shows or the pane a
tab's keyboard is on; a tab that joined, a new order, a frame or the chrome leaves the keyboard where a person has
it.

While the daemon is away the queue is kept and the windows keep working. The workspace a new connection reports
replaces what the core held, the queue is sent again, and the windows settle as above. Quitting waits up to a
second for the queue to empty, because of the rule at attach: once the daemon holds a window, what it holds wins
over that window's arrangement file, so a last tab switch that never reached the daemon would be undone at the
next launch. A workspace that holds no window is filled from the files instead, which is how an install that
predates the store gets one (Fencil: `workspace-sync-conflict-rule`).

The windows call each daemon by its `id` in the config file, and every place recorded in the workspace names its
daemon that way. The workstation's daemon records its own panes under `local` until the windows first tell it their
name for it. When that name is new or changes, the daemon moves what it recorded to the new one. An SSH daemon's
records follow a rename if the same host, SSH options, and socket appear once in each configuration, with the old
name removed and the new name previously unused. The workspace records configured SSH endpoints while they
connect. Before hiding a pane for having no place in its window, the core waits for the workspace to list its
daemon and for that daemon to report which panes it holds.

The daemon still holds a window as closed when somebody reopens it here, so it is told the window is open before
its account of that window is applied. A window a launch brings back is not one of these: if it was closed at the
daemon while Zeno was not running, it is shut.

A window the daemon holds that this install has never shown is taken into the record of holders below, closed, with
an arrangement written from the daemon's account, and opened if the daemon has it open. That is how a window added
at the daemon becomes a window on screen. Two kinds are left out: a window named after a process (`pid-4321`),
which remembered nothing and whose process is gone, is forgotten at the daemon; and a Zeno whose own windows
remember nothing has nowhere to keep an arrangement, so it leaves the daemon's window as it is.

A closed window that holds nothing is dropped from that record, and then forgotten at the daemon. A tab counts as
gone only when every machine Zeno follows is connected, has finished restoring and is not stopping, because a tab
missing from any other machine's account may still be there. For the same reason a window is kept while the
daemon places one of its tabs on a machine Zeno no longer follows. A closed window this install has never shown is
kept too, since the program that made it may be about to give it a tab. The daemon may give a forgotten window's
name to the next window it makes, which is then a new window here as well.

Frames at the daemon are in logical points from the primary display's top left, which a shell on any platform can
report. The arrangement file keeps the platform's own rectangle. Zeno lets macOS move and restore open windows
when displays disconnect and reconnect. Once the display geometry settles, the shell reports the displays and
the current frames together. The core fits windows whose title bars are still off-screen, and fits saved frames
when it applies them on attach or after a workspace request. The daemon keeps the saved frame across system
moves and across manual adjustments while its recorded display is disconnected.

Not everything has moved. Launch still reads the arrangement files and `tabs.toml`, before any daemon is attached,
and those files are still written. The attached daemons, text sizes and removed panes are written to the daemon
and read from the files. A daemon from
before workspaces (protocol minor under 23) is asked nothing, and the files are then the only record, as they were.

**Every tab belongs to exactly one window, and that is written down where every window reads it** (kan
a_2Mhi0EZlv). `~/.zeno/state/<install>/holding/tabs.toml` says which window holds each tab. The app reads it once
at launch and writes it as tabs move, and it is the only writer: two windows of one app change it under one lock in
memory. A pane is drawn by one bridge at a time, so a tab two windows both listed was a
tab whose panes the second took from the first at a click - and before this every window listed every tab, so a
window holding nothing drew the next tab anybody made. Now a window lists the tabs the record gives it and no others,
and its arrangement names only those.

A window here is its arrangement's name, `window-2`, not its process, so a window keeps its tabs across a quit and
`zeno window reopen` comes back to them. A row with a pid is a window that was open, and a close clears it, so a
row a quit or a crash left still carrying one is a window the next launch reopens. A tab a window asks for is recorded as its own before anybody else can take it: the window writes that it
is waiting on that machine before it asks, and one write takes the tab and clears the wait, because the daemon
announces a new tab to every window before the asking one hears its answer. A tab nothing asked for - made by another
client, or held by a window whose arrangement has gone, or every tab on the first launch after this existed - joins
the window that was in front most recently.

But composition is the piece nobody else can save. A daemon's saved state is scoped to itself: it can record that its
part of a tab carries a name and the tab's whole tree, but not which window shows that tab or where the tab sits in
the window's list, because no daemon knows the windows exist. Zeno is the only
layer that sees across them, which makes that part of durability genuinely ours - and it follows that restore is
per-daemon and partial by nature, since after a reboot the local daemon comes back from its own file while the remote
one never noticed.

What Zeno must not do here: keep its own session store, or infer an agent's resume token by reading its output.
The first is the multiplexer non-goal and the second is the agent-framework one. Reporting a session reference the
harness hands over is metadata about a pane and is fine, and that is how an agent comes back after a restart: its
hooks report the session's id, the daemon reads the arguments the agent process was started with off the pane's
foreground job, where detection already reads it, and the agent's manifest says how its harness resumes a session
and which of those arguments may go along. The command that makes is saved with the pane, and a restart starts the
pane with it (`resume_agents`). It stays saved for thirty seconds after detection sees the agent leave the pane,
because a machine shutting down ends the agents before the daemon, and the daemon cannot tell that from an agent
somebody quit: an exit status reaches the daemon only from a pane's run script or an integrated shell, and a
shutdown's SIGTERM is a nonzero one like a crash's. Built when the session
is reported, because then the agent is running and its arguments can be read, and saved whole, because a restarting
daemon restores before its manifests have loaded. The arguments come from the process rather than the command a pane
was made with, so a wrapper has already expanded into the harness's own flags, which the manifest can describe, and
an agent started by hand at the shell has them too.

Programs without a harness resume can register one through OSC 7577. The owning daemon verifies
the report with a token it placed in that PTY's initial environment, checks the owning process, and
stores the authenticated command in its private pane state. It checks the owning machine's
`resume.toml` (beside `config.toml`) at startup, at registration, and before launching the command,
and logs a warning while denying all resumes if the file is malformed. A live replacement takes over the
token and replay checks along with the existing PTY. A restore or reopen starts a new PTY with a
new token and passes the approved arguments to the program without evaluating them as shell text.

## Extensibility: harness directories and Lua plugins

Zeno separates two extension mechanisms that answer two different questions (Fencil: `harness-catalog`,
`lua-agent-plugins`, `lua-runtime-placement-and-scope`, `lua-ui-and-cli-surfaces`, `config-toml-and-init-lua`,
`package-fetching-and-pinning`). [`lua-plugins.md`](lua-plugins.md) is the design the plugin runtime is built from:
its crates, the wire formats and the test harness. [`contracts.md`](contracts.md) is the design of what outside code
is written against: the Lua API, the API for programs, `zeno events --json`, and the names they share.

- **A harness directory teaches Zeno about a program running inside a pane.** Each one - bundled (Claude Code,
  Codex, Antigravity, OpenCode) and user-supplied alike - holds `manifest.toml`, an optional
  `adapter.toml`, the hook or plugin files the harness itself runs, and optional bounded helpers invoked only on
  explicit install, refresh, or stale-copy checks. Loading is strictly passive data (zero code runs on load or per
  terminal redraw), and Rust implements no specific harness: it holds only the generic screen, attribution, wake socket,
  and helper primitives. A daemon loads them in layers, lowest first: Zeno's own, the app's manifests, directories
  synced from the app's machine (`~/.zeno/synced/harnesses/`), the machine's own `~/.zeno/harnesses/`, then
  override files. With `sync_harnesses` on, the local daemon's SSH link copies the app machine's harness
  directories to each managed machine as one archive, unpacked beside the last copy and put in use by renaming a
  link over the old one, so a reader never meets half a copy or none, at each connect and each
  `SetMachineLinks`; the far daemon's directory watcher picks the copy up, so the sync needs no request of its own
  (Fencil: `harness-directory-sync`).
- **A Lua plugin tells Zeno what to do across panes.** Standard Lua 5.4 runs inside each pane's owning daemon
  (sandboxed via `mlua` with memory and instruction budgets), so plugins survive the app quitting or another machine
  disconnecting. A pool of threads runs the plugins, each in a Lua state of its own, so one that is slow or stuck holds
  up no other (`lua-plugins.md`, section 4.3). Listeners default to local-owned subjects (`scope = "local"`) with opt-in
  `scope = "all"` on linked daemons. Zeno's own agent automations (compaction first, then helpers, stall notices, and
  messaging behaviors) use the same primitives as user plugins. The daemon ships its built-in plugins in its data
  directory: `compaction`, `conversation`, `files`, `helpers`, `models`, `stalls`, `tour`, and `watch`.
  Rust keeps per-byte work, readiness-gated typing (the doorbell), delivery guarantees, attribution and durability.
  Lua decides when to compact or notify an agent and when to close a helper that has come to rest. For
  harnesses split into a thin terminal client in the pane and a detached worker outside its process group, the
  daemon also supports delegated attachment tokens (`ZENO_PANE_TOKEN`, minted via `zeno-daemon delegate mint`
  only under positive foreground-agent attribution, bound to the terminal client's pid and start time, stored only as
  SHA-256 hashes verified in constant time, carried across live daemon handoffs as hashes, and invalidated on client
  exit, pane close, revocation, or replacement).

**What a plugin, a program or a person asks for ends once, and is written down first**
(`contracts.md`, sections 4.2 to 4.5; `crates/zeno-verbs` holds the rules with no IO, and
`crates/zeno-daemon/src/verbs/` applies them). The daemon that is asked binds the operation's name to a use and
counts the tries under it. The daemon that runs the pane, or keeps the member, keeps a record of each use, so a try
that arrives twice acts once. Each keeps its side in a journal beside its socket, `<socket>.verbs/asked.log` and
`acting.log`: one JSON line for each change, appended and synced before the step the change covers. A try is bound
before it is sent, queued before its work is, and marked started before its line is typed. A person's request is
bound under the session's lock, so its binding and its queued record are left in memory for the `verbs` thread to
write, and are on the disk before the started record is (Fencil: `person-request-journal-sync`). The journals have a
lock of their own, and a write holds neither the session's lock nor the one on the bindings and records, so that a
thread holding the session's lock never waits on a disk for them. So a daemon that stops between a line in the journal and the step finds the line when it starts again, and ends what it finds: work still
queued ends `gave_up` with `restarted`, and a line marked started ends `unknown` with `interrupted`, since it may
have been typed. A handoff seals both journals before the new daemon reads them. Each journal is rewritten to what
it still keeps when the daemon starts, and while it runs once the file passes 256 KiB and four times its length after
the last rewrite. One thread, `verbs`, carries everything out and never holds the session's lock while it writes. A line is typed in three steps for that reason:
under the session's lock the typist checks the line's guards, with no lock it has the start recorded, and under the
lock again it rechecks and types. A try for a pane on a linked machine crosses the link as `PeerFrame.verb_try`,
waits while the link is down, and is sent again when the link returns; the far daemon's record answers a repeat.

Declarative settings stay in `config.toml` (including `[plugins.<name>]` tuning tables), read-only from Lua, with an
optional `init.lua` beside it for user code. Built-in plugins ship in the daemon's data archive; user Lua pushes from
the laptop over the daemon protocol and caches on disk, while durable plugin state lives behind a namespaced
`PluginStore` trait backed by atomic JSON files carried across handoffs. Plugins draw keyed pane
decorations in the sidebar and header, send the person a tracked post with `zeno.post`, and prompt them in the
window that ran an action (`ui.pick`, `ui.input`, `ui.confirm`; `docs/contracts.md`, section 5.9). A prompt is
the answer to the request that ran the action, and the answer to it is a request of its own, so neither the seam nor
the daemon protocol holds a request open while the person decides. A pane type's code asks with no request to
answer, so its daemon offers the question to one attached app at a time until one says that a window of its own
shows the pane: only an app knows which window that is. Interactive
canvases render Markdown, HTML, or images (an HTML page's scripts run under WebKit's Lockdown Mode; Fencil: `macos-minimum-version`,
`canvas-scripts-off`). Plugins can also publish
namespaced records and events on the daemon API and declare typed CLI subcommands, while core
structural CLI verbs remain in Rust and always take precedence.

Third-party harness directories, Lua plugins, and TOML themes share one package manager (`zeno pkg` backed by
`[packages]` in `config.toml`), pinned to a commit SHA, never auto-updated unless opted in per source, validated
before replacing loaded state, and synced to SSH machines over the daemon link rather than cloned remotely.

## The diagnostic log

One run, one file, every process. The app names it, and every bridge it spawns inherits the path, so a keystroke
leaving the app and arriving at a daemon reads as consecutive lines rather than as a correlation exercise across
clocks. Records are one JSON object per line - time, level, process, pid, a dotted event name, then fields - which
makes the log greppable by hand and an assertion surface for tests: a launch smoke test can assert that
`channel.connected` appeared and that no `error` record did.

**It is that surface on purpose, and `./dev --contract` is what reads it.** Worth stating outright because the
alternative reading - that the log is a debugging convenience tests happen to use - would make a record's name and
fields free to change, and they are not. What a check asserts on is the answer to a question (`did the roster open
over a refused config`), and a record that stops answering it is a change to a contract rather than to a log line.
The line this does *not* cross is the one below: the log is not how a **person** is told something is wrong. That
mistake cost an evening - a config refused at 18:55 went to the log and nowhere else - and the roster is where a
person finds out. The two are different audiences for the same fact.

What makes it worth asserting on rather than a poor substitute for a real test is that it spans processes a test
cannot otherwise see at once: the app, its bridges and its daemon write to one file, so a check can state that a
gesture reached a pane without a window, a keyboard or a screenshot. Its limit is the same shape - it says what the
app *did*, never what it *drew*, so pixels, layout and legibility stay outside it and stay manual.

Events are named for the question they answer, not for the code that emitted them. The load-bearing ones are the
boundaries where a process can silently stop mattering: the control socket binding, a bridge dialing back, the first
frame painted, and the reason a pane's stream ended.

On by default in every build, and `ZENO_LOG=0` turns it off. A terminal multiplexer's logs are unusually
sensitive, so what the user typed is recorded only under a separate switch: by default a keystroke record carries
its shape - which key, how many bytes - and not its content. The default must stay the one that cannot leak a
password into a file destined for a bug report. It used to be opt-in outside debug builds, which made no difference
while every bundle was one; the optimized bundles of 0.9.0 would otherwise have stopped writing the file bug
reports are made of.

Where the file lives is an OS question and therefore the shell's; nothing in the core knows the path. On macOS it is
`~/Library/Logs/zeno/`, where Console lists it, with `latest.jsonl` naming the newest run. A run with `ZENO_HOME`
set logs to `logs/` under that home instead, so an isolated run - a test, a bug being reproduced - neither mixes its
records into the person's own runs nor takes `latest.jsonl` from them. `ZENO_LOG_FILE` names one file outright and
wins over both.

When Zeno itself traps, libghostty's sentry-native crash handler saves an envelope in its cache
and ends the process with `_exit(6)` before macOS can write a crash report or Zeno can finish its
log. On the next launch, `ghostty_init` flushes that envelope into a `.ghosttycrash` dump under
`~/.local/state/ghostty/crash` (or `$XDG_STATE_HOME/ghostty/crash`). Zeno matches that dump's
event timestamp against the previous unclosed run log, prints the dump path to stderr, and records
`app.previous_crash` in the new run log.

## Usage records

How Zeno is used is recorded apart from the diagnostic log, as typed events in `zeno_core::telemetry` (Fencil:
`local-usage-telemetry`). The log says what one run did and may name a path. A usage record is kept for a year, so
no event has a field that could hold free text: each is a number, an enum, or a name checked against a short grammar
when it is built and again when it is read. Names a person gives are left out, except those of plugins and harnesses.
A pane's type is named only when Zeno ships it, and is `other` when it does not.

Each writer has a file of its own for each UTC month, `<role>-YYYY-MM.jsonl`. Its header carries the
format version, a random `file_id`, and the writer's role. Readers also accept older headers that
include an install name. Every line is one `write` of at most 4 KiB on an `O_APPEND` descriptor, so
several processes can share a file without a lock. A recorder writes on a thread of its own and drops
the newest events when the disk stalls, so a keystroke never waits for one.

A daemon records in `<install>.telemetry/` beside its socket and the app in `state/<install>/telemetry/`, which the
shell names in `Startup`. A checkout's use is therefore never counted as the release's, and a test that names no
directory records nothing. Each deletes old files only from its own directory. A daemon reads no config, so the app
sends it `[telemetry]` as `SetTelemetry`, which it keeps through a restart. It records nothing until it is first told.
While recording is off the directory holds an empty file named `disabled`, so that a `zeno` command can find out
with one `stat`. A command writes only into a directory a daemon has already made.

The app copies each SSH daemon's files, byte for byte, into `remote/<identity>/` in its own directory, with a
`PullTelemetry` request when the machine connects, every 15 minutes, and for `zeno telemetry sync`. The identity is
the one the daemon drew for itself (`<install>.identity`), because the app's own name for a machine is the person's. A
copy's length is how much of the file has been copied, so no cursor is written down that a crash could leave wrong. The
machine's directory is locked from reading that length to adding the answer, and while `zeno telemetry clear` deletes
from it, so that a part on its way cannot bring back what was just deleted. The daemon cuts each part at the end of a
line, and sends a file whose `file_id` no longer matches the copy's from its start. It neither deletes nor remembers
anything for a pull, so several apps can copy one daemon. Each machine is copied on a connection of its own, off the
one that carries what the person types. Copies are held to `retain_days` and not to `max_disk_mb`, since a month
deleted for its size would be copied again at the next pull; the daemon that owns the files already holds them to that
limit.

Each use is recorded once, by the one process that can name it from a declaration rather than from what was typed:

| Use | Recorded by |
|---|---|
| an action picked by chord, menu, context menu or omni bar, a plugin's included | the app, from the `ActionUsed` the shell sends as it is picked |
| a core action run over the app's socket | the app, with its outcome |
| a core action a program asks a daemon for | that daemon, with what the window answered |
| a plugin's action run by a program or a plugin | the daemon that runs it, when its handler ends |
| a core `zeno` command | the command itself, after it has answered |
| a plugin's `zeno` command | the daemon that runs it |

The rest follows from that:

- The app hears of a pick before it is carried out, so a picked action has no outcome.
- `zeno action run` leaves two records, a command and an action.
- A name nothing declares is dropped, and a command line that does not read keeps at most its first word, when that is a
  command Zeno has.
- A pane is recorded only under an id Zeno minted.
- A daemon that stops or hands over records none of its panes as closed, and none as created when they come back.
- A failure is a subsystem and a code, without its message. One that stands, such as a machine that stays unreachable,
  is recorded when it begins and not at each retry.
- No crate may name a harness, so a command's record says that an agent ran it and not which. The pane's id leads to the
  daemon's record of the harness seen there.

## Seams and test hooks

The injected edges, matching `testing.md`: the clock, and the renderer seam (tests feed pane channels through
libghostty-vt and assert the resulting grid). The backend connection is deliberately *not* one of them - tests
spawn a real zeno-daemon built from the same commit rather than a stand-in, so the adapter is judged against the
daemon itself. What is injectable there is narrower and lives in the code's own shape: the message reader takes a
reader rather than a socket, so a recorded stream can be cut anywhere, and the connection loop takes a socket path,
so a killed daemon is the disconnect case. The perf harness measures at the same edges, at 1 and 15 panes (desiderata budgets).

## Deliberately open

Left to implementing agents with better information at build time:

- The concurrency mechanism, as long as the event-model property holds.
- Wire framing of the app's CLI and IPC endpoint.
- Reconciliation cadence and the liveness probe.

Project-level undecideds - the language split, optimistic UI, reproducible presentation
state - are tracked on the kan board.
