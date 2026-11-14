//! OSC over UDP (PRD §5.2, FR-S5 groundwork).
//!
//! [`OscReceiver`] listens on a port in a background thread and keeps the
//! latest numeric value of every address. [`OscListener`] hands every
//! message to a callback, and binds its socket on its own thread too.
//! [`OscSender`] sends named values from a background thread. The cook
//! path only swaps values under a short lock; all decoding, encoding and
//! socket calls happen on the I/O threads.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use rosc::{OscMessage, OscPacket, OscType};

use crate::reopen::{Backoff, ErrorSlot, Lifecycle};

/// How often I/O threads wake to check for shutdown.
const POLL: Duration = Duration::from_millis(50);

/// Most addresses a receiver keeps. Anyone on the network can send to the
/// port, so new addresses past this are ignored rather than growing the
/// map (and the per-frame copy into channels) without bound.
pub const MAX_ADDRESSES: usize = 1024;

/// Channel name for an OSC address: `/mixer/fader1` → `mixer_fader1`.
pub fn channel_name(address: &str) -> String {
    let name = address.trim_start_matches('/').replace('/', "_");
    if name.is_empty() { "osc".into() } else { name }
}

/// A numeric argument as a finite number: NaN and infinities would poison
/// everything downstream.
fn number(arg: &OscType) -> Option<f64> {
    let v = match arg {
        OscType::Float(f) => f64::from(*f),
        OscType::Double(d) => *d,
        OscType::Int(i) => f64::from(*i),
        OscType::Long(l) => *l as f64,
        OscType::Bool(b) => f64::from(u8::from(*b)),
        _ => return None,
    };
    v.is_finite().then_some(v)
}

/// Receives on `socket` until `stop`, passing each packet to `packet`.
fn receive(socket: &UdpSocket, stop: &AtomicBool, mut packet: impl FnMut(OscPacket)) {
    let mut buf = [0u8; rosc::decoder::MTU];
    while !stop.load(Ordering::Relaxed) {
        match socket.recv_from(&mut buf) {
            Ok((n, _)) => match rosc::decoder::decode_udp(&buf[..n]) {
                Ok((_, p)) => packet(p),
                Err(e) => log::debug!("bad OSC packet: {e:?}"),
            },
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(e) => log::warn!("OSC receive failed: {e}"),
        }
    }
}

#[derive(Debug, Default)]
struct Received {
    values: BTreeMap<String, f32>,
    /// Messages to new addresses dropped because the map was full.
    ignored: u64,
}

fn store(packet: OscPacket, received: &Mutex<Received>) {
    match packet {
        OscPacket::Message(m) => {
            // A double too large for an f32 is not finite either.
            if let Some(v) = m
                .args
                .first()
                .and_then(number)
                .map(|v| v as f32)
                .filter(|v| v.is_finite())
            {
                let name = channel_name(&m.addr);
                let mut r = received.lock().expect("osc values");
                if let Some(slot) = r.values.get_mut(&name) {
                    *slot = v;
                } else if r.values.len() < MAX_ADDRESSES {
                    r.values.insert(name, v);
                } else {
                    r.ignored += 1;
                }
            }
        }
        OscPacket::Bundle(b) => {
            for p in b.content {
                store(p, received);
            }
        }
    }
}

/// Receives OSC messages on a UDP port.
#[derive(Debug)]
pub struct OscReceiver {
    values: Arc<Mutex<Received>>,
    stop: Arc<AtomicBool>,
    port: u16,
    thread: Option<JoinHandle<()>>,
}

impl OscReceiver {
    /// Listens on all interfaces at `port` (0 picks a free port; see [`Self::port`]).
    pub fn bind(port: u16) -> io::Result<Self> {
        Self::bind_to(Ipv4Addr::UNSPECIFIED.into(), port)
    }

    /// Listens on this computer only: nothing on the network can reach the
    /// port, and Windows Firewall does not ask about it.
    pub fn bind_loopback(port: u16) -> io::Result<Self> {
        Self::bind_to(Ipv4Addr::LOCALHOST.into(), port)
    }

