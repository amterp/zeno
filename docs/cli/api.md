# The API, for programs

A program that is not an agent in a pane, such as a dashboard, a phone's server or a notifier,
reads and acts on Zeno through the daemon's API: protobuf over the daemon's Unix socket, with a
schema and a version of its own (MIP-10). `zeno window --json` is written for agents and scripts
and makes no promise to a program; the API does.

    zeno docs api --schema > zeno_api.proto

prints the schema this `zeno` was built with. Generate bindings from that file alone, in any
language: it imports nothing. Its header has every rule a client needs, and this page is the way
in. `extras/api-client-go/` in Zeno's repository is a client generated from it, in Go.

## Connecting

The daemon listens on a socket only its user can open. A program finds it as `zeno msg` does:
`$ZENO_DAEMON_SOCKET`, which every pane Zeno makes has, and otherwise this install's daemon,
`~/.zeno/daemon/release.sock` for the installed app. `zeno daemons` lists every daemon on
this machine with its socket.

Every frame either way is a four-byte big-endian length, then one message of at most 16 MiB. The
first frame a client sends is a `Hello`:

    kind:   KIND_API
    api:    the version the client was generated from, such as 0.8
    client: a name and a version, which the daemon logs and scopes operation ids by

The name is 1 to 64 lowercase letters, digits, `-`, `_` and `.`, starting with a letter. Two
programs that give one name share their operation ids, and a program asking two daemons is two
callers, so instances of one program running at once take a name each, such as `lookout.laptop`.
A Hello with any other name is welcomed, and each request that takes an operation id is then
refused INVALID with the grammar.

The daemon answers with a `HelloAnswer`: a `Welcome`, or a `Refused` saying why. After a Welcome
the client sends `Request`s and the daemon sends `DaemonMessage`s, until either end hangs up.
Nothing starts a daemon for a program that finds none listening: Zeno's app starts one, and so
does a `zeno msg` verb.

## Versions

A version is a major and a minor. The daemon serves a client of its own major no older than the
oldest version it still serves, and a newer minor too, saying its own version in the Welcome; the
client then checks that it can read that daemon. A release that changes the schema raises the minor
once. A daemon that speaks 0.18 serves clients from 0.18 onward. Until Zeno's 1.0 the API is 0.x and
a minor may break clients; the release notes say when one does. `Welcome.machine.features` lists
every request and topic this daemon serves. A field added to an existing request has an entry in
`features.options` as `<request>.<field>`. A field added to an existing answer or event is covered
by an entry in `features.fields`, which can cover several fields introduced together. The registry
in `proto/zeno_api.features.toml` tracks these entries for additions above the oldest minor served.
A daemon that serves you has everything this page marks with that minor or an older one, so such an
addition has no entry, and needs no check.

## Publishing an overlay

Since API 0.14, check `Welcome.machine.features.requests` for `ui.put_overlay` and check
`overlay_features` for every control the card uses. Placement, stacks, expiry, Markdown,
immediate buttons, emphasis, link previews, choices, a composer and observed workspace effects are
served. Since 0.17, `OVERLAY_ROLE_MESSAGE` points a card at one message, named by `at.group` and
`at.number`, and Welcome lists `OVERLAY_FEATURE_MESSAGE`. A refusal leaves the previous generation
intact.

Send `Ui.PutOverlay` with a key and an `OverlaySpec`. Its answer gives an `OverlayAccepted` with
the generation and a private response handle. The connection owns the key, even if another client
uses the same name in its Hello. It alone receives `DaemonMessage.overlay_feedback`. Feedback is
outside the numbered event subscription and requires no `api.subscribe`. Use `Ui.RemoveOverlay`
on the same connection, or close it to withdraw all its cards. An interactive generation ends
with `NEEDS_WINDOW` if there is no eligible app.

On the workstation, a program holding the handle can send `Ui.Respond` with the generation,
button ID and a response ID. Retrying the same response ID for the same button delivers it once.
The publisher sees a script-origin button response. A card with choices or a composer sends what
the person picked and wrote as a `submitted` feedback with a submission ID. Acknowledge it with
`Ui.AckSubmission` on the publishing connection, with a refusal reason if it was not taken. The
window shows the submission as sending until then, and as uncertain if the connection closes first.

## A first session

    → Hello            kind KIND_API, api 0.9, client "dashboard"
    ← HelloAnswer      welcome: this daemon's version, identity and features
    → Request          correlation "1", api.subscribe: TOPIC_PANES, TOPIC_ATTENTION
    ← Answer           correlation "1", DONE, a snapshot: every pane, what waits on the human
    ← Event            number 1: a pane changed
    ← Event            number 2: a message is waiting for the human
    ...

Every request carries a correlation id the client chooses, of at most 1024 bytes, and its answer
repeats it. Every answer is one of five outcomes: DONE, ALREADY_SO, REFUSED with a refusal code
and a reason, NOT_SENT, or UNKNOWN, which may have happened and is never read as refused. The
header's "Requests and answers" says what each promises, and what the daemon sends in place of an
answer or a snapshot past 16 MiB.

## Requests

Requests are namespaced by what they act on, each an arm of `Request`'s oneof. A request the daemon
does not know is refused as UNSUPPORTED and the connection stays open. A connection carries out its
requests one at a time, in the order sent. To read while a send with keys, a confirmed send, or
a restart runs, use a second connection.

### api.subscribe

Names the topics the client wants. The answer carries a snapshot of them, and every event after it
follows on the same connection, numbered from 1 in an epoch of the subscription's own. A gap in
the numbers, or a new epoch, means subscribe again: the fresh snapshot is the whole repair. One
connection holds one subscription, and subscribing again replaces it. Subscribing reads nothing
for the human and moves nobody's place in any group.

### api.read_pane

One page of a pane's text, at most 4 MiB: the newest rows, the rows from a row on, or what its
agent printed in its last turn, the pages `zeno pane read` reads. Rows are numbered from the
start of the pane's history, so a page's `first_row` and `rows` say where the next one starts. A
pane read is not a pane seen: a finished agent stays DONE.

Since API 0.14, set `find` to nonempty literal text to search the active screen and its history,
ignoring ASCII case. The owning daemon returns `pane_matches` with a row number for each row
where a match starts, oldest first. The numbers use the same coordinates as a page read.
`alternate` identifies results from the alternate screen, which has its own row numbering.

### msg.history

A page of a group's log: the entries after `after` up to `through`, oldest first, bounded by bytes
per page, with `more` when older entries of the range were left for another page. A client passes
the snapshot's `latest` as `through`, since the live stream carries every entry after it, so after
reconnecting it fetches only what it lacks. A group deleted, or whose earlier entries are gone,
says so rather than answering nothing.

### msg.post

