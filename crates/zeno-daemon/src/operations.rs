//! The operation ids a daemon remembers, so that a program that asks again for something it may
//! already have got never gets it twice (MIP-10, section 5; Fencil:
//! public-api-outcomes-idempotency-and-ack).
//!
//! A program names an operation with an id of its choosing, scoped by the client name its Hello
//! gave. The daemon that carries the operation out keeps a record of it for [`RETENTION_MS`]
//! from when it began, and for as long as it is still under way, saved with the rest of what it
//! keeps, so the record outlives a reconnect, a handoff and a restart. A repeat of a done operation gets its first result; a repeat of one whose fate is
//! not known is never carried out again.
//!
//! The cap never forgets a record before its time: a store holding [`CAPACITY`] refuses a new
//! operation instead, since forgetting one early would carry out a retry of it twice.

use serde::{Deserialize, Serialize};

/// How long a record is kept: a day, long enough for a program's server to restart and for a
/// phone that was offline overnight to ask again.
pub(crate) const RETENTION_MS: u64 = 24 * 60 * 60 * 1000;

/// The most records a store holds.
pub(crate) const CAPACITY: usize = 4096;

/// One remembered operation, as a daemon saves it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Record<R> {
    client: String,
    id: String,
    /// What was asked ([`fingerprint`]), so that a reused id is told from a repeat.
    asked: u64,
    /// When it was begun, in milliseconds since 1970: a wall clock, since the record has to
    /// mean the same in a restarted daemon.
    at_ms: u64,
    state: State<R>,
    /// The daemon of another machine that it was sent on to, which carries it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sent_to: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State<R> {
    /// Begun and not finished.
    UnderWay,
    Done(R),
    /// It may have been carried out, and nothing can say whether it was.
    Uncertain,
}

/// Who carries out an operation that a store remembers.
#[derive(Debug, PartialEq)]
pub(crate) enum CarriedOut {
    Here,
    /// The daemon of another machine, by its identity.
    By(String),
}

/// What a store said of an operation about to be carried out.
#[derive(Debug, PartialEq)]
pub(crate) enum Begun<R> {
    /// Not seen before: it is now under way, and the caller carries it out.
    New,
    /// The same operation, still being carried out.
    UnderWay,
    /// The same operation, carried out before, with what it came to.
    Done(R),
    /// The same operation, whose fate is not known.
    Uncertain,
    /// The same operation, sent on to this daemon, which alone knows what it came to. It is under
    /// way again, and the caller asks that daemon.
    SentTo(String),
    /// The id named another operation.
    Reused,
    /// The store is full, and nothing was begun.
    Full,
}

impl<R> Record<R> {
    fn is_kept(&self, now_ms: u64) -> bool {
        matches!(self.state, State::UnderWay) || now_ms < self.at_ms.saturating_add(RETENTION_MS)
    }
}

/// The operations one daemon carries out of one kind, such as the panes it makes.
#[derive(Debug)]
pub(crate) struct Operations<R> {
    /// Oldest first.
    records: Vec<Record<R>>,
    capacity: usize,
}

impl<R> Default for Operations<R> {
    fn default() -> Self {
        Operations { records: Vec::new(), capacity: CAPACITY }
    }
}

impl<R: Clone> Operations<R> {
    /// The store a daemon saved. An operation it saved while under way may have been carried out
    /// before that daemon stopped or handed over, which nothing here can know.
    pub(crate) fn from_saved(records: Vec<Record<R>>) -> Self {
        let records = records
            .into_iter()
            .map(|mut record| {
                if matches!(record.state, State::UnderWay) {
                    record.state = State::Uncertain;
                }
                record
            })
            .collect();
        Operations { records, ..Operations::default() }
    }

    /// What a daemon saves of the store.
    pub(crate) fn saved(&self) -> Vec<Record<R>> {
        self.records.clone()
    }

    /// Begins the operation `client` calls `id`, which asks what `asked` fingerprints, unless it
    /// was seen within the retention period.
    pub(crate) fn begin(&mut self, client: &str, id: &str, asked: u64, now_ms: u64) -> Begun<R> {
        self.begin_by(client, id, asked, None, now_ms)
    }

