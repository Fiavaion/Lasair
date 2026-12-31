//! MIDI 1.0 input and output (`midir`: WinMM/WinRT, CoreMIDI, ALSA).
//!
//! [`MidiIn`] opens its port on a thread. The driver callback parses
//! messages into a short queue, which the cook drains with `try_lock`
//! (rule 1). [`MidiOut`] hands messages to its own thread through a
//! channel, so sending never blocks the cook. Either can be created
//! detached (no device) to inject or capture messages, for tests and
//! virtual routing.
//!
//! A port that is missing, or goes away while open, is reopened by its
//! thread with back-off ([`Backoff`]) once it is back; the thread checks
//! the system's port list every [`PORT_CHECK`] to notice it has gone (the
//! drivers give no other sign). `error()` says "not connected" meanwhile.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use midir::MidiIO;

use crate::reopen::{Backoff, ErrorSlot, Signal, keep_open};

/// How often an open port's thread checks that the port still exists.
pub const PORT_CHECK: Duration = Duration::from_secs(1);

/// Microseconds on a process-wide monotonic clock. Real-time messages
/// carry their arrival time on it, so the beat clock can extrapolate to
/// the cook's "now" (driver timestamps have a different origin on every
/// platform).
pub fn now_micros() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// A channel-voice message; channels are 1–16.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    NoteOn {
        channel: u8,
        note: u8,
        velocity: u8,
    },
    NoteOff {
        channel: u8,
        note: u8,
    },
    Control {
        channel: u8,
        controller: u8,
        value: u8,
    },
    /// −8192…8191, centre 0.
    PitchBend {
        channel: u8,
        value: i16,
    },
    ChannelPressure {
        channel: u8,
        value: u8,
    },
    Program {
        channel: u8,
        program: u8,
    },
    /// MIDI Time Code quarter frame (`F1`): piece 0–7 and its 4-bit value.
    QuarterFrame {
        piece: u8,
        value: u8,
    },
    /// MIDI Time Code full frame (universal real-time SysEx): rate code
    /// 0 = 24, 1 = 25, 2 = 29.97 drop-frame, 3 = 30 fps.
    TimecodeFull {
        hours: u8,
        minutes: u8,
        seconds: u8,
        frames: u8,
        rate: u8,
    },
    /// Timing clock (`F8`), 24 per quarter note. `micros` is the arrival
    /// time on [`now_micros`]'s clock.
    Clock {
        micros: u64,
    },
    /// Start (`FA`): play from the beginning at the next clock.
    Start {
        micros: u64,
    },
    /// Continue (`FB`): play from the song position at the next clock.
    Continue {
        micros: u64,
    },
    /// Stop (`FC`).
    Stop {
        micros: u64,
    },
    /// Song Position Pointer (`F2`) in MIDI beats (sixteenth notes).
    SongPosition {
        sixteenths: u16,
    },
}

/// Parses one complete MIDI message (as delivered by `midir`). Other
/// system and unknown messages give `None`. Note-on with velocity 0 is a
/// note-off. Real-time messages get `micros` 0; see [`parse_at`].
pub fn parse(bytes: &[u8]) -> Option<Message> {
    parse_at(bytes, 0)
}

