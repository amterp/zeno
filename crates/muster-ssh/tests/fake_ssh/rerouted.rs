//! A cable plugged in under a master that was opened on wifi.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use muster_ssh::{Connection, Routes, Tunnel};

use crate::fake;

/// A machine whose wifi is `en0` and whose cable is `en8`. A master stays on the interface that
/// was preferred when it was first seen.
#[derive(Default)]
struct Laptop {
    cabled: AtomicBool,
    unreachable: AtomicBool,
    opened_on: Mutex<Vec<(u32, String)>>,
    tried: AtomicUsize,
}

impl Laptop {
    fn route(&self) -> String {
        if self.cabled.load(Ordering::SeqCst) { "en8" } else { "en0" }.to_string()
    }
}

impl Routes for Laptop {
    fn held_by(&self, master: u32) -> Option<Connection> {
        let mut opened_on = self.opened_on.lock().unwrap();
        let interface = match opened_on.iter().find(|(seen, _)| *seen == master) {
            Some((_, interface)) => interface.clone(),
            None => {
                opened_on.push((master, self.route()));
                self.route()
            }
        };
        Some(Connection { interface, remote: SocketAddr::from((Ipv4Addr::LOCALHOST, 22)) })
    }

    fn preferred(&self, _remote: SocketAddr) -> Option<String> {
        Some(self.route())
    }

    fn reaches(&self, _remote: SocketAddr) -> bool {
        self.tried.fetch_add(1, Ordering::SeqCst);
        !self.unreachable.load(Ordering::SeqCst)
    }
}

fn open(laptop: &Arc<Laptop>, scratch: &fake::Scratch) -> (Tunnel, String) {
    let forward = fake::forward(scratch.path());
    let control = forward.control_path.clone();
    let routes: Arc<dyn Routes> = Arc::<Laptop>::clone(laptop);
    let never = AtomicBool::new(false);
    let tunnel = Tunnel::open_routed(forward, Arc::new(|_| {}), &never, routes)
        .expect("the fake master should open");
    fake::until("the master's interface to be read", &control, || {
        !laptop.opened_on.lock().unwrap().is_empty()
    });
    (tunnel, control)
}

#[test]
fn a_master_moves_to_the_interface_its_host_is_now_reached_by() {
    let (laptop, scratch) = (Arc::new(Laptop::default()), fake::Scratch::new());
    let (tunnel, control) = open(&laptop, &scratch);

    laptop.cabled.store(true, Ordering::SeqCst);
    fake::until("a second master", &control, || fake::count(&control, "master") == 2);
    fake::until("the second master to be on the cable", &control, || {
        laptop.opened_on.lock().unwrap().iter().any(|(_, interface)| interface == "en8")
    });
    let exits = fake::count(&control, "control exit");
    assert_eq!(exits, 1, "the first master was not asked to leave: {:?}", fake::asked(&control));
    drop(tunnel);
}

#[test]
fn a_master_stays_where_it_is_when_the_new_interface_cannot_reach_its_host() {
    let (laptop, scratch) = (Arc::new(Laptop::default()), fake::Scratch::new());
    laptop.unreachable.store(true, Ordering::SeqCst);
    let (tunnel, control) = open(&laptop, &scratch);

    laptop.cabled.store(true, Ordering::SeqCst);
    fake::until("the new interface to be tried", &control, || {
        laptop.tried.load(Ordering::SeqCst) > 0
    });
    let checked = fake::count(&control, "control check");
    fake::until("two more checks", &control, || {
        fake::count(&control, "control check") >= checked + 2
    });
    let asked = fake::asked(&control);
    assert_eq!(fake::count(&control, "control exit"), 0, "a working master was ended: {asked:?}");
    assert_eq!(fake::count(&control, "master"), 1, "a second master was started: {asked:?}");
    drop(tunnel);
}