    /// [`begin`](Self::begin) for an operation about to be sent on to the daemon `to`. One of
    /// unknown fate can be sent again, to the daemon it went to first, by one caller at a time.
    pub(crate) fn send(
        &mut self,
        client: &str,
        id: &str,
        asked: u64,
        to: &str,
        now_ms: u64,
    ) -> Begun<R> {
        let begun = self.begin_by(client, id, asked, Some(to.to_string()), now_ms);
        let sent_to = self.find(client, id).and_then(|record| record.sent_to.clone());
        match (begun, sent_to) {
            (Begun::Uncertain, Some(daemon)) => {
                self.settle(client, id, State::UnderWay);
                Begun::SentTo(daemon)
            }
            (begun, _) => begun,
        }
    }

    fn begin_by(
        &mut self,
        client: &str,
        id: &str,
        asked: u64,
        sent_to: Option<String>,
        now_ms: u64,
    ) -> Begun<R> {
        // One under way is never forgotten, however long its start takes: a retry would begin it
        // again under the same id, and the first, finishing late, would settle the second's record.
        self.records.retain(|record| record.is_kept(now_ms));
        if let Some(record) = self.find(client, id) {
            if record.asked != asked {
                return Begun::Reused;
            }
            return match &record.state {
                State::Done(result) => Begun::Done(result.clone()),
                State::UnderWay => Begun::UnderWay,
                State::Uncertain => Begun::Uncertain,
            };
        }
        if self.records.len() >= self.capacity {
            return Begun::Full;
        }
        self.records.push(Record {
            client: client.to_string(),
            id: id.to_string(),
            asked,
            at_ms: now_ms,
            state: State::UnderWay,
            sent_to,
        });
        Begun::New
    }

    /// Who carries the operation out, when it was asked for here within the retention period.
    pub(crate) fn carried_out(&self, client: &str, id: &str, now_ms: u64) -> Option<CarriedOut> {
        let record = self.find(client, id).filter(|record| record.is_kept(now_ms))?;
        Some(record.sent_to.clone().map_or(CarriedOut::Here, CarriedOut::By))
    }

    /// The operation was carried out, and came to `result`.
    pub(crate) fn done(&mut self, client: &str, id: &str, result: R) {
        self.settle(client, id, State::Done(result));
    }

    /// The operation may have been carried out, and nothing can say whether it was.
    pub(crate) fn uncertain(&mut self, client: &str, id: &str) {
        self.settle(client, id, State::Uncertain);
    }

    /// The operation was refused before anything was carried out, so asking again under the same
    /// id may carry it out.
    pub(crate) fn forget(&mut self, client: &str, id: &str) {
        self.records.retain(|record| record.client != client || record.id != id);
    }

    fn settle(&mut self, client: &str, id: &str, state: State<R>) {
        let found =
            self.records.iter_mut().find(|record| record.client == client && record.id == id);
        if let Some(record) = found {
            record.state = state;
        }
    }

    fn find(&self, client: &str, id: &str) -> Option<&Record<R>> {
        self.records.iter().find(|record| record.client == client && record.id == id)
    }
}

