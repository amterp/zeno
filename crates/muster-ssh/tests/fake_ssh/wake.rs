//! System wake and route-change probing on a supervised SSH master.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use muster_ssh::{
    ClockReading, Connection, Forward, MasterProbe, Probe, Routes, SleepClock, Tunnel,
};

use crate::fake;

struct FakeClock {
    reading: Mutex<ClockReading>,
}

impl FakeClock {
    fn new() -> Arc<FakeClock> {
        Arc::new(FakeClock {
            reading: Mutex::new(ClockReading {
                including_sleep: Duration::from_secs(100),
                awake: Duration::from_secs(100),
            }),
        })
    }

    fn sleep(&self, by: Duration) {
        self.reading.lock().unwrap().including_sleep += by;
    }
}

impl SleepClock for FakeClock {
    fn read(&self) -> Option<ClockReading> {
        Some(*self.reading.lock().unwrap())
    }
}

struct FakeProbe {
    fail: AtomicBool,
    calls: AtomicUsize,
}

impl FakeProbe {
    fn new(fail: bool) -> Arc<FakeProbe> {
        Arc::new(FakeProbe { fail: AtomicBool::new(fail), calls: AtomicUsize::new(0) })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Probe for FakeProbe {
    fn check(&self, _forward: &Forward, _stopping: &AtomicBool) -> Result<(), String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            Err("ssh did not finish within 5s".to_string())
        } else {
            Ok(())
        }
    }
}

struct NoRoutes;

impl Routes for NoRoutes {
    fn held_by(&self, _master: u32) -> Option<Connection> {
        None
    }

    fn preferred(&self, _remote: SocketAddr) -> Option<String> {
        None
    }
}

struct SwitchableRoutes {
    preferred: Mutex<Option<String>>,
    opened_on: Mutex<HashMap<u32, String>>,
}

impl SwitchableRoutes {
    fn new(initial: &str) -> Arc<SwitchableRoutes> {
        Arc::new(SwitchableRoutes {
            preferred: Mutex::new(Some(initial.to_string())),
            opened_on: Mutex::new(HashMap::new()),
        })
    }

    fn set_preferred(&self, next: Option<&str>) {
        *self.preferred.lock().unwrap() = next.map(str::to_string);
    }
}

impl Routes for SwitchableRoutes {
    fn held_by(&self, master: u32) -> Option<Connection> {
        let current = self.preferred.lock().unwrap().clone().unwrap_or_else(|| "en0".to_string());
        let mut opened_on = self.opened_on.lock().unwrap();
        let interface = opened_on.entry(master).or_insert(current).clone();
        Some(Connection { interface, remote: SocketAddr::from((Ipv4Addr::LOCALHOST, 22)) })
    }

    fn preferred(&self, _remote: SocketAddr) -> Option<String> {
        self.preferred.lock().unwrap().clone()
    }
}

fn open_supervised(
    scratch: &fake::Scratch,
    routes: Arc<dyn Routes>,
    clock: Arc<dyn SleepClock>,
    probe: Arc<dyn Probe>,
) -> (Tunnel, Forward) {
    let forward = fake::forward(scratch.path());
    let never = AtomicBool::new(false);
    let tunnel =
        Tunnel::open_supervised(forward.clone(), Arc::new(|_| {}), &never, routes, clock, probe)
            .expect("the fake master should open");
    fake::until("first supervisor check", &forward.control_path, || {
        fake::count(&forward.control_path, "control check") >= 1
    });
    (tunnel, forward)
}

