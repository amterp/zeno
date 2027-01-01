# Testing

Code written largely by AI agents needs the suite, not the author's memory, to be the proof it works. Classic
integration-test discipline - real internals, fake edges, deterministic, asserted black-box - is the substrate, but a
native GUI over long-running daemons bends it in specific ways, and the neighbors show how. ghostty's Zig core
carries hundreds of test blocks (324 in Terminal.zig alone) while its macOS shell ships none: even the best
native-app team treats the AppKit layer as untestable and survives by keeping it thin. herdr's ~3,500 test functions
name their integration suites after user-visible behaviors (detach_reattach, multi_client, live_handoff) and feed
them recorded corpora (keyboard_protocol_corpus.tsv, per-OS terminal-variant tables). cmux's CI once passed with
every test silently skipped ("Executed 0 tests"); they now lint for it.

Zeno's principles, adapted to that evidence:

- **Thin shell, thick core.** Testability is structural, not bolted on (a rule borrowed from
  [radish](https://github.com/amterp/radish)). Every decidable behavior - layout mirroring, input translation, state
  tracking, intent - lives in a headless core with no I/O, no clock, no OS types. The shell only wires OS events in
  and surfaces out, so its failure modes are wiring failures, covered by a small smoke layer. If something is hard
  to test, it is in the wrong layer: move it, don't mock around it.
- **Do not fake the backend. Run a real one.** This started as "fake only the seams, and audit the fakes against
  reality," on the reasoning that a real daemon would be too slow for the default gate. Measured, that reasoning was
  wrong: herdr, the daemon Zeno ran first, cost 25 ms to spawn and answer, a session snapshot 0.7 ms, and a full
  mirror bootstrap - snapshot, subscribe, first event - 0.7 ms. Thirty repeated runs across serial and parallel
  execution produced no failures. Zeno-daemon answers its first request in about 4 ms. `./dev --perf` checks
  that it still answers within 25 ms on a quiet machine. A test that needs an agent state pays the detector's
  three-second startup grace once per pane, unless it holds the daemon's clock (below), which the harness then moves
  past the grace.

  So the backend seam is not faked at all. Tests that need a daemon spawn a real one through
  `crates/zeno-harness` - one daemon per test, stopped on drop including on a panic, isolated by a scratch root
  holding its socket, its HOME and its log. What this buys is the removal of a whole category: there is no
  hand-written daemon in this repo, so there is nothing to drift, and "a drifted fake daemon is Zeno's top
  false-green risk" stops being a risk we manage and becomes one we do not have.

  A test daemon also stops when its test process exits, however it exits, because a killed test never reaches its
  drop. The harness starts each daemon with `ZENO_DAEMON_ENDS_WITH` set to the test's pid, and the daemon watches
  that process and stops when it exits, as it does on SIGTERM. The harness also puts each daemon in a process group
  of its own, so a group kill of the test, which is how `tools/run-tests.py` ends a job, leaves the daemon alive
  long enough to close its panes. Each pane leads a session of its own, so a pane whose program ignores SIGHUP
  outlives a daemon that is killed outright, and drop therefore stops the daemon with SIGTERM rather than SIGKILL.
  A handoff's successor inherits the variable, and the daemon launch allowlist carries it, so a daemon the seam or
  the CLI starts in a test ends with the test too. `crates/zeno-harness/tests/ending.rs` kills a process holding
  such daemons, alone and with its group, and checks nothing it started is left. `./dev --doctor` lists any pane
  shell left without its daemon.

  The same variable lets an agent run the suite. A daemon looks for an agent among the processes above whatever sends
  it a request, and refuses an agent what it would let a person do; above a test it looks no further. A test that
  starts a daemon without the harness sets the variable itself.

  It also catches what a stand-in cannot. When Zeno ran herdr, building the subscription against it turned up
  two facts no invented one would have contradicted: a subscription is requested by a dotted name and answered
  with a snake one, and half-closing the write side - which is how every other herdr call signals it is finished -
  ends a subscription on the spot. Both fail as silence rather than as an error, which is the shape of bug a fake
  is worst at.

  The daemon is built from the same commit rather than pinned: the daemon's own tests hand the harness
  `CARGO_BIN_EXE_zeno-daemon`, and cargo gives that only to the daemon's own package, so a test anywhere else -
  the seam's, the CLI's, the bridge's - calls `Daemon::start_built()`, which finds the daemon in the target
  directory the test runs from. `./dev` builds the workspace before testing, so that daemon is
  from the same commit; a narrowed `cargo test -p` builds only its own package and gets whichever daemon was built
  last. Its built-in plugins come from the data directory `./dev` assembles, which `cargo test` alone does not
  refresh, so `zeno_harness::daemon_data()` compares the plugins there with the checkout's `plugins/` and fails
  every test that asks for it, naming `./dev -b`, when they differ.

  A daemon loads its detection manifests after it starts answering, and until then finds no agent and refuses
  messages. So the harness waits for that load whenever it starts, restarts or replaces a daemon. A test of that time
  names a file in `ZENO_DAEMON_DETECT_HOLD`: while the file exists, the load does not finish and the harness does
  not wait. A restarted daemon also answers before it has brought back its panes, and a stopping one after it has
  closed them: `ZENO_DAEMON_RESTORE_HOLD` and `ZENO_DAEMON_STOP_HOLD` each name a file that keeps it there.
  `ZENO_DAEMON_RING_HOLD` names one that stops the thread that wakes agents once it has pressed Return for a wake
  left in a prompt, before it types another. A file a plugin reads with `zeno.fs.read` is held while a file of that
  name with `.hold` added exists, as a disk that does not answer would hold it.

  Plugins run side by side, so which of two runs first differs from run to run. `ZENO_PLUGIN_SEED=<number>` has a
  debug daemon run one plugin at a time and choose the next by chance from that number, so a failure can be run
  again: `ZENO_PLUGIN_SEED=7 cargo test -p zeno-daemon --test daemon -- plugin`.

  The request builders the daemon's tests read with, such as `make`, `beside` and `until_text`, are in
  `zeno_harness::requests`, so that other packages' tests share them. A window's test points the seam at its daemon
  with `zeno_config()`. The daemon's fake agent drives the same detector as a real agent:
  `Daemon::start_detecting()` gives the daemon a home holding a fake agent (`crates/zeno-harness/fake-agent/`)
  under the name `claude` and an override manifest that reads its markers - `start_detecting_as` puts both under
  an id no shipped manifest has, and `start_detecting_laid_out` lays that harness out as a person's harness
  directory, with or without an adapter, which `crates/zeno-cli/tests/cli/unknown_harness.rs` holds to every
  capability - `run_agent` starts it in a pane, and
  `set_agent_state` tells it what to paint - so no test sets a state the detector did not reach. Every daemon the
  harness starts reads Zeno's own harness directories from the checkout's `extras/harnesses/` (`--extras`), and
  detection's tests load them with `Manifests::shipped`, so a test detects OpenCode as an installed daemon does.
  Beside the control
  connection it drives the other two the way a bridge and the app will: a `Stream` that attaches and gives or
  withholds credit, and an `Input`.
  What a pane's program received is read from inside it - a program in raw mode copying its input to a file - and
  the bytes it should have received come from libghostty's own encoders, configured from a terminal fed the same
  modes, so no test spells an escape sequence the encoder is the authority on. The flood test holds the structure
  that keeps one pane's flood from delaying another's echo and times nothing; an ignored test beside it prints the
  latency. `./dev --latency` times the same keystroke through the daemon with `crates/zeno-latency`: the pane's
  stream read directly, and the real bridge (`zeno-bridge --daemon-socket`) onto a PTY where a surface would be,
  beside the bare PTY measured in the same run, idle, in a window of fifteen panes and beside a pane flooding into
  a surface that reads slowly. Last it times a pane read, of the last rows and of the whole history, and an echo,
  idle and then beside nice-10 burners two to a core, which is what a build beside Zeno looks like. It starts its
  own daemon from `target/release` by spawning it, as a SwiftPM build does, rather than through Launch Services as a
  bundle does. `--socket` measures a daemon already running instead,
  which is how a devenv's is measured through a forwarded socket, and skips the section beside a build, whose load
  would reach this machine rather than that one; and
  `--flood-surface fast` floods a surface that keeps up, so the flood's time is what the link and the daemon's flow
  control allow. With a daemon of its own it also runs the core in its process and times a tab switch and a pane
  focus twice, with the daemon answering and with every request that changes its workspace held, and fails a
  switch that did not show its tab on return or was slower held than answered: navigation waits for no daemon
  (Fencil: `window-action-order`). It then times a key from where the app hands it to the core, with no keys
  declared by the pane's type and with 100, since that is where a declared key is looked up. Last it times a key
  that moves the selection in a list of 10,000 items, in a pane type written in Rust and in one written in Lua,
  beside the same key in `cat`, idle and with a plugin that never rests in the same daemon
  (`docs/pane-types.md`, section 17). Agent
  detection is checked against what herdr did: the first test in
  `crates/zeno-daemon/tests/daemon/detection.rs` reruns the `detection` scenario recorded in
  `corpus/herdr-0.8.0/detection/` with the same fake agent and override manifest, and prints each state's settle
  time beside herdr's. Everything else herdr was recorded doing is kept as a
  reference: `corpus/herdr-0.8.0/MIGRATION.json` gives each recorded fact a verdict - pinned to the test that holds
  zeno-daemon to the same behavior, different on purpose and why, or about herdr alone - and
  `crates/zeno-daemon/tests/daemon/migration.rs` fails when a fact has none or a verdict names a test that is gone.

  A lost answer is staged the same way. `Daemon::withholding_answers_where` puts a relay in front of the real
  daemon that passes every connection through and, for the requests a test picks out, reads the daemon's answer and
  never delivers it. The daemon does the work and every byte a caller receives is one it sent, so what is staged is a transport
  fault - the thing a loaded machine produces and no request can ask for - rather than a daemon of Zeno's
  invention.

  Nothing consults PATH for a daemon: a test that resolved its own could quietly run against one nobody built
  from this commit. The contract tier (`crates/zeno-contract`) is no exception: it launches the app against a
  daemon built from the same commit, whether the harness started it or the app did.
- **Detect wire drift mechanically, not by waiting for a test to fail.** zeno-daemon is built from this repo, so
  its wire cannot drift from the code under test. What can drift is the wire between two builds, because an app adopts
  whichever daemon is running. So `proto/zeno_daemon.v<major>.baseline.proto` records the schema as its last minor
  version was published, and a test in `zeno-daemon-proto` fails when a field's number or type moved, a number was
  freed without being reserved, or the schema changed without its minor version moving past the baseline's.
- **Inject at the seams the code already has, not by impersonating a daemon.** Three different things get called
  fault injection, and only one needs machinery. *Daemon state* - a blocked agent, fifteen panes, a pane whose
  program died - is driven through the daemon's own requests and the fake agent, which can produce all of it on
  request. *Daemon-internal timing* is two things: how long the daemon waits is the test's to say, by holding its clock
  (below), and how its threads interleave is not injectable at all, so nothing may depend on it. *Transport faults* are
  the real case, and they
  enter at two places: a parser that takes a reader rather than a socket, fed recorded bytes cut wherever a test
  wants, covers truncation, split reads and malformed lines offline; and process control covers the rest, since
  killing a real daemon ends a held-open subscription in 0.8 ms. A daemon that stops between writing a verb's
  record and taking the step the record covers is the one case a kill cannot time, so a debug build reads
  `ZENO_DAEMON_VERBS_FAULT=exit-after:<record>` and exits as soon as a journal line of that kind is on the disk
  (`binding`, `sent`, `queued`, `started`, `then`, `then-begun`, `ended`, `ending`); `tests/daemon/verbs.rs` restarts
  it without the fault and reads how the verb ended. `ZENO_DAEMON_CLOCK_OFFSET_MS` moves the clock bindings and
  records are kept by, for two daemons whose clocks disagree. Every daemon a test starts is one build, so two
  more stand in for linked daemons of different builds: `ZENO_DAEMON_PEERS_SPEAK=1.31` has a daemon take every
  linked daemon to speak that protocol, and `ZENO_DAEMON_FIELD_SINCE=Expect.session=21` gives schema fields a
  later minor than the schema records, as a build ahead of its peer would have.
  `ZENO_DAEMON_API_SAID=0.3` has a daemon say another API version in its Welcome and to a linked daemon,
  which puts a breaking API minor between two. What a dropped link does to a verb is staged by
  `zeno_harness::VerbPump`, a relay between two real daemons that loses, repeats or holds the whole frames a verb
  crosses the link as, those of a plugin's post and a banner's answer included, and passes every other frame as it
  came. A proxy that corrupted real traffic was
  considered and rejected - it would reintroduce byte-level protocol emulation, which is the thing being deleted.
- **Record reality, replay it as data.** Oracles come from capture, not belief: ANSI streams from real agent
  sessions, key encodings from real terminals, daemon event logs. Cases are text files a reviewer can read, in the
  style of [go-snap](https://github.com/amterp/go-snap); adding coverage means adding data, not test code.
- **Cases outlive implementations.** The core's tests are a conformance suite: one corpus of cases, and a thin
  driver per language that feeds them in and compares what comes out. The shape is Web Platform Tests', or
  CommonMark's - and herdr's own `keyboard_protocol_corpus.tsv`, which puts input and expectation in the same row.
  What this buys is that a core rewritten in another language (MIP-1, Fencil: `shell-core-seam`) is verified by cases a
  working implementation already passed, rather than by reading the old tests and hoping. It is the same argument as the
  backend contract corpus, one layer further in: the corpus is the executable definition of what a replacement must
  provide. Roughly four fifths of the suite fits this; the shell's does not and should not try (see below).

  That port is done, so there is one driver again rather than two, and the cross-language check the corpus was
  briefly performing is gone with it. Worth saying plainly: what remains is a suite of readable cases that outlived
  a rewrite, which is what it was for. The next thing to run them will be a second backend or a second shell, and
  the cases are already waiting.
- **Assert what the user sees and what the daemon receives.** The user-facing oracle is the terminal grid, computed
  in the harness by libghostty-vt - the production engine. The daemon-facing oracle is the exact intent messages on
  the wire. Never pixels (GPU-flaky), never internal structures (false confidence in both directions).
- **Deterministic or it does not merge.** Injected clock, event-driven waits (the daemon's subscription events,
  and a pane's text read until it holds what is expected: `zeno_harness::requests::events_until` and
  `until_text`), no sleeps, nothing reaches the network. Async byte streams are replayed, never raced. A real
  daemon does not weaken this: what makes a test flaky is waiting on wall-clock time, not talking to a process, and
  zeno-daemon's own suite is built the same way.

  **"No sleeps" means no fixed wait standing in for a condition**, and two things in the suite look like sleeps
  without being one. A poll interval inside a deadline-bounded `until` is not a wait - what the test waits for is
  the condition, and the deadline only decides how long it takes to fail. And *proving a negative* takes elapsed
  time unless the test holds the daemon's clock, since there is no event for "nothing further arrives". Both are
  legitimate; both need a measured number and a comment saying which measurement, because a wait sized by guesswork
  is the flake this rule exists to prevent.

  **A test of how long the daemon waits holds its clock.** `Daemon::start_held` starts a daemon whose clock stands
  still. `Daemon::advance` moves it and returns once the daemon has done everything that led to, so a test of a
  two-minute wait takes milliseconds. A test that nothing happened counts lines of the log as far as the one `advance`
  returns, and the count fails unless it has every line from the first. Where an agent could show the thing happening
  too, the test also checks everything the agent heard, since a path that logs nothing would pass the count. Only a
  wait on an agent, a person, a surface or a policy goes by that clock. A wait on the machine, such as for a process to
  end, still passes in real time, as everything outside the daemon does (`crates/zeno-daemon/src/clock.rs`). Hence
  five rules:

  - Before advancing, wait until whatever the last step set off outside the daemon has shown. `advance` waits for the
    daemon's keys to be written to a pane, and not for the program there to read them or paint. It waits for text a
    test sends with a pane `Send` request, and not for text typed on an input connection. A linked machine is outside
    too.
  - Nothing happens in the middle of an advance: no output, no typing, no post. To have something happen a minute
    into a wait, advance a minute, do it, and advance again.
  - What a program draws after something is typed counts as the echo of it until the test has advanced 500 ms.
  - A daemon has one clock. Time passed for one agent has passed for every other.
  - Passing time does not make the daemon look at something again when nothing about it is due. A test that somebody
    is told only once has to cause a second look, at a later time than the first: advance, then push a plugin's
    settings or hand the daemon over.

  An advance the daemon has not settled after within 15 seconds fails the test and says which part of the daemon had
  not finished; `crates/zeno-daemon/src/settle.rs` is how it tells.

  Some negatives need no elapsed time, because the daemon does its work in an order. To show that it did not do one
  thing, cause another that it does only after the first, wait for that, and then look. A test that a pane's name was
  never typed into its agent has the daemon type a line there: one thread types both, a name before a line, so once
  the agent has read the line, a name that was going to be typed has been. Unlike a fixed wait, this still checks
  something on a machine too slow for the wait. It holds only where one thread does both in that order: a message
  posted to an idle agent is typed by whoever posts it, and says nothing about the name.

  **A window knows a thing before it has acted on it.** One thread copies what a daemon says into the window's record
  of that daemon, which `ReadWindow` reads. Another then does what each change calls for, in order, such as listing a
  blocked agent as asking for somebody. A test that waits for a pane to read `blocked` and then looks at that list can
  look too early, so it waits for the list. To show that the window did nothing, ring a bell in a new pane and wait
  for the window to mark it (`until_heard` in `tests/seam/unreachable.rs`): it marks a bell once it has acted on all it
  was told before. To find tests that look too early, add a sleep of 400 ms to the top of `announce` in
  `session/notices.rs` and run the window's tests. A test that then fails may have found a race in Zeno instead.
  To test such a race, `HeldNotices` in `tests/seam/held_notices.rs` stops the second thread at a bell until the test
  lets it go.

  A deadline is only tight on purpose when the time is the subject. A test about something else - which machine
  a window starts on, what an answer renders as - gives the step it waits for `PATIENCE`, or sets the production
  deadline in its way through `zeno::testing` (`set_startup_grace`, `set_typeable_deadline`), never a margin that
  held on the machine it was written on. Every test of a window waits for a daemon's answers, so `fresh_session` gives
  them a minute, where a person gets ten seconds. A test of an answer that never comes calls
  `zeno::testing::use_product_patience`. And a scratch path carries the process id, since another checkout's run
  of the same test is using the same name at the same time.

  **There is one `until`, in `zeno-harness`, and it has one deadline.** There were twenty-four, one per test file,
  because the way a test gets written is by copying the nearest one - and they had drifted to deadlines of two, ten,
  fifteen, twenty and thirty seconds, with not one of the outliers saying why. The deadline is `PATIENCE`, a minute.
  One generous number works because a wait ends as soon as its condition holds, so the deadline only decides how long
  a broken test takes to say so. It is a minute because that has to hold on GitHub's 3-core runner at a load of 25 as
  well as on an idle Mac: it was 20 seconds until nearly every flake in the 0.31.0 build turned out to be a wait reaching
  that. It does not change with the machine or its load. A wait that truly needs longer takes `until_within` and
  states its reason at the call site, which is the one place a reader can check it. Every wait also carries a slot
  for what was true instead, because a timeout saying only that a condition never came true sends whoever hit it back
  to add exactly that and run again.

  **The distribution is measurable, so argue from it.** Four cards accumulated arguing whether daemon-backed tests
  wedge or run out of room, and each argued from a stopwatch held around `cargo test` - which times the build, the
  process start and the wait together. On a loaded machine that is almost all process start: the measurement that
  read as 2.4 seconds of headroom under a 20-second deadline was a 12 ms wait inside a 10-second invocation.
  `ZENO_WAIT_LOG=1` makes every wait record what it cost and `tools/wait-margins.py` reads them back, and the
  answer that ended the argument was that the whole family had over 19 of its 20 seconds to spare and was failing on a
  **500 ms** socket timeout three layers down, which is why four rounds of looking at deadlines never found it. A
  deadline here is not a suspect until the numbers make it one.

  **The gate names the waits that came closest to timing out.** One test waited 18 to 25 seconds alone against a
  20-second deadline, and nothing said so until it timed out in a gate. So a wait that ends in time but uses more
  than half its allowance adds a line of JSON to `target/gate/slow-waits-<uuid>.jsonl`, and every run, green or
  red, ends with the worst ten. `zeno_harness::until` and the harness's other waits do it, and so does the Swift
  tests' `until`. It fails nothing.
- **No test shows a window or takes the keyboard.** `Tests/KeepsWindowsHidden` replaces the AppKit methods that would,
  as the test bundle loads: a window ordered in says it is visible, a sheet is attached to its host, and neither reaches
  the screen. `ZENO_GUI_TESTS=1`, which `./dev --contract` sets, leaves AppKit as it is.
- **Tiered by what a tier can reach, not by what it fakes.** Most of the core is pure - a keymap, a fold over
  events, a byte-stream parser - and needs no daemon in any tier, so those stay microseconds. Tests that need a
  daemon spawn one and stay in the default gate, because 25 ms is not a tier boundary. What remains genuinely out
  of the gate is what needs something a developer's machine cannot be assumed to have: `--contract` needs a
  logged-in GUI session to launch the app - and to draw the Swift tests that stand up a real libghostty
  surface, `SurfaceGUITests`, which skip themselves in an ordinary run and say so, and which may not need
  their window to be key, since macOS makes none of a test process's windows key - `--latency` and `--perf`
  measure timing and would be flaky as
  assertions (`--latency` prints verdicts against MIP-3's targets and fails only when it cannot measure),
  the SSH tier needs the devenv container - which holds no zeno-daemon, so the SSH tier's tests install this
  build's the way the app does, and is the checkout's own, named, ported and keyed after its path, so two
  worktrees run the tier at once without recreating each other's - `--linux`, which runs the daemon's,
  detection's and messaging's suites on Linux, needs docker, here or on the machine `--on` names, and runs them
  only on that machine's own architecture (it first starts one container with a time limit, and says so if Docker
  Desktop is stuck; a build cache on an external drive is copied from and never mounted, since that mount is what
  makes it stick),
  and `--claude-code` needs the network and a model: it drives the Claude Code installed here for one turn, in a
  pane with Zeno's hooks and one without, and checks both read working and then idle. It runs with
  `ANTHROPIC_API_KEY` and `--bare` when that is set, and otherwise with `claude`'s own login and only project
  settings, so nobody's own hooks take part; with neither it fails and says which is missing. It also has two
  sessions message each other through the daemon, the second woken from idle by its wake socket, and holds how
  Claude Code treats a wake from outside the session to the newest recording under `corpus/claude-code-*/`, which
  `ZENO_RECORD_CLAUDE_WAKE_SOCKET=1` rewrites (`docs/observations/claude-code-2.1.283.md`). It checks that the
  prompt is still found in a 24-column pane and in shell mode. `--codex` does the same
  for the Codex installed here: a pane with `extras/harnesses/codex`'s hooks and one without read working and then idle,
  Esc mid-turn and the end of a typed `/compact` read idle from Codex's own reports, and a message posted to an idle
  Codex rings it and is answered.
  It runs with `codex`'s own login or `OPENAI_API_KEY`, trusts its scratch folders for the run only, and fails
  saying which is missing when it has neither (`docs/observations/codex-0.154.0.md`). `--agy` does the same for
  the Antigravity installed here, with `agy`'s own login, and also compacts it and resumes its session after both
  restarts. Its panes start without `ZENO_DAEMON`, so an adapter installed for this user stays quiet and what a pane
  reports is this checkout's. The gate still
  compiles the Linux daemons and lints their Linux code,
  so what `--linux` alone catches is behavior: dash as `/bin/sh`, `/proc`, `close_range`. That is the real line, and it is
  narrower than the one drawn when the backend was going to be faked.

  **`tools/live-checks` finds out when a harness's update breaks Zeno.** It installs the newest version of Claude
  Code, Codex, Antigravity and OpenCode, each in a directory of its own, and runs that harness's tier against it. The
  copies a person uses are never touched. `ZENO_HARNESS_BIN` names the directory to the tests, whose panes then start
  shells that are not login ones, since a profile would put the person's copy first again. A tier that fails is run
  once more. A test that fails twice files a card with the version and the tests that failed, or comments on the card still open
  for that harness. What the tests printed stays in a log on the machine, because the board is public. A pass records
  its version in `results.json`. Installs, logs and results are in `~/.local/state/zeno-live-checks`, or where
  `ZENO_LIVE_CHECKS_HOME` says. Only one run goes at a time. To run it every Monday at 04:00, from the checkout to test:

      zeno schedule add --cron '0 4 * * 1' --id live-checks --catch-up 3d -- /bin/zsh -lic tools/live-checks

  The interactive login shell is there for its `PATH`, which has to hold `cargo`, `rad`, `npm` and `kan`. A run tests whatever
  that checkout has checked out, and leaves a card it filed uncommitted there.

  **A tier that measures time reads the machine before it judges one.** Everywhere else a loaded machine only
  makes a run slow; in `--perf` it makes the run lie, because those numbers are judged against a checked-in
  baseline and a benchmark that spent its time waiting for a core reports a regression nothing in the code caused.
  So `--perf` refuses above a one-minute load average of the machine's *performance* core count - past that many
  runnable threads the scheduler starts handing work to the slower cores - and `--perf --anyway` measures without
  gating for anyone who wants the numbers regardless. Refusing is defensible there and nowhere else, so nowhere
  else does it.

  **A red gate says what load it ran at.** Several worktrees running the gate at once is a normal way to work
  here, and it takes a machine far past its fast cores: one night four gate failures on main in a row were each
  a different test that passed alone, at load 13 to 62. A failure that reads as a broken test teaches an agent to
  re-run the whole gate, which settles nothing either way. So the gate neither refuses a loaded machine nor
  stretches its deadlines. Instead it runs a failed test again itself (below), and prints a command per failing
  test binary that re-runs only the tests that failed. And when the one-minute load reached the performance-core
  count at any point, sampled at the start and every five seconds through the Rust suite, it says so, with the
  peak. One test binary's failure stops no other, and a red Rust suite does not keep the Swift suite or the checks
  beside them from running, so the end of a red run names everything that failed.

  **A test that fails and then passes alone is flaky, and a flaky test is a bug.** Of the 30 gates run while
  0.31.0 was built, 19 were red, and all but three of those on tests that then passed alone. Finding that out by
  hand took 10 to 80 minutes each time. So once every binary has finished, `tools/run-tests.py` runs each
  failed test again with nothing beside it. One that fails again has failed, and the gate is red. One that passes
  twice is flaky: the gate is not red for it, and names it last, just above the verdict. In GitHub Actions it is
  also a warning annotation. The rerun only says which kind of failure this is. Passing alone shows that a test
  can pass, not that Zeno has no race, so a flaky test gets a card and a fix the same day.

  Some failures are never called flaky. A test that hung is not run again, nor is any test of a binary that was
  ended for hanging or that crashed without naming one. And past ten failures none is run again, because that is
  a broken commit or machine. Every test that failed, flaky or not, is a line of JSON in
  `target/gate/failed-tests-<uuid>.jsonl`, with what it printed the first time and the load then.

  The Linux suites go by the same rules, in `./dev --linux` and in `gate.yml`, since `tools/linux-run/ci` shares them
  (`tools/failed_tests.py`). The Swift tests run again by the same rules too, through `tools/run-swift-tests.py`. It takes the names of
  failed tests from Swift Testing's event stream, because `swift test --filter` does not match the names a run prints.

  `tools/linux-run/ci` ends a binary once no test in it has finished for 180 seconds, which is as long as one test may
  take on a Mac with no earlier time to go by. It prints `HUNG` and the tests that were running, fails them, and goes
  on to the next binary. It sets no limit on the whole binary, as the Mac's runner does, because no times are kept there
  to base one on. What else the binary prints does not count, since a daemon that a hung test started goes on printing.

  The `gate.yml` and `--on` archives omit debug sections, which leaves assertion locations intact and
  reduces backtrace frames to function names.

  `tools/run-swift-tests.py` ends the Swift run by the same limit: once its event stream has said nothing for 180
  seconds, it kills `swift test` and every process under it. Swift Testing starts nearly every test at once, so a test
  that blocks the main thread leaves hundreds unfinished. To tell which one hung, the runner first takes the stacks of
  the test program with macOS's `sample`, and names the unfinished tests whose functions are on them. If there are
  none, it names every unfinished test, unless more than ten are.

  **`./dev --stress` finds flaky tests before a gate does.** Six different tests that depend on timing failed on the
  day 0.31.0 was released, each passing when run again, and five had a race of their own. The tier runs the Rust suite
  three times with little CPU to go round, and lists what failed. A test that limits how long something may take fails
  there too, without being wrong.

  **The gate times a program's start before it runs a test.** Three full gates failed on an idle machine because
  587,000 files in `target/debug/deps` made every test binary take 25 seconds to start, and it took nine hours to
  find that out, since load was all a red run talked about. `tools/launch-time.py` now starts a fresh copy of a
  small test binary there and a fresh script before test discovery, says how long each took, and warns when either
  is slow (2 seconds and 1), naming the likely cause. A red run repeats the warning. It fails nothing.

  Nearly all of those files were object files that rustc kept for their line numbers. The dev profile in `Cargo.toml`
  now has it keep none, and says what a backtrace loses by it. `./dev` also clears the debug build of a checkout that
  holds 10,000 files there.

  **A test does not make a program it could share.** macOS checks each new program the first time it starts, one at a
  time for the whole machine, so a suite that makes many slows the tests of every checkout. Ten minutes of one
  checkout repeating three tests that each copy `zeno` left another waiting 370 s to list its tests. Write a stand-in
  script once and symlink to it wherever a test needs one, as `zeno_harness::write_script` does. A hard link to a
  script is checked again.

  Each run keeps its timing marks in `target/gate/steps-<uuid>.txt`, including a failed run. Two
  invocations in one checkout therefore print separate timing tables. Each footer prints its
  file's path.

  Every run says what the machine was doing, narrowed flags included, because the failure this guards against is
  not a red run but a plausible one: seventy-four minutes of a machine with seven of its ten cores eaten by
  orphaned background loops read as nothing worse than a gate taking half an hour, which is not obviously wrong
  for a run that builds two toolchains. The baseline records the same sample, so a comparison can say whether the
  two runs were measured under conditions that resemble each other at all. `./dev --doctor` is the other half:
  load says the machine is busy, and the doctor says what is on it - the daemons and containers this repo's own
  tooling leaves behind, and what is currently eating the CPU.
- **One test binary per crate.** A crate's integration tests are modules of `tests/<name>/main.rs`, beside the
  `support` module they share, rather than a binary per file. Every binary links the crate and its dependencies
  again, and macOS scans each new one before its first run, so 154 of them spent much of a gate linking and listing
  rather than testing. What it costs is a shared process: whatever one test sets for the process, every test in its
  binary sees. So no test sets the environment. The settings the seam reads from it for the suite's sake are set
  through `zeno::testing` and put back by `fresh_session`, and a test that uses the seam's one session takes that
  turn first; a bridge test's `Typing` takes it for you. A test that needs a process of its own stays a top-level
  file, which cargo builds as its own binary, and says why at the top: `zeno-seam/tests/named_daemon.rs` sets
  `HOME`, and `zeno-daemon-client/tests/log_relay.rs` installs the process's log sink. A file without its `mod`
  line compiles to nothing and the gate stays green, so `tools/test-mods.py` fails the gate on one, here or in a
  crate's `src/`, where a `tests.rs` whose `#[cfg(test)] mod tests;` is missing goes as quietly.
- **The gate runs the binaries side by side.** `cargo test` runs one test binary at a time, and the seam's tests
  take turns for its one session, so the suite spent 400 s mostly waiting with cores idle. `./dev` runs the
  binaries itself instead (`tools/run-tests.py`), 2.4 jobs to a core: the seam's and the daemon's tests
  each in a process of their own, every other binary whole, the longest known first. That took the suite to about
  105 s with the tests unchanged, because they mostly wait - sixteen at once on a ten-core Mac kept two cores busy
  on average. It is also more load than a binary at a time, so a test that reads a file the moment something else
  writes it meets that race sooner here than under `cargo test`, as the fake agent's pid file did.
  Each job has a deadline of three times its last successful duration, with a floor of 240 s for whole
  binaries and doc tests and 180 s for split tests. The runner keeps those times in the ignored
  `target/gate/test-times.json`. Fresh checkouts without the file use the floors. At the
  deadline the runner ends the job's process group, prints `HUNG`, and fails the gate. It names the
  exact split test or any unfinished tests libtest has named in a whole binary's output. The failure
  report includes its output and a rerun command that also covers tests that failed before the hang.
  A run in which no test ran at all fails too.
  No hosted CI runs. The gate runs on a contributor's Mac, and `./release` runs it again before it publishes, with
  `./dev --linux` for the Linux suites, which run only on the architecture docker runs natively. `./dev --linux --on`
  is how the other one gets tested.
  `.github/workflows/gate.yml` can still be started by hand once GitHub Actions is turned on for the repository. Its
  jobs together run what `./dev` runs locally plus the Linux suites:
  `build` runs style, macOS build, clippy, the gate's own tests, static checks, discovery, doc tests and Swift
  tests, then packs the Rust test binaries (`tools/pack-macos-tests.py`) for parallel `rust-tests` shards (`tools/run-tests.py
  --manifest --shard`), while `linux-build` cross-compiles and packs the Linux suites beside it for sharded
  `linux` runners (`tools/linux-run/ci --shard`). A final `gate` job (`tools/verify-ci-shards.py`) runs whatever
  happened to the others, and fails unless each passed, all shards reported and their test counts sum to the
  discovered totals for macOS and both Linux architectures.
- **`./dev --changed` runs the suites a change can break.** Before it, the choice was the whole gate or a list of
  `cargo test -p` commands worked out by hand. While 0.31.0 was built such a list was written about 30 times, and twice
  it missed a crate. `tools/changed-suites.py` now writes it. A crate's suite runs when one of the crate's files
  changed, when a crate it is built from did, or when its source names a changed file by path, as zeno-cli's does
  `docs/cli/msg.md`. Swift's runs by the same rule. What neither cargo nor the source says is in that script's tables:
  zeno-harness runs zeno-daemon's binary, so a change to the daemon runs every suite that starts one.

  The daemon's integration tests are most of a run, about 280 s on a busy ten-core Mac. So when all that changed of
  the daemon is modules of that test binary with nothing `pub` in them, only those modules' tests run from it. No
  other module can use a module with nothing `pub`, so no other test can break. The
  exception is `migration`, which reads the others' source and so always runs.

  It never guesses. A changed file that nothing covers is refused, and the gate fails if any file in the repository is
  like that. A change of nothing but prose no suite reads, such as this file, passes after style and lint. It builds
  and lints every crate, since cargo repeats only what changed, and leaves out the Linux builds, the app, and the checks
  that no suite has quietly lost its tests. One of those checks holds the number of skipped Rust tests to
  `SKIPPED_SUITES` in `dev`. `--changed` runs it when an `#[ignore]`, an ignored doc example, or a count in
  that table changes. It also counts when any line of a Rust attribute changes in a file with an ignored
  test, including a condition split across lines. The check misses a `cfg` on a `mod` declaration in a
  separate file that contains no ignored tests. Listing skipped tests compiles every crate's tests.

  Run `./dev --contract` in a logged-in macOS GUI session before landing changes to app launch,
  bundle contents, real terminal surfaces, or the contract tests themselves. `./dev --changed`
  prints a reminder when it recognizes a changed path in those areas. Also run the contract tier
  when you change the bundle recipe in `dev`, where the path alone can't tell which step changed.
  This tier launches the app against a real daemon and runs `SurfaceGUITests` with real libghostty
  surfaces. It launches copies under `/tmp`, because macOS asks the person at the Mac before an app
  may read an external drive, where `zeno.cache` can put the build directory.

  Run `./dev --linux` before landing a change to the daemon, detection, messaging or their tests, since a test can
  pass on the Mac and fail every time on Linux. `./dev --changed` reminds of this too. In a new daemon test, wait for
  the shell's prompt before typing into a pane: on Linux, text typed earlier can put a command's output behind it.

  **An unformatted commit is refused when it is made.** Two gates in the 0.31.0 build failed at their style step, and
  each cost a whole gate's wait. So `./dev` installs a pre-commit hook, `tools/pre-commit`, which formats what is
  staged and refuses the commit if that differs. It takes a fraction of a second, and it runs no clippy, which would
  take too long. It checks a merge or a cherry-pick whose conflict somebody resolved, but git does not run it for
  `git rebase --continue`, so run `./dev -l` after one.

  **Run `./dev -l` after cherry-picking more than one branch, before `./dev --changed`.** Branches that each pass clippy
  can fail it together: one makes another's `#[expect]` unnecessary, or several lengthen the same function past clippy's
  limit.

  **The gate's own tools have tests too**, which `tools/gate-tests.py` runs side by side in the test step. They used
  to run one after another in the style step, which grew from 7 seconds to 45. Its table says which files each one
  reads, and `--changed` runs a test when one of those changed, or all of them for a tool no row names.
- **A Swift test that points the seam somewhere holds it while it does.** `Core.dispatcher` is one mutable global
  for the process, so a test that swaps it is writing where every other test reads. These tests all run on the main
  actor and so are never truly concurrent - but a test that awaits gives the actor up, and another test's recorder
  can be installed underneath it before it comes back. A find test stayed flaky that way until its author stopped
  awaiting between setting the global and using it, and the failure read as the feature under test being broken
  (kan a_2LMRCjcSV). So `@Test(.ownsTheSeam)` - or one annotation on the suite - holds the seam for the length of
  one test and puts back what it found, and `seam(_:)` is the only door: it reports a test that swaps the global
  without holding it, rather than leaving the next flake to say so. What that gives up is interleaving rather than
  parallelism, which is the bug rather than the throughput.
- **The suite proves itself.** A bug fix lands as a failing test first, then the fix - two commits, so running the
  test at each shows red then green (cmux's discipline). Guard against silently skipped tests. Performance is measured against cardinality
  budgets separately; a functional green is never a performance claim.

The seams these tests inject at, and the oracles they read, are defined in `architecture.md` (seams and test hooks).

## QA runs

The suite checks what somebody thought to check. A QA run looks for the rest: agents with different goals each
explore a throwaway Zeno in a macOS sandbox, a second agent repeats what the first one found from its steps alone,
and only then does it become a card. `tools/qa/README.md` says how to start one and what the sandbox stops, and
`tools/qa/ORCHESTRATOR.md` is for the agent that runs a night of it. No gate runs one, since the agents reach a
model. The gate does run the tests of its findings and of the process that ends everything in a box.

**Run `tools/qa/box-test.py` and `tools/qa/stand-in-test.py` after changing the sandbox, the stand-in agent or a
charter's config.** They start real boxes, and the gate leaves them out: with three copies at once on a Mac's
efficiency cores, the stand-in's test failed 1 run in 15, on an agent that exited with an error and was never read
as `crashed`.

## The UI contact sheet

`./dev --ui-sheet` draws 13 window states in one captioned PNG for visual review. It checks that a
ring's top edge is brighter with its light there than with the light half a lap away, and that pixels around the split
change from the start to the end of the push. Each comparison uses two captures from the same run.
The sheet runs on request, outside the gate.

Run it after changing anything drawn in the window - the sidebar, pane headers, borders, overlay cards, colors,
pane animations - and open what it wrote. `./dev --changed` reminds you when a change touches `Sources/ZenoMac/`.
The sheet goes to `target/ui-sheet/contact-sheet.png`, or wherever `--out` says, and each tile at twice its point
size to a directory of the same name beside it. An agent reads the sheet with its image-reading file tool for the
whole picture, then reads the tile it changed for detail, since a tool that shrinks a large image loses a header's
text. The tiles are:

| Tile | Size (pt) | What it is for |
|---|---|---|
| Dark, standard width | 1280×800 | sidebar, a four-pane split, the top-left header's drag pill and menu button, a program's progress bar, a colored tab and pane |
| Dark, narrow width | 760×560 | how headers truncate and what the sidebar gives up |
| Light, standard width | 1280×800 | chrome contrast on a light terminal |
| Sidebar hidden | 1280×800 | the traffic lights over the top-left header |
| Ring, light on top and far | 1280×800 | an emphasis ring with its light at two places on its lap, with a card and a spotlight over a busy grid |
| Split start, midway and end | 1280×800 | the first, middle and final frames of a push |
| Zoom, unzoom, float and move midway | 1280×800 | which pane is on top partway, what shows behind it, and that no terminal is stretched |

Each tile is a real `ZenoWindow` handed a roster, agent states and a pane tree as the core would send them, with a
recording seam answering its requests (`Tests/ZenoMacTests/UIContactSheetScenes.swift`). In place of libghostty,
each pane gets a `PaneSurface` that draws nothing and a view under it that paints colored shell, build and agent
output. The window is never put on screen: `cacheDisplay(in:to:)` draws its frame view, traffic lights included,
into a bitmap, so no Screen Recording permission is asked for. It is a Swift test because the suite's fixtures
already stand up a window. `ZENO_UI_SHEET` names the PNG and enables it, and without it the gate lists it as
skipped. A new variant is a new entry in `SheetVariant.all`.

To choose between several looks for something, on screen and moving, use a mock instead (`docs/mocks.md`).

## The UI map

`tools/ui-map/ui-map` draws several hundred of the window's states and lists the strings Zeno shows, on a board in a
browser where a person annotates them. It is for walking through the whole UI now and then, where the contact sheet is
for checking one change. The map describes one commit and is brought up to date on request
(`tools/ui-map/UPDATING.md`). `Package.swift` leaves its screens in `Tests/ZenoMacTests/UIMap/` out of the test build
unless `ZENO_UI_MAP` is set, so a change to a view never has to update them.

## The real app, headless

`zeno --headless` runs the whole app with windows nobody sees, so a change can be tried end to end on a Mac somebody
is using, several at a time. `zeno window screenshot` pictures a window, terminals included, and `zeno input` clicks,
drags and types in it. `docs/cli/headless.md` is how to start one and what it cannot tell you.

It works by exchanging the AppKit methods that reach the window server for ones that tell `HeadlessScreen`
(`Sources/ZenoMac/Headless/`). Two things follow for new code in the shell:

- An AppKit call that shows something and is not in `HeadlessIntercepts` puts a window on the person's screen. The app
  asks the window server about its own windows once a second and ends itself on finding one, and the log line,
  `headless.window_shown`, says what to look for.
- What is not a method - a C function such as `NSBeep`, or a window another process owns, such as an open panel -
  cannot be exchanged. Each is called from one file, which asks `Headless.isOn`, and `HeadlessTests` fails when a
  second file calls one.

A test that needs a window to believe it is shown runs in an exit test, because the exchange lasts as long as its
process (`WindowPictureTests`, `SyntheticInputTests`).

`tools/headless-check` drives two headless Zenos of this checkout's build at once: it types in each, clicks, splits a
pane from a chord and from a menu, drags a divider and saves a picture. It takes under a minute after `./dev -b` and is
not in the gate. Run it after changing the shell's windows, menus or input.

## The conformance corpus

Three things go wrong with tests-as-data, and each is answered by something that fails the build rather than by
good intentions.

**The reasoning evaporates.** A test named "an arrow is handed to the daemon, not encoded here", with a comment
explaining that application cursor mode is invisible from the app and a guess produces bytes a pager rejects, is
the best documentation in this repo. A row in a table is not. So every case carries a `why`, and a driver **fails
a case whose `why` is missing or empty** - the same standing as an empty suite. Cases are JSON, one file per
concept, because prose survives it and both languages parse it without a dependency.

**A wrong oracle gets agreed on twice.** If the corpus is wrong, every implementation passes and every
implementation is wrong. Each file declares its `source`:

- `recorded` - captured from real libghostty-vt, a real terminal, or real herdr when Zeno ran it. Carries the
  command that regenerates it, so it can be re-derived rather than believed.
- `ported` - lifted from an existing suite. Trusted exactly as far as that implementation was, which is the honest
  label for most of an extraction.
- `authored` - our own policy, with a citation. Zeno's keymap defaults have no oracle beyond ghostty's config;
  saying so is better than implying a verification we do not have.

And the rule that makes the corpus a spec rather than a record of one implementation's habits: **when two
implementations disagree on a case, the corpus is never edited to match whichever is louder.** The answer comes
from a recording or from a dependency's source, and the commit says which.

**A file whose subject is narrower than JSON says so.** JSON has one number type, and a case written `0.05`
against a quantity the wire carries as an `f32` never matches - the driver answers `0.05000000074505806`, and the
only decimals left writable are the ones binary spells exactly. Putting the long form in the file would fix the
comparison and cost the corpus the thing it is for. So a file may declare `numbers` as `f32`, and both sides are
narrowed before they are compared. Declared per file rather than assumed everywhere, because narrowing is a loss:
under `f32`, two numbers differing past the seventh digit become one.

**A red suite becomes a scavenger hunt.** A failing row is worse to debug than a failing named test unless the
driver is built for it. Failure output names the file, the case, the `why` - included precisely because that is
the moment it is needed - then input, expected, actual, and the first difference. Bytes render readably: `ESC [ A`,
not `[27, 91, 65]`. The driver's own output is tested, like any other thing whose failure mode is silence.

And the hazard all three share: a corpus no driver reads is the silently-skipped suite in a new costume. So the
gate checks that every corpus file is claimed by a driver, that every driver reports how many cases it ran, and
that the count is never zero.

**Snapshots are oracles too**, so they live beside the cases in `corpus/snapshots/` rather than under one
language's tests. Some behavior is one matrix with one reason rather than N behaviors with N justifications - what
nineteen common keystrokes encode to under each keyboard protocol - and a rendered file is the honest shape for
that. Both implementations read the same bytes, which is what makes "the port did not have to re-record them"
worth anything: a snapshot that gets regenerated to make a rewrite pass was never an oracle.

**What a snapshot renders is data too**, in a `survey` section beside the cases. The rendering belongs to the driver,
but the inputs to it are the corpus's to state: a keystroke list left in one language's tests is nineteen entries the
next language re-types, and then a snapshot both languages agree on says nothing about a list only one of them has. A
survey argues its reason once - that is the whole argument for it not being cases - so the per-case `why` rule does not
apply to it, and the gate holds it to a `why` of its own instead.

**What stays native.** Not everything should be data, and forcing it produces an unreadable pseudo-language. The
line falls where behavior stops being expressible in Zeno's vocabulary: driving an `NSView` with a synthesized
`NSEvent`, or proving that two processes appending to one log file never tear a line. Translation *into* the
vocabulary is the hybrid case - a macOS driver maps `NSEvent` to a `KeyEvent` and asserts against a portable
expectation, and a GTK shell would write its own table producing the same `KeyEvent`.

**The API's corpus is conversations.** `corpus/conformance/api-*.json` holds what a program and the daemon say to each
other over the API (MIP-10, Fencil: `public-api-own-schema-and-version`), one file per concept. Requests and answers
are written in protobuf's canonical JSON for `zeno_api.proto`, which every protobuf library reads, so a daemon or
client written in another language can be held to the same cases with its own `protojson`. The driver,
`crates/zeno-daemon/tests/daemon/api_corpus.rs`, encodes and decodes through the schema alone rather than through the
generated Rust types. A case's `given` is the daemon it starts on, `{"daemon": {}}` or `{"daemon": {"detecting": true}}`
(with optional `"trust_osc_7501": true` to opt the fake agent into OSC 7501 fallback while process-only) for one that
detects agents, and its `expect` is the conversation, played in order:

- `{"as": "a", "hello": {...}, "heard": [...]}` dials a new connection for client `a` and reads its HelloAnswer.
- `{"as": "a", "send": {...}, "heard": [...]}` sends a Request and reads up to and including the answer carrying its
  correlation id. With `"then": "hang_up"` instead of `heard`, it hangs up without reading.
- `{"as": "a", "read": n, "heard": [...]}` reads `n` messages. With `"passing": {...}` it passes over any message that
  matches that and not the next one expected, for the changes a pane makes on its own while its program starts.
- `{"as": "a", "hang_up": true}` closes the connection.
- Steps around clients include `{"daemon": "hand_off"}`, `{"daemon": "restart"}` (an orderly stop
  and start), and `{"pane": "p1", "made": true}` for a new terminal.
  `{"pane": "paper", "canvas": "Notes"}` makes a Markdown canvas with that title.
  `{"pane": "discussion", "conversation": "review"}` makes a pane for a group on the test daemon.
  `{"pane": "p1", "closed": true}` closes a pane, and `{"pane": "p1", "shows": "text"}` waits until its screen holds the
  text, `{"pane": "p1", "agent": "started"}` and the states `working`, `blocked` and `idle`, `{"pane": "p1",
  "seen": true}` to mark a finished pane seen, `{"pane": "p1", "report": {"agent": "claude", "state": "working"}}`
  for a hook state report, `{"pane": "c1", "conversation": {"daemon_id": "local", "group": "review"}}` to open a
  conversation pane, `{"pane": "p1", "session": "s-1"}`, the pane's agent reporting its session as its adapter does, `{"agent": "a", "joins": "g"}`,
  `{"agent": "a", "posts": "body", "to": [...]}`, which may also offer `"answers": [...]` or answer with
  `"answering": {"question": 4, "answer": "Yes"}`, and as `"agent": "@human"` is the desk's post, `{"agent": "a",
  "reads": "g"}`, `{"agent": "a", "deletes": "g"}`, `{"human": "reads", "group": "g"}` at the desk, and `{"app": "attending"}` and `{"app": "gone"}`.
  Each finishes before the next step starts; a restart, once the daemon says it has brought back what it saved.

A client hears nothing the case does not say. After the last step, each client still connected is sent a request no
daemon serves and must hear only its refusal, apart from what a `passing` it declared allows, and a client told it is
over, by a refused Hello or an Ended, must hear its connection end. A request rather than a pause, so everything the
daemon sent before it is read and the check never waits on a clock; something the daemon sends later still than that
goes unseen. The driver also holds every frame a client hears, the ones `passing` passes over included, to the
numbering the schema promises: each event one past the last in its subscription's epoch, each answer through the last
event heard, and each end at it. Either fault is written into the conversation as played, so it fails like any other
difference, and an event's `number` can be `"*"` where a pane's own changes make the count vary.

What differs from run to run is written as a token. `"*"` is any value that is there, and `"?"` any value or none, for
a field a pane fills when its program gets to it, such as a title. `"$name"` binds a whole value the first time it is
heard and must be equal every time after, and is replaced by that value in what is sent; two names never bind one
value, so a second subscription's `"$second"` epoch that repeated `"$first"` fails. `"${name}"` inside a string is a
bound value's text. `api`, the version the client speaks, and `scratch`, a directory of the case's own, are bound
before the first step. Everything else is compared exactly, so a field the daemon starts filling fails the case, and
prose a program is told not to parse, `reason` and `detail`, is written `"*"`.

**An answer changes only with a break the daemon admits to.** Played by the commit that wrote it, a corpus can always
be edited to agree. So `./release`, once its gate has passed, copies the API's files into `corpus/api-baseline/` with
the schema they were recorded against and a `VERSION` naming the API version it ships them as, and while the daemon
still serves clients of that version (`SERVES_FROM` in `crates/zeno-api/src/version.rs` is no newer), every shipped
case must be in the corpus with the same `given` and `expect`, but for what a client of that version skips. Its `why`
may be reworded; a message the daemon sends may hold a field the shipped schema did not have, while what the client
sends stays as shipped, since an old client cannot send a new field; and a list under `features` may gain entries,
since a client asks the Welcome what is served. A field the shipped schema had and the case did not show was
at its zero, so its being set now is a change, and so is a message the shipped conversation did not hear, even an event
of a kind that schema lacked, since it takes a number and moves every number after it. An answer a release recorded
changes, then, in the change that moves the oldest version served past it, which is the API's rule until 1.0 (MIP-10,
Fencil: `contracts-stay-0x`, `public-api-own-schema-and-version`): raising the minor alone does not free it, because
every change to the schema does that and the old client is still welcomed. Adding a case is a conversation added to a
file; a new file is a three-line test in the driver naming it, which is what `corpus-lint` holds it to.
