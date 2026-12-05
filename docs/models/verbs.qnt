// -*- mode: Bluespec; -*-

// How a verb is repeated, cancelled and ended when the daemon that was asked and the daemon that
// acts are different machines: docs/contracts.md, sections 4.4 to 4.6. README.md beside this file
// says what the model covers, what it leaves out and how to check it.
//
// One operation name, one caller. The caller calls the verb, repeats the call, cancels and
// forgets. "A" is the daemon that was asked and "B" the daemon that acts. A message once sent
// stays in `soup` and may be delivered at any time, any number of times, or never, which covers a
// link that drops, delays, reorders and repeats. A deadline is an action that may fire at any
// time, so the two daemons' clocks agree on nothing.
//
// Each rule of the design is a constant. With every rule on, `safe` holds. Turning one off gives
// the behavior the rule exists to prevent: verbs_rules.qnt has an instance for each.
module verbs {
  const MAX_USES: int
  const MAX_TRIES: int

  // A writes each fact to its binding before the step the fact covers: the use's id before
  // sending, "sent" before sending, an ending before telling the caller.
  const A_WRITES_AHEAD: bool
  // A cancel for a try that was sent is decided by B, and the try stays in flight until then.
  const CANCEL_WAITS: bool
  // A ends a try by itself only while B owes it no answer under this use.
  const OWED_RULE: bool
  // A try carries a number, and B does nothing for a number below the highest it has seen.
  const TRY_NUMBERS: bool
  // B keeps an ending that did nothing, with its number, as the use's last ending.
  const KEEP_NOTHING: bool
  // B keeps every ending after which the use has acted or may have.
  const KEEP_STICKY: bool
  // B records each step as begun before it writes that step to the pane.
  const B_WRITES_AHEAD: bool
  // B checks `expect` again before it writes to the pane.
  const CHECK_BEFORE_WRITE: bool
  // B forgets a use only when it owes A no answer under it, or A has stopped sending under it.
  const RETIRE_FIRST: bool
  // A message sent before B forgot its use does nothing when it arrives after: by then it is
  // past its try's deadline.
  const LATE_DOES_NOTHING: bool

  pure val USES = 1.to(MAX_USES)
  pure val TRIES = 1.to(MAX_TRIES)

  // Endings that say the try did nothing. `unreachable` is A's `gave_up` for a try it never sent.
  pure val NOTHING = Set("refused", "gave_up", "cancelled", "unreachable")
  // Endings after which no repeat acts. `interrupted` is B's `unknown` at the first line.
  // `then_stopped` is any of `refused`, `gave_up`, `cancelled` and `superseded` at step `then`:
  // the first line took effect and none of the follow-up was typed. `then_interrupted` is
  // `unknown` at step `then`.
  pure val STICKY = Set("done", "interrupted", "then_stopped", "then_interrupted")
  // `no_answer`, A's `unknown`, is in neither set: a repeat after it is sent, and B decides.

  // B's states for work it holds. `then` is a first line that took effect with its follow-up
  // waiting, and `then_started` a follow-up being typed.
  pure val LIVE = Set("queued", "started", "then", "then_started")

  // A's binding for one use of the name. `ts` is none, unsent, sent or ended. `owed` says a try
  // of this use was sent and B has not yet said how the use stands. `retired` says the use's
  // time is over and A sends nothing more under it.
  type Asked = { tryNo: int, ts: str, owed: bool, cancelWanted: bool, last: str, retired: bool }
  // B's record for one use: the highest try number seen, and how the use stands there. `st` is
  // none, a state of LIVE, or an ending.
  type Acting = { tryNo: int, st: str }
  type Msg = { kind: str, use: int, tryNo: int, ending: str }
  type Heard = { use: int, tryNo: int, ending: str }

