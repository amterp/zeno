# Models

A model here states part of a design as a small state machine that a checker can run. It is checked
by hand with the commands below and is not part of `./dev`.

## `verbs.qnt`: a verb across two machines

`docs/contracts.md`, sections 4.4 to 4.6, says how a verb is repeated, cancelled and ended when the
daemon that was asked and the daemon that acts are different machines. Four reviews of that prose
each found new defects in it, so its rules are written from this model, in
[Quint](https://quint-lang.org). Change the model first, check it, then change the sections.

### What it has

- One operation name and one caller, which calls the verb, repeats the call, cancels, and forgets
  the name to begin a new use of it. A cancel or a `forget` after a try ended `no_answer` sends a
  cancel under that try's number.
- The daemon that was asked ("A" in the file) with its binding, and the daemon that acts ("B") with
  its record for each use.
- A link that drops, delays, reorders and repeats messages: a message once sent may be delivered at
  any time, any number of times, or never.
- A deadline for each try that can pass at any moment, on each daemon separately, so the two clocks
  agree on nothing.
- A restart of either daemon. The daemon that acts loses what it had queued. The daemon that was
  asked loses nothing when it writes ahead, and the switch for that rule shows what it loses
  otherwise.
- A verb with one step or two: a first line, and a follow-up that waits until the first line took
  effect.
- An `expect` guard that stops holding and holds again at any moment.
- Records that expire. A use's time runs out at the daemon that was asked, and the daemon that acts
  forgets a record, in the order the 24 and 48 hours of section 4.4 give.

### What it checks

`safe` is the conjunction of these, and each is a property section 4.4 states:

| Invariant | Property |
|---|---|
| `actsOnce` | a use of a name acts at most once: one first line, and a follow-up only after it |
| `endsOnce` | a try ends at most once for its caller |
| `doneIsTrue` | `done`, and any ending at step `then`, is said only of a use whose first line was written |
| `nothingIsTrue` | once an ending that did nothing is said of a try, nothing is written under that try's number or a lower one. This covers a cancel that was answered `cancelled` |
| `stickyIsLast` | once the caller is told `done`, `unknown` with `interrupted`, or an ending at step `then`, that try is the use's last |
| `guardsHeld` | the first line is written only while `expect` holds at the daemon that acts |

### The rules, and what fails without each

Each rule is a constant. `verbs_rules.qnt` has instances with every rule on, and one for each rule
turned off. The checker finds a counterexample in every one of those:

| Rule turned off | Instance | Fails |
|---|---|---|
| The daemon that was asked writes its binding, "sent" and an ending before the step each covers | `without_asked_writing_ahead` | `safe` |
| A cancel for a try that was sent is decided by the daemon that acts | `without_cancel_waiting` | `nothingIsTrue` |
| The daemon that was asked ends a try by itself only while it is owed no answer under the use | `without_owed_rule` | `nothingIsTrue` |
| A try carries a number, and a lower number does nothing | `without_try_numbers` | `actsOnce`, `nothingIsTrue` |
| The record keeps an ending that did nothing, with its number | `without_keeping_nothing` | `actsOnce`, `nothingIsTrue` |
| The record keeps every ending after which the use acted or may have | `without_keeping_sticky` | `safe` |
| Each step is recorded as begun before it is written to the pane | `without_acting_writing_ahead` | `safe` |
| `expect` is checked again before the write | `without_check_before_write` | `safe` |
| The daemon that acts forgets a use only when it owes no answer or nothing more is sent under it | `without_retiring_first` | `safe` |
| A message that arrives after its use was forgotten starts no work | `without_late_rule` | `safe` |

Every instance was checked against `safe`. The first four one-use instances were also checked
against each property alone, which is where the property names come from. The others were not: with
keeping `done` switched off, a search for a property that holds had not ended after two hours, so
check a rule-off instance against `safe`, where the counterexample is found in about a second.

Several of these are defects that reviews of the prose found by reading. Without try numbers, a
resend cannot be told from a repeat, and a late copy of a refused try acts. Without waiting for the
daemon that acts, a try told `cancelled` still runs. Without keeping `done`, one call resent across a
lost link acts twice, which was the finding about a Lua call with no `operation`. Without the order
of forgetting, a try sent after the record expired acts a second time.

### What it leaves out

- **Clocks.** Expiry is two actions, and the order between them is assumed from section 4.4's 24 and
  48 hours. The model does not derive that order from deadlines, and it marks every message sent
  before a record was forgotten as `late`, which the same section argues from the 12 hours. The
  time a try has left, and what two clocks that differ do to a caller, are prose alone: a deadline
  here is an action that can happen at any moment.
- **Liveness.** Nothing is checked about what eventually happens. That a try's ending is always
  written is an argument from its deadline, not a result.
- **What a verb carries.** A try has no fields, target or deadline as values, and there is one
  operation name, so `operation_reused`, the fields a repeat brings, and which deadline a queued try
  keeps are prose alone.
- **The answers `queued` and `started`, and `already`.** Only endings cross the link back. An answer
  from the record to the same number is the earlier ending message, still deliverable.
- **Refusals at the call.** `invalid`, `rate_limited`, `queue_full` and `peer_too_old` begin no try,
  so nothing here represents them.
- **Other guards.** `unless` is checked only as a try is taken up, a follow-up is not checked
  against `expect`, and a post's guards can be checked by a daemon that is neither of the two
  (section 4.3). The model has one `expect` that the daemon that acts owns.
- **Whether the harness takes a line.** `unknown` with `interrupted` stands for a line left in the
  prompt, which may or may not be taken.
- **Other operations on the same pane.** `pending`, `superseded` and the one-queued-line rule appear
  only as a queued try ending `refused` or `gave_up` for no stated reason.
- **`api.operation`.** Its `record` part reads and changes nothing. Taking an ending it finds for
  the try in flight is the same step as hearing that ending.
- **Telling the caller.** The model writes an ending and tells the caller in one step. A restart
  between the two loses the telling, which section 5.4 says.
- **Two callers at once.** Each step of the daemon that was asked is atomic, which is rule 1's "one
  at a time".

### Checking it

Quint 0.35 and Java 17 or later. Quint writes `_apalache-out/` and `tmp/` into the directory it
runs in, so run it outside the checkout:

    npm install @informalsystems/quint        # in a scratch directory, not here
    printf '{"workers": 2, "maxHeap": "-Xmx2G"}\n' > tlc.json

    # every rule on: expect "No violation found"
    npx quint verify <repo>/docs/models/verbs_rules.qnt --main=design --backend=tlc \
      --invariant=safe --tlc-config=tlc.json

    # one rule off: expect a violation
    npx quint verify <repo>/docs/models/verbs_rules.qnt --main=without_try_numbers --backend=tlc \
      --invariant=safe --tlc-config=tlc.json

    # a state the model must reach: a violation of the negation is a trace that reaches it
    npx quint verify <repo>/docs/models/verbs_rules.qnt --main=small --backend=tlc \
      --invariant='not(wAnsweredUnderLaterNumber)' --tlc-config=tlc.json

`quint run` samples instead of checking every state, and finds little here: most of the interesting
states need several unlikely steps in a row.

Results on 2026-12-05, with the TLC that Apalache 0.62.4 bundles, every reachable state visited:

| Instance | Bounds | Distinct states | `safe` |
|---|---|---|---|
| `design` | 2 uses of 2 tries | 69,801,346 | held, in 57 minutes, before the cancel after `no_answer` was added |
| `three_tries` | 1 use of 3 tries | 362,920 | holds |
| `two_uses` | 2 uses of 1 try | 171,082 | holds |
| `small` | 1 use of 2 tries | 18,188 | holds |

The cancel after `no_answer` was added after the `design` run and changes two of the caller's
actions. `three_tries`, `two_uses`, `small` and every rule-off instance were checked again with it,
and `design` was not.

Every witness in the file is reached: each ending, a cancel decided by the daemon that acts, a
cancel that came too late, a cancel that stopped a follow-up, a cancel after `no_answer` that took
back queued work, a second try that acts, work answered
under a later try's number, two uses that each act, and a forgotten use with a copy of its try
still on the way.