Posts as `zeno msg post` does: as the human unless `as` names another participant, to the group it
names or, naming none, the conversation holding only the author and `to`, made for it when there is
none. Every post records the client's name from its Hello, shown beside the author as `Alex (@human)
via lookout`. That name is attribution, not identity: any program can give any name. Since 0.8, a
post Zeno made for a plugin, by `@zeno`, names that plugin in `via_plugin`. Since 0.11, a post an
HTML canvas's page made has `author_kind` `AUTHOR_KIND_CANVAS`; on every other post it is unset. A
post offering `options` is a question, and one with `answering` answers a question. An answer is
composed as the CLI composes one, `Answer: Yes` and then the post's body as a note, and goes to
whoever asked unless `to` names others. A question takes one answer, so a second is refused
ANSWERED, and a phone can say it was answered at the desk.

Since 0.3, an `answering` with no `answer` answers the question in the post's own words, picking
none of its answers: the body is composed `Answer: ` and then the words, and a post with no words
is refused INVALID. It settles the question for the desk and every client, as a picked answer does,
and in history it reads as `answering` with an empty `answer`. A daemon that serves it lists the
option `msg.post.answer_in_words` in its Welcome; one before 0.3 refuses it INVALID and posts
nothing. A question kept on another machine whose daemon is too old to keep it is refused
UNSUPPORTED.

Since 0.3, a question may name in `recommended` the offered answer its author recommends, as written
in `options`, which a client can draw apart from the others; history gives it back. It changes
nothing about which answers settle the question, and one not among `options` is refused INVALID. A
daemon that serves it lists the option `msg.post.recommended` in its Welcome. One before 0.3 ignores
the field and posts the question without it, so ask there first. A question kept on another machine
whose daemon is too old to keep it is refused UNSUPPORTED.

Since 0.5, `no_reply` marks a post that wants nothing back, as `zeno msg post --no-reply` does:
it wakes whom it is for as any post does, but a helper that reads it and ends its turn without
posting is not reported to its parent as gone idle without posting. History gives it back on the
post. A daemon that serves it lists the option `msg.post.no_reply` in its Welcome; one before 0.5
ignores the field.

Since 0.8, a post can request `delivery` of `now` or `when_idle`. Leaving it unspecified uses the
group's policy. In a `when_idle` group, `policy.may_override` lists who can request `now`. An absent
list lets anyone ask, and a denied post returns POLICY. Any author can ask to wait for idle.
A daemon that serves this lists `msg.post.delivery` in Welcome.

A kept post's `delivery` and `override` describe the mode its home assigned and whether it
differed from the policy when the post was kept. Policy changes leave those fields as recorded.
Posts written before the home recorded them have neither field. Recipient outcomes describe the
initial attempt to reach each recipient.

It carries a required operation id, as `pane.new` does. A repeat is ALREADY_SO with the first
post's group and number, across a reconnect, a handoff and a restart, and after the group is
deleted. The id names the conversation and whom the post is `to`: a repeat with another body is
the same post, and one to somebody else is refused OPERATION_REUSED. Since 0.8 `api.operation` and
`api.cancel` know it. A post to a group kept on another machine is NOT_SENT when it never left
this daemon, and UNKNOWN when it was sent and the reply was lost; asking again under the same id
is safe in both, and settles it once that machine answers. A post whose daemon went down before
its answer came is UNKNOWN on every repeat. Where the human is homed on another machine, a post as
them is refused UNSUPPORTED: post through that machine's daemon.

Since 0.7, `Posted.recipient_outcomes` describes how the daemon first tried to reach each resolved
recipient. A held wake reports DEFERRED and can include the reason. A harness with no readable
prompt and no other wake route reports NO_READABLE_PROMPT. A known unreachable machine reports
UNREACHABLE. An older peer's answer or a lost reply can give UNKNOWN. A repeated operation can omit
the list.

Since 0.8, `about` names the pane the post is about, here or on a linked machine, which `expect`
and `unless` are checked against once before the post is sent: `expect` as for `pane.compact`, and
`unless` with `pending` and `holding`. `unless` also takes `out_of_reach`, which refuses the post
while somebody it is `to` would not hear it, and needs no `about`. A guard that fails refuses the
post with `guard <word>` and posts nothing. The guards on a linked machine's pane are checked
there: the post is NOT_SENT when that machine cannot be reached, and INVALID when its daemon is too
old to check them. A repeat of a post that went out is answered ALREADY_SO with it, whatever its
guards say now. The guards are not part of what the operation names. `give_up_after_ms` sets the
post operation's deadline, 10 minutes when it is 0. A call the post makes to a linked machine keeps
its own limit (5 seconds for guard checks and recipient lookups, 15 seconds for posting to a group
kept on another machine), so the answer can arrive that much later than a shorter
`give_up_after_ms`.

`between` names two or more participants or panes whose conversation the post goes in, when it
names no `group`: the group of exactly them, otherwise the only group they all share, otherwise a
new group of exactly them. A post naming both `group` and `between` is refused INVALID.

A client's post answer records routing. To confirm a read, observe the intended recipient's
continuing membership and place on its daemon through `TOPIC_PLACES`, or check its explicit
reply. A later join can start the recipient's place past the post.

### msg.ack

Moves the human's place in a group on to `through`, the number of the last message the client
showed them, and never back. What arrived since stays unread at the desk, and an Unread event says
the new place before the answer. Only this acknowledges anything: fetching history, replying and
dismissing a notification read nothing for the human.

### pane.new

Makes a pane as `zeno pane new --run` does: a command in a directory, which must be absolute, in a
tab of its own and hidden if asked. As a helper of another pane it is hidden among its parent's
helpers, quiet unless asked otherwise, and in its parent's directory unless given one. Since 0.11,
`env` sets variables for the command, and optional placement fields (`tab`, `window`, `split`,
`floating`, `scope`, `rect`, `minimized`) route creation through the workstation daemon to place the
new pane in an existing tab or float it over a tab or window. `tab` takes a tab's id, or a pane's id
to put the new pane wherever that pane is: in its tab, or over its window with `scope` `window`.

Since 0.15, `beside` names the pane a `split` splits, in place of its tab's selected pane, and
`ratio` is the share of the split that pane keeps, above 0 and below 1.

Since 0.12, use `show_in_sidebar = false` to leave the pane out of the sidebar.

Since 0.18, `type` names the pane's type, `terminal` when unset, and `args_json` is a JSON object of
the arguments the type declares, by name. The daemon checks both before it makes anything. It refuses
a type it does not know NOT_FOUND, arguments the type does not take INVALID, and one pane more than
`max_typed_panes` allows LIMIT. A type that draws rows runs no program, so it takes no `run`,
`directory`, `env` or `helper_of`.

`machine`, a daemon's identity from `Source.daemon`, makes it on that machine: the answering
daemon's own, or since 0.8 a machine linked to it ("Other machines"). It carries an operation id
the client chooses, a UUID will do, which the daemon making the pane remembers for 24 hours by the
client's name, across a reconnect, a handoff and an orderly restart, so a client that gives no
name in its Hello is refused INVALID. A repeat is never
carried out again: it is ALREADY_SO with the first pane, or UNKNOWN when the first may have run and
lost its result. When a type opens its pane on another machine, the daemon you asked remembers that
too, and sends a repeat to the same machine even if the type has changed since. The header's
"Operation ids" has the rest.

### pane.send

Types into a pane as `zeno pane send` does: the text, then each key as a keystroke a dialog or menu
reads, then Return if asked. Text sent to an agent whose prompt already holds a draft is refused
unless the request asks to append, since the next Return would submit both. A key the daemon cannot
read, or a send of nothing, is refused INVALID before anything is typed. Text with a line longer
than the pane's terminal takes is refused too, and since 0.15 `force` sends it anyway.

With `confirm`, the daemon reads the pane back: DONE once the text shows more often than it did,
REFUSED when the pane shows it was not taken, and UNKNOWN when the pane changed without showing it
or could not be read. That says the text arrived, not that it was submitted. Without `confirm`,
DONE means the daemon handed the send to the pane. In a pane that holds rows, `confirm` changes
nothing, because the pane's type always says what became of the send: DONE once it has acted on it,
REFUSED when nothing there takes the text, and UNKNOWN when it is still busy with earlier input. A send with keys also waits for the pane's
visible text to settle, up to the same limit as the CLI. Either way, a send is refused with nothing
typed while the pane's agent is restarting, or while its program has stopped reading and the daemon
holds as much of its input as it will, and sending it again later is safe. A send is never retried
for the client: one answered UNKNOWN may have been typed, and sending it again may type it twice.

### pane.close

Closes a pane, ending whatever runs in it. For a plain close, the pane's PaneClosed event reaches
the subscription before the answer, carrying the request's correlation id. A pane already gone is refused NOT_FOUND,
so asking again is safe without an operation id, until somebody reopens the pane: a close sent
again after that closes the reopened pane. The DONE answer carries `closed.reopen_until_ms`, the
latest `pane.reopen` can bring the pane back, on the daemon's clock, and leaves it out when the
pane is not remembered. A pane can be pushed out sooner, when 64 more close after it.

Since 0.17, a plain close is refused while any of the pane's helpers, or a helper of theirs, is
still working, and the answer's message names them. Close it again once they have finished, or hand
them to another pane first with `pane.adopt`.

Also since 0.17, `after_turn` closes the pane once its agent rests and its helpers have finished,
as `zeno pane close --after-turn` does. DONE says the close is queued, with no `closed`, and the
pane's PaneClosed event reports it when it happens. It needs an agent in the pane, is refused
INVALID with `with_parent`, and is forgotten if the agent leaves or the daemon restarts. Welcome
lists the option `pane.close.after_turn`.

Since 0.8, `with_parent` closes the pane as part of its parent's closing, so reopening the parent
reopens it, as a plugin's `pane:close{ with_parent = true }` does. It is refused `busy` unless the
pane is an orphan nobody took over, at rest, with no agent starting or being restarted in it. It
takes `guards` with `expect` and `unless = holding`, is bound to an operation ("Operations on
verbs"), and is answered when it ends, with no `closed`. A close without `with_parent` that names
guards is the same verb: it closes the pane only while the guards hold, is bound to the guards'
operation, and is also answered when it ends, with no `closed`. On a linked pane, a close routed as
a verb (`with_parent` or `guards`) does not promise PaneClosed before the answer or with the
request's correlation id.

### pane.reopen

Brings back a pane closed within the hour, or the time the person's config gives, as `zeno pane
reopen` does: under its id and callsign, in its directory, where it was in its tab, running its
agent's session again with the flags it ran with. It names the pane by its id or its callsign as
it closed, and carries an operation id, as `pane.new` does, so asking again after a lost answer is
answered ALREADY_SO with the same pane. Answered with MadePane, as `pane.new` is. A pane no longer
remembered, because it was never closed here, its time is up or it was reopened already, is
refused NOT_FOUND. The answer can take a few seconds: the pane starts once what ran in it has
ended. Welcome's features list it from API 0.3.

Since 0.8, `machine` names the daemon the pane ran on, for a pane on a linked machine ("Other
machines"). Without it the daemon carries a reopen to the linked machine it last saw the pane close
on, for as long as it remembers, which is the 64 most recent closes there in this run of the
daemon; naming it reaches that machine's record of the operation however long ago the pane closed.
Welcome lists the option `pane.reopen.machine`.

### pane.reopenable

Since 0.15, lists the closed panes a `pane.reopen` can still bring back, the last to close first,
on the daemon asked and on every machine linked to it. Answered with ReopenablePanes: each pane's
id, its callsign, name, harness and directory as it closed, the pane it was a helper of, when it
closed and the latest it can be reopened, and its `source`, whose `daemon` `pane.reopen` takes as
`machine`. Times are on the clock of the daemon the pane closed on. A machine whose link is down is
listed as last known, and one on an older Zeno leaves out what it does not report. Panes with no
time of closing are listed last. A PaneClosed event carries the same record as `reopenable_pane`,
when the pane can be reopened.

### pane.adopt

Since 0.15, gives a helper a new parent, as `zeno pane adopt` does: `pane` names one helper, and
`helpers_of` every helper of a pane but `parent` itself, on every linked machine. Answered when it
ends, with AdoptedHelpers: DONE with the ids of the helpers that changed parent, or ALREADY_SO with
none when each was that pane's helper already. A pane that is not open is REFUSED as NOT_FOUND,
though the one in `helpers_of` may have closed. A pane that is no helper, and a new parent that is
one of the helpers or below one, are REFUSED with the reason in words, and nothing changes. UNKNOWN
gives in its reason the helpers handed over before one could not be. It takes `guards`, which are
about `pane`, so a request with `helpers_of` can carry only an operation.

### pane.compact

Compacts the context of the agent in a pane, as `zeno pane compact` does, with an optional focus
and a prompt to carry on with. Each accepts up to 64 KiB. The focus must fit on one line, and
multiline follow-ups use bracketed paste. The daemon types the compaction once the agent is idle
at an empty prompt. A pane running no agent, or one whose harness Zeno cannot compact, is
refused. A compaction already queued for the pane is replaced and ends `superseded`.

Since 0.8, `guards` say what must still hold, so a client that decided from an earlier read acts
only if nothing has moved since. `expect` names fields of the pane with the values the client read:
`session`, `harness`, `parent`, `state`, `compacting_itself` and `context_generation`, and the
number of an episode the client read (`turn`, `work`, `rest`, `block`, `wait`, `unread_input`,
`orphan`), which the pane must still be in; `absent` lists the ones the pane must not have. `unless`
takes `pending`, which refuses while the pane has a compaction, a clear, a line or the prompt after
one queued, and `holding`, which refuses while the member in the pane holds a message unread.
`give_up_after_ms` is how long the daemon tries, 10 minutes when it is 0. The daemon that runs the
pane checks `expect` when it takes the work up and again before each line it types, and `unless`
when it takes the work up. A guard that fails is answered REFUSED with the reason `guard <word>`,
the word being the field or the condition that failed.

### Operations on verbs

Since 0.8, `pane.compact`, `pane.clear`, `pane.type`, `msg.ring` and `pane.close` with
`with_parent` or `guards` are each bound to an operation, as a plugin's verbs are (`docs/contracts.md`, section
4.4). `operation` in `guards`, or on `msg.ring` itself, names it; a request that names none is given
a name no other request has. The daemon keeps the name under the name the program's Hello gave,
with the pane or member it was first used for:

| A repeat under the name, when the work | is answered |
|---|---|
| has not ended | from that work, and queues nothing |
| ended `done`, or may have happened | ALREADY_SO, and does nothing more |
| ended any other way | by trying again |
| was for another pane or member | REFUSED OPERATION_REUSED |

The daemon keeps a name for 24 hours after its work ended, and across a restart and a handoff.

A compaction, a clear or a line is answered as soon as it is queued or refused, with a
`VerbStanding`: its `standing` and the `submission` number its ending will carry.

| Answer | `standing` | When |
|---|---|---|
| DONE | `queued` | taken up now |
| ALREADY_SO | `queued` or `started` | a repeat of work still in flight |
| ALREADY_SO | `done` | a repeat of work that happened |
| UNKNOWN | `unknown` | it may have happened; `ending` says why that is not known |
| REFUSED | | not taken up, with the reason word, or a repeat of work that ended another way, in `ending` |

A pane no daemon this one reaches runs is NOT_FOUND, and a request during a handoff UNAVAILABLE.
`msg.ring`, the changes to groups and `pane.close` with `with_parent` or `guards` are answered when
they end instead, with the outcome the ending gives. The endings are a plugin's: `done`, `refused`,
`gave_up`, `cancelled`, `superseded` and `unknown`, the last for a line that was typed and whose
taking nobody saw. A request about a pane on a linked machine is sent to that machine's daemon by
the daemon asked, and is answered the same way, once that machine's daemon has queued or refused
it. Until it has, the request waits for its `give_up_after_ms` or for a minute, whichever is
shorter. Past the minute it is UNKNOWN with no `ending`: the work may still be taken up, and
`api.operation` reads how it stands.

How a queued verb ends later is an `intentEnded` event on the panes topic, which every subscriber
hears, whoever asked: the pane, the verb, the operation, the submission, the client, and the
ending's `outcome`, `reason`, `guard` and `step`. `step` is `line`, or for the prompt after a
compaction or a clear, `then`.

### pane.type

Since 0.8. Types a line into a pane's agent once it is idle at an empty prompt, as a plugin's
`pane:type_line` does, and presses Return. `turn_by` says whom the turn it starts is for: `message`,
the default, or `chore`, a line nobody waits on. Takes `guards` as `pane.compact` does.

### msg.ring

Since 0.8. Rings a member again for what it holds unread in a group, as a plugin's `zeno.ring`
does. It takes no guards: a program cannot read a holding. Refused `nothing_held` when the member
holds nothing, and `woken` when it was already rung for what it holds.

### msg.group_new and the other changes to groups

Since 0.15. `msg.group_new`, `msg.group_set`, `msg.group_add`, `msg.group_remove`,
`msg.group_delete`, `msg.pause` and `msg.resume` make and change message groups, as `zeno msg
group`, `zeno msg pause` and `zeno msg resume` do. Each acts as the human, or as the participant
`as` names, and is held to the group's `membership`: a change it does not allow is refused
`POLICY`. A change to a group another machine keeps is carried there. `operation` names the change,
and only `msg.group_new` requires it.

`msg.group_new` makes the group of its maker and `members`, and makes none when a member means
nobody (`NOT_FOUND`). `policy` gives values and `fields` says which of them to take: `ring`, `allow`,
`membership`, `may_override` and `delivery`. A new group takes the rest from what any group starts
with, and `msg.group_set` leaves them as they are, so a client need not read a policy to change part
of it. `msg.group_add`, `msg.pause` and `msg.resume` are answered `ALREADY_SO` when they changed
nothing. Removing somebody who is not in the group is `NOT_FOUND`.

A name already taken is `REFUSED` with the sentence in `reason`, and `api.operation` gives that
ending the reason `exists`. A change whose answer was lost on its way back is `UNKNOWN`: read the
group before making it again under another operation.

Showing a group's conversation in a window is a change to the workspace: `workspace.change` takes
`msg_open` and `msg_close` since 0.15. Opening is answered with the pane in `Answer.made`, and
`ALREADY_SO` when it was open with the keyboard in it.

### forward.add, forward.list, forward.remove, forward.open

Since 0.15. The SSH forwards of `zeno forward`, asked of the daemon on the machine Zeno's app runs on.
Every other daemon refuses them `UNSUPPORTED`, and so does that one when the request comes from another
machine's daemon. `forward.add` takes the SSH machine's name, `listen` and `to`, each a port or a
socket's absolute path as text, and `reverse` to listen on the SSH machine instead. Its answer's
`forwarded` has the forward's `id` and the address it got, which is how a client learns the port
`listen` of `0` took.

`forward.open` takes a pane, and a `port` when its processes listen on several. It forwards the port
when the pane is on an SSH machine, opens no browser, and answers with `url`. A pane on this machine
needs no forward, so there the answer has no `id`. The forward belongs to the pane, and a window
removes it once the pane has closed. Both are `ALREADY_SO` when the forward was there. `operation` is
optional on the three that change something; give one to `forward.add` with a `listen` of `0`, which
otherwise makes another forward each time it is sent.

### api.operation

Since 0.8. How one of the program's operations stands, which submits nothing: an
`OperationStanding` with its `standing` (`none` for a name the daemon does not know, `queued`,
`started`, `done` or `unknown`), the `ending` once it has one, and the `record` that the daemon
acting on the pane keeps of the work. That daemon's record is read across the link when it is
another machine's, and left out when that machine does not answer within five seconds. For a post
whose answer was lost, the read waits as long for the machine that keeps the group to say whether
it has the post, and never makes it; a post it has reads `done` in `record`. A client that missed
`intentEnded`, or never subscribed, reads the ending here. Asked of the daemon the verb was sent to.

### api.cancel

Since 0.8. Takes back what one of the program's operations has queued and not typed, which then
ends `cancelled`. A cancel that finds nothing in flight ends nothing and is answered DONE.

### plugin.list_actions

Since 0.8. The action catalog the omni bar, a keybinding and `zeno action list` read: Zeno's
own `core.<binding>` actions, then each loaded plugin's `<plugin>.<name>`. Each entry has its
`id`, `title`, `arguments` (name, type, the words an enum may be, whether it is required, and
help), whether it `takes_pane`, and whether it `needs_window`: only a person at a window can run
it. A core action needs a window when it opens a field or a dialog for the person, such as
`core.rename_pane`, and a plugin action does when its handler asks the person.

### plugin.run_action

Runs an action by its id, such as `wake.snooze`. Send the named arguments in `args_json`, a JSON
object. `pane` is the pane acted on, which the handler reads as `ctx.pane`, and `caller_pane`
(since 0.8, the option `plugin.run_action.caller_pane`) the pane the program sits in, read as
`ctx.caller_pane`. An action about a pane on a linked machine runs on that machine's daemon; one
with no pane runs on the daemon asked. The handler's `ctx.caller` is `api`.

A core action runs in a Zeno window attached to the daemon asked, as `zeno action run` runs
it: in the window showing its pane, else the one in front. An action that takes a pane never moves
the person's keyboard. The focus actions, such as `core.next_pane` and `core.next_tab`, move it
to another pane or tab while the person may be typing, as `zeno pane show --focus` and `zeno tab
focus` do. A window on the daemon's own machine runs it before one attached over ssh. The daemon
waits up to 10 seconds for the window to say what it did: DONE carries what the window noted as
`stdout`, a window that refuses it answers REFUSED with its reason, and a window that does not
answer in time, or closes first, leaves the answer UNKNOWN. A core action that acts on a pane and
is sent no `pane` is refused INVALID, rather than acting on the pane the person has in front of
them, and with no window attached every core action is refused NEEDS_WINDOW.

An id not in the catalog is refused NO_ACTION, and an action that `needs_window` NEEDS_WINDOW.
While the daemon's plugins have not started, or are too busy to list their
actions, both requests are refused UNAVAILABLE and asking again is safe. A DONE answer carries the handler's stdout, stderr, exit status, and
optional JSON. An UNKNOWN answer means the invocation may have run. It takes no operation id: the
verbs the handler calls carry their own, and a lost answer cannot be asked for again.

### plugin.run_command

Runs a plugin's CLI command from its `argv`, in `cwd`, as `zeno <command>` does, answering as
`plugin.run_action` does. `pane` is the pane acted on and `caller_pane` the program's own, as for
`plugin.run_action`; without `pane`, a command that takes a pane argument acts on the one its
arguments name. A command declared to run on its caller's daemon is refused when `caller_pane` is on
another machine, with nothing run: ask the daemon that owns `caller_pane`.

### pane.rename, pane.color, pane.set_quiet, pane.set_seen, pane.set_hidden

Since 0.11, each sets one thing about a pane, as the CLI's `zeno pane rename`, `color`, `quiet`,
`seen` and `unread`, and `hide` and `show` do:

| Request | Sets |
|---|---|
| `pane.rename` | `name`, or no name when it is left out |
| `pane.color` | `color`, a terminal hue or `#rrggbb`, or no color when it is left out |
| `pane.set_quiet` | `quiet`: nothing about a quiet pane interrupts the person |
| `pane.set_seen` | `seen`: true marks the pane's finish seen, and false marks an idle agent's finish unread |
| `pane.set_hidden` | `hidden`: true moves the pane to a hidden tab of its own with its agent running, and false shows the tab that holds it |