    fn bind_to(addr: IpAddr, port: u16) -> io::Result<Self> {
        let socket = UdpSocket::bind((addr, port))?;
        socket.set_read_timeout(Some(POLL))?;
        let port = socket.local_addr()?.port();
        let values = Arc::new(Mutex::new(Received::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (v, s) = (Arc::clone(&values), Arc::clone(&stop));
        let thread = std::thread::Builder::new()
            .name(format!("lsr-osc-in-{port}"))
            .spawn(move || receive(&socket, &s, |packet| store(packet, &v)))?;
        Ok(Self {
            values,
            stop,
            port,
            thread: Some(thread),
        })
    }

    /// The bound port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Runs `f` on the latest value of every received address, by channel name.
    pub fn with_values<R>(&self, f: impl FnOnce(&BTreeMap<String, f32>) -> R) -> R {
        f(&self.values.lock().expect("osc values").values)
    }

    /// Messages ignored because [`MAX_ADDRESSES`] addresses were already kept.
    pub fn ignored(&self) -> u64 {
        self.values.lock().expect("osc values").ignored
    }
}

impl Drop for OscReceiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What an [`OscListener`] shares with its thread.
#[derive(Debug, Default)]
struct Listening {
    stop: AtomicBool,
    /// `None` while binding; then the bound address or why it failed.
    bound: Mutex<Option<Result<SocketAddr, String>>>,
}

/// Receives OSC on a UDP port and calls `on_message` with each message's
/// address and numeric arguments (others are skipped), bundles unpacked.
///
/// Creating one never touches the network: its thread binds the socket,
/// and [`Self::bound`] says where, or why it could not. A failed bind is
/// not retried; start another listener (when the settings change).
#[derive(Debug)]
pub struct OscListener {
    shared: Arc<Listening>,
    thread: Option<JoinHandle<()>>,
}

impl OscListener {
    /// Listens at `addr` (port 0 picks a free port).
    pub fn start(addr: SocketAddr, on_message: impl FnMut(&str, &[f64]) + Send + 'static) -> Self {
        Self::with_binder(move || UdpSocket::bind(addr), on_message)
    }

    /// Listens on the socket `bind` gives, called on the listener's thread.
    pub fn with_binder(
        bind: impl FnOnce() -> io::Result<UdpSocket> + Send + 'static,
        mut on_message: impl FnMut(&str, &[f64]) + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Listening::default());
        let sh = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("lsr-osc-listen".into())
            .spawn(move || {
                let socket = bind().and_then(|s| {
                    s.set_read_timeout(Some(POLL))?;
                    let addr = s.local_addr()?;
                    Ok((s, addr))
                });
                let socket = match socket {
                    Ok((s, addr)) => {
                        *sh.bound.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(addr));
                        s
                    }
                    Err(e) => {
                        log::warn!("OSC in: {e}");
                        *sh.bound.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(Err(e.to_string()));
                        return;
                    }
                };
                let mut args = Vec::new();
                receive(&socket, &sh.stop, |p| {
                    deliver(p, &mut on_message, &mut args)
                });
            });
        let thread = match spawned {
            Ok(t) => Some(t),
            Err(e) => {
                *shared.bound.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(Err(format!("cannot start OSC thread: {e}")));
                None
            }
        };
        Self { shared, thread }
    }

    /// `None` while binding; then where it listens, or why it does not.
    /// Allocates only for an error.
    pub fn bound(&self) -> Option<Result<SocketAddr, String>> {
        self.shared
            .bound
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

fn deliver(packet: OscPacket, on: &mut impl FnMut(&str, &[f64]), args: &mut Vec<f64>) {
    match packet {
        OscPacket::Message(m) => {
            args.clear();
            args.extend(m.args.iter().filter_map(number));
            on(&m.addr, args);
        }
        OscPacket::Bundle(b) => {
            for p in b.content {
                deliver(p, on, args);
            }
        }
    }
}

impl Drop for OscListener {
    /// Stops the thread, waiting at most one receive poll (50 ms).
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Debug, Default)]
struct Outbox {
    entries: Vec<(String, f32)>,
    len: usize,
    dirty: bool,
    life: Lifecycle,
    target: Option<SocketAddr>,
}

fn life(out: &mut Outbox) -> &mut Lifecycle {
    &mut out.life
}

/// Sends named values as OSC messages (`<prefix>/<name> <float>`).
///
/// Creating one never blocks: the sender's thread looks up the host and
/// binds the socket, retrying with back-off ([`Backoff`]) while the name
/// does not resolve; [`Self::error`] says why meanwhile.
#[derive(Debug)]
pub struct OscSender {
    shared: Arc<(Mutex<Outbox>, Condvar)>,
    error: Arc<ErrorSlot>,
    thread: Option<JoinHandle<()>>,
}

impl OscSender {
    /// Sends to `host` (a name or an address) at `port`.
    pub fn new(host: &str, port: u16, prefix: &str) -> Self {
        let host = host.to_owned();
        Self::with_resolver(
            move || crate::reopen::resolve(&host, port),
            prefix,
            Backoff::default(),
        )
    }