#[test]
fn wake_with_healthy_master_keeps_it_even_when_daemon_socket_is_unresponsive() {
    let scratch = fake::Scratch::new();
    let clock = FakeClock::new();
    let probe = FakeProbe::new(false);
    let (tunnel, forward) = open_supervised(
        &scratch,
        Arc::new(NoRoutes),
        Arc::<FakeClock>::clone(&clock),
        Arc::<FakeProbe>::clone(&probe),
    );

    // Replace the forwarded daemon socket with a listener that never accepts or answers,
    // standing in for a wedged remote daemon: SSH stays healthy, so wake must not recycle.
    std::fs::remove_file(&forward.local_socket).unwrap();
    let _silent_daemon = UnixListener::bind(&forward.local_socket).unwrap();

    clock.sleep(Duration::from_mins(1));
    fake::until("one wake probe", &forward.control_path, || probe.calls() == 1);
    let checks = fake::count(&forward.control_path, "control check");
    fake::until("two more checks after wake", &forward.control_path, || {
        fake::count(&forward.control_path, "control check") >= checks + 2
    });

    assert_eq!(probe.calls(), 1, "one wake should trigger exactly one probe");
    assert_eq!(fake::count(&forward.control_path, "control exit"), 0);
    assert_eq!(fake::count(&forward.control_path, "master"), 1);
    drop(tunnel);
}

#[test]
fn wake_with_dead_master_recycles_it() {
    let scratch = fake::Scratch::new();
    let clock = FakeClock::new();
    let probe = FakeProbe::new(true);
    let (tunnel, forward) = open_supervised(
        &scratch,
        Arc::new(NoRoutes),
        Arc::<FakeClock>::clone(&clock),
        Arc::<FakeProbe>::clone(&probe),
    );

    clock.sleep(Duration::from_mins(1));
    fake::until("master recycled on wake", &forward.control_path, || {
        fake::count(&forward.control_path, "master") == 2
    });

    assert_eq!(probe.calls(), 1);
    assert_eq!(fake::count(&forward.control_path, "control exit"), 1);
    drop(tunnel);
}

#[test]
fn wake_covers_proxied_host_with_no_observable_routes() {
    let scratch = fake::Scratch::new();
    let clock = FakeClock::new();
    let probe = FakeProbe::new(false);
    let (tunnel, forward) = open_supervised(
        &scratch,
        Arc::new(NoRoutes),
        Arc::<FakeClock>::clone(&clock),
        Arc::<FakeProbe>::clone(&probe),
    );
    fake::behind_a_proxy(&forward.control_path);

    // First wake: master answers -> kept.
    clock.sleep(Duration::from_secs(30));
    fake::until("first wake probe on proxied host", &forward.control_path, || probe.calls() == 1);
    assert_eq!(fake::count(&forward.control_path, "control exit"), 0);
    assert_eq!(fake::count(&forward.control_path, "master"), 1);

    // Second wake: master is dead -> recycled.
    probe.fail.store(true, Ordering::SeqCst);
    clock.sleep(Duration::from_secs(30));
    fake::until("proxied master recycled on dead wake", &forward.control_path, || {
        fake::count(&forward.control_path, "master") == 2
    });
    assert_eq!(probe.calls(), 2);
    assert_eq!(fake::count(&forward.control_path, "control exit"), 1);
    drop(tunnel);
}

#[test]
fn route_change_with_dead_master_recycles_immediately() {
    let scratch = fake::Scratch::new();
    let routes = SwitchableRoutes::new("en0");
    let clock = FakeClock::new();
    let probe = FakeProbe::new(true);
    let (tunnel, forward) = open_supervised(
        &scratch,
        Arc::<SwitchableRoutes>::clone(&routes),
        Arc::<FakeClock>::clone(&clock),
        Arc::<FakeProbe>::clone(&probe),
    );
    fake::until("initial interface observed", &forward.control_path, || {
        tunnel.interfaces().is_some()
    });

    let checks_before = fake::count(&forward.control_path, "control check");
    routes.set_preferred(Some("en8"));
    fake::until("master recycled on route switch", &forward.control_path, || {
        fake::count(&forward.control_path, "master") == 2
    });

    assert_eq!(probe.calls(), 1);
    assert_eq!(fake::count(&forward.control_path, "control exit"), 1);
    // Recycled on the first poll that noticed the change, not after reroute's 5-poll settle.
    assert!(
        fake::count(&forward.control_path, "control check") <= checks_before + 2,
        "route change waited too many polls before recycling"
    );
    drop(tunnel);
}