Each is a verb a plugin shares (`docs/contracts.md`, section 4). It takes `guards` with `expect`
and `unless = holding`, is bound to an operation ("Operations on verbs"), and is answered when it
ends: DONE, ALREADY_SO when the pane was already so, or REFUSED with the reason word. Marking
unread is refused `busy` for an agent that is not idle and `no_agent` for a pane that runs none.
One about a pane on a linked machine is carried to the daemon that runs the pane.

### pane.restart

Ends the agent in a pane and resumes its session at the shell left behind, with the flags it ran
with, as `zeno pane restart` does. The answer names the program ended, whether it had to be
killed, and the line typed. An agent whose harness reported no session is refused with nothing
ended. An agent that was ended but whose session could not be resumed is answered UNKNOWN, since
REFUSED would say nothing happened: the reason says what was done and gives the line that resumes
the session.

### pane.restart_type

Since 0.18. Starts what a pane's type runs again, as `zeno pane restart-type` does. The pane keeps
what it holds, and a shell its program. The type gets back the fields it saved, unless `start_over`
is set, which forgets them first. It takes `guards` and an operation, and is answered when it ends,
as `pane.rename` is: DONE, or REFUSED, saying why, for a pane whose type runs no code or is provided
by no plugin.

### pane.new_canvas

