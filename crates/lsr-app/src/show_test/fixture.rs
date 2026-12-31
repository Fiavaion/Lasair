//! The test fixture of a show test: a listener on this computer that
//! takes the show's Art-Net as a lighting node would, and keeps count.
//! It runs on a thread of its own; the test reads the counts at the end.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// One universe as the fixture received it.
#[derive(Debug, Clone, PartialEq)]
pub struct Universe {
    pub packets: u64,
    /// Packets whose slots differed from the one before: the picture
    /// reaching the lights moves.
    pub changes: u64,
    /// Sequence numbers skipped: packets the show sent that did not
    /// arrive.
    pub lost: u64,
    /// The longest time without a packet, in seconds (to the end of the
    /// count as well).
    pub longest_gap_s: f64,
    /// Slots in the last packet, and how many of them were above 0.
    pub slots: usize,
    pub lit: usize,
}

#[derive(Debug)]
struct Seen {
    packets: u64,
    changes: u64,
    lost: u64,
    longest_gap: Duration,
    last_at: Instant,
    sequence: u8,
    data: Vec<u8>,
}

#[derive(Debug)]
struct Count {
    since: Instant,
    universes: BTreeMap<u16, Seen>,
    /// Datagrams that were not Art-Net DMX.
    other: u64,
}

/// An Art-Net `ArtDmx` packet: its sequence number, port address
/// (universe) and slots.
pub fn art_dmx(packet: &[u8]) -> Option<(u8, u16, &[u8])> {
    if packet.len() < 18 || &packet[..8] != b"Art-Net\0" {
        return None;
    }
    // OpDmx 0x5000, low byte first.
    if packet[8..10] != [0x00, 0x50] {
        return None;
    }
    let universe = u16::from_le_bytes([packet[14], packet[15]]);
    let length = usize::from(u16::from_be_bytes([packet[16], packet[17]]));
    let data = packet.get(18..18 + length)?;
    Some((packet[12], universe, data))
}

impl Count {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            universes: BTreeMap::new(),
            other: 0,
        }
    }

    fn packet(&mut self, packet: &[u8], now: Instant) {
        let Some((sequence, universe, data)) = art_dmx(packet) else {
            self.other += 1;
            return;
        };
        let since = self.since;
        let seen = self.universes.entry(universe).or_insert_with(|| Seen {
            packets: 0,
            changes: 0,
            lost: 0,
            longest_gap: Duration::ZERO,
            last_at: since,
            sequence: 0,
            data: Vec::with_capacity(512),
        });
        seen.longest_gap = seen.longest_gap.max(now - seen.last_at);
        seen.last_at = now;
        // Sequence numbers run 1 to 255 and start again; 0 means the
        // sender does not count.
        if seen.packets > 0 && sequence != 0 && seen.sequence != 0 {
            let expected = if seen.sequence == 255 {
                1
            } else {
                seen.sequence + 1
            };
            let skipped = (i32::from(sequence) - i32::from(expected)).rem_euclid(255);
            seen.lost += skipped as u64;
        }
        seen.sequence = sequence;
        if seen.packets > 0 && seen.data != data {
            seen.changes += 1;
        }
        seen.data.clear();
        seen.data.extend_from_slice(data);
        seen.packets += 1;
    }

    fn universes(&self, now: Instant) -> Vec<(u16, Universe)> {
        self.universes
            .iter()
            .map(|(u, s)| {
                (
                    *u,
                    Universe {
                        packets: s.packets,
                        changes: s.changes,
                        lost: s.lost,
                        longest_gap_s: s.longest_gap.max(now - s.last_at).as_secs_f64(),
                        slots: s.data.len(),
                        lit: s.data.iter().filter(|b| **b > 0).count(),
                    },
                )
            })
            .collect()
    }
}

