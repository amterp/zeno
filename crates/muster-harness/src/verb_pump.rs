//! A link between two real daemons that loses, repeats, holds and reorders the verbs on it.
//!
//! A verb for a pane on another machine crosses the link as a try, perhaps a cancel, and an
//! admission and an ending back (`PeerFrame.verb_try`, `verb_cancel`, `verb_admitted`,
//! `verb_ended`). What a dropped VPN does to those is what `docs/contracts.md`, section 4.4, is written against: a try that arrives twice,
//! an ending that never arrives, a cancel that overtakes its try. No request asks a daemon to
//! lose a frame, so a [`Relay`](crate::Relay) carrying the link through a [`VerbPump`] does it.
//! Every other frame passes as it came, and every frame delivered is one a real daemon sent.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use muster_daemon_proto::connection::{receive, send};
use muster_daemon_proto::peer_call::Call;
use muster_daemon_proto::peer_frame::Frame;
use muster_daemon_proto::peer_reply::Reply;
use muster_daemon_proto::{Hello, HelloAnswer, PeerFrame};

use crate::{Pump, until};

/// Which of a verb's frames a rule is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VerbFrame {
    /// From the daemon that was asked to the one that acts.
    Try,
    /// The same way as its try.
    Cancel,
    /// From the daemon that acts back to the one that was asked.
    Admitted,
    /// The same way as an admission.
    Ended,
    /// The reply to the asking daemon's read of the record, the same way.
    Record,
    /// A banner's answer carried from the group's home to the plugin's daemon.
    BannerAnswered,
    /// A page of banner answers replied from the group's home to the plugin's daemon.
    BannerAnswers,
    /// A post made as Muster, sent to the home of its group.
    Post,
}

impl VerbFrame {
    fn of(frame: &PeerFrame) -> Option<VerbFrame> {
        match &frame.frame {
            Some(Frame::Reply(reply)) if matches!(reply.reply, Some(Reply::VerbRecord(_))) => {
                Some(VerbFrame::Record)
            }
            Some(Frame::Reply(reply)) if matches!(reply.reply, Some(Reply::BannerAnswers(_))) => {
                Some(VerbFrame::BannerAnswers)
            }
            Some(Frame::Call(call)) if matches!(call.call, Some(Call::Muster(_))) => {
                Some(VerbFrame::Post)
            }
            Some(Frame::BannerAnswered(_)) => Some(VerbFrame::BannerAnswered),
            Some(Frame::VerbTry(_)) => Some(VerbFrame::Try),
            Some(Frame::VerbCancel(_)) => Some(VerbFrame::Cancel),
            Some(Frame::VerbAdmitted(_)) => Some(VerbFrame::Admitted),
            Some(Frame::VerbEnded(_)) => Some(VerbFrame::Ended),
            _ => None,
        }
    }
}

/// One end of a relayed link, written by both directions' threads and by a release.
type Writer = Arc<Mutex<UnixStream>>;

#[derive(Debug, Default)]
struct Rules {
    /// How many of the next frames of a kind are lost.
    dropping: HashMap<VerbFrame, usize>,
    /// How many of the next frames of a kind are delivered twice.
    repeating: HashMap<VerbFrame, usize>,
    /// The kinds held back, with the frames held so far and where each was going.
    held: HashMap<VerbFrame, Vec<(PeerFrame, Writer)>>,
    /// The kinds of which only the first frame is held.
    held_one_only: std::collections::HashSet<VerbFrame>,
    /// Subset of `held` that only holds frames coming back from the dialed (far) daemon.
    held_from_far_only: std::collections::HashSet<VerbFrame>,
    /// Frames captured as they pass through, for later replay onto the current link.
    captured: HashMap<VerbFrame, Vec<PeerFrame>>,
    /// The current writer toward the dialed (far) daemon.
    to_far: Option<Writer>,
    /// How many frames of each kind have reached the pump.
    seen: HashMap<VerbFrame, usize>,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum Stall {
    #[default]
    Off,
    AtNextTry,
    Holding,
}

/// Carries a link, passing every frame through except the verb frames its rules name.
#[derive(Debug, Default)]
pub struct VerbPump {
    rules: Mutex<Rules>,
    stall: Mutex<Stall>,
    resumed: Condvar,
}

impl VerbPump {
    pub fn new() -> Arc<VerbPump> {
        Arc::new(VerbPump::default())
    }

    fn rules(&self) -> MutexGuard<'_, Rules> {
        self.rules.lock().expect("the verb pump's rules")
    }

    /// Loses the next `count` frames of `kind`.
    pub fn lose(&self, kind: VerbFrame, count: usize) {
        *self.rules().dropping.entry(kind).or_default() += count;
    }

    /// Delivers the next frame of `kind` twice.
    pub fn repeat(&self, kind: VerbFrame) {
        *self.rules().repeating.entry(kind).or_default() += 1;
    }

    /// Holds every frame of `kind` from now until [`VerbPump::release`].
    pub fn hold(&self, kind: VerbFrame) {
        let mut rules = self.rules();
        rules.held_from_far_only.remove(&kind);
        rules.held.entry(kind).or_default();
    }

    /// Holds the next frame of `kind` until [`VerbPump::release`], letting those after it pass.
    pub fn hold_next(&self, kind: VerbFrame) {
        self.hold(kind);
        self.rules().held_one_only.insert(kind);
    }

    /// Holds frames of `kind` sent from the dialed (far) daemon back to the dialing (near) daemon,
    /// letting the opposite direction pass through.
    pub fn hold_from_far(&self, kind: VerbFrame) {
        let mut rules = self.rules();
        rules.held_from_far_only.insert(kind);
        rules.held.entry(kind).or_default();
    }