Since 0.6. Opens a Markdown, HTML, or image document in a canvas pane. Give it an operation id and
choose a placement. Use `new_tab {}` for a visible tab of its own. Use `beside` with an existing
pane's id and a side (`left`, `right`, `up`, or `down`) for a local split. Its optional ratio is
the existing pane's share, strictly between 0 and 1, with half as the default.

The answer gives the pane id and callsign. Repeating the same operation id and request returns
the original result as ALREADY_SO. An optional `opened_by` pane id lets that pane find its canvas
with `zeno canvas write` and no pane argument. A canvas stays open after its opener closes.
Since 0.12, `show_in_sidebar = false` omits the canvas from the sidebar. The daemon advertises
`pane.new_canvas.show_in_sidebar`.

Supply the document kind and up to 12 MiB of body bytes. Markdown and HTML use UTF-8. Images name
their media type, which must match the bytes. The daemon supports PNG, JPEG, GIF, WebP, and SVG.
A title may use up to 256 UTF-8 bytes and may not contain control characters.

### pane.write_canvas

Since 0.6. Replaces the entire document and returns its new revision after the file is durable.
The last write wins. If the file was replaced but its durability could not be confirmed, the
answer is UNKNOWN. The daemon does not retry a write. Another write may have landed by the time
you decide whether to send it again.