#[test]
fn route_drop_waits_for_route_return_before_probing() {
    let scratch = fake::Scratch::new();
    let routes = SwitchableRoutes::new("en0");
    let clock = FakeClock::new();
    let probe = FakeProbe::new(true);
    let (tunnel, forward) = open_supervised(
        &scratch,
        Arc::<SwitchableRoutes>::clone(&routes),
        Arc::<FakeClock>::clone(&clock),
        Arc::<FakeProbe>::clone(&probe),
    );
    fake::until("initial interface observed", &forward.control_path, || {
        tunnel.interfaces().is_some()
    });

    // While there is no route, do not probe into a missing route and end a master that could
    // outlive a brief Wi-Fi drop.
    routes.set_preferred(None);
    fake::until("route disappearance observed", &forward.control_path, || {
        tunnel.interfaces().is_none()
    });
    let checks_while_lost = fake::count(&forward.control_path, "control check");
    fake::until("two checks with no route", &forward.control_path, || {
        fake::count(&forward.control_path, "control check") >= checks_while_lost + 2
    });
    assert_eq!(probe.calls(), 0, "should not probe while route is absent");
    assert_eq!(fake::count(&forward.control_path, "control exit"), 0);

    // Once the route returns, probe once and recycle if the master died during the drop.
    routes.set_preferred(Some("en0"));
    fake::until("master recycled once route returned", &forward.control_path, || {
        fake::count(&forward.control_path, "master") == 2
    });
    assert_eq!(probe.calls(), 1);
    assert_eq!(fake::count(&forward.control_path, "control exit"), 1);
    drop(tunnel);
}

#[test]
fn wake_survives_a_slow_control_check() {
    let scratch = fake::Scratch::new();
    let clock = FakeClock::new();
    let probe = FakeProbe::new(true);
    let (tunnel, forward) = open_supervised(
        &scratch,
        Arc::new(NoRoutes),
        Arc::<FakeClock>::clone(&clock),
        Arc::<FakeProbe>::clone(&probe),
    );

    // First `-O check` after wake times out (`Silent` arm); the pending wake must survive to
    // the next healthy poll rather than being lost.
    fake::slow_checks(&forward.control_path, 1);
    clock.sleep(Duration::from_mins(1));
    fake::until("master recycled after slow check clears", &forward.control_path, || {
        fake::count(&forward.control_path, "master") == 2
    });
    assert_eq!(probe.calls(), 1);
    assert_eq!(fake::count(&forward.control_path, "control exit"), 1);
    drop(tunnel);
}

#[test]
fn proxied_host_ignores_forwarded_socket_closing_as_route_change() {
    let scratch = fake::Scratch::new();
    let routes = SwitchableRoutes::new("lo0");
    let clock = FakeClock::new();
    let probe = FakeProbe::new(true);
    let (tunnel, forward) = open_supervised(
        &scratch,
        Arc::<SwitchableRoutes>::clone(&routes),
        Arc::<FakeClock>::clone(&clock),
        Arc::<FakeProbe>::clone(&probe),
    );
    fake::behind_a_proxy(&forward.control_path);
    fake::until("forwarded socket observed", &forward.control_path, || {
        tunnel.interfaces().is_some()
    });

    // Forwarded TCP socket closes and another opens later: must not trigger a route-change probe
    // on a proxied host.
    routes.set_preferred(None);
    fake::until("forwarded socket closed", &forward.control_path, || tunnel.interfaces().is_none());
    routes.set_preferred(Some("lo0"));
    fake::until("forwarded socket reopened", &forward.control_path, || {
        tunnel.interfaces().is_some()
    });
    let checks = fake::count(&forward.control_path, "control check");
    fake::until("two more checks", &forward.control_path, || {
        fake::count(&forward.control_path, "control check") >= checks + 2
    });
    assert_eq!(probe.calls(), 0, "closing a forwarded socket on a proxy is not a route change");
    assert_eq!(fake::count(&forward.control_path, "master"), 1);

    // A real wake on that same proxied host still probes even when no forwarded socket is open.
    routes.set_preferred(None);
    fake::until("forwarded socket closed again", &forward.control_path, || {
        tunnel.interfaces().is_none()
    });
    clock.sleep(Duration::from_secs(30));
    fake::until("proxied host recycled on wake", &forward.control_path, || {
        fake::count(&forward.control_path, "master") == 2
    });
    assert_eq!(probe.calls(), 1);
    drop(tunnel);
}