/// [`parse`], stamping real-time messages with their arrival time.
pub fn parse_at(bytes: &[u8], micros: u64) -> Option<Message> {
    let status = *bytes.first()?;
    match status {
        0xF8 => return Some(Message::Clock { micros }),
        0xFA => return Some(Message::Start { micros }),
        0xFB => return Some(Message::Continue { micros }),
        0xFC => return Some(Message::Stop { micros }),
        0xF2 => {
            let (lsb, msb) = (*bytes.get(1)?, *bytes.get(2)?);
            return (lsb < 0x80 && msb < 0x80).then_some(Message::SongPosition {
                sixteenths: (u16::from(msb) << 7) | u16::from(lsb),
            });
        }
        _ => {}
    }
    if status == 0xF1 {
        let d = *bytes.get(1)?;
        return (d < 0x80).then_some(Message::QuarterFrame {
            piece: d >> 4,
            value: d & 0x0F,
        });
    }
    // F0 7F <device> 01 01 hh mm ss ff F7
    if let [0xF0, 0x7F, _, 0x01, 0x01, hh, mm, ss, ff, 0xF7] = *bytes {
        return Some(Message::TimecodeFull {
            hours: hh & 0x1F,
            minutes: mm & 0x3F,
            seconds: ss & 0x3F,
            frames: ff & 0x1F,
            rate: (hh >> 5) & 0x03,
        });
    }
    let channel = (status & 0x0F) + 1;
    let data = |i: usize| bytes.get(i).copied().filter(|b| *b < 0x80);
    Some(match status & 0xF0 {
        0x80 => Message::NoteOff {
            channel,
            note: data(1)?,
        },
        0x90 => match (data(1)?, data(2)?) {
            (note, 0) => Message::NoteOff { channel, note },
            (note, velocity) => Message::NoteOn {
                channel,
                note,
                velocity,
            },
        },
        0xB0 => Message::Control {
            channel,
            controller: data(1)?,
            value: data(2)?,
        },
        0xC0 => Message::Program {
            channel,
            program: data(1)?,
        },
        0xD0 => Message::ChannelPressure {
            channel,
            value: data(1)?,
        },
        0xE0 => Message::PitchBend {
            channel,
            value: ((i16::from(data(2)?) << 7) | i16::from(data(1)?)) - 8192,
        },
        _ => return None,
    })
}

/// A control change, channel 1–16, as bytes.
pub fn control_change(channel: u8, controller: u8, value: u8) -> [u8; 3] {
    [
        0xB0 | (channel.clamp(1, 16) - 1),
        controller & 0x7F,
        value & 0x7F,
    ]
}

/// Picks the port whose name contains `wanted` (case-insensitive), or the
/// first port when `wanted` is empty.
fn choose<'a>(names: impl Iterator<Item = &'a str>, wanted: &str) -> Option<usize> {
    let wanted = wanted.to_lowercase();
    names
        .enumerate()
        .find(|(_, n)| wanted.is_empty() || n.to_lowercase().contains(&wanted))
        .map(|(i, _)| i)
}

/// Whether a port named `name` is in the system's list (blocks while the
/// system enumerates; port threads only).
fn present(io: &impl MidiIO, name: &str) -> bool {
    io.ports()
        .iter()
        .any(|p| io.port_name(p).is_ok_and(|n| n == name))
}

/// What a port thread reports while its port cannot be opened.
fn not_connected(kind: &str, device: &str) -> String {
    if device.is_empty() {
        format!("no MIDI {kind} connected")
    } else {
        format!("no MIDI {kind} matching {device:?} connected")
    }
}

#[derive(Debug, Default)]
struct InShared {
    queue: Mutex<Vec<Message>>,
    port: Mutex<Option<String>>,
}

/// Most queued messages kept if the cook stalls (oldest are dropped).
const MAX_QUEUE: usize = 4096;

impl InShared {
    fn push(&self, msg: Message) {
        if let Ok(mut q) = self.queue.lock() {
            if q.len() >= MAX_QUEUE {
                q.remove(0);
            }
            q.push(msg);
        }
    }
}

/// A MIDI input port.
#[derive(Debug)]
pub struct MidiIn {
    shared: Arc<InShared>,
    error: Arc<ErrorSlot>,
    /// Stops the port's thread; `None` when detached.
    signal: Option<Arc<Signal>>,
}

impl Drop for MidiIn {
    fn drop(&mut self) {
        if let Some(s) = &self.signal {
            s.stop();
        }
    }
}

