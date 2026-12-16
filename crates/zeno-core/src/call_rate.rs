use std::time::Duration;

const CALLS_PER_SECOND: f64 = 20.0;
const BURST: f64 = 40.0;

/// The budget shared by a plugin's intents or by a canvas page's bridge calls.
#[derive(Debug)]
pub struct CallRate<T> {
    tokens: f64,
    topped: T,
}

impl<T: Copy> CallRate<T> {
    pub fn new(now: T) -> Self {
        Self { tokens: BURST, topped: now }
    }

    pub fn last_call(&self) -> T {
        self.topped
    }

    /// After this much idle time the bucket can be discarded, as it would refill to a burst.
    pub fn refill_time() -> Duration {
        Duration::from_secs_f64(BURST / CALLS_PER_SECOND)
    }

    pub fn admit(
        &mut self,
        now: T,
        since: impl FnOnce(T, T) -> Duration,
        allowed: impl FnOnce() -> bool,
    ) -> bool {
        let refill = since(now, self.topped).as_secs_f64() * CALLS_PER_SECOND;
        self.tokens = (self.tokens + refill).min(BURST);
        self.topped = now;
        if self.tokens < 1.0 || !allowed() {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}
