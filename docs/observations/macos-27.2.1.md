# macOS permissions at 27.2.1

What happens to a pane's permissions when the app its daemon was started from is moved, replaced or
deleted, and what gives them back.

Measured 2026-12-14 on macOS 27.2.1 / arm64. `tools/tcc-probe/handoff` builds throwaway apps in the
shape of Zeno's, hands over from one daemon to another, and records which app macOS charges each
part to. Its transcript is `corpus/macos-27.2.1/handoff-app-gone.txt`. Section 3 reads
`app-deleted-volume.txt` beside it, the log of a Zeno this happened to. Section 5 was measured on
2026-12-21, by `tools/tcc-probe/names` with throwaway apps and `tools/tcc-probe/granted` with the
Zeno installed on one machine, which its owner had granted Screen Recording and Accessibility.

`macos-26.4.1.md` explains the responsible process and why Launch Services starts the daemon. Both
still hold. This file corrects its section 9, which found that panes keep their app through a handoff
and did not ask what happens once that app is gone.

## 1. How to ask which app a process is charged to

`responsibility_get_attribution_for_audittoken` returns the app's path and its signing identifier. It
needs no entitlement and answers about other processes as well as the caller. It takes a pointer to
an audit token and a zero, and reads only the token's pid and pid version. Both are private: the
function is in libquarantine, and Apple documents nothing about it.

It answers what `responsibility_get_pid_responsible_for_pid` cannot. That call returns "itself" for
every process that outlives a handoff, as 26.4.1's section 9 recorded, while tccd goes on charging the
first daemon's app.

## 2. A pane loses its permissions once the app's file and its path are both gone

macOS records the app's file and its path when the daemon starts, and every process started under that
daemon inherits both. A handoff starts the new daemon as a child of the old one, so the new daemon
and its panes inherit them too. tccd opens the file by its id, and falls back to the path:

| the first daemon's app | a pane is judged as |
|---|---|
| stays where it is | the outer app |
| is moved | the moved app, at its new place |
| is replaced at the same path, and the old file kept | the old app, where it was moved to |
| is replaced at the same path, and the old file deleted | the app now at that path |
| is deleted, with nothing at its path | **the program asking, by its own path** |
| is deleted, with a link at its path to the new app | the outer app |

The outer app is the one the helper is nested in, as `ZenoDaemon.app` is in `Zeno.app`. This table
is of the Developer Tool check. Section 5 has when other permissions reach the outer app. The moved
and replaced rows name the helper itself only because the probe moves it out of its outer app, or
replaces it without signing the outer app again. An update moves `Zeno.app` whole.

The fifth row is the fault. tccd logs `Failed to fetch responsible file descriptor: [2: No such file or
directory]` and a grant given to Zeno is not consulted.

So an update that keeps the helper's name does no harm, and one that renames it breaks every open pane
once the old copy of the app is deleted. Until then nothing is wrong, which can put days between the
update and the first refusal.

## 3. What the refusal looks like

Zeno 0.32.0 renamed `ZenoSessions.app` to `ZenoDaemon.app`. On one machine, 153 processes were
still charged to the old name on 2026-12-14. What they met on an external drive depended on the program,
since each was judged by its own path:

- `eza` raised a prompt under its own path.
- `atlas` was allowed, on a consent it had been given itself.
- `mkdir` and `diskutil` were refused with no prompt. tccd logs `Policy disallows prompt` for programs
  that ship with macOS. They print "Operation not permitted", which reads as a failing drive.

**Full Disk Access for ZenoDaemon did not reach an open pane.** Two minutes after it was turned on, a
program in a pane asked for it, was judged by its own path, and was refused.

**Access to the drive came back anyway, and why is not known.** After the volume was mounted again, one
program in a pane was allowed it, on a consent given earlier. tccd was asked nothing more about
removable volumes in the fifteen minutes recorded after that, while programs it had refused before
wrote to the drive. That fits macOS remembering the answer for everything charged to the same app until
the volume is next mounted. Nothing here tested it.

## 4. A daemon can take its own app's identity without ending

