//! A network link to a machine that a test can slow, hang and cut: a TCP proxy in front of the
//! machine's SSH port, which every connection to it goes through.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Small enough that two connections sharing a slow link take turns, as packets do.
const CHUNK_BYTES: usize = 16 << 10;

pub(crate) struct SlowLink {
    pub(crate) port: u16,
    state: Arc<State>,
}

#[derive(Default)]
struct State {
    /// Each way. 0 is as fast as it goes.
    bytes_per_second: AtomicUsize,
    hung: AtomicBool,
    refusing: AtomicBool,
    connections: AtomicUsize,
    /// There and back.
    carried_bytes: [AtomicUsize; 2],
    open: Mutex<Vec<TcpStream>>,
    /// When the link is next free, there and back.
    free_at: [Mutex<Option<Instant>>; 2],
}

impl SlowLink {
    pub(crate) fn to(port: u16) -> SlowLink {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = SlowLink { port: listener.local_addr().unwrap().port(), state: Arc::default() };
        let state = Arc::clone(&link.state);
        std::thread::spawn(move || {
            for near in listener.incoming() {
                let near = near.unwrap();
                if state.refusing.load(Ordering::Relaxed) {
                    continue;
                }
                let Ok(far) = TcpStream::connect(("127.0.0.1", port)) else { continue };
                state.connections.fetch_add(1, Ordering::Relaxed);
                for stream in [&near, &far] {
                    stream.set_nodelay(true).unwrap();
                    state.open.lock().unwrap().push(stream.try_clone().unwrap());
                }
                let ways = [(near.try_clone().unwrap(), far.try_clone().unwrap()), (far, near)];
                for (way, (from, to)) in ways.into_iter().enumerate() {
                    let state = Arc::clone(&state);
                    std::thread::spawn(move || state.carry(from, to, way));
                }
            }
        });
        link
    }

    pub(crate) fn limit(&self, bytes_per_second: usize) {
        self.state.bytes_per_second.store(bytes_per_second, Ordering::Relaxed);
    }

    /// Whether nothing moves, with every connection still open.
    pub(crate) fn hang(&self, hung: bool) {
        self.state.hung.store(hung, Ordering::Relaxed);
    }

    /// Whether new connections are closed at once.
    pub(crate) fn refuse(&self, refusing: bool) {
        self.state.refusing.store(refusing, Ordering::Relaxed);
    }

    /// Ends every connection.
    pub(crate) fn cut(&self) {
        for stream in self.state.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    /// How many bytes have gone there and come back.
    pub(crate) fn carried_bytes(&self) -> [usize; 2] {
        self.state.carried_bytes.each_ref().map(|bytes| bytes.load(Ordering::Relaxed))
    }

    /// How many connections there have been.
    pub(crate) fn connections(&self) -> usize {
        self.state.connections.load(Ordering::Relaxed)
    }
}

impl State {
    fn carry(&self, mut from: TcpStream, mut to: TcpStream, way: usize) {
        let mut chunk = vec![0; CHUNK_BYTES];
        while let Ok(read @ 1..) = from.read(&mut chunk) {
            self.wait_for_the_link(read, way);
            self.carried_bytes[way].fetch_add(read, Ordering::Relaxed);
            if to.write_all(&chunk[..read]).is_err() {
                break;
            }
        }
        let _ = to.shutdown(Shutdown::Write);
    }

    fn wait_for_the_link(&self, bytes: usize, way: usize) {
        while self.hung.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let rate = self.bytes_per_second.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }
        let sent_at = {
            let mut free_at = self.free_at[way].lock().unwrap();
            let begins = free_at.map_or_else(Instant::now, |at| at.max(Instant::now()));
            #[expect(clippy::cast_precision_loss, reason = "a time to wait")]
            let takes = Duration::from_secs_f64(bytes as f64 / rate as f64);
            *free_at.insert(begins + takes)
        };
        std::thread::sleep(sent_at.saturating_duration_since(Instant::now()));
    }
}