### pane.read_canvas

Since 0.6. Returns the document bytes, kind, title, and revision. A canvas read or write refuses
a missing pane as NOT_FOUND and a terminal as INVALID. Check Welcome's features before using
any of the three canvas requests.

Since 0.13, an HTML canvas includes `script_errors` once a window reports on the current revision.
An empty report means the page loaded without errors. A report holds up to 20 distinct errors in
order and says whether more were dropped. A URL canvas returns the address stored in
`document.body` as a string in `url`. Welcome advertises `pane.read_canvas.script_errors` and
`pane.read_canvas.url`. Since 0.14, an error's kind may be `KIND_LOAD`, a `<script src>` that
did not load, with the script's URL as `source`.

### pane.screenshot_canvas

Since 0.14. Returns a PNG of a canvas's page with its `width_px` and `height_px`, taken by the Zeno
window that draws it: the part in view, at the display's pixel scale. Since 0.17, `full_page` asks
for the whole page. A page too large for one picture is refused with its size, and a window older
than daemon protocol 1.30 gives NEEDS_WINDOW rather than a picture of the part in view. The window
needs no Screen Recording permission. The daemon asks the app attached to the canvas's daemon and
waits up to 10 seconds for the picture. It refuses a missing pane as NOT_FOUND, a terminal as
INVALID, no attached app as NEEDS_WINDOW, and a window that cannot be reached or does not answer in
time as UNAVAILABLE. A window that cannot take the picture, because the canvas is hidden or still
loading, is refused with its reason. A request naming a pane on another machine is carried to the
daemon running it. Welcome advertises `pane.screenshot_canvas`.

### pane.scroll_canvas

Since 0.17. Scrolls the page of any kind of canvas and answers with `CanvasScrolled`: `y_css_px`,
where the view starts now, `height_css_px`, the page's height, and `visible_css_px`, how much of it
shows at once. Give one of two fields. `to` is `top`, `bottom`, a distance from the top in CSS
pixels, or a CSS selector whose first match goes to the top of the view. `by_pages` is how many views
to move down, or up when negative. The page stops at its ends.

Giving neither field or both is refused INVALID, as is a pane that is not a canvas. A missing pane is
NOT_FOUND, and a canvas with no attached window, or only one older than daemon protocol 1.30,
NEEDS_WINDOW. A selector that matches nothing is refused with that reason, and nothing moves. When
the window does not say within 10 seconds what it did, the answer is UNKNOWN, since the page may have
moved. A request naming a pane on another machine is carried to the daemon running it. Welcome
advertises `pane.scroll_canvas`.

### pane.navigate_canvas

Since 0.15. Moves the page of a URL canvas: `STEP_RELOAD`, `STEP_BACK` or `STEP_FORWARD`. DONE means
the Zeno window drawing the canvas was told. It does not wait for the page, and going back with no
earlier page is also DONE. Any other kind of pane is refused INVALID, a missing one NOT_FOUND, and a
canvas with no attached window, or only one older than daemon protocol 1.28, NEEDS_WINDOW. When the
window does not say within 10 seconds what it did, the answer is UNKNOWN, since the page may have
moved. A request naming a pane on another machine is carried to the daemon running it. Welcome
advertises `pane.navigate_canvas`.

### pane.describe

Since 0.18, says what the type of a pane declares, for a pane on this machine or a linked one: the
arguments one is made with, and the fields, methods, events and keys it has. A pane whose type has no
code, such as a terminal, declares none, and the answer's lists are empty. `problem` says why a
type's code does not run in the pane, when it should. A linked daemon too old to say is refused
`UNSUPPORTED`.

With `type` in place of `pane`, it describes a type by its name with no pane of it, from the types the
daemon that is asked knows. A name it does not know is refused `INVALID`. An argument of the type
`file` is an object with the machine's identity as `daemon`, its name as `machine` and an absolute
`path`. `zeno pane call` and `zeno pane new --type` make one of what is typed; other clients send it.

### pane.get

Since 0.18, reads the fields a pane's type makes public, all of them or the one that `field` names. A
field with no value is left out, and a name the type does not have is refused `INVALID` with those it
has. `revision` is the pane's at that moment, and is absent for a pane whose type has no code.

### pane.items

Since 0.18, reads items of a list in a pane that draws rows: those that the list's filter leaves, on
the screen or not. `list` is the list's id, and may be left out when the pane has one. `from` is the
position of the first item to read, counted from 1, and `limit` how many: 100 when it is 0, and 512 at
most. An answer's items come to 4 MiB at most, so it can hold fewer. Read on after the last until
`matching` items are read. A list that is still `loading` may get more.

The daemon that runs the pane answers without the code of its type, so also while that is busy or
broken. A pane with no list, or none of that name, is refused `INVALID`, and a list that gives nothing
within 5 seconds, as one from a machine that does not answer, `UNAVAILABLE`.

### pane.call

Since 0.18, runs a method that the pane's type declares and answers with what it returned, in
`returned`, together with the pane's `revision` once it had ended. `args` is an object with the
arguments by name, at most 64 KiB as JSON. A string in it is read as a person's typing is, so `"2"`
will do for a number. A wrong argument is refused `INVALID` with what the method takes.

A request waits for the method for `wait_ms`, 60 seconds at most, which 0 means too. When the method
has not ended by then, the answer is UNKNOWN with a `standing` of STARTED, and the method goes on. Ask
again under the same operation to wait for it further. That gives the first call's result and does
not run the method again. `api.cancel` asks the method to end early, and the method says how it ended.

A call that did not return has a `standing` whose `ending` gives the reason:

| Outcome | Reason | |
|---|---|---|
| REFUSED | `failed` | the method says that nothing happened, and `reason` has its words. It may be asked for again under its operation |
| REFUSED | `no_method` | the type has no method of that name |
| REFUSED | `invalid` | the arguments are not what it takes |
| REFUSED | `cannot` | the code of the pane's type does not run |
| UNKNOWN | `interrupted` | the method was stopped partway, as by a reload of its plugin. Part of what it does may have happened |

### pane.next_event

Since 0.18, answers with the first event that a pane's type tells of, or field that it changes, after
the revision `after`, or from now on when that is absent. `name` picks one event or field. The answer
comes at once when something has already happened, and otherwise after `wait_ms`, 60 seconds at most,
with nothing in `happened`. Ask again with the answer's `revision` as `after`, and nothing is missed
between the two. The connection's later requests wait meanwhile.

`missed` says that something may have happened that the pane's daemon no longer knows of, because it
started again after that revision or has let go of an event since. It keeps each field's last change,
and the last 256 events of a pane or 1 MiB of them, whichever is less. Read the fields again, and go
on from the answer's `revision`. A wait on a linked machine's pane goes on while the link is down, and
one on a pane that closes is refused `NOT_FOUND`.

A client that follows panes for long subscribes to `TOPIC_PANES` instead, and hears of the same things
in `PaneTypeEvent`. When a pane tells of more at once than it keeps, that client hears only of what was
kept.

### api.open_url

Since 0.15. Opens an `http://` or `https://` page in the person's browser, through the Zeno window
attached to this daemon. The window shows a notice with the client name from your Hello. DONE means
the window has asked the browser for the page.

The refusals are INVALID for a URL `zeno open` would not accept, POLICY when `open_urls` is
`"deny"`, NEEDS_WINDOW with no current window attached, and LIMIT past 4 pages in 10 seconds from
one client name or 8 from every program together. No reason repeats the URL. UNKNOWN means the
window did not answer within 10 seconds, so the page may have opened.