    /// Sends to the address `resolve` gives, called on the sender's thread
    /// and again after each `backoff` wait until it works.
    pub fn with_resolver(
        mut resolve: impl FnMut() -> io::Result<SocketAddr> + Send + 'static,
        prefix: &str,
        backoff: Backoff,
    ) -> Self {
        let shared = Arc::new((Mutex::new(Outbox::default()), Condvar::new()));
        let error = Arc::new(ErrorSlot::new("OSC out"));
        let (sh, err) = (Arc::clone(&shared), Arc::clone(&error));
        let prefix = prefix.trim_end_matches('/').to_owned();
        let spawned = std::thread::Builder::new()
            .name("lsr-osc-out".into())
            .spawn(move || {
                let Some((socket, target)) =
                    crate::reopen::connect(&sh, life, &err, backoff, || {
                        let target = resolve()?;
                        Ok((UdpSocket::bind(crate::source_addr(target))?, target))
                    })
                else {
                    return;
                };
                if let Ok(mut out) = sh.0.lock() {
                    out.target = Some(target);
                }
                let mut batch: Vec<(String, f32)> = Vec::new();
                loop {
                    {
                        let (lock, cv) = &*sh;
                        let mut out = lock.lock().expect("osc outbox");
                        while !out.dirty && !out.life.stop {
                            out = cv.wait_timeout(out, POLL).expect("osc outbox").0;
                        }
                        if out.life.stop {
                            return;
                        }
                        batch.clear();
                        batch.extend(out.entries[..out.len].iter().cloned());
                        out.dirty = false;
                    }
                    for (name, value) in &batch {
                        let msg = OscPacket::Message(OscMessage {
                            addr: format!("{prefix}/{name}"),
                            args: vec![OscType::Float(*value)],
                        });
                        match rosc::encoder::encode(&msg) {
                            Ok(bytes) => {
                                if let Err(e) = socket.send_to(&bytes, target) {
                                    log::warn!("OSC send to {target} failed: {e}");
                                }
                            }
                            Err(e) => log::warn!("OSC encode failed: {e:?}"),
                        }
                    }
                }
            });
        let thread = spawned
            .map_err(|e| error.set(format!("cannot start OSC thread: {e}")))
            .ok();
        Self {
            shared,
            error,
            thread,
        }
    }

    /// Where messages go, once the host has resolved.
    pub fn target(&self) -> Option<SocketAddr> {
        self.shared.0.lock().ok().and_then(|out| out.target)
    }

    /// Why nothing is being sent (the host does not resolve, the socket
    /// cannot bind); `None` once sending. Allocates only when there is one.
    pub fn error(&self) -> Option<String> {
        self.error.get()
    }

    /// Queues the current values for sending. Reuses storage, so a steady
    /// set of names does not allocate on the caller's thread. Values queued
    /// before the host resolves are replaced by later ones; the latest set
    /// is sent once it does.
    pub fn publish<'a>(&self, values: impl IntoIterator<Item = (&'a str, f32)>) {
        let (lock, cv) = &*self.shared;
        let mut out = lock.lock().expect("osc outbox");
        let out = &mut *out;
        let mut n = 0;
        for (name, value) in values {
            if n < out.entries.len() {
                let e = &mut out.entries[n];
                if e.0 != name {
                    e.0.clear();
                    e.0.push_str(name);
                }
                e.1 = value;
            } else {
                out.entries.push((name.to_owned(), value));
            }
            n += 1;
        }
        out.len = n;
        out.dirty = true;
        cv.notify_one();
    }
}