  var asked: int -> Asked
  // The use the name is bound to, or 0.
  var current: int
  var minted: int
  var acting: int -> Acting
  var soup: Set[Msg]
  // Messages that were sent before B forgot their use.
  var dead: Set[Msg]
  // Whether the verb's `expect` holds at B right now.
  var guardHolds: bool

  // What follows only observes. The caller's uses are counted in `epoch`, which `forget` and a
  // use's expiry raise, and `owner` says which of the caller's uses each id was minted for.
  var epoch: int
  var owner: int -> int
  var heard: Set[Heard]
  var heardCount: int -> int
  var writes: int -> int
  var writeTry: int -> int
  var writeGuarded: int -> bool
  var thenWrites: int -> int
  // A cancel reached B after B had begun to write under the use.
  var cancelMetWork: int -> bool

  pure def key(u: int, n: int): int = u * 10 + n
  pure def tryMsg(u: int, n: int): Msg = { kind: "try", use: u, tryNo: n, ending: "" }
  pure def cancelMsg(u: int, n: int): Msg = { kind: "cancel", use: u, tryNo: n, ending: "" }
  pure def endingMsg(u: int, n: int, e: str): Msg = { kind: "ending", use: u, tryNo: n, ending: e }

  pure val NO_MSGS: Set[Msg] = Set()
  pure val UNBOUND: Asked =
    { tryNo: 0, ts: "none", owed: false, cancelWanted: false, last: "", retired: false }

  // ---- A: the daemon that was asked ---------------------------------------------------------

  pure def inFlight(r: Asked): bool = r.ts == "unsent" or r.ts == "sent"
  pure def cancellable(r: Asked): bool = r.ts == "unsent" or (r.ts == "sent" and not(r.cancelWanted))

  // A try is A's to end only while nothing sent under its use is unanswered: B may still hold
  // work from an earlier try that A gave up waiting for.
  pure def endsAtAsked(r: Asked): bool = r.ts == "unsent" and not(OWED_RULE and r.owed)

  // Once a cancel is carried, the try itself is never sent: `ts` becomes sent without a try
  // message, so only the cancel is resent.
  pure def cancelAtAsked(r: Asked, u: int): { rec: Asked, msgs: Set[Msg], ends: bool } =
    if (endsAtAsked(r))
      { rec: { ...r, ts: "ended", last: "cancelled" }, msgs: NO_MSGS, ends: true }
    else if (r.ts == "sent" and not(CANCEL_WAITS))
      { rec: { ...r, ts: "ended", last: "cancelled" }, msgs: Set(cancelMsg(u, r.tryNo)), ends: true }
    else
      { rec: { ...r, ts: "sent", cancelWanted: true }, msgs: Set(cancelMsg(u, r.tryNo)), ends: false }

  pure def deadlineEnding(r: Asked): str = if (endsAtAsked(r)) "unreachable" else "no_answer"

  // A's try has ended and B still owes an answer, so B may hold the use's work queued. A cancel
  // or a `forget` then sends a cancel under the last number, and changes nothing A holds.
  pure def withdrawable(r: Asked): bool = r.ts == "ended" and r.owed and not(r.retired)

  // ---- B: the daemon that acts --------------------------------------------------------------

  pure def didNothing(st: str): bool = Set("none", "refused", "gave_up", "cancelled").contains(st)
  pure def below(n: int, rec: Acting): bool = TRY_NUMBERS and n < rec.tryNo
  pure def above(n: int, rec: Acting): bool = not(TRY_NUMBERS) or n > rec.tryNo

  pure def kept(n: int, e: str): Acting =
    if (STICKY.contains(e)) {
      if (KEEP_STICKY) { tryNo: n, st: e } else { tryNo: 0, st: "none" }
    } else {
      if (KEEP_NOTHING) { tryNo: n, st: e } else { tryNo: 0, st: "none" }
    }