A loopback host means the machine this daemon runs on. Over SSH the window forwards the port first
(`zeno docs ssh`). The request is never carried to another machine's daemon: connect to the daemon
whose `localhost` you mean. Welcome advertises `api.open_url`.

### workspace.get

Since 0.11. Returns the `WorkspaceSnapshot` that `TOPIC_WORKSPACE` carries, described under
Topics. A daemon that keeps no workspace refuses it as UNAVAILABLE. `WorkspaceRequest.Change`, also
under Topics, changes the workspace.

### workspace.screenshot_window

Since 0.16. Returns a PNG of a whole window, chrome and terminals included, as `zeno window
screenshot` saves it (`zeno docs window`), with its `width_px` and `height_px` and its size in
points. `window` is the window's ID in the workspace, such as `window-2`. The workstation's daemon
asks the app attached to it and waits up to 10 seconds. It refuses a window that does not exist or is
closed as NOT_FOUND, no attached app speaking daemon protocol 1.29 as NEEDS_WINDOW, and an app that
cannot be reached or does not answer in time as UNAVAILABLE. A daemon that keeps no workspace, as on
an SSH machine, refuses it as NEEDS_WINDOW too. Welcome advertises `workspace.screenshot_window`.

## Topics

### Panes

`TOPIC_PANES`: every pane the daemon runs, each as a whole `Pane`, with its name, callsign,
directory, harness, the agent's state and since when, what the agent reports of itself, its parent
and whether it is hidden or quiet. An event when a pane appears, when anything a client reads of
it changes, and its id when it closes. A client replaces what it holds of a pane with each event's.
The feed carries pane records. A change of `title` alone arrives with the next pane update.

Since 0.18, `PaneTypeEvent` says what the type of a pane tells of: an event that the type declares,
with its value, or the name of a field that changed. `revision` is the pane's as it was then. When a
field changes several times in quick succession, one event may stand for all of them.

Since 0.18, `Pane.type` names the pane's type: `terminal`, `canvas` or `conversation`, which Zeno
ships, or a plugin's name and the type's, such as `files.browser`. `type_source` says where the type
came from. `content` says what the pane holds: a shell, rows its type draws, a web page or document,
or a conversation. `type_title` is what the type calls the pane, where `title` is what the program in
the pane calls itself. A type can be built on any content, so read `content` to learn what a pane takes,
and `type` to find the panes of one type. The oneof `body` holds the detail of a canvas or a
conversation. A reader lists a pane whose content it does not know and refuses terminal commands for
it. These replaced the oneof `kind`, and a client from before 0.18 is refused.

Since 0.8, a pane includes `state_source` alongside its agent state. To draw a pane, use
`display_state` and `display_state_source`. When OSC 7501 supplies the display, look up
`display_program_status_id` in `program_status`. An empty id selects the root record. Records carry
the pane's program-reported state, message, title, app, progress and provenance. An OSC error record
has state `STATE_ERROR`. If the pane displays that record, `display_state` is `DISPLAY_STATE_ERROR`.
While the code of a pane's type asks the person something, `asks` says what, and `display_state` is
`DISPLAY_STATE_BLOCKED` whatever the agent does.
Use `state` to follow agent detection and `state_since_ms` to time that state. A program record
carries its own `since_ms`.

Since 0.9, a pane with no agent holds the command its shell is running as one more record, with id
`@command`. Its `source` is `STATE_SOURCE_OSC133` when shell integration reported it and
`STATE_SOURCE_PROCESS` when the daemon read the terminal's foreground process, and
`display_state_source` says the same when the command decides the display.

Since 0.6, a canvas's `Pane.canvas` holds the revision, kind, title, byte count, and optional
opener id. A successful write publishes its revision through PaneChanged before its answer.
Fetch the body with `pane.read_canvas` when you need it.

Since 0.8, `Pane.conversation.daemon` names the daemon keeping the group's message log by its
fixed identity, as `Home.daemon` does. The group uses its name on that daemon. The pane's `source`
identifies the daemon that owns its placement. A conversation has no terminal text or agent state.
Opening a conversation for a linked group's replica requires protocol 1.20 or newer at its home
so the app can learn the group's identity.

Since 0.4, `context_change` is the last time the agent's context was cleared or compacted: its kind
and `at_ms`, when the daemon heard of it. It arrives in a PaneChanged like any other change, and in
every snapshot, so a client that was away catches up. A client that keeps these stores each it sees
by pane, kind and `at_ms` and ignores a repeat; one that missed two sees the later. It is kept across
a handoff and absent after a restart, and absence removes nothing a client stored.

Only what the agent's harness tells Zeno counts, never `context_used` falling:

| Harness | Cleared | Compacted |
|---|---|---|
| Claude Code | at `/clear` | a moment after a compaction finishes, its own and not a sub-agent's |
| Codex | at the first prompt after `/clear` or `/new`, since no hook runs before it | as a compaction finishes, its own and not a sub-agent's |
| Others | never | never |

An agent whose adapter is not installed, or was installed before 0.4, reports neither. A cleared
agent's `session` changes, in the same event or one just before or after it; a compacted one keeps
its own.

Since 0.8, `context_generation` numbers the agent's context. The daemon raises it whenever the
context starts over: an agent arriving or leaving, the agent's session replaced by another, a clear
or a compaction its harness reported, and once when the pane comes back after a restart or a reopen.
It never falls, and a handoff keeps it. Unlike `session`, which a clear can keep, it tells two
contexts apart, so a client that acts on what it read can ask the daemon to act only if
`context_generation` has not moved since. When it rises, the context's `context_used` and
`context_tokens` are absent until the agent reports them again, unless the report that began the
context gave them. `context_used` is a percent from 0 to 100.

Since 0.7, `Pane.session_transcript` can carry the session ID, an absolute transcript path on the
pane's machine, and a normalized working directory. It comes from the pane's foreground harness,
with the matching session ID and directory. The field stays absent until a matching report arrives.

Live handoff carries the value with the pane. A cold restart, reopen, agent replacement,
directory change, or session change can leave it absent until a fresh report. The API returns
the reported path. A client that opens it on the pane's machine must verify the pane, session,
directory, and containment of the opened file in the harness's transcript directory.

Since 0.8, `Facts.context_tokens` carries raw context token count where the harness's adapter
reports one. `Pane.idle_since_ms` dates when the pane entered shown state `IDLE` after the `waiting`
and `done` overlays, and is absent while the pane is not `IDLE` or when the daemon did not see it
become idle. `Pane.last_input_at_ms` dates when the pane last accepted interactive or programmatic
input, including a doorbell wake. It is absent until input is accepted. A snapshot or the next pane
change carries the latest timestamp. Input alone does not publish a pane change. Both timestamps are
milliseconds since the Unix epoch on the pane's daemon clock and survive live handoff.

Since 0.9, `Facts.context_window_tokens` carries the size of the model's whole context window in
tokens, where the harness's adapter reports one (`pane.facts.context_window_tokens`). It is kept
through a compaction or a clear and forgotten with the session. `context_used` is a percent of
that whole window for every harness, never of a smaller window a harness compacts at by itself.

Since 0.10, `PaneWait.deadline_ms` is when a wait its agent declared with a deadline
(`report --until-time`) ends, in milliseconds since the epoch. The daemon ends the wait then and
tells the agent. Such a wait has no `limit_ms`.

