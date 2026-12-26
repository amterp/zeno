# Running a QA night

You run a night of QA on Zeno: agents explore it in sandboxes, other agents reproduce what they
find, and what is real becomes a card on the board. It runs before each nightly release, on what is
about to be released. The person asleep wants to know in the morning whether that is fit to ship. A
finding nobody reproduced costs them more than one left out.

[README.md](README.md) explains boxes, findings and `qa`. Read it first. Fixing, reviewing,
integrating and releasing follow the repository's `AGENTS.md` and the person's own instructions.
This covers the rest.

## Before the person leaves

Ask, and start no agent until they have answered:

1. **How many QA agents may run, in total and at once?** Never assume a number. Each one is a real
   agent that uses the person's plan for as long as it explores, and each finding needs a second one
   to reproduce it. Three is a sensible first night.
2. By what hour do they want your report? Do you only file cards, or also fix what you find? Unless
   they say so, fix nothing. If you fix, ask when the release is due, and whether you may make it or
   only prepare it.
3. Is there an area that changed lately or that they distrust?
4. May you file cards for what works and only looks wrong, or fix it? Unless they say so, those
   findings wait for them.

When nothing but the board has changed since the last QA run, say so and run none.

Then build the commit to be released (`./dev -b`), start one box, run `qa check` on it, and end it.
`qa check` fails if anything of the box is outside its sandbox, has a window on the screen or became
the front app. If it fails, start no agents and tell the person.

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
  it with `--of` and the card's id. Set `seen_in` to the version you run, and `blocks_stable` by what
  `kan board describe` says is serious. For one that blocks, look in the history for the version that
  introduced it and set `introduced_in` if you find it.
- It did not: read the steps for what they leave out, repair them, and try once more with another
  agent. After that, `qa mark f003 seen-once`. It gets no card, and is named in your report.

Never tell the second agent what is wrong. One that knows will see it.

**Fix** only if the person said so. Take what was reproduced in this order: crashes and hangs; lost
work or text; a wrong or stuck state; the rest, which can stay on the board. Each fix gets a test
that fails without it. After it lands, run the finding's steps once more on the new build.

**What only looks wrong** has `--kind looks`, and gets no card and no fix unless the person allowed
it. If they did, take only what is plainly a mistake, such as cut text or a color that cannot be
read, and leave whatever is a matter of taste or of what Zeno should be. Run
`qa looks` once at the end for those that are left, and check that each picture shows what its title
says.

## When to stop

If you only file cards, stop exploring in time to reproduce what was found and report by the hour the
person named.

If you also fix, exploring always finds more than the night can fix, so stop it by the clock. Before
the release is due:

| Hours before | Stop | For a release at 6:00 |
|---|---|---|
| 4 | starting new exploring | 2:00 |
| 3½ | starting new reproducing | 2:30 |
| 1¾ | starting new fixes | 4:15 |

From then on run only the full gate, `./dev --contract` and the release. Stop exploring sooner when
more reproduced bugs are waiting than can be fixed by the last of these times.

A fix that is not reviewed and green by then stays out, and its card says how far it got. A release
that would ship a reproduced bug whose card has `blocks_stable=yes` is not ready: leave it unmade and
say why.

## At the end

Run `tools/qa/qa end --all`, then `tools/qa/qa list`. If a box is orphaned, report the processes it
names. Do not end them by guessing. `qa end` keeps the files of a box that may still run something.

Write the report, most important first, and save it as `~/.zeno-qa/<run>/report-<version>.md`, where
the version is the one the commit is released as. `tools/stable-candidate` shows which versions have
one when a stable release is chosen.

1. Whether the version is fit to release as a nightly, and what stops it if not. A reproduced bug that
   blocks a stable release stops it.
2. What was reproduced, with cards, the ones that block a stable release first.
3. What was fixed, if you were to fix, each with its finding and commit.
4. The looks page, to be answered by number. Open it as a canvas.
5. Findings seen once, a line each.
6. How many agents ran, on which charters, and what they used. Which charters found nothing, and
   what no charter reached.
7. That every box has ended, or what is left.