  // A try numbered above the record. It is carried out only when the use's last try did nothing.
  // Otherwise the record takes the number and the try is answered from the record. `refused`
  // stands for every ending B can give a try as it arrives: a failed guard, any other refusal,
  // and `gave_up` for a try that arrives after its deadline.
  pure def onTry(rec: Acting, u: int, n: int, takeUp: bool): { rec: Acting, msgs: Set[Msg] } =
    if (didNothing(rec.st)) {
      if (takeUp) { rec: { tryNo: n, st: "queued" }, msgs: NO_MSGS }
      else { rec: kept(n, "refused"), msgs: Set(endingMsg(u, n, "refused")) }
    } else if (STICKY.contains(rec.st)) {
      { rec: { ...rec, tryNo: n }, msgs: Set(endingMsg(u, n, rec.st)) }
    } else {
      { rec: { ...rec, tryNo: n }, msgs: NO_MSGS }
    }

  // A cancel numbered at or above the record. It writes `cancelled` while nothing was written
  // to the pane under this use, and stops a follow-up that is still waiting. Otherwise it is
  // answered from the record.
  pure def onCancel(rec: Acting, u: int, n: int): { rec: Acting, msgs: Set[Msg] } =
    if (rec.st == "queued" or rec.st == "none" or (didNothing(rec.st) and above(n, rec))) {
      { rec: kept(n, "cancelled"), msgs: Set(endingMsg(u, n, "cancelled")) }
    } else if (rec.st == "then") {
      { rec: kept(n, "then_stopped"), msgs: Set(endingMsg(u, n, "then_stopped")) }
    } else if (STICKY.contains(rec.st)) {
      { rec: { ...rec, tryNo: n }, msgs: Set(endingMsg(u, n, rec.st)) }
    } else if (LIVE.contains(rec.st)) {
      { rec: { ...rec, tryNo: n }, msgs: NO_MSGS }
    } else {
      { rec: rec, msgs: NO_MSGS }
    }

  // A restart or a handoff loses what B had queued. Without the record written ahead, B takes a
  // step it had begun to type for one still waiting.
  pure def restartEnding(rec: Acting): str =
    if (rec.st == "started") { if (B_WRITES_AHEAD) "interrupted" else "gave_up" }
    else if (rec.st == "then_started") { if (B_WRITES_AHEAD) "then_interrupted" else "then_stopped" }
    else if (rec.st == "then") "then_stopped"
    else "gave_up"
  pure def afterRestart(rec: Acting): Acting =
    if (LIVE.contains(rec.st)) kept(rec.tryNo, restartEnding(rec)) else rec

  pure def mayEnd(st: str, e: str): bool = or {
    st == "queued" and Set("gave_up", "refused").contains(e),
    st == "started" and Set("done", "interrupted").contains(e),
    st == "then" and e == "then_stopped",
    st == "then_started" and Set("done", "then_interrupted").contains(e),
  }

  // ---- frames -------------------------------------------------------------------------------