Since 0.10, a pane whose agent ended with a signal or a nonzero exit status that Zeno did not
cause reads `PANE_STATE_CRASHED`, and `DISPLAY_STATE_CRASHED`, until an agent starts in it or
somebody types into it. `Pane.crash` is set exactly while it does: `exit_status`, the `signal`'s
name (`SIGSEGV`, empty for an exit of the agent's own), the `harness` that crashed, whether a
restart `resumes` its session, and `report_path`, the path to a macOS crash report or a Linux
systemd core dump. The path stays empty until Zeno finds a file. `report_pending` is true
while Zeno is looking. A client older than 0.10 that maps unknown enum values to unspecified
reads such a pane as having no state.

Since 0.4, `name_from_session` says the pane took `name` from its agent's session, rather than
being given it by `pane new --name` or a rename. A harness may write such a name itself, as Claude
Code titles a session from how it began, so a client may prefer not to show it. It survives a
resume, a restart, a reopen and a handoff, and a rename in Zeno ends it, even to the same text. It
says where the name came from and not who chose it: a person's `/rename` in Claude Code reads the
same as Claude Code's own title. Only Claude Code's adapter reports a session's name.

### Machines

`TOPIC_MACHINES`: each daemon in the snapshot, by its identity, its display name, its version and
its features: the daemon answering first, then every machine linked to it. The answering daemon's
name is its host name; a linked machine's is what the link calls it, the name given it in the
person's config, which is also how members on it are named here (`critic@winbox`). Since 0.8, a
MachineChanged event when a machine is first linked, or when its daemon says something new of
itself, such as a newer daemon that replaced it serving more. Whether a machine is reachable is its
source's state, which every subscription hears.

### Messages

`TOPIC_MESSAGES`: every group the daemon keeps, without bodies: its members, its policy, whether it
is paused, the number of its latest entry and the human's place in it. An event when a group is
made, changes or is deleted, and one for every entry logged, a post with its body. A post can be
up to 1 MiB, so `msg.history` is how a client catches up on a long backlog.

Since 0.14, each name a group gives a participant comes with a `Participant` beside it: a group's
`participants` beside its `members`, a post's `author_participant` and `to_participants` beside
`author` and `to`, and a waiting post's `author_participant`. Each gives the participant's pane id,
when it is an agent in a pane, and the identity of the daemon it runs on, as `Source.daemon` names
it, so a client need not take `name@machine` apart to find either. A pane on another machine is
given when that machine's daemon said it; the daemon is empty for a machine that is not linked. They
say where the participant is now, not where it was when it posted. Address a participant by its
name, as before.

### Attention

`TOPIC_ATTENTION`: what waits on the human now, as state rather than as a record of
notifications. Each pane asking for them, blocked or stuck; each group with messages that would
ring them, with how many and the newest; and their presence at the desk as Zeno's app reports
it, which reads as unknown once the app stops reporting. With Zeno's app not running there is no
presence, and attention still accumulates. An event when any of it changes, and one when the app
shows the human a banner or posts a notification, which a client may use and nothing depends on.
A Return or Esc typed at a blocked pane's dialog keeps it asking until its screen shows what the
key did, so a dialog that ignored the key is one asking spell, not two. What the human has read of a group is one event to a client hearing either this topic or Messages.

### Places

`TOPIC_PLACES`, since 0.3: where each member of each group on this machine has read, the human
included, so a client can mark which posts each addressee has read. For each group, `places` maps a
member's name to the number of the last entry it has read. A Places event replaces a group's map
whenever a place moves or a member joins or leaves, and comes after the Logged events of the entries
it reaches. A member's place moves to the newest entry when it reads, and not when it posts.
Joining starts a member's place at its Joined entry, past what came before, so post N has been read
by member M when `places[M]` is at least N and no Joined entry for M follows N. A member on another
machine is absent, its place unknown here: its own daemon keeps it.

### Plugins

Subscribe to `TOPIC_PLUGINS` on the daemon running a plugin. The first snapshot carries every
current record on that daemon. Later events set or remove individual records, identified by
`source`, `plugin`, `namespace`, `key`, and optional `pane`. A record carries `set_at_ms` and
`durable`. Removals and custom events carry `at_ms`. A custom event identifies its `source`,
`plugin`, `namespace`, `name`, and the `pane` when it is about one.

A record or event carries a typed `value`. Its `integer` arm holds a signed 64-bit integer and its
`number` arm holds a double. Objects and lists can contain values of any kind. Custom events have
no history. Reconnect with a new subscription after a handoff to read the restored durable records.
An older record whose store did not save `set_at_ms` uses the time it was restored.

### Workspace

`TOPIC_WORKSPACE`, since 0.11: what the workstation's windows hold. `Snapshot.workspace` is one
`WorkspaceSnapshot`: each window with its tabs in order, the tab it shows, its frame and sidebar,
and its floating panes, then the window the keyboard is in, the daemons the windows were attached
to, and the screens the shell last reported. A tab is in at most one window. A window's
`floating` entries are the panes that float over it whichever tab it shows, from the back of their
stack; such a pane's own daemon reports it as not hidden. Each change sends a
`workspace_changed` event carrying the whole snapshot again, and `workspace_rev` rises by one with
each, through a daemon restart and a handoff, so within one connection a client keeps the snapshot
with the highest `workspace_rev` it has seen. The snapshot of a new connection replaces whatever
the client held, whatever its `workspace_rev`: a daemon that lost its file, or could not write its
last change before it was killed, starts from an older state and counts from there.

Only one daemon keeps a workspace: the one on the machine the windows are on, which the app gave
its list of SSH machines, even an empty list. Every daemon lists the topic. Any other daemon,
including one that has not yet been given that list, answers a subscription with no
`Snapshot.workspace` and sends no event. If it is given the list later, it sends
`workspace_changed` then. The topic is never served to another machine's daemon, so a workstation
does not see an SSH machine's workspace through it.

A running Zeno keeps this store current: each window it opens, closes, moves or changes tabs in
is in the next snapshot. `Window.open` says whether the window is on screen; a closed window
stays listed with its tabs, as it can be reopened onto them. A frame is in logical points from the
primary display's top left corner, and is the frame recorded for the window, which is not where
it sits while the display it was on is unplugged.

`WorkspaceRequest.Change` submits a window, tab or pane workspace verb (including `PaneMove`
floating/tiling options and `PaneSetRect`) with the same guards and operation ID as other verbs.
`WorkspaceSnapshot.Window.focused_float` records which window-scoped float holds the keyboard. A
linked daemon forwards workspace requests to the workstation. The workstation keeps membership,
order, focus, window floats and frames, and asks the daemon that owns the pane or tab to change its
layout. Since 0.15, `PaneResize` moves a tiled pane's divider or evens out its tab, row or column,
and `PaneMove` takes `onto`, `new_tab` and `name`. A disconnected or older link refuses a request it
cannot carry. See [Workspace verbs](../contracts.md#47-workspace-verbs) for the supported changes
and their results.

Two changes came in 0.15. `tab_hide` takes a tab out of its window on every machine holding part of
it, with its panes still running, and is ALREADY_SO for a hidden tab. `pane_set_font_size` sets how
far a pane's text is from the configured size, in whole points held to 64 either way, or steps it
`larger` or `smaller`, or clears it with `reset`. Welcome lists the options
`workspace.change.tab_hide` and `workspace.change.pane_set_font_size`.

Since 0.17, `window_forget` removes a closed window and closes the idle shells in it, as `zeno
window forget` does. It is refused while the window is open, or while a pane in it holds anything
but an idle shell. Welcome lists the option `workspace.change.window_forget`.

## Other machines

Since 0.8, a daemon whose Welcome lists the field `machines.linked` answers for every machine
linked to it. Their panes arrive in the same
snapshot and events as its own, each naming the daemon that runs it in `Pane.source`. Each machine is
in `TOPIC_MACHINES` with its own daemon's features, as that daemon's own programs see them, so a
client asks there whether a request about one of its panes is served. Its state is in
`Snapshot.sources` and SourceChanged events:

- CATCHING_UP: the link is up and that machine's panes are still being brought up to date.
- CURRENT: what the snapshot holds of it is what it holds now.
- UNREACHABLE: the link is down, since `unreachable_since_ms` by the answering daemon's clock. Each
  of its panes reads `PANE_STATE_UNREACHABLE`, with `last_state` saying what it was last doing,
  until the link is back and its daemon catches it up.

Events from one machine keep that machine's order, and events from different machines have no
order between them. A pane gone while the link was down closes when the machine catches up.

A request about another machine's pane, a `pane.new` naming another machine's identity in
`machine` or a pane there in `helper_of`, and a `pane.reopen` naming by its id a pane that closed
there, are carried over the link to the daemon holding it, which carries it out by the same
code as its own programs' requests and answers it. The answer comes back as it was given, after
the events the request caused there have reached this subscription. Two answers are this daemon's
own: NOT_SENT while the link is down, since the request never left, and UNKNOWN when the link went
down after the request was sent, since it may have happened there. An operation id reaches the other
daemon kept apart from every other client's, so asking again with the same id after an UNKNOWN never
makes a pane twice. A request that machine's daemon does not list in its own features is refused
UNSUPPORTED here, and nothing is sent.

A daemon answers for its direct links. A client on the laptop sees the laptop and every linked
devenv. A client on a devenv sees that devenv and the laptop. A machine whose daemon speaks a
protocol older than 1.32 keeps its link for messages and appears in the API after it is updated. The
daemon's log says so as `daemon.api.link_too_old`.

Since 0.8, the local daemon keeps the app's last SSH configuration and maintains the links
after the app closes. A Welcome with `machines.ssh_links` advertises link status in
`Snapshot.machine_links` and `MachineLinkChanged` events under `TOPIC_MACHINES`. Each entry is
keyed by its configured name and includes the far daemon's source once it has answered. This
lets a client show a host that has never connected. Authentication and host key failures carry
SSH's last error line and wait for an explicit config reload. Unreachable connections retry.

A link whose far daemon is from a Zeno too old to share its panes and groups with this one reads
`MACHINE_LINK_STATE_TOO_OLD`, and its `detail` says which protocol that daemon speaks. This daemon
reads nothing from it and asks nothing of it until a newer Zeno app attaches to that machine and
takes its panes over, which replaces the daemon. A machine never read is not in this daemon's API
at all. A machine that was read before, and whose daemon was since replaced by one that old, keeps
its last known panes and groups, each pane `unreachable`, and its source state is
`SOURCE_STATE_TOO_OLD` where a dropped link's would be unreachable.

On a config reload that removes a machine, `MachineLinkChanged.removed` removes the named link.
`MachineRemoved` tells subscriptions that include linked sources to clear the far daemon's
source and machine, along with its cached panes and followed groups. A link that is temporarily
unreachable keeps those records.

A daemon whose Welcome also lists the field `groups.linked` shows in `TOPIC_MESSAGES` the groups
kept on the machines linked to it, which nobody here has to join. Each is named as the link names
its machine, the name in the person's config: a group `pair` kept on `winbox` is `pair@winbox`,
its members there read `builder@winbox`, and this machine's members lose their suffix, as they
would if somebody here joined it. `Group.home` names the daemon keeping it, its events carry that
daemon in `Event.source`, and `human_place` is absent, since the human here is not a member.
Whether a followed group is behind is its machine's state: CURRENT in `Snapshot.sources` means
it is as that daemon holds it now.

This daemon keeps none of their posts. It holds each group as the keeping daemon last described it,
and `msg.history` of it is carried to that daemon and answered in this daemon's names. So a link
that was down for a day costs one snapshot when it comes back. Once the machine reads CURRENT
again:

- a group made meanwhile arrives as GroupMade, with `latest` saying how far it has got;
- a group that gained posts meanwhile arrives as GroupChanged with a higher `latest`, and with no
  Logged for those posts: page them with `msg.history` after the last entry you hold;
- a group deleted and made again under the same name arrives as GroupDeleted and then GroupMade,
  since its log is another group's;
- a group deleted meanwhile arrives as GroupDeleted.

While the link is down such a group stays as last known, and `msg.history` of it is answered
NOT_SENT. A machine whose daemon refuses to show its groups, as one too old to or with too many
for one snapshot, is shown for its panes alone, and none of its groups. If the link's name for a
machine changes, its groups go under the old names and come again under the new ones.

A group that somebody here joins is shown once, as the copy this daemon holds: a subscriber is told
the followed group is deleted, then that the copy is made, and the other way round when they leave.
Another machine's daemon is never shown that copy, only the groups kept here.

## Ending and budgets

The daemon ends a connection with an `Ended` saying why, when it can: REPLACED when a newer daemon
took over, so connect to the same socket and subscribe again; STOPPING when it exits; FELL_BEHIND
when the client stopped reading and more than 4096 messages or 32 MiB waited for it, with the
number of the last event it was sent. A client ended for falling behind subscribes again and
fetches the pages it lacks.

## Streaming pane and plugin events from a shell (`zeno events --json`)

A shell script or tool that wants pane and plugin updates without generating a protobuf
client can run `zeno events --json`. It connects directly to this machine's daemon socket
(`$ZENO_DAEMON_SOCKET`, else the install default), does not start a daemon if none is listening,
and prints one JSON object per line (NDJSON), flushed per line, until stopped:

- The first line is the snapshot: `{"type":"snapshot","api":"0.11","daemon_api":"0.11","epoch":...,
  "through":...,"sources":[...],"panes":[...],"machine_links":[...],"plugin_records":[...]}`. `api`
  is the API schema version of the JSON projection this CLI emits. `daemon_api` is the version the
  daemon reported in `Welcome`.
- Each subsequent line is one API event: `pane_appeared`, `pane_changed`, `pane_closed`,
  `source_changed`, `machine_link_changed`, or `machine_removed`, carrying `epoch`, `number`,
  `source`, and the event's payload. Each `pane` object carries the full `zeno.api.Pane` record,
  including linked machines' panes with their `source` identity.
- A `pane_closed` line carries the pane id under `pane`, the close `reason` (`exited` or
  `requested`), and `by` when the closing pane is known. The last two keys are null when the
  owner could not supply them.
- Since 0.18, a `pane_type_event` line carries the `PaneTypeEvent` under `event`: something the
  type of a pane told of, or a field of it that changed.
- The stream can also include `plugin_record_set`, `plugin_record_removed`, and `plugin_event` lines.
  Each `value` is printed as JSON, including every digit of a signed 64-bit integer.
- Since 0.8, an `intent_ended` line carries the `IntentEnded` event under `intent`: how a verb
  queued on a pane ended ("Operations on verbs").
- When the daemon ends the stream cleanly, the last line is `{"type":"ended","reason":...,
  "epoch":...,"reached":...,"detail":...,"resubscribe":true|false}` and the command exits 3.

JSON shows each protobuf oneof's name and the arm it holds. For example, a canvas pane has `"body":
"canvas"` and a `canvas` object. An unset oneof has a `null` value and no arm. The subscription's
`epoch` can be any nonzero unsigned 64-bit integer. It prints with every digit. Use an
integer-preserving JSON parser to compare epochs since a double can lose digits above 2^53.

Delivery of `ended` is best-effort: a consumer that falls behind the daemon's queue budget receives
`ended` with `"reason": "fell_behind"` and `"resubscribe": true` if it reads within five seconds,
and is otherwise hung up on without an `ended` line (as also happens if the daemon is killed),
causing `zeno events --json` to exit 3 on EOF. Every change dropped while behind or disconnected
is gone and cannot be recovered from the daemon. On any non-zero exit - with or without an `ended`
line - restart `zeno events --json` and reconcile against the fresh snapshot's current pane
records (not the missed intermediate transitions). Closing stdout (such as `| head -n 1`) exits 0
without waiting for another event.

`zeno events --json` follows the daemon API's schema version (reported as `api` on the snapshot
line), not the looser rule for agent-facing CLI verbs like `zeno window --json`: while the API
is 0.x a minor bump may break shape and says so in the release notes; from 1.0 existing fields keep
their names and meanings within a major version.

## What the API does not do yet

Workspace changes, tabs and focus are now in [Workspace](#workspace), and linked machines' groups,
history and links without a window open are in [Other machines](#other-machines). The CLI still
reaches further: remote attention (linked machines' `TOPIC_ATTENTION`, `TOPIC_PLACES`, and
`human_place` on followed groups), standalone group administration (there is no standalone create
request - `msg.post` creates a conversation when needed - and no joining, leaving, deleting,
pausing or policy change), schedules, and harness, plugin or package management are not served by
the API. A `zeno` verb added later that reads or acts on agents comes to the API in the same
change, or the change says why not.