impl Drop for OscSender {
    fn drop(&mut self) {
        crate::reopen::stop_worker(&self.shared, life, self.thread.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn names() {
        assert_eq!(channel_name("/mixer/fader1"), "mixer_fader1");
        assert_eq!(channel_name("/"), "osc");
    }

    #[test]
    fn sender_to_receiver_over_loopback() {
        let rx = OscReceiver::bind_loopback(0).unwrap();
        let tx = OscSender::new("127.0.0.1", rx.port(), "/lsr/");
        tx.publish([("level", 0.25), ("beat", 3.0)]);
        assert!(
            wait_for(|| rx.with_values(|v| v.len() == 2)),
            "both values arrive"
        );
        rx.with_values(|v| {
            assert_eq!(v.get("lsr_level"), Some(&0.25));
            assert_eq!(v.get("lsr_beat"), Some(&3.0));
        });
        tx.publish([("level", 0.75)]);
        assert!(wait_for(
            || rx.with_values(|v| v.get("lsr_level") == Some(&0.75))
        ));
    }

    #[test]
    fn receiver_handles_ints_bools_and_bundles() {
        let rx = OscReceiver::bind_loopback(0).unwrap();
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let bundle = OscPacket::Bundle(rosc::OscBundle {
            timetag: rosc::OscTime {
                seconds: 0,
                fractional: 1,
            },
            content: vec![
                OscPacket::Message(OscMessage {
                    addr: "/a".into(),
                    args: vec![OscType::Int(7)],
                }),
                OscPacket::Message(OscMessage {
                    addr: "/b".into(),
                    args: vec![OscType::Bool(true)],
                }),
                OscPacket::Message(OscMessage {
                    addr: "/text".into(),
                    args: vec![OscType::String("x".into())],
                }),
            ],
        });
        sock.send_to(
            &rosc::encoder::encode(&bundle).unwrap(),
            ("127.0.0.1", rx.port()),
        )
        .unwrap();
        assert!(
            wait_for(|| rx.with_values(|v| v.len() == 2)),
            "numeric arguments only"
        );
        rx.with_values(|v| assert_eq!((v.get("a"), v.get("b")), (Some(&7.0), Some(&1.0))));
    }

    #[test]
    fn addresses_are_capped_and_non_finite_values_dropped() {
        let r = Mutex::new(Received::default());
        let msg = |addr: String, v: f32| {
            OscPacket::Message(OscMessage {
                addr,
                args: vec![OscType::Float(v)],
            })
        };
        store(msg("/nan".into(), f32::NAN), &r);
        store(msg("/inf".into(), f32::INFINITY), &r);
        assert!(r.lock().unwrap().values.is_empty());
        for i in 0..MAX_ADDRESSES + 10 {
            store(msg(format!("/a/{i}"), 1.0), &r);
        }
        // Known addresses still update once the map is full.
        store(msg("/a/0".into(), 2.0), &r);
        let r = r.into_inner().unwrap();
        assert_eq!(r.values.len(), MAX_ADDRESSES);
        assert_eq!(r.ignored, 10);
        assert_eq!(r.values.get("a_0"), Some(&2.0));
    }

    /// Damaged and hostile packets: random bytes, and valid packets with
    /// bytes changed, cut or inserted. Decoding and storing never panics.
    #[test]
    fn mutated_packets_never_panic() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let nested = OscPacket::Bundle(rosc::OscBundle {
            timetag: rosc::OscTime {
                seconds: 1,
                fractional: 2,
            },
            content: vec![
                OscPacket::Message(OscMessage {
                    addr: "/x/y".into(),
                    args: vec![OscType::Float(0.5), OscType::Int(3)],
                }),
                OscPacket::Bundle(rosc::OscBundle {
                    timetag: rosc::OscTime {
                        seconds: 0,
                        fractional: 1,
                    },
                    content: vec![OscPacket::Message(OscMessage {
                        addr: "/z".into(),
                        args: vec![OscType::Double(1.5), OscType::String("s".into())],
                    })],
                }),
            ],
        });
        let seeds = [rosc::encoder::encode(&nested).unwrap(), {
            rosc::encoder::encode(&OscPacket::Message(OscMessage {
                addr: "/b".into(),
                args: vec![OscType::Bool(true), OscType::Blob(vec![1, 2, 3])],
            }))
            .unwrap()
        }];
        let r = Mutex::new(Received::default());
        let rounds: usize = std::env::var("LSR_FUZZ_ROUNDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(20_000);
        let mut decoded = 0;
        for _ in 0..rounds {
            let mut bytes = seeds[(rand() % 2) as usize].clone();
            match rand() % 4 {
                0 => {
                    let n = (rand() % 64) as usize;
                    bytes = (0..n).map(|_| rand() as u8).collect();
                }
                1 => {
                    for _ in 0..1 + rand() % 4 {
                        let i = (rand() as usize) % bytes.len();
                        bytes[i] = rand() as u8;
                    }
                }
                2 => bytes.truncate((rand() as usize) % (bytes.len() + 1)),
                _ => {
                    let i = (rand() as usize) % (bytes.len() + 1);
                    let junk: Vec<u8> = (0..rand() % 9).map(|_| rand() as u8).collect();
                    bytes.splice(i..i, junk);
                }
            }
            if let Ok((_, packet)) = rosc::decoder::decode_udp(&bytes) {
                decoded += 1;
                store(packet, &r);
            }
        }
        assert!(decoded > 0);
        assert!(r.lock().unwrap().values.values().all(|v| v.is_finite()));
    }

    /// The socket is bound on the listener's thread, never the caller's;
    /// messages arrive with their numeric arguments; a port in use shows
    /// as the listener's error.
    #[test]
    fn listener_binds_off_the_calling_thread() {
        let binder = Arc::new(Mutex::new(None));
        let got = Arc::new(Mutex::new(Vec::new()));
        let (b, g) = (binder.clone(), got.clone());
        let rx = OscListener::with_binder(
            move || {
                *b.lock().unwrap() = Some(std::thread::current().id());
                UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
            },
            move |addr, args| g.lock().unwrap().push((addr.to_owned(), args.to_vec())),
        );
        assert!(wait_for(|| rx.bound().is_some()), "binds");
        let addr = rx.bound().unwrap().unwrap();
        assert!(addr.ip().is_loopback());
        assert_ne!(
            *binder.lock().unwrap(),
            Some(std::thread::current().id()),
            "bound on another thread"
        );
        let msg = OscPacket::Message(OscMessage {
            addr: "/fader".into(),
            args: vec![
                OscType::Float(0.5),
                OscType::String("x".into()),
                OscType::Int(2),
            ],
        });
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.send_to(&rosc::encoder::encode(&msg).unwrap(), addr)
            .unwrap();
        assert!(wait_for(|| !got.lock().unwrap().is_empty()));
        assert_eq!(
            got.lock().unwrap()[0],
            ("/fader".to_owned(), vec![0.5, 2.0])
        );

        // The same port again: in use, reported, not panicking.
        let busy = OscListener::start(addr, |_, _| {});
        assert!(wait_for(|| busy.bound().is_some()));
        assert!(busy.bound().unwrap().is_err());
        let start = Instant::now();
        drop((rx, busy));
        assert!(start.elapsed() < Duration::from_secs(2), "stops promptly");
    }

    #[test]
    fn dropping_stops_threads_promptly() {
        let start = Instant::now();
        drop(OscReceiver::bind_loopback(0).unwrap());
        drop(OscSender::new("127.0.0.1", 9, "/x"));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    /// The lookup fails twice, then works: the error shows meanwhile and
    /// clears, only the latest values are sent, and the creating thread
    /// never runs the lookup.
    #[test]
    fn unresolved_host_retries_with_backoff() {
        use std::sync::atomic::AtomicUsize;
        let rx = OscReceiver::bind_loopback(0).unwrap();
        let port = rx.port();
        let calls = Arc::new(AtomicUsize::new(0));
        let callers = Arc::new(Mutex::new(Vec::new()));
        let (c, ids) = (calls.clone(), callers.clone());
        let start = Instant::now();
        let tx = OscSender::with_resolver(
            move || {
                ids.lock().unwrap().push(std::thread::current().id());
                match c.fetch_add(1, Ordering::SeqCst) {
                    0 | 1 => Err(io::Error::new(io::ErrorKind::NotFound, "cannot resolve x")),
                    _ => Ok(SocketAddr::from(([127, 0, 0, 1], port))),
                }
            },
            "/lsr",
            Backoff::new(Duration::from_millis(100), Duration::from_millis(100)),
        );
        // The caller-thread check below is the proof; this only catches a
        // constructor that waits, with room for a busy machine.
        assert!(start.elapsed() < Duration::from_secs(1), "returns at once");
        tx.publish([("old", 1.0)]);
        assert!(wait_for(|| tx.error().is_some()), "the failure shows");
        assert_eq!(tx.error().as_deref(), Some("cannot resolve x"));
        assert_eq!(tx.target(), None);
        tx.publish([("level", 0.5)]);
        assert!(wait_for(|| rx.with_values(|v| v.contains_key("lsr_level"))));
        assert!(
            rx.with_values(|v| !v.contains_key("lsr_old")),
            "only the latest set"
        );
        assert_eq!(tx.error(), None, "the error clears");
        assert_eq!(tx.target(), Some(SocketAddr::from(([127, 0, 0, 1], port))));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(
            start.elapsed() >= Duration::from_millis(200),
            "waits between tries"
        );
        let me = std::thread::current().id();
        assert!(callers.lock().unwrap().iter().all(|id| *id != me));
    }

    /// Dropping a sender whose lookup is still running does not wait for it.
    #[test]
    fn dropping_during_a_slow_lookup_does_not_wait() {
        let tx = OscSender::with_resolver(
            || {
                std::thread::sleep(Duration::from_millis(500));
                Err(io::Error::new(io::ErrorKind::TimedOut, "slow"))
            },
            "/x",
            Backoff::default(),
        );
        std::thread::sleep(Duration::from_millis(50));
        let start = Instant::now();
        drop(tx);
        assert!(start.elapsed() < Duration::from_millis(100));
    }
}