  action keepBinding = all { current' = current, minted' = minted, epoch' = epoch, owner' = owner }
  action keepAsked = all { asked' = asked, keepBinding }
  action keepHeard = all { heard' = heard, heardCount' = heardCount }
  action keepFirstWrite = all { writes' = writes, writeTry' = writeTry, writeGuarded' = writeGuarded }
  action keepWrites = all {
    keepFirstWrite, thenWrites' = thenWrites, cancelMetWork' = cancelMetWork, dead' = dead,
  }
  action keepActing = all { acting' = acting, keepWrites, guardHolds' = guardHolds }

  action hear(u: int, n: int, e: str): bool = all {
    heard' = heard.union(Set({ use: u, tryNo: n, ending: e })),
    heardCount' = heardCount.setBy(key(u, n), c => c + 1),
  }

  action init = all {
    asked' = 0.to(MAX_USES).mapBy(_ => UNBOUND),
    current' = 0,
    minted' = 0,
    acting' = USES.mapBy(_ => { tryNo: 0, st: "none" }),
    soup' = NO_MSGS,
    dead' = NO_MSGS,
    guardHolds' = true,
    epoch' = 1,
    owner' = USES.mapBy(_ => 0),
    heard' = Set(),
    heardCount' = tuples(USES, TRIES).map(p => key(p._1, p._2)).mapBy(_ => 0),
    writes' = USES.mapBy(_ => 0),
    writeTry' = USES.mapBy(_ => 0),
    writeGuarded' = USES.mapBy(_ => true),
    thenWrites' = USES.mapBy(_ => 0),
    cancelMetWork' = USES.mapBy(_ => false),
  }

  // ---- the caller ---------------------------------------------------------------------------

  // A first call under the name: A binds the name to a new use before it sends anything.
  action call = all {
    current == 0,
    minted < MAX_USES,
    asked' = asked.set(minted + 1, { ...UNBOUND, tryNo: 1, ts: "unsent" }),
    current' = minted + 1,
    minted' = minted + 1,
    owner' = owner.set(minted + 1, epoch),
    epoch' = epoch,
    soup' = soup, keepActing, keepHeard,
  }

  // A repeat after an ending that lets the caller try again. A repeat while a try is in flight,
  // or after an ending of STICKY, is answered from A's binding and changes nothing.
  action repeat = {
    val r = asked.get(current)
    all {
      current != 0,
      r.ts == "ended",
      not(STICKY.contains(r.last)),
      r.tryNo < MAX_TRIES,
      asked' = asked.set(current, { ...r, tryNo: r.tryNo + 1, ts: "unsent", cancelWanted: false, last: "" }),
      keepBinding, soup' = soup, keepActing, keepHeard,
    }
  }

  action cancel = {
    val r = asked.get(current)
    val c = cancelAtAsked(r, current)
    all {
      current != 0,
      cancellable(r) or withdrawable(r),
      asked' = if (cancellable(r)) asked.set(current, c.rec) else asked,
      soup' = soup.union(if (cancellable(r)) c.msgs else Set(cancelMsg(current, r.tryNo))),
      if (cancellable(r) and c.ends) hear(current, r.tryNo, "cancelled") else keepHeard,
      keepBinding, keepActing,
    }
  }

  // `forget` cancels what the use has in flight and frees the name. The old use keeps its
  // binding, so its cancel is still carried and its try still ends once.
  action forget = {
    val r = asked.get(current)
    val c = cancelAtAsked(r, current)
    all {
      current != 0,
      asked' = if (cancellable(r)) asked.set(current, c.rec) else asked,
      soup' = if (cancellable(r)) soup.union(c.msgs)
              else if (withdrawable(r)) soup.union(Set(cancelMsg(current, r.tryNo)))
              else soup,
      if (cancellable(r) and c.ends) hear(current, r.tryNo, "cancelled") else keepHeard,
      current' = 0,
      epoch' = epoch + 1,
      minted' = minted, owner' = owner, keepActing,
    }
  }

  // ---- A's own steps ------------------------------------------------------------------------

  // The first send. Every later resend is the same message, which the soup already repeats.
  action aSend(u: int): bool = {
    val r = asked.get(u)
    all {
      r.ts == "unsent",
      asked' = asked.set(u, { ...r, ts: "sent", owed: true }),
      soup' = soup.union(Set(tryMsg(u, r.tryNo))),
      keepBinding, keepActing, keepHeard,
    }
  }

  action aDeadline(u: int): bool = {
    val r = asked.get(u)
    all {
      inFlight(r),
      asked' = asked.set(u, { ...r, ts: "ended", last: deadlineEnding(r) }),
      hear(u, r.tryNo, deadlineEnding(r)),
      keepBinding, soup' = soup, keepActing,
    }
  }

  // A takes an ending only for the try it is waiting on. B's answer says how the whole use
  // stands, so B owes nothing after it.
  action aHear(m: Msg): bool = {
    val r = asked.get(m.use)
    all {
      soup.contains(m),
      m.kind == "ending",
      r.ts == "sent",
      r.tryNo == m.tryNo,
      asked' = asked.set(m.use, { ...r, ts: "ended", last: m.ending, owed: false }),
      hear(m.use, m.tryNo, m.ending),
      keepBinding, soup' = soup, keepActing,
    }
  }

  // A use's time is over: A sends nothing more under it, and a call under the name begins a new
  // use. Only a use whose try has ended can be retired, since a try ends by its deadline.
  action aRetire(u: int): bool = {
    val r = asked.get(u)
    all {
      r.ts == "ended",
      not(r.retired),
      asked' = asked.set(u, { ...r, retired: true }),
      current' = if (current == u) 0 else current,
      epoch' = if (current == u) epoch + 1 else epoch,
      minted' = minted, owner' = owner,
      soup' = soup, keepActing, keepHeard,
    }
  }

  // With everything written ahead, a restart of A changes nothing it holds. Without, a restart
  // can lose the binding, the fact that a try was sent, or the ending A told the caller.
  action aRestartLoses(u: int): bool = {
    val r = asked.get(u)
    all {
      not(A_WRITES_AHEAD),
      any {
        all { current == u, inFlight(r), current' = 0, asked' = asked },
        all { r.ts == "sent", not(r.cancelWanted), current' = current,
              asked' = asked.set(u, { ...r, ts: "unsent", owed: false }) },
        all { r.ts == "ended", not(r.retired), not(r.owed), r.last != "unreachable",
              r.last == "cancelled" implies r.cancelWanted,
              current' = current, asked' = asked.set(u, { ...r, ts: "sent", last: "" }) },
      },
      minted' = minted, epoch' = epoch, owner' = owner,
      soup' = soup, keepActing, keepHeard,
    }
  }

  // ---- B's own steps ------------------------------------------------------------------------

  pure def arrives(m: Msg, gone: Set[Msg]): bool = not(LATE_DOES_NOTHING and gone.contains(m))

  action bTry(m: Msg, accept: bool): bool = {
    val rec = acting.get(m.use)
    val out = onTry(rec, m.use, m.tryNo, accept and guardHolds)
    all {
      soup.contains(m),
      arrives(m, dead),
      m.kind == "try",
      above(m.tryNo, rec),
      acting' = acting.set(m.use, out.rec),
      soup' = soup.union(out.msgs),
      keepWrites, guardHolds' = guardHolds, keepAsked, keepHeard,
    }
  }

  action bCancel(m: Msg): bool = {
    val rec = acting.get(m.use)
    val out = onCancel(rec, m.use, m.tryNo)
    all {
      soup.contains(m),
      arrives(m, dead),
      m.kind == "cancel",
      not(below(m.tryNo, rec)),
      acting' = acting.set(m.use, out.rec),
      soup' = soup.union(out.msgs),
      cancelMetWork' = cancelMetWork.setBy(m.use, c =>
        c or Set("started", "then", "then_started").contains(rec.st) or STICKY.contains(rec.st)),
      keepFirstWrite, thenWrites' = thenWrites, dead' = dead,
      guardHolds' = guardHolds, keepAsked, keepHeard,
    }
  }

  // B begins to type the first line.
  action bStart(u: int): bool = {
    val rec = acting.get(u)
    all {
      rec.st == "queued",
      guardHolds or not(CHECK_BEFORE_WRITE),
      acting' = acting.set(u, { ...rec, st: "started" }),
      writes' = writes.setBy(u, w => w + 1),
      writeTry' = writeTry.set(u, rec.tryNo),
      writeGuarded' = writeGuarded.set(u, guardHolds),
      thenWrites' = thenWrites, cancelMetWork' = cancelMetWork, dead' = dead,
      guardHolds' = guardHolds, soup' = soup, keepAsked, keepHeard,
    }
  }

  // The first line took effect, and the verb has a follow-up that now waits its turn.
  action bLineTaken(u: int): bool = {
    val rec = acting.get(u)
    all {
      rec.st == "started",
      acting' = acting.set(u, { ...rec, st: "then" }),
      keepWrites, guardHolds' = guardHolds, soup' = soup, keepAsked, keepHeard,
    }
  }

  // B begins to type the follow-up. `expect` is not checked for it (section 4.3).
  action bThenStart(u: int): bool = {
    val rec = acting.get(u)
    all {
      rec.st == "then",
      acting' = acting.set(u, { ...rec, st: "then_started" }),
      thenWrites' = thenWrites.setBy(u, w => w + 1),
      keepFirstWrite, cancelMetWork' = cancelMetWork, dead' = dead,
      guardHolds' = guardHolds, soup' = soup, keepAsked, keepHeard,
    }
  }

  // A try ends at B. `mayEnd` says which ending each state allows.
  action bEnd(u: int, e: str): bool = {
    val rec = acting.get(u)
    all {
      mayEnd(rec.st, e),
      acting' = acting.set(u, kept(rec.tryNo, e)),
      soup' = soup.union(Set(endingMsg(u, rec.tryNo, e))),
      keepWrites, guardHolds' = guardHolds, keepAsked, keepHeard,
    }
  }

  action bRestart = {
    val live = USES.filter(u => LIVE.contains(acting.get(u).st))
    all {
      live != Set(),
      acting' = acting.keys().mapBy(u => afterRestart(acting.get(u))),
      soup' = soup.union(live.map(u => endingMsg(u, acting.get(u).tryNo, restartEnding(acting.get(u))))),
      keepWrites, guardHolds' = guardHolds, keepAsked, keepHeard,
    }
  }

  // B forgets a use whose work has ended. B keeps a record for 48 hours after the latest
  // deadline it has seen, and while it owes an answer A sends nothing under the use later than
  // 24 hours after the first owed try's deadline. So when B forgets, either it owes nothing or
  // A has retired the use, which is RETIRE_FIRST, and every message sent so far under the use is
  // past its try's deadline, which is `dead`.
  action bForget(u: int): bool = {
    val rec = acting.get(u)
    all {
      rec.st != "none",
      not(LIVE.contains(rec.st)),
      asked.get(u).retired or not(asked.get(u).owed) or not(RETIRE_FIRST),
      acting' = acting.set(u, { tryNo: 0, st: "none" }),
      dead' = dead.union(soup.filter(m => m.use == u and m.kind != "ending")),
      keepFirstWrite, thenWrites' = thenWrites, cancelMetWork' = cancelMetWork,
      guardHolds' = guardHolds, soup' = soup, keepAsked, keepHeard,
    }
  }

  action guardChanges = all {
    guardHolds' = not(guardHolds),
    acting' = acting, keepWrites, soup' = soup, keepAsked, keepHeard,
  }

  // One action per kind of step, each choosing only what it needs, so the checker does not
  // generate the same step under every choice the step ignores.
  action stepUse = {
    nondet u = USES.oneOf()
    any {
      aSend(u), aDeadline(u), aRetire(u), aRestartLoses(u),
      bStart(u), bLineTaken(u), bThenStart(u), bForget(u),
    }
  }

  action stepHear = {
    nondet u = USES.oneOf()
    nondet n = TRIES.oneOf()
    nondet e = STICKY.union(Set("refused", "gave_up", "cancelled")).oneOf()
    aHear(endingMsg(u, n, e))
  }

  action stepDeliver = {
    nondet u = USES.oneOf()
    nondet n = TRIES.oneOf()
    nondet accept = Set(true, false).oneOf()
    any { bTry(tryMsg(u, n), accept), bCancel(cancelMsg(u, n)) }
  }

  action stepEnd = {
    nondet u = USES.oneOf()
    nondet e = STICKY.union(Set("refused", "gave_up")).oneOf()
    bEnd(u, e)
  }

  action step = any {
    call, repeat, cancel, forget,
    stepUse, stepHear, stepDeliver, stepEnd,
    bRestart, guardChanges,
  }

  // ---- properties ---------------------------------------------------------------------------

  // 1. A use of an operation's name acts at most once: one first line, and one follow-up after
  // it at most.
  val actsOnce = and {
    1.to(MAX_USES).forall(ep =>
      USES.filter(u => owner.get(u) == ep).fold(0, (sum, u) => sum + writes.get(u)) <= 1),
    USES.forall(u => thenWrites.get(u) <= writes.get(u)),
  }

  // 2. Each try ends at most once for its caller.
  val endsOnce = heardCount.keys().forall(k => heardCount.get(k) <= 1)

  // 3. `done`, and any ending at step `then`, only when the first line was written.
  val doneIsTrue = heard.forall(h =>
    Set("done", "then_stopped", "then_interrupted").contains(h.ending) implies writes.get(h.use) >= 1)

  // 4. After `refused`, `gave_up` or `cancelled` at the first line for a try, nothing is written
  // under that try's number or a lower one. A later write needs a higher number, which only a
  // later call by the caller mints. `unknown` promises nothing.
  val nothingIsTrue = heard.forall(h => NOTHING.contains(h.ending) implies
    (writeTry.get(h.use) == 0 or writeTry.get(h.use) > h.tryNo))

  // 5. Once the caller heard an ending of STICKY for a try, that try is the use's last.
  val stickyIsLast = heard.forall(h => STICKY.contains(h.ending) implies asked.get(h.use).tryNo == h.tryNo)

  // 6. The first line is written only while `expect` holds at B.
  val guardsHeld = USES.forall(u => writeGuarded.get(u))

  val safe = and { actsOnce, endsOnce, doneIsTrue, nothingIsTrue, stickyIsLast, guardsHeld }

  // ---- witnesses: states the model must be able to reach --------------------------------------

  def heardOf(e: str): bool = heard.exists(h => h.ending == e)
  val wDone = heardOf("done")
  val wRefused = heardOf("refused")
  val wGaveUp = heardOf("gave_up")
  val wInterrupted = heardOf("interrupted")
  val wThenStopped = heardOf("then_stopped")
  val wThenInterrupted = heardOf("then_interrupted")
  val wUnreachable = heardOf("unreachable")
  val wNoAnswer = heardOf("no_answer")
  // A cancel that B decided.
  val wCancelledAtActing = USES.exists(u => asked.get(u).cancelWanted and asked.get(u).last == "cancelled")
  // A cancel that reached B too late: B had already begun to write.
  val wCancelTooLate = USES.exists(u => cancelMetWork.get(u) and asked.get(u).last == "done")
  // A cancel sent after the try ended `no_answer` took back what B still had queued.
  val wCancelAfterNoAnswer = USES.exists(u => and {
    asked.get(u).last == "no_answer", not(asked.get(u).cancelWanted),
    acting.get(u).st == "cancelled", acting.get(u).tryNo == asked.get(u).tryNo,
  })
  // A cancel that stopped a follow-up after the first line took effect.
  val wCancelStopsFollowUp = USES.exists(u => asked.get(u).cancelWanted and asked.get(u).last == "then_stopped")
  // A later try acts after an earlier one ended without acting.
  val wSecondTryActs = USES.exists(u => writeTry.get(u) == 2)
  // A lost answer: the first try's work is reported under the second try's number.
  val wAnsweredUnderLaterNumber = heard.exists(h => h.ending == "done" and h.tryNo > writeTry.get(h.use))
  // Both uses of the name act, once each.
  val wBothUsesAct = MAX_USES >= 2 and writes.get(1) == 1 and writes.get(MAX_USES) == 1
  // B forgot a use that had acted, with a copy of its try still on the way.
  val wForgotActedUse = USES.exists(u => writes.get(u) == 1 and acting.get(u).st == "none" and dead.exists(m => m.use == u))
}