impl MidiIn {
    /// Opens the input whose name contains `device` ("" for the first).
    /// Never blocks; see [`Self::port`] and [`Self::error`]. The port's
    /// thread reopens it when it comes back after an unplug.
    pub fn open(device: &str) -> Self {
        let shared = Arc::new(InShared::default());
        let error = Arc::new(ErrorSlot::new("MIDI in"));
        let signal = Arc::new(Signal::default());
        let device = device.to_owned();
        let (sh, e, s) = (shared.clone(), error.clone(), signal.clone());
        let spawned = std::thread::Builder::new()
            .name("lsr-midi-in".into())
            .spawn(move || {
                let mut lister: Option<midir::MidiInput> = None;
                keep_open(
                    &s,
                    &e,
                    Backoff::default(),
                    PORT_CHECK,
                    |_| connect_in(&device, &sh),
                    |(_, name)| {
                        if lister.is_none() {
                            lister = midir::MidiInput::new("Lasair").ok();
                        }
                        if lister.as_ref().is_none_or(|l| present(l, name)) {
                            return Ok(());
                        }
                        if let Ok(mut p) = sh.port.lock() {
                            *p = None;
                        }
                        Err(format!("MIDI input {name:?} not connected"))
                    },
                );
            });
        if let Err(e) = spawned {
            error.set(format!("cannot start MIDI thread: {e}"));
        }
        Self {
            shared,
            error,
            signal: Some(signal),
        }
    }

    /// An input with no device; feed it with [`Self::push`].
    pub fn detached() -> Self {
        let shared = Arc::new(InShared::default());
        if let Ok(mut p) = shared.port.lock() {
            *p = Some("detached".into());
        }
        Self {
            shared,
            error: Arc::new(ErrorSlot::new("MIDI in")),
            signal: None,
        }
    }

    /// Queues a message as if it came from the device.
    pub fn push(&self, msg: Message) {
        self.shared.push(msg);
    }

    /// Moves queued messages into `out` (cleared first); never blocks.
    pub fn drain(&self, out: &mut Vec<Message>) {
        out.clear();
        if let Ok(mut q) = self.shared.queue.try_lock() {
            std::mem::swap(&mut *q, out);
        }
    }

    /// The open port's name; `None` while not connected.
    pub fn port(&self) -> Option<String> {
        self.shared.port.lock().ok().and_then(|p| p.clone())
    }

    /// Why no messages arrive (no such port, the port went away); `None`
    /// while connected. Allocates only when there is an error.
    pub fn error(&self) -> Option<String> {
        self.error.get()
    }
}

/// Connects to the input matching `device`; the connection and the port's
/// name. Dropping the connection closes the port.
fn connect_in(
    device: &str,
    shared: &Arc<InShared>,
) -> Result<(midir::MidiInputConnection<()>, String), String> {
    let input = midir::MidiInput::new("Lasair").map_err(|e| e.to_string())?;
    let ports = input.ports();
    let names: Vec<String> = ports
        .iter()
        .map(|p| input.port_name(p).unwrap_or_default())
        .collect();
    let index = choose(names.iter().map(String::as_str), device)
        .ok_or_else(|| not_connected("input", device))?;
    let callback_shared = shared.clone();
    let connection = input
        .connect(
            &ports[index],
            "lasair-in",
            move |_, bytes, _| {
                if let Some(msg) = parse_at(bytes, now_micros()) {
                    callback_shared.push(msg);
                }
            },
            (),
        )
        .map_err(|e| e.to_string())?;
    let name = names[index].clone();
    if let Ok(mut p) = shared.port.lock() {
        *p = Some(name.clone());
    }
    Ok((connection, name))
}

/// Most messages a detached output keeps until they are read.
const MAX_RECORDED: usize = 65_536;

/// A short message on its way out: up to three bytes.
#[derive(Debug, Clone, Copy)]
struct Raw {
    bytes: [u8; 3],
    len: u8,
}

impl Raw {
    fn new(bytes: &[u8]) -> Self {
        let len = bytes.len().min(3);
        let mut b = [0; 3];
        b[..len].copy_from_slice(&bytes[..len]);
        Self {
            bytes: b,
            len: len as u8,
        }
    }