#[test]
fn route_change_with_healthy_master_probes_once_and_does_not_loop() {
    let scratch = fake::Scratch::new();
    let routes = SwitchableRoutes::new("en0");
    let clock = FakeClock::new();
    let probe = FakeProbe::new(false);
    let (tunnel, forward) = open_supervised(
        &scratch,
        Arc::<SwitchableRoutes>::clone(&routes),
        Arc::<FakeClock>::clone(&clock),
        Arc::<FakeProbe>::clone(&probe),
    );
    fake::refuse_logins(&forward.control_path);
    fake::until("initial interface observed", &forward.control_path, || {
        tunnel.interfaces().is_some()
    });

    routes.set_preferred(Some("en8"));
    fake::until("one route-change probe", &forward.control_path, || probe.calls() == 1);
    let checks = fake::count(&forward.control_path, "control check");
    fake::until("two more checks after route probe", &forward.control_path, || {
        fake::count(&forward.control_path, "control check") >= checks + 2
    });

    assert_eq!(probe.calls(), 1, "steady preferred interface should not re-probe");
    assert_eq!(fake::count(&forward.control_path, "control exit"), 0);
    assert_eq!(fake::count(&forward.control_path, "master"), 1);
    drop(tunnel);
}

#[test]
fn wake_and_route_change_on_same_poll_runs_one_probe() {
    let scratch = fake::Scratch::new();
    let routes = SwitchableRoutes::new("en0");
    let clock = FakeClock::new();
    let probe = FakeProbe::new(false);
    let (tunnel, forward) = open_supervised(
        &scratch,
        Arc::<SwitchableRoutes>::clone(&routes),
        Arc::<FakeClock>::clone(&clock),
        Arc::<FakeProbe>::clone(&probe),
    );
    fake::refuse_logins(&forward.control_path);
    fake::until("initial interface observed", &forward.control_path, || {
        tunnel.interfaces().is_some()
    });

    clock.sleep(Duration::from_secs(45));
    routes.set_preferred(Some("en8"));
    fake::until("combined wake and route probe", &forward.control_path, || probe.calls() >= 1);
    let checks = fake::count(&forward.control_path, "control check");
    fake::until("two more checks", &forward.control_path, || {
        fake::count(&forward.control_path, "control check") >= checks + 2
    });

    assert_eq!(probe.calls(), 1, "simultaneous wake and route change should run one probe");
    assert_eq!(fake::count(&forward.control_path, "control exit"), 0);
    drop(tunnel);
}

#[test]
fn master_probe_rides_existing_master_and_stops_on_cancellation() {
    let scratch = fake::Scratch::new();
    let forward = fake::forward(scratch.path());
    let tunnel = fake::open(forward.clone());

    // Refuse fresh logins and leave a refusing daemon socket: MasterProbe must still succeed
    // because it rides the open master and never touches the daemon socket.
    fake::refuse_logins(&forward.control_path);
    std::fs::remove_file(&forward.local_socket).unwrap();
    fake::refusing_socket(&forward.local_socket);

    let stopping = AtomicBool::new(false);
    MasterProbe.check(&forward, &stopping).expect("probe over live master should succeed");
    assert_eq!(fake::count(&forward.control_path, "login"), 0);
    assert_eq!(fake::count(&forward.control_path, "run"), 1);

    // A hung probe exits promptly when `stopping` flips, rather than waiting out the full timeout.
    fake::mute_probes(&forward.control_path);
    let stop = Arc::new(AtomicBool::new(false));
    let cancel = Arc::clone(&stop);
    let canceler = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        cancel.store(true, Ordering::Relaxed);
    });
    let started = Instant::now();
    let result = MasterProbe.check(&forward, &stop);
    canceler.join().unwrap();
    assert!(result.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "probe should cancel promptly, took {:?}",
        started.elapsed()
    );
    drop(tunnel);
}
