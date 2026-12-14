//! A cable plugged in under a master that was opened on wifi.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use muster_ssh::{Connection, Routes, Tunnel};

use crate::fake;

/// A machine whose wifi is `en0` and whose cable is `en8`. A master stays on the interface that
/// was preferred when it was first seen.
#[derive(Default)]
struct Laptop {
    cabled: AtomicBool,
    opened_on: Mutex<HashMap<u32, String>>,
}

impl Laptop {
    fn route(&self) -> String {
        if self.cabled.load(Ordering::SeqCst) { "en8" } else { "en0" }.to_string()
    }
}

impl Routes for Laptop {
    fn held_by(&self, master: u32) -> Option<Connection> {
        let mut opened_on = self.opened_on.lock().unwrap();
        let interface = opened_on.entry(master).or_insert_with(|| self.route()).clone();
        Some(Connection { interface, remote: SocketAddr::from((Ipv4Addr::LOCALHOST, 22)) })
    }

    fn preferred(&self, _remote: SocketAddr) -> Option<String> {
        Some(self.route())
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
        laptop.opened_on.lock().unwrap().values().any(|interface| interface == "en8")
    });
    fake::until("the tunnel to say it is on the cable", &control, || {
        tunnel.interfaces().is_some_and(|now| now.held == "en8" && now.preferred == "en8")
    });
    let exits = fake::count(&control, "control exit");
    assert_eq!(exits, 1, "the first master was not asked to leave: {:?}", fake::asked(&control));
    drop(tunnel);
}

/// Plugs the cable in, and checks that the master is still the first one once `looked` and two
/// more checks have gone by.
fn stays(laptop: &Laptop, control: &str, what: &str, looked: &str) {
    laptop.cabled.store(true, Ordering::SeqCst);
    fake::until(what, control, || fake::count(control, looked) > 0);
    let checked = fake::count(control, "control check");
    fake::until("two more checks", control, || {
        fake::count(control, "control check") >= checked + 2
    });
    let asked = fake::asked(control);
    assert_eq!(fake::count(control, "control exit"), 0, "a working master was ended: {asked:?}");
    assert_eq!(fake::count(control, "master"), 1, "a second master was started: {asked:?}");
}

/// The host may be out of reach by the new interface, or the login the master was opened with may
/// no longer work, as with a certificate that has expired.
#[test]
fn a_master_stays_where_it_is_when_a_new_login_fails() {
    let (laptop, scratch) = (Arc::new(Laptop::default()), fake::Scratch::new());
    let (tunnel, control) = open(&laptop, &scratch);
    fake::refuse_logins(&control);
    stays(&laptop, &control, "a login to be tried", "login");
    drop(tunnel);
}

/// The only connection such a master can hold is one it forwards.
#[test]
fn a_master_behind_a_proxy_stays_where_it_is() {
    let (laptop, scratch) = (Arc::new(Laptop::default()), fake::Scratch::new());
    let (tunnel, control) = open(&laptop, &scratch);
    fake::behind_a_proxy(&control);
    stays(&laptop, &control, "its config to be read", "config");
    assert_eq!(fake::count(&control, "login"), 0, "{:?}", fake::asked(&control));
    let now = tunnel.interfaces().expect("the interfaces are known");
    assert_eq!((now.held.as_str(), now.preferred.as_str()), ("en0", "en8"));
    drop(tunnel);
}