    fn as_slice(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

#[derive(Debug)]
struct OutShared {
    port: Mutex<Option<String>>,
    /// Bumped each time the port connects or goes ([`MidiOut::connected`]).
    connections: std::sync::atomic::AtomicU64,
    error: ErrorSlot,
    /// Detached outputs record what they would have sent, and when.
    sent: Mutex<Vec<(Raw, Instant)>>,
}

impl Default for OutShared {
    fn default() -> Self {
        Self {
            port: Mutex::default(),
            connections: std::sync::atomic::AtomicU64::new(0),
            error: ErrorSlot::new("MIDI out"),
            sent: Mutex::default(),
        }
    }
}

impl OutShared {
    fn set_port(&self, name: Option<String>) {
        if let Ok(mut p) = self.port.lock() {
            *p = name;
        }
        self.connections
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Where a [`MidiOut`]'s messages go; cloneable, so a timing thread (the
/// clock) can send on the same port as the cook.
#[derive(Debug, Clone)]
pub struct OutHandle {
    shared: Arc<OutShared>,
    tx: Option<Sender<Raw>>,
}

impl OutHandle {
    /// The open port's name; `None` while not connected.
    pub fn port(&self) -> Option<String> {
        self.shared.port.lock().ok().and_then(|p| p.clone())
    }

    /// Why nothing is sent, if so.
    pub fn error(&self) -> Option<String> {
        self.shared.error.get()
    }

    /// Queues up to three bytes (a short message) for sending; never blocks.
    pub fn send_raw(&self, bytes: &[u8]) {
        let msg = Raw::new(bytes);
        match &self.tx {
            Some(tx) => {
                let _ = tx.send(msg);
            }
            None => {
                // A detached port is for tests and virtual routing; a clock
                // left running into one must not grow without bound.
                if let Ok(mut s) = self.shared.sent.lock()
                    && s.len() < MAX_RECORDED
                {
                    s.push((msg, Instant::now()));
                }
            }
        }
    }
}

/// A MIDI output port.
#[derive(Debug)]
pub struct MidiOut {
    handle: OutHandle,
}

impl MidiOut {
    /// Opens the output whose name contains `device` ("" for the first).
    /// Never blocks. The port's thread reopens it when it comes back after
    /// an unplug; messages sent while it is not connected are dropped.
    pub fn open(device: &str) -> Self {
        let shared = Arc::new(OutShared::default());
        let (tx, rx) = channel::<Raw>();
        let thread_shared = shared.clone();
        let device = device.to_owned();
        let spawned = std::thread::Builder::new()
            .name("lsr-midi-out".into())
            .spawn(move || {
                let sh = &thread_shared;
                let mut lister: Option<midir::MidiOutput> = None;
                serve_out(
                    &rx,
                    &sh.error,
                    Backoff::default(),
                    PORT_CHECK,
                    || {
                        let (connection, name) = connect_out(&device)?;
                        sh.set_port(Some(name.clone()));
                        Ok((connection, name))
                    },
                    |(connection, _), bytes| {
                        if let Err(e) = connection.send(bytes) {
                            log::warn!("MIDI out: {e}");
                        }
                    },
                    |(_, name)| {
                        if lister.is_none() {
                            lister = midir::MidiOutput::new("Lasair").ok();
                        }
                        if lister.as_ref().is_none_or(|l| present(l, name)) {
                            return Ok(());
                        }
                        sh.set_port(None);
                        Err(format!("MIDI output {name:?} not connected"))
                    },
                );
            });
        if let Err(e) = spawned {
            shared.error.set(format!("cannot start MIDI thread: {e}"));
        }
        Self {
            handle: OutHandle {
                shared,
                tx: Some(tx),
            },
        }
    }

    /// Makes a MIDI source named `name` on this computer (CoreMIDI, ALSA):
    /// other programs, and this one's own inputs, see it as an input port
    /// and receive what is sent here, as from a controller. Never blocks:
    /// [`Self::port`] is the name once the source is there, and
    /// [`Self::error`] why it is not. Windows has no virtual MIDI ports;
    /// there the error says so and nothing is sent.
    pub fn virtual_port(name: &str) -> Self {
        let shared = Arc::new(OutShared::default());
        let (tx, rx) = channel::<Raw>();
        #[cfg(unix)]
        {
            use midir::os::unix::VirtualOutput;
            let (sh, name) = (shared.clone(), name.to_owned());
            let spawned = std::thread::Builder::new()
                .name("lsr-midi-out".into())
                .spawn(move || {
                    serve_out(
                        &rx,
                        &sh.error,
                        Backoff::default(),
                        PORT_CHECK,
                        || {
                            let connection = midir::MidiOutput::new("Lasair")
                                .map_err(|e| e.to_string())?
                                .create_virtual(&name)
                                .map_err(|e| e.to_string())?;
                            sh.set_port(Some(name.clone()));
                            Ok(connection)
                        },
                        |connection, bytes| {
                            if let Err(e) = connection.send(bytes) {
                                log::warn!("MIDI out: {e}");
                            }
                        },
                        // The source is this thread's own: it cannot go away.
                        |_| Ok(()),
                    );
                });
            if let Err(e) = spawned {
                shared.error.set(format!("cannot start MIDI thread: {e}"));
            }
        }
        #[cfg(not(unix))]
        {
            drop(rx);
            shared.error.set(format!(
                "this system has no virtual MIDI ports, so no port {name:?}"
            ));
        }
        Self {
            handle: OutHandle {
                shared,
                tx: Some(tx),
            },
        }
    }

    /// An output with no device that records messages ([`Self::sent`]).
    pub fn detached() -> Self {
        let shared = Arc::new(OutShared::default());
        shared.set_port(Some("detached".into()));
        Self {
            handle: OutHandle { shared, tx: None },
        }
    }

    /// Queues a message for sending; never blocks.
    pub fn send(&self, msg: [u8; 3]) {
        self.handle.send_raw(&msg);
    }

    /// Queues up to three bytes (real-time and Song Position messages are
    /// shorter than a channel message); never blocks.
    pub fn send_raw(&self, bytes: &[u8]) {
        self.handle.send_raw(bytes);
    }

    /// A cloneable sender onto this port, for a timing thread.
    pub fn handle(&self) -> OutHandle {
        self.handle.clone()
    }

    /// Messages a detached output has recorded (drained), short ones padded
    /// with zeros.
    pub fn sent(&self) -> Vec<[u8; 3]> {
        self.drain_sent()
            .into_iter()
            .map(|(m, _)| m.bytes)
            .collect()
    }

    /// [`Self::sent`] with each message's exact bytes and when it was sent.
    pub fn sent_raw(&self) -> Vec<(Vec<u8>, Instant)> {
        self.drain_sent()
            .into_iter()
            .map(|(m, t)| (m.as_slice().to_vec(), t))
            .collect()
    }

    fn drain_sent(&self) -> Vec<(Raw, Instant)> {
        self.handle
            .shared
            .sent
            .lock()
            .map(|mut s| std::mem::take(&mut *s))
            .unwrap_or_default()
    }

    /// While connected, a number that changes each time the port connects
    /// again (after an unplug); `None` while not connected. Allocates
    /// nothing, unlike [`Self::port`]: for a frame's check.
    pub fn connected(&self) -> Option<u64> {
        let up = self
            .handle
            .shared
            .port
            .lock()
            .ok()
            .is_some_and(|p| p.is_some());
        up.then(|| {
            self.handle
                .shared
                .connections
                .load(std::sync::atomic::Ordering::Acquire)
        })
    }

    /// The open port's name; `None` while not connected.
    pub fn port(&self) -> Option<String> {
        self.handle.shared.port.lock().ok().and_then(|p| p.clone())
    }

    /// Why nothing is sent (no such port, the port went away); `None`
    /// while connected. Allocates only when there is an error.
    pub fn error(&self) -> Option<String> {
        self.handle.shared.error.get()
    }
}

/// Connects to the output matching `device`; the connection and the
/// port's name.
fn connect_out(device: &str) -> Result<(midir::MidiOutputConnection, String), String> {
    let output = midir::MidiOutput::new("Lasair").map_err(|e| e.to_string())?;
    let ports = output.ports();
    let names: Vec<String> = ports
        .iter()
        .map(|p| output.port_name(p).unwrap_or_default())
        .collect();
    let index = choose(names.iter().map(String::as_str), device)
        .ok_or_else(|| not_connected("output", device))?;
    let connection = output
        .connect(&ports[index], "lasair-out")
        .map_err(|e| e.to_string())?;
    Ok((connection, names[index].clone()))
}

/// An output port's thread: connects with `connect` (retrying after
/// `backoff` waits, the reason in `error`), passes queued messages to
/// `send`, and every `check_every` asks `check` whether the port is still
/// there; when not, drops the connection and connects again. Messages
/// queued while not connected are dropped. Returns when every sender (the
/// handle and its clones) is gone.
fn serve_out<C>(
    rx: &Receiver<Raw>,
    error: &ErrorSlot,
    mut backoff: Backoff,
    check_every: Duration,
    mut connect: impl FnMut() -> Result<C, String>,
    mut send: impl FnMut(&mut C, &[u8]),
    mut check: impl FnMut(&C) -> Result<(), String>,
) {
    loop {
        match connect() {
            Ok(mut connection) => {
                backoff.reset();
                error.clear();
                let mut next_check = Instant::now() + check_every;
                let reason = loop {
                    match rx.recv_timeout(next_check.saturating_duration_since(Instant::now())) {
                        Ok(msg) => send(&mut connection, msg.as_slice()),
                        Err(RecvTimeoutError::Disconnected) => return,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    // Checked between messages too, so steady traffic
                    // cannot hide a lost port.
                    if Instant::now() >= next_check {
                        next_check = Instant::now() + check_every;
                        if let Err(e) = check(&connection) {
                            break e;
                        }
                    }
                };
                drop(connection);
                error.set(reason);
            }
            Err(e) => error.set(e),
        }
        // Wait out the back-off; there is nowhere to send meanwhile.
        let until = Instant::now() + backoff.delay();
        loop {
            match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

/// Names of the MIDI input and output ports (blocks while the system
/// enumerates; call it off the render thread).
pub fn ports() -> (Vec<String>, Vec<String>) {
    let ins = midir::MidiInput::new("Lasair")
        .map(|m| {
            m.ports()
                .iter()
                .filter_map(|p| m.port_name(p).ok())
                .collect()
        })
        .unwrap_or_default();
    let outs = midir::MidiOutput::new("Lasair")
        .map(|m| {
            m.ports()
                .iter()
                .filter_map(|p| m.port_name(p).ok())
                .collect()
        })
        .unwrap_or_default();
    (ins, outs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_channel_voice_messages() {
        assert_eq!(
            parse(&[0x92, 60, 100]),
            Some(Message::NoteOn {
                channel: 3,
                note: 60,
                velocity: 100
            })
        );
        assert_eq!(
            parse(&[0x90, 60, 0]),
            Some(Message::NoteOff {
                channel: 1,
                note: 60
            })
        );
        assert_eq!(
            parse(&[0xBF, 7, 127]),
            Some(Message::Control {
                channel: 16,
                controller: 7,
                value: 127
            })
        );
        assert_eq!(
            parse(&[0xE0, 0, 0x40]),
            Some(Message::PitchBend {
                channel: 1,
                value: 0
            })
        );
        assert_eq!(
            parse(&[0xE0, 0x7F, 0x7F]),
            Some(Message::PitchBend {
                channel: 1,
                value: 8191
            })
        );
        assert_eq!(parse(&[0xFE]), None, "active sensing is ignored");
        assert_eq!(parse_at(&[0xF8], 42), Some(Message::Clock { micros: 42 }));
        assert_eq!(parse(&[0xFA]), Some(Message::Start { micros: 0 }));
        assert_eq!(parse(&[0xFB]), Some(Message::Continue { micros: 0 }));
        assert_eq!(parse(&[0xFC]), Some(Message::Stop { micros: 0 }));
        assert_eq!(
            parse(&[0xF2, 0x01, 0x02]),
            Some(Message::SongPosition { sixteenths: 257 })
        );
        assert_eq!(parse(&[0xF2, 0x01]), None, "truncated");
        assert_eq!(
            parse(&[0xF1, 0x35]),
            Some(Message::QuarterFrame { piece: 3, value: 5 })
        );
        assert_eq!(
            parse(&[0xF0, 0x7F, 0x7F, 0x01, 0x01, 0x20 | 13, 59, 30, 24, 0xF7]),
            Some(Message::TimecodeFull {
                hours: 13,
                minutes: 59,
                seconds: 30,
                frames: 24,
                rate: 1
            })
        );
        assert_eq!(parse(&[0xB0, 7]), None, "truncated");
        assert_eq!(parse(&[0xB0, 0x80, 1]), None, "data bytes are 7-bit");
        assert_eq!(control_change(1, 7, 64), [0xB0, 7, 64]);
        assert_eq!(control_change(16, 200, 255), [0xBF, 0x48, 0x7F]);
    }

    #[test]
    fn port_choice_by_substring() {
        let names = ["Midi Through", "nanoKONTROL2 CTRL", "IAC Bus 1"];
        assert_eq!(choose(names.iter().copied(), ""), Some(0));
        assert_eq!(choose(names.iter().copied(), "nanokontrol"), Some(1));
        assert_eq!(choose(names.iter().copied(), "bus"), Some(2));
        assert_eq!(choose(names.iter().copied(), "launchpad"), None);
    }

    #[test]
    fn detached_handles_queue_and_record() {
        let input = MidiIn::detached();
        input.push(Message::Program {
            channel: 1,
            program: 3,
        });
        let mut out = Vec::new();
        input.drain(&mut out);
        assert_eq!(
            out,
            [Message::Program {
                channel: 1,
                program: 3
            }]
        );
        input.drain(&mut out);
        assert!(out.is_empty());
        let output = MidiOut::detached();
        output.send([0xB0, 1, 2]);
        output.send_raw(&[0xF8]);
        assert_eq!(output.sent(), [[0xB0, 1, 2], [0xF8, 0, 0]]);
        output.send_raw(&[0xFA]);
        assert_eq!(output.sent_raw()[0].0, [0xFA], "exact length is kept");
    }

    /// The port is missing at first, appears, goes, and comes back: the
    /// error shows while it is away and clears, messages go to the live
    /// connection, only the port's thread connects, and the thread ends
    /// when the last sender drops.
    #[test]
    fn output_reconnects_when_its_port_comes_back() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::Duration;
        let wait_for = |what: &str, mut cond: Box<dyn FnMut() -> bool + '_>| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !cond() {
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let (tx, rx) = channel::<Raw>();
        let error = Arc::new(ErrorSlot::new("test"));
        let connects = Arc::new(AtomicUsize::new(0));
        let plugged = Arc::new(AtomicBool::new(false));
        /// (connection number, bytes) for each message sent.
        type Sent = Vec<(usize, Vec<u8>)>;
        let sent: Arc<Mutex<Sent>> = Arc::default();
        let callers: Arc<Mutex<Vec<std::thread::ThreadId>>> = Arc::default();
        let thread = {
            let (error, connects, plugged, sent, callers) = (
                error.clone(),
                connects.clone(),
                plugged.clone(),
                sent.clone(),
                callers.clone(),
            );
            std::thread::spawn(move || {
                serve_out(
                    &rx,
                    &error,
                    Backoff::new(Duration::from_millis(20), Duration::from_millis(40)),
                    Duration::from_millis(10),
                    || {
                        callers.lock().unwrap().push(std::thread::current().id());
                        let n = connects.fetch_add(1, Ordering::SeqCst);
                        if plugged.load(Ordering::SeqCst) {
                            Ok(n)
                        } else {
                            Err(not_connected("output", "x"))
                        }
                    },
                    |n, bytes| sent.lock().unwrap().push((*n, bytes.to_vec())),
                    |_| {
                        if plugged.load(Ordering::SeqCst) {
                            Ok(())
                        } else {
                            Err("MIDI output \"x\" not connected".into())
                        }
                    },
                );
            })
        };
        wait_for(
            "two failed attempts",
            Box::new(|| connects.load(Ordering::SeqCst) >= 2),
        );
        assert_eq!(
            error.get().as_deref(),
            Some("no MIDI output matching \"x\" connected")
        );
        plugged.store(true, Ordering::SeqCst);
        wait_for("connected", Box::new(|| error.get().is_none()));
        tx.send(Raw::new(&[0xB0, 1, 2])).unwrap();
        wait_for("sent", Box::new(|| sent.lock().unwrap().len() == 1));

        plugged.store(false, Ordering::SeqCst);
        wait_for("the loss shows", Box::new(|| error.get().is_some()));
        let before = connects.load(Ordering::SeqCst);
        plugged.store(true, Ordering::SeqCst);
        wait_for(
            "reconnected",
            Box::new(|| connects.load(Ordering::SeqCst) > before && error.get().is_none()),
        );
        tx.send(Raw::new(&[0xB0, 1, 3])).unwrap();
        wait_for("sent again", Box::new(|| sent.lock().unwrap().len() == 2));
        let sent = sent.lock().unwrap().clone();
        assert!(sent[1].0 > sent[0].0, "on the new connection");
        assert_eq!(sent[1].1, [0xB0, 1, 3]);

        let start = Instant::now();
        drop(tx);
        thread.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));
        let me = std::thread::current().id();
        assert!(callers.lock().unwrap().iter().all(|id| *id != me));
    }

    /// A port of our own is a port like any other: an input opened by
    /// its name receives what is sent on it. Where the system's MIDI
    /// service does not run (a build machine without a session) there is
    /// nothing to test.
    #[cfg(unix)]
    #[test]
    fn a_virtual_port_is_heard_by_an_input_opened_by_its_name() {
        let name = format!("Lasair test {}", std::process::id());
        let wait = |what: &str, cond: &mut dyn FnMut() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !cond() {
                if Instant::now() >= deadline {
                    return Err(what.to_owned());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        };
        let out = MidiOut::virtual_port(&name);
        if wait("the port", &mut || out.port().is_some()).is_err() {
            eprintln!("no MIDI service here ({:?}): not tested", out.error());
            return;
        }
        assert_eq!(out.port().as_deref(), Some(name.as_str()));
        assert_eq!(out.error(), None);
        // The system may list it under a longer name (ALSA: the client's
        // name before it, numbers after).
        let listed = || ports().0.iter().any(|p| p.contains(&name));
        assert!(listed(), "{:?}", ports().0);
        let input = MidiIn::open(&name);
        wait("the input", &mut || input.port().is_some()).unwrap();
        assert!(input.port().is_some_and(|p| p.contains(&name)));
        // The system connects the two a moment after the input opens:
        // send until the first message is through.
        let mut got = Vec::new();
        let mut all = Vec::new();
        wait("a message", &mut || {
            out.send(control_change(1, 7, 64));
            input.drain(&mut got);
            all.extend(got.iter().copied());
            !all.is_empty()
        })
        .unwrap();
        assert_eq!(
            all[0],
            Message::Control {
                channel: 1,
                controller: 7,
                value: 64
            }
        );
        out.send_raw(&[0x91, 60, 100]);
        wait("the note", &mut || {
            input.drain(&mut got);
            got.contains(&Message::NoteOn {
                channel: 2,
                note: 60,
                velocity: 100,
            })
        })
        .unwrap();
        // The port goes with its handle.
        drop(out);
        wait("the port gone", &mut || !listed()).unwrap();
    }

    #[test]
    fn opening_without_devices_reports_an_error_without_blocking() {
        let start = std::time::Instant::now();
        let input = MidiIn::open("surely no such port");
        assert!(start.elapsed() < std::time::Duration::from_millis(100));
        while input.error().is_none() && input.port().is_none() {
            assert!(start.elapsed().as_secs() < 10, "the open finished");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(input.error().is_some());
    }
}