/// See the module docs.
#[derive(Debug)]
pub struct Fixture {
    port: u16,
    count: Arc<Mutex<Count>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn lock(count: &Mutex<Count>) -> std::sync::MutexGuard<'_, Count> {
    count
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Fixture {
    /// Listens on UDP `port` of this computer (0: any free port).
    pub fn start(port: u16) -> std::io::Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, port))?;
        socket.set_read_timeout(Some(Duration::from_millis(100)))?;
        let port = socket.local_addr()?.port();
        let count = Arc::new(Mutex::new(Count::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (theirs, stopped) = (count.clone(), stop.clone());
        let thread = std::thread::Builder::new()
            .name("show-test-dmx".into())
            .spawn(move || {
                let mut buf = [0u8; 1024];
                while !stopped.load(Ordering::Relaxed) {
                    if let Ok(n) = socket.recv(&mut buf) {
                        lock(&theirs).packet(&buf[..n], Instant::now());
                    }
                }
            })?;
        Ok(Self {
            port,
            count,
            stop,
            thread: Some(thread),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Starts the count again from now (when the warm-up is over).
    pub fn reset(&self) {
        *lock(&self.count) = Count::new();
    }

    /// The universes received since the count started, by number.
    pub fn universes(&self) -> Vec<(u16, Universe)> {
        lock(&self.count).universes(Instant::now())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn art_dmx_packets_are_read_and_others_are_not() {
        let p = lsr_io::dmx::artnet_dmx(3, 7, &[1, 2, 3, 4]);
        assert_eq!(art_dmx(&p), Some((7, 3, &[1u8, 2, 3, 4][..])));
        assert_eq!(art_dmx(b"Art-Net\0"), None, "too short");
        let mut poll = p.clone();
        poll[9] = 0x20;
        assert_eq!(art_dmx(&poll), None, "another opcode");
        let mut short = p;
        short[17] = 200;
        assert_eq!(art_dmx(&short), None, "fewer slots than it says");
    }

    #[test]
    fn the_count_keeps_changes_gaps_and_lost_packets() {
        let mut c = Count::new();
        let t0 = c.since;
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let packet = |seq: u8, level: u8| lsr_io::dmx::artnet_dmx(1, seq, &[level, 0, 0, 0]);
        c.packet(&packet(254, 10), ms(100));
        c.packet(&packet(255, 10), ms(125));
        // After 255 comes 1: nothing lost.
        c.packet(&packet(1, 20), ms(150));
        // 2 and 3 never arrived.
        c.packet(&packet(4, 20), ms(900));
        c.packet(b"hello", ms(910));
        c.packet(&lsr_io::dmx::artnet_dmx(2, 1, &[0; 8]), ms(920));
        let u = c.universes(ms(1000));
        assert_eq!(u.len(), 2);
        let (n, one) = &u[0];
        assert_eq!(*n, 1);
        assert_eq!((one.packets, one.changes, one.lost), (4, 1, 2));
        assert!((one.longest_gap_s - 0.75).abs() < 1e-9, "{one:?}");
        assert_eq!((one.slots, one.lit), (4, 1));
        // The time since the last packet counts as a gap too.
        let later = c.universes(ms(3000));
        assert!((later[0].1.longest_gap_s - 2.1).abs() < 1e-9);
        assert_eq!(c.other, 1);
        assert_eq!(u[1].1.lit, 0);
    }

    #[test]
    fn a_fixture_receives_on_this_computer() {
        let f = Fixture::start(0).unwrap();
        let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        for seq in 1..=3u8 {
            tx.send_to(
                &lsr_io::dmx::artnet_dmx(5, seq, &[seq; 16]),
                (Ipv4Addr::LOCALHOST, f.port()),
            )
            .unwrap();
        }
        let asked = Instant::now();
        loop {
            let u = f.universes();
            if u.first().is_some_and(|(_, u)| u.packets == 3) {
                assert_eq!(u[0].0, 5);
                assert_eq!((u[0].1.changes, u[0].1.lost, u[0].1.slots), (2, 0, 16));
                break;
            }
            assert!(asked.elapsed() < Duration::from_secs(5), "{u:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
        f.reset();
        assert!(f.universes().is_empty());
    }
}
