use std::collections::BTreeMap;

use crate::composition::DaemonId;

use super::{Cleared, RemoteLogTime, Reported};

/// Healthy SSH links vary by tens of milliseconds. A gap of this size warrants a warning.
const DELAY_THRESHOLD_NS: u64 = 2_000_000_000;

/// Keep the warning visible while records and terminal output from the stall catch up.
const WARNING_HOLD_NS: u64 = 10_000_000_000;

#[derive(Debug, Default)]
pub(super) struct Links {
    samples: BTreeMap<DaemonId, Delivery>,
    reported: BTreeMap<DaemonId, u64>,
}

#[derive(Debug)]
struct Delivery {
    offset_ns: i128,
    daemon_mono_ns: u64,
    late: Option<Lateness>,
}

#[derive(Debug)]
struct Lateness {
    delay_sec: u64,
    keep_until_ns: u64,
}

impl Links {
    pub(super) const fn new() -> Self {
        Self { samples: BTreeMap::new(), reported: BTreeMap::new() }
    }

    pub(super) fn record(&mut self, daemon: &DaemonId, time: RemoteLogTime) -> bool {
        let RemoteLogTime { daemon_mono_ns, received_ns, receiver_awake_ns } = time;
        if daemon_mono_ns == 0 || received_ns == 0 || receiver_awake_ns == 0 {
            return false;
        }
        // Records queued while this machine slept arrive together when it wakes. Measure
        // delivery on its awake clock so the time asleep does not count as link delay.
        let offset_ns = i128::from(receiver_awake_ns) - i128::from(daemon_mono_ns);
        let Some(sample) = self.samples.get_mut(daemon) else {
            self.samples.insert(daemon.clone(), Delivery { offset_ns, daemon_mono_ns, late: None });
            return false;
        };
        // Concurrent writers can enqueue their records out of timestamp order.
        if daemon_mono_ns <= sample.daemon_mono_ns {
            return false;
        }
        // Allow gradual clock drift at up to 100 parts per million.
        let drift_ns = (daemon_mono_ns - sample.daemon_mono_ns) / 10_000;
        sample.daemon_mono_ns = daemon_mono_ns;
        sample.offset_ns = offset_ns.min(sample.offset_ns + i128::from(drift_ns));
        let delay_ns = u64::try_from(offset_ns - sample.offset_ns).unwrap_or(u64::MAX);
        if delay_ns < DELAY_THRESHOLD_NS {
            return false;
        }
        let delay_sec = delay_ns.saturating_add(500_000_000) / 1_000_000_000;
        let keep_until_ns = received_ns.saturating_add(WARNING_HOLD_NS);
        if let Some(late) = &mut sample.late
            && late.keep_until_ns > received_ns
        {
            late.keep_until_ns = keep_until_ns;
            let worsened = delay_sec > late.delay_sec;
            late.delay_sec = late.delay_sec.max(delay_sec);
            return worsened;
        }
        sample.late = Some(Lateness { delay_sec, keep_until_ns });
        true
    }

    pub(super) fn ended(&mut self, daemon: &DaemonId) {
        self.samples.remove(daemon);
    }

    pub(super) fn delayed(&self, daemon: &DaemonId) -> bool {
        self.samples.get(daemon).is_some_and(|delivery| delivery.late.is_some())
    }

    pub(super) fn reconcile(&mut self, now_ns: u64) -> Reported {
        let mut changes = Reported::default();
        for (daemon, delivery) in &mut self.samples {
            if delivery.late.as_ref().is_some_and(|late| late.keep_until_ns <= now_ns) {
                delivery.late = None;
            }
            if let Some(late) = &delivery.late
                && self.reported.get(daemon) != Some(&late.delay_sec)
            {
                let delay_sec = late.delay_sec;
                if self.reported.insert(daemon.clone(), delay_sec).is_none() {
                    changes.delayed_links.push(daemon.clone());
                }
                changes.raise.push((
                    super::link_key(daemon),
                    format!(
                        "The link to {daemon} delivered daemon log records about {delay_sec} seconds \
                         late. The daemon had already written those records during the delay.",
                    ),
                    None,
                ));
            }
        }
        self.reported.retain(|daemon, _| {
            let why = match self.samples.get(daemon) {
                Some(delivery) if delivery.late.is_some() => return true,
                Some(_) => Cleared::LinkDelayPassed,
                None => Cleared::DaemonAway,
            };
            changes.clear.push((super::link_key(daemon), why));
            false
        });
        changes
    }

    pub(super) fn next_wake(&self, now_ns: u64) -> Option<u64> {
        if self.reported.keys().any(|daemon| !self.samples.contains_key(daemon)) {
            return Some(0);
        }
        self.samples
            .iter()
            .filter_map(|(daemon, delivery)| {
                let late = delivery.late.as_ref()?;
                Some(if self.reported.get(daemon) == Some(&late.delay_sec) {
                    late.keep_until_ns.saturating_sub(now_ns)
                } else {
                    0
                })
            })
            .min()
    }
}