`responsibility_spawnattrs_setdisclaim` makes a spawned process its own responsible process. Set
together with `POSIX_SPAWN_SETEXEC`, which replaces the calling process instead of starting another, it
lets a process change what it is charged to: the pid, the parent and the open descriptors stay.

In the `-own` rows of the transcript the new daemon does this as it starts. It and the panes it makes
are then charged to the new app, by the call in section 1. tccd judged the daemon as the outer app, as
it judged one Launch Services started. It logged no check for the new panes in these rows, so that a
grant to Zeno reaches them is inferred: in the `opened` rows, a pane charged to the same app was
judged as the outer app.

It changes nothing for processes already running. A pane that lived through the handoff stays charged
to the old app, and so does everything started in it.

## 5. Which grant reaches a pane depends on the permission and on the app's name

A pane is charged to the helper, `ZenoDaemon.app`. Whether macOS then looks for a grant to the app
around it differs by permission:

| the outer app's name | Screen Recording is judged as | Accessibility is judged as |
|---|---|---|
| `Outer.app`, `Outer-0.35.0.app` | the outer app | the helper |
| `Outer.app.0.35.0`, `Outer.app_20261221-160000` | **the helper** | the helper |

**Screen Recording reaches the outer app only while its name ends in `.app`.** macOS looks at the name
the app has now, so renaming it changes the answer for panes already open. The `mended` arm gained the
outer app this way and the `trashed` arm lost it.

**Accessibility never reaches the outer app.** A grant to Zeno does nothing for a pane. The grant has to
be to Zeno Daemon. An executable beside the outer app's own, in its `Contents/MacOS`, was judged as the
outer app for both permissions, which is what one grant for both would take.

**This is how a real Zeno lost its grant.** An installer had moved the old app aside as
`Zeno.app.0.35.0` and handed its panes to newer daemons, which inherited it. With Screen Recording
granted to Zeno (`granted.txt`):

| a pane of | has Screen Recording |
|---|---|
| a daemon Launch Services started from `Zeno.app` | yes |
| the same daemon, started as its own app as in section 4 | yes |
| a daemon started from `Zeno-0.36.0.app`, and the one it handed over to | yes |
| a daemon started from `Zeno.app.0.35.0`, and the one it handed over to | **no** |

**The path macOS reports did not show it.** The call in section 1 returns the path recorded when the
first daemon started. For the everyday daemon that was `/Applications/Zeno.app`, the same as the
installed app's, while tccd judged it at `Zeno.app.0.35.0`. `responsibility_identity_open_binary_fd`
opens the judged file, and failed with EPERM here. tccd is an Apple program with entitlements that
Zeno cannot have, which is probably why it succeeds there.

**Renaming the copy mended the panes already open.** Once it was called `Zeno-0.35.0.app` and Zeno Daemon
was turned on for Accessibility, a program in a pane from before both captured the screen, read other
apps' window titles, and read the frontmost app's name through the Accessibility API. Nothing was
restarted. tccd judged the first as `dev.amterp.zeno` and the last as `dev.amterp.zeno.daemon`. The
machine's owner reports that the first capture also raised a prompt about direct access to the screen and
system audio, which named Zeno Daemon, and that they allowed it. This run has no transcript in `corpus/`.

**Asking about Accessibility stores something.** `AXIsProcessTrusted` raises no prompt. For an app with no
entry, tccd stored one, switched off, which is how Zeno Daemon comes to be in the list to turn on. The
scripts therefore do not ask. `accessibility.txt` keeps what drafts of them recorded.

## 6. What is not measured

- **A granted folder or volume.** Sections 2 to 4 rest on the Developer Tool checks macOS makes by itself
  when a program starts. They name the app charged and raise no prompt. Only Screen Recording and
  Accessibility were tried with a real grant.
- **Every other permission.** Which of them reach the outer app, as Screen Recording does, was not asked.
- **A Developer ID, in sections 2 to 4.** The throwaway apps are signed ad hoc.
- **Other versions.** The functions in sections 1 and 4 are private and can change with any release.
  Run `handoff`, `names` and `granted` in `tools/tcc-probe` again after a macOS upgrade.
