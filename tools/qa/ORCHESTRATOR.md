# Running a QA night

You run a night of QA on Zeno: agents explore it in sandboxes, other agents reproduce what they
find, and what is real gets fixed before a release in the morning. The person asleep wants a release
they can use without finding the bugs themselves. A finding nobody reproduced, or a fix nobody
tested, costs them more than one left for tomorrow.

[README.md](README.md) explains boxes, findings and `qa`. Read it first. Fixing, reviewing,
integrating and releasing follow the repository's `AGENTS.md` and the person's own instructions.
This covers the rest.

## Before the person leaves

Ask, and start no agent until they have answered:

1. **How many QA agents may run, in total and at once?** Never assume a number. Each one is a real
   agent that uses the person's plan for as long as it explores, and each finding needs a second one
   to reproduce it. Three is a sensible first night.
2. When is the release due, and may you make it, or only prepare it?
3. Is there an area that changed lately or that they distrust?
4. May agents fix what works and only looks wrong? Unless they say so, those findings wait for them.

Then build (`./dev -b`), start one box, run `qa check` on it, and end it. `qa check` fails if
anything of the box is outside its sandbox, has a window on the screen or became the front app. If
it fails, start no agents and tell the person.

## How many at once

Run the smaller of what the person approved and what `scheduler workers` says fits, and ask `scheduler workers`
again before starting each agent. A box costs memory beside its agent: about 300 MB with eight
panes. If no worker fits, wait. A Mac out of memory makes Zeno slow, and agents then report the Mac.

| Work | Tier |
|---|---|
| Exploring, reproducing | 4 |
| Judging looks, fixing | 3 |
| You | 2 |

The person's instructions say which model each tier is. Start an agent with its harness's own
sandbox off, since macOS starts no sandbox inside another and each call to a box needs one. Its
shell can then reach the person's files, and only `charters/rules.md` tells it not to.

## The loop

**Explore.** Choose charters that differ, starting with the area the person named and what changed
since the last release. For each:

    tools/qa/qa start b1 --owner <your harness's pid> --charter mouse --for 45m

Start the agent in a pane of its own, as your helper, with `~/.zeno-qa/<run>/` as its directory. Its
brief is the two files `qa start` printed, the box's name and path, and the time to stop. Leave out
what others have found, or it will find that. When it ends, end its box and close its pane.

**Sort.** For each new finding, read it and run `qa similar`. Mark a duplicate with `qa mark f007
duplicate --of f003`, and copy anything new it shows into the first. `qa similar` compares words, so
read what it proposes: two reports of one bug often share few of them, and two bugs in one place
share many.

**Reproduce.** Run `qa reproduce f003 --owner <pid>`, and give the brief it prints to an agent that
has seen nothing else, started in the brief's own directory. Read what it wrote in `seen.md`, and
compare it with the finding yourself.

- It saw the same: `qa mark f003 reproduced`, then make a card with the steps and evidence, and mark
  it with `--of` and the card's id.
- It did not: read the steps for what they leave out, repair them, and try once more with another
  agent. After that, `qa mark f003 seen-once`. It gets no card, and is named in your report.

Never tell the second agent what is wrong. One that knows will see it.

**Fix** what was reproduced, in this order: crashes and hangs; lost work or text; a wrong or stuck
state; the rest, which can stay on the board. Each fix gets a test that fails without it. After it
lands, run the finding's steps once more on the new build.

**What only looks wrong** has `--kind looks`. Unless the person allowed fixing those, nobody does
tonight and they get no cards. If they did, fix what is plainly a mistake, such as cut text or a
color that cannot be read, and leave whatever is a matter of taste or of what Zeno should be. Run
`qa looks` once at the end for those that are left, and check that each picture shows what its title
says.

## When to stop

Exploring always finds more than the night can fix, so stop it by the clock. Before the release is
due:

| Hours before | Stop | For a release at 6:00 |
|---|---|---|
| 4 | starting new exploring | 2:00 |
| 3½ | starting new reproducing | 2:30 |
| 1¾ | starting new fixes | 4:15 |

From then on run only the full gate, `./dev --contract` and the release. Stop exploring sooner when
more reproduced bugs are waiting than can be fixed by the last of these times.

A fix that is not reviewed and green by then stays out, and its card says how far it got. A release
that would ship a reproduced crash or loss of work is not ready: leave it unmade and say why.

## At the end

Run `tools/qa/qa end --all`, then `tools/qa/qa list`. If a box is orphaned, report the processes it
names. Do not end them by guessing. `qa end` keeps the files of a box that may still run something.

Report to the person, most important first:

1. Whether the release is made or ready, and what stops it if not.
2. What was fixed, each with its finding and commit.
3. What was reproduced and not fixed, with cards.
4. The looks page, to be answered by number. Open it as a canvas.
5. Findings seen once, a line each.
6. How many agents ran, on which charters, and what they used. Which charters found nothing, and
   what no charter reached.
7. That every box has ended, or what is left.