/// What a request asks, as a number that is the same for the same bytes in every build: FNV-1a
/// over them. A hash a later build could compute differently would read a repeat handed to it
/// as a reused id.
pub(crate) fn fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn store() -> Operations<String> {
        Operations::default()
    }

    #[test]
    fn a_repeat_of_a_done_operation_gets_its_first_result() {
        let mut store = store();
        assert_eq!(store.begin("lookout", "a", 1, NOW), Begun::New);
        assert_eq!(store.begin("lookout", "a", 1, NOW), Begun::UnderWay);
        store.done("lookout", "a", "p1".to_string());
        assert_eq!(store.begin("lookout", "a", 1, NOW + 1), Begun::Done("p1".to_string()));
    }

    #[test]
    fn an_id_used_for_another_request_is_reused_whatever_its_state() {
        let mut store = store();
        store.begin("lookout", "a", 1, NOW);
        assert_eq!(store.begin("lookout", "a", 2, NOW), Begun::Reused);
        store.done("lookout", "a", "p1".to_string());
        assert_eq!(store.begin("lookout", "a", 2, NOW), Begun::Reused);
    }

    #[test]
    fn ids_belong_to_the_client_that_chose_them() {
        let mut store = store();
        store.begin("lookout", "1", 1, NOW);
        assert_eq!(store.begin("stage-manager", "1", 2, NOW), Begun::New);
    }

    #[test]
    fn a_forgotten_operation_can_be_begun_again_and_an_uncertain_one_cannot() {
        let mut store = store();
        store.begin("lookout", "a", 1, NOW);
        store.forget("lookout", "a");
        assert_eq!(store.begin("lookout", "a", 1, NOW), Begun::New);
        store.uncertain("lookout", "a");
        assert_eq!(store.begin("lookout", "a", 1, NOW), Begun::Uncertain);
    }

    #[test]
    fn a_record_is_kept_for_a_day_and_no_longer() {
        let mut store = store();
        store.begin("lookout", "a", 1, NOW);
        store.done("lookout", "a", "p1".to_string());
        let last = NOW + RETENTION_MS - 1;
        assert_eq!(store.begin("lookout", "a", 1, last), Begun::Done("p1".to_string()));
        assert_eq!(store.begin("lookout", "a", 1, NOW + RETENTION_MS), Begun::New);
    }

    #[test]
    fn an_operation_still_under_way_outlives_the_retention_period() {
        let mut store = store();
        store.begin("lookout", "a", 1, NOW);
        let later = NOW + 2 * RETENTION_MS;
        assert_eq!(store.begin("lookout", "a", 1, later), Begun::UnderWay);
        store.forget("lookout", "a");
        assert_eq!(store.begin("lookout", "a", 1, later), Begun::New);
    }

    #[test]
    fn a_full_store_refuses_a_new_operation_and_still_answers_its_earliest() {
        let mut store = Operations { capacity: 3, ..store() };
        for id in ["a", "b", "c"] {
            assert_eq!(store.begin("lookout", id, 1, NOW), Begun::New);
            store.done("lookout", id, format!("made {id}"));
        }
        assert_eq!(store.begin("lookout", "d", 1, NOW), Begun::Full);
        assert_eq!(store.begin("lookout", "a", 1, NOW), Begun::Done("made a".to_string()));
        // Room comes back as records age out, never sooner.
        assert_eq!(store.begin("lookout", "d", 1, NOW + RETENTION_MS), Begun::New);
    }

    #[test]
    fn an_operation_saved_under_way_comes_back_uncertain() {
        let mut store = store();
        store.begin("lookout", "a", 1, NOW);
        store.begin("lookout", "b", 1, NOW);
        store.done("lookout", "b", "p1".to_string());
        let saved = serde_json::to_vec(&store.saved()).unwrap();

        let mut loaded = Operations::<String>::from_saved(serde_json::from_slice(&saved).unwrap());
        assert_eq!(loaded.begin("lookout", "a", 1, NOW), Begun::Uncertain);
        assert_eq!(loaded.begin("lookout", "b", 1, NOW), Begun::Done("p1".to_string()));
    }

    #[test]
    fn an_operation_sent_on_is_remembered_with_where_it_went() {
        let mut store = store();
        assert_eq!(store.send("lookout", "a", 1, "far", NOW), Begun::New);
        assert_eq!(store.send("lookout", "a", 2, "far", NOW), Begun::Reused);
        let saved = serde_json::to_vec(&store.saved()).unwrap();
        let mut store = Operations::<String>::from_saved(serde_json::from_slice(&saved).unwrap());
        let by = |daemon: &str| Some(CarriedOut::By(daemon.to_string()));
        assert_eq!(store.carried_out("lookout", "a", NOW), by("far"));
        let begun = store.send("lookout", "a", 1, "elsewhere", NOW);
        assert_eq!(begun, Begun::SentTo("far".to_string()));
        store.done("lookout", "a", "p1".to_string());
        assert_eq!(store.begin("lookout", "a", 1, NOW), Begun::Done("p1".to_string()));
        assert_eq!(store.carried_out("lookout", "a", NOW + RETENTION_MS), None);
    }

    /// Two tries at once would each settle the record, and the one refused could erase what the
    /// other made.
    #[test]
    fn an_operation_sent_on_is_sent_by_one_caller_at_a_time() {
        let mut store = store();
        assert_eq!(store.send("lookout", "a", 1, "far", NOW), Begun::New);
        assert_eq!(store.send("lookout", "a", 1, "far", NOW), Begun::UnderWay);
        store.uncertain("lookout", "a");
        assert_eq!(store.begin("lookout", "a", 1, NOW), Begun::Uncertain);
        assert_eq!(store.send("lookout", "a", 1, "far", NOW), Begun::SentTo("far".to_string()));
        assert_eq!(store.send("lookout", "a", 1, "far", NOW), Begun::UnderWay);
    }

    #[test]
    fn a_fingerprint_is_fnv_1a() {
        assert_eq!(fingerprint(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fingerprint(b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
