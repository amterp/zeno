// -*- mode: Bluespec; -*-

// Instances of verbs.qnt. `design` has every rule on and `safe` must hold in it. Each other
// module turns one rule off, and `safe` must fail in it: that is what shows the rule is needed.

module design {
  import verbs(MAX_USES = 2, MAX_TRIES = 2, A_WRITES_AHEAD = true, CANCEL_WAITS = true,
    OWED_RULE = true, TRY_NUMBERS = true, KEEP_NOTHING = true, KEEP_STICKY = true,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = true).* from "./verbs"
}

module three_tries {
  import verbs(MAX_USES = 1, MAX_TRIES = 3, A_WRITES_AHEAD = true, CANCEL_WAITS = true,
    OWED_RULE = true, TRY_NUMBERS = true, KEEP_NOTHING = true, KEEP_STICKY = true,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = true).* from "./verbs"
}

module two_uses {
  import verbs(MAX_USES = 2, MAX_TRIES = 1, A_WRITES_AHEAD = true, CANCEL_WAITS = true,
    OWED_RULE = true, TRY_NUMBERS = true, KEEP_NOTHING = true, KEEP_STICKY = true,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = true).* from "./verbs"
}

module small {
  import verbs(MAX_USES = 1, MAX_TRIES = 2, A_WRITES_AHEAD = true, CANCEL_WAITS = true,
    OWED_RULE = true, TRY_NUMBERS = true, KEEP_NOTHING = true, KEEP_STICKY = true,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = true).* from "./verbs"
}

module without_asked_writing_ahead {
  import verbs(MAX_USES = 2, MAX_TRIES = 1, A_WRITES_AHEAD = false, CANCEL_WAITS = true,
    OWED_RULE = true, TRY_NUMBERS = true, KEEP_NOTHING = true, KEEP_STICKY = true,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = true).* from "./verbs"
}

module without_cancel_waiting {
  import verbs(MAX_USES = 1, MAX_TRIES = 2, A_WRITES_AHEAD = true, CANCEL_WAITS = false,
    OWED_RULE = true, TRY_NUMBERS = true, KEEP_NOTHING = true, KEEP_STICKY = true,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = true).* from "./verbs"
}

module without_owed_rule {
  import verbs(MAX_USES = 1, MAX_TRIES = 2, A_WRITES_AHEAD = true, CANCEL_WAITS = true,
    OWED_RULE = false, TRY_NUMBERS = true, KEEP_NOTHING = true, KEEP_STICKY = true,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = true).* from "./verbs"
}

module without_try_numbers {
  import verbs(MAX_USES = 1, MAX_TRIES = 2, A_WRITES_AHEAD = true, CANCEL_WAITS = true,
    OWED_RULE = true, TRY_NUMBERS = false, KEEP_NOTHING = true, KEEP_STICKY = true,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = true).* from "./verbs"
}

module without_keeping_nothing {
  import verbs(MAX_USES = 1, MAX_TRIES = 2, A_WRITES_AHEAD = true, CANCEL_WAITS = true,
    OWED_RULE = true, TRY_NUMBERS = true, KEEP_NOTHING = false, KEEP_STICKY = true,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = true).* from "./verbs"
}

module without_keeping_sticky {
  import verbs(MAX_USES = 1, MAX_TRIES = 2, A_WRITES_AHEAD = true, CANCEL_WAITS = true,
    OWED_RULE = true, TRY_NUMBERS = true, KEEP_NOTHING = true, KEEP_STICKY = false,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = true).* from "./verbs"
}

module without_acting_writing_ahead {
  import verbs(MAX_USES = 1, MAX_TRIES = 2, A_WRITES_AHEAD = true, CANCEL_WAITS = true,
    OWED_RULE = true, TRY_NUMBERS = true, KEEP_NOTHING = true, KEEP_STICKY = true,
    B_WRITES_AHEAD = false, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = true).* from "./verbs"
}

module without_check_before_write {
  import verbs(MAX_USES = 1, MAX_TRIES = 2, A_WRITES_AHEAD = true, CANCEL_WAITS = true,
    OWED_RULE = true, TRY_NUMBERS = true, KEEP_NOTHING = true, KEEP_STICKY = true,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = false,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = true).* from "./verbs"
}

module without_retiring_first {
  import verbs(MAX_USES = 1, MAX_TRIES = 2, A_WRITES_AHEAD = true, CANCEL_WAITS = true,
    OWED_RULE = true, TRY_NUMBERS = true, KEEP_NOTHING = true, KEEP_STICKY = true,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = false, LATE_DOES_NOTHING = true).* from "./verbs"
}

module without_late_rule {
  import verbs(MAX_USES = 1, MAX_TRIES = 2, A_WRITES_AHEAD = true, CANCEL_WAITS = true,
    OWED_RULE = true, TRY_NUMBERS = true, KEEP_NOTHING = true, KEEP_STICKY = true,
    B_WRITES_AHEAD = true, CHECK_BEFORE_WRITE = true,
    RETIRE_FIRST = true, LATE_DOES_NOTHING = false).* from "./verbs"
}