    /// Records a copy of every frame of `kind` that passes through, without delaying it, so
    /// [`VerbPump::replay_to_far`] can deliver it again later (including across a relink).
    pub fn capture(&self, kind: VerbFrame) {
        self.rules().captured.entry(kind).or_default();
    }

    /// Sends every captured frame of `kind` onto the current link toward the dialed (far) daemon.
    /// Returns how many frames were sent.
    pub fn replay_to_far(&self, kind: VerbFrame) -> usize {
        let (frames, to_far) = {
            let rules = self.rules();
            (rules.captured.get(&kind).cloned().unwrap_or_default(), rules.to_far.clone())
        };
        let Some(to) = to_far else { return 0 };
        for frame in &frames {
            deliver(&to, frame);
        }
        frames.len()
    }

    /// How many frames of `kind` are held.
    pub fn held(&self, kind: VerbFrame) -> usize {
        self.rules().held.get(&kind).map_or(0, Vec::len)
    }

    /// How many frames of `kind` have reached the pump, delivered or not.
    pub fn seen(&self, kind: VerbFrame) -> usize {
        self.rules().seen.get(&kind).copied().unwrap_or(0)
    }

    /// Delivers the frames of `kind` held so far, oldest first, and holds no more of them.
    pub fn release(&self, kind: VerbFrame) {
        let held = {
            let mut rules = self.rules();
            rules.held_from_far_only.remove(&kind);
            rules.held_one_only.remove(&kind);
            rules.held.remove(&kind).unwrap_or_default()
        };
        for (frame, to) in held {
            deliver(&to, &frame);
        }
    }

    /// Takes the next try from the daemon that dialed and then reads nothing more from it, as a
    /// far end that has stopped reading, until [`VerbPump::resume`] delivers the try.
    pub fn stall(&self) {
        *self.stall_state() = Stall::AtNextTry;
    }

    pub fn until_stalled(&self) {
        until("the relay to hold a try", || *self.stall_state() == Stall::Holding, ());
    }

    pub fn resume(&self) {
        *self.stall_state() = Stall::Off;
        self.resumed.notify_all();
    }

    fn stall_state(&self) -> MutexGuard<'_, Stall> {
        self.stall.lock().expect("the verb pump's stall")
    }

    fn hold_if_stalling(&self) {
        let mut stall = self.stall_state();
        if *stall == Stall::AtNextTry {
            *stall = Stall::Holding;
        }
        let holding = |stall: &mut Stall| *stall == Stall::Holding;
        drop(self.resumed.wait_while(stall, holding).expect("the verb pump's stall"));
    }

    /// What to do with `frame`, bound for `to`.
    fn pass(&self, frame: PeerFrame, to: &Writer, from_far: bool) {
        let Some(kind) = VerbFrame::of(&frame) else {
            deliver(to, &frame);
            return;
        };
        let times = {
            let mut rules = self.rules();
            *rules.seen.entry(kind).or_default() += 1;
            if let Some(captured) = rules.captured.get_mut(&kind) {
                captured.push(frame.clone());
            }
            let hold_this = from_far || !rules.held_from_far_only.contains(&kind);
            let one_only = rules.held_one_only.contains(&kind);
            if hold_this
                && let Some(held) = rules.held.get_mut(&kind)
                && (held.is_empty() || !one_only)
            {
                held.push((frame, Arc::clone(to)));
                return;
            }
            let take = |counts: &mut HashMap<VerbFrame, usize>| {
                let left = counts.entry(kind).or_default();
                let taken = *left > 0;
                *left = left.saturating_sub(1);
                taken
            };
            if take(&mut rules.dropping) {
                0
            } else if take(&mut rules.repeating) {
                2
            } else {
                1
            }
        };
        for _ in 0..times {
            deliver(to, &frame);
        }
    }
}

fn deliver(to: &Writer, frame: &PeerFrame) {
    // A link that has gone takes nothing more, which the daemons at its ends see for themselves.
    let _ = send(&mut *to.lock().expect("a relayed link's writer"), frame);
}

impl Pump for Arc<VerbPump> {
    fn carry(&self, mut client: UnixStream, daemon: &Path) {
        let Ok(mut upstream) = UnixStream::connect(daemon) else { return };
        // The handshake passes as it is; everything after it on a link is a `PeerFrame`.
        let Ok(Some(hello)) = receive::<Hello>(&mut client) else { return };
        if send(&mut upstream, &hello).is_err() {
            return;
        }
        let Ok(Some(answer)) = receive::<HelloAnswer>(&mut upstream) else { return };
        if send(&mut client, &answer).is_err() {
            return;
        }
        let (Ok(to_daemon), Ok(to_client)) = (upstream.try_clone(), client.try_clone()) else {
            return;
        };
        let (to_daemon, to_client) =
            (Arc::new(Mutex::new(to_daemon)), Arc::new(Mutex::new(to_client)));
        self.rules().to_far = Some(Arc::clone(&to_daemon));
        let pump = Arc::clone(self);
        let back = std::thread::spawn(move || {
            while let Ok(Some(frame)) = receive::<PeerFrame>(&mut upstream) {
                pump.pass(frame, &to_client, true);
            }
            let _ = to_client.lock().expect("writer").shutdown(std::net::Shutdown::Both);
        });
        while let Ok(Some(frame)) = receive::<PeerFrame>(&mut client) {
            if VerbFrame::of(&frame) == Some(VerbFrame::Try) {
                self.hold_if_stalling();
            }
            self.pass(frame, &to_daemon, false);
        }
        let _ = to_daemon.lock().expect("writer").shutdown(std::net::Shutdown::Both);
        let _ = back.join();
    }
}
