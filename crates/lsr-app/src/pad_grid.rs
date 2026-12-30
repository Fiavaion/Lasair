//! The Stage's pad grid (FR-S5, PRD A114): a controller's pads laid over
//! the Stage's clips, run in the show. Its notes arrive through the
//! mappings' hub ([`ControlHub::set_pads`]) and become the same
//! [`StageCommand`]s the Stage tab sends, so launch modes, quantise and
//! held flashes behave as with the mouse. The pads are lit from what the
//! layers play, through the device's MIDI output; only changes are sent.
//!
//! Rows are the Stage tab's layers, top first (from `layer_offset`);
//! columns its clips (from `column_offset`). Nothing here allocates on a
//! frame where no pad was pressed and no light changed.

use lsr_format::mappings::PadGrid;
use lsr_io::mapping::{ControlHub, PadEvent};
use lsr_io::midi::{MidiOut, OutHandle};
use lsr_stage::{Deck, Layer, LayerStatus, SLOTS};

use crate::stage_run::StageCommand;

/// A light not sent yet (any velocity differs from it).
const UNSENT: u8 = 0xFF;

/// See the module docs.
#[derive(Debug, Default)]
pub struct PadGridRun {
    grid: Option<PadGrid>,
    /// The lights' output, and its connection when the lights were last
    /// sent ([`MidiOut::connected`]: a reconnect sends them all again).
    out: Option<MidiOut>,
    connection: Option<u64>,
    /// Bumped each time the grid is set: the report hands the editor the
    /// output again only then.
    serial: u64,
    /// The velocity last sent for each note.
    sent: Vec<u8>,
    /// This frame's pad notes (keeps its capacity).
    events: Vec<PadEvent>,
}

/// The `row`th layer of the Stage tab, top first.
fn row_layer(deck: &Deck, row: usize) -> Option<&Layer> {
    deck.layers
        .len()
        .checked_sub(row + 1)
        .map(|i| &deck.layers[i])
}

impl PadGridRun {
    /// Takes the project's pad grid (or none) and listens for it on `hub`.
    /// The lights' output opens when the grid names a device.
    pub fn set(&mut self, hub: &ControlHub, grid: Option<&PadGrid>) {
        if self.grid.as_ref() == grid {
            return;
        }
        hub.set_pads(grid.map(|g| (g.device.as_str(), g.channel)));
        // Lights the old grid left on go off, whatever changed (another
        // layout or channel would leave them lit).
        self.all_off();
        let device = |g: Option<&PadGrid>| g.map(|g| g.device.clone()).filter(|d| !d.is_empty());
        if device(self.grid.as_ref()) != device(grid) {
            self.out = device(grid).map(|d| MidiOut::open(&d));
        }
        self.grid = grid.cloned();
        self.connection = None;
        self.serial += 1;
        self.sent.clear();
        self.sent.resize(128, UNSENT);
        self.events.reserve(256);
    }

    /// Changes each time the grid is set.
    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// The lights' output, for the editor to say where they go (or why
    /// they do not), and a number that changes when it may be another.
    pub fn output(&self) -> (u64, Option<OutHandle>) {
        (self.serial, self.out.as_ref().map(MidiOut::handle))
    }

    /// Whether a grid is set (its MIDI inputs must be open).
    pub fn active(&self) -> bool {
        self.grid.is_some()
    }

    /// The pads pressed since the last frame, as Stage commands for
    /// `deck` (the deck the Stage shows), given to `send` in order.
    pub fn commands(
        &mut self,
        hub: &ControlHub,
        deck: Option<&Deck>,
        mut send: impl FnMut(StageCommand),
    ) {
        let Some(g) = &self.grid else { return };
        hub.drain_pads(&mut self.events);
        let Some(deck) = deck else { return };
        let layer = |row: usize| row_layer(deck, usize::from(g.layer_offset) + row);
        for e in &self.events {
            if let Some((row, column)) = g.pad(e.note) {
                let slot = usize::from(g.column_offset) + column;
                if let Some(l) = layer(row).filter(|_| slot < SLOTS) {
                    send(if e.pressed {
                        StageCommand::Press {
                            layer: l.node,
                            slot,
                        }
                    } else {
                        StageCommand::Release {
                            layer: l.node,
                            slot,
                        }
                    });
                }
            } else if !e.pressed {
                // Only pads act on release.
            } else if let Some(i) = g.column_notes.iter().position(|n| *n == e.note) {
                let column = usize::from(g.column_offset) + i;
                if column < SLOTS {
                    send(StageCommand::Column(column));
                }
            } else if let Some(i) = g.stop_notes.iter().position(|n| *n == e.note) {
                if let Some(l) = layer(i) {
                    send(StageCommand::Stop { layer: l.node });
                }
            } else if g.stop_all == Some(e.note) {
                send(StageCommand::StopAll);
            }
        }
    }

    /// Lights the pads from what `deck`'s layers play (`status` reads a
    /// layer's status line). Sends only what changed, and everything
    /// again once the device is back after an unplug.
    pub fn lights(&mut self, deck: Option<&Deck>, status: impl Fn(&Layer) -> Option<LayerStatus>) {
        let (Some(g), Some(out)) = (&self.grid, &self.out) else {
            return;
        };
        let connection = out.connected();
        if connection != self.connection {
            self.connection = connection;
            self.sent.fill(UNSENT);
        }
        if self.connection.is_none() {
            return;
        }
        let channel = g.channel.unwrap_or(1) - 1;
        let lights = g.lights;
        // Each note is lit once a frame, by the first thing it is, in the
        // order a press resolves it: pads, then column, stop and stop-all
        // notes. A note that is two things does not flicker between them.
        let mut lit = 0u128;
        let mut send = |note: u8, velocity: u8, sent: &mut [u8]| {
            let bit = 1u128 << note;
            if lit & bit != 0 {
                return;
            }
            lit |= bit;
            let at = usize::from(note);
            if sent[at] != velocity {
                sent[at] = velocity;
                out.send([0x90 | channel, note, velocity]);
            }
        };
        let current = deck.and_then(Deck::current_column);
        for row in 0..usize::from(g.rows) {
            let layer = deck.and_then(|d| row_layer(d, usize::from(g.layer_offset) + row));
            let st = layer.and_then(&status);
            for column in 0..usize::from(g.columns) {
                let Some(note) = g.note(row, column) else {
                    continue;
                };
                let slot = usize::from(g.column_offset) + column;
                let v = match (layer, st) {
                    _ if slot >= SLOTS => lights.empty,
                    (Some(_), Some(s)) if s.playing == Some(slot) => lights.playing,
                    (Some(_), Some(s)) if s.queued == Some(Some(slot)) => lights.queued,
                    (Some(l), _) if l.clip(slot).is_some() => lights.clip,
                    _ => lights.empty,
                };
                send(note, v, &mut self.sent);
            }
        }
        for (i, &note) in g.column_notes.iter().enumerate() {
            let slot = usize::from(g.column_offset) + i;
            let any = deck.is_some_and(|d| d.layers.iter().any(|l| l.clip(slot).is_some()));
            let v = if current == Some(slot) {
                lights.playing
            } else if any {
                lights.clip
            } else {
                lights.empty
            };
            send(note, v, &mut self.sent);
        }
        for (row, &note) in g.stop_notes.iter().enumerate() {
            let layer = deck.and_then(|d| row_layer(d, usize::from(g.layer_offset) + row));
            let playing = layer.and_then(&status).is_some_and(|s| s.playing.is_some());
            send(
                note,
                if playing { lights.clip } else { lights.empty },
                &mut self.sent,
            );
        }
        if let Some(note) = g.stop_all {
            send(note, lights.clip, &mut self.sent);
        }
    }

    /// Turns off every light this grid lit.
    fn all_off(&mut self) {
        let (Some(g), Some(out)) = (&self.grid, &self.out) else {
            return;
        };
        let channel = g.channel.unwrap_or(1) - 1;
        for (note, v) in self.sent.iter_mut().enumerate() {
            if *v != UNSENT && *v != 0 {
                out.send([0x90 | channel, note as u8, 0]);
            }
            *v = UNSENT;
        }
    }

    /// An output that records what it is sent, for tests.
    #[cfg(test)]
    fn detach(&mut self) {
        self.out = Some(MidiOut::detached());
    }
}

impl Drop for PadGridRun {
    fn drop(&mut self) {
        self.all_off();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsr_core::graph::NodeId;
    use lsr_io::midi::Message;

    /// A deck of three layers (bottom first): the bottom one (node 1)
    /// has a clip in slot 0, the top one (node 3) in slots 0 and 2.
    fn deck() -> Deck {
        let layer = |n: u64, clips: &[usize]| Layer {
            node: NodeId(n),
            name: format!("layer{n}"),
            input: n as usize,
            group: None,
            mixer: NodeId(9),
            mixer_input: n as usize,
            level: 1.0,
            target: None,
            stored: None,
            target_driven: false,
            clock: None,
            legato: false,
            clips: clips
                .iter()
                .map(|&slot| lsr_stage::Clip {
                    slot,
                    source: NodeId(100 + slot as u64),
                    label: String::new(),
                    mode: lsr_stage::LaunchMode::default(),
                    transition: None,
                    beats: 0.0,
                })
                .collect(),
            warnings: Vec::new(),
            chain: Vec::new(),
        };
        Deck {
            mixer: NodeId(9),
            name: "deck".into(),
            stage: true,
            grouped: false,
            layers: vec![layer(1, &[0, 3]), layer(2, &[]), layer(3, &[0, 2])],
            groups: Vec::new(),
            crossfader: 0.5,
            master: 1.0,
            autopilot: lsr_stage::Autopilot {
                mode: lsr_stage::AutopilotMode::Off,
                after: lsr_stage::AutopilotAfter::Beats(4),
            },
            chain: Vec::new(),
        }
    }

    /// Pads 36..51 from the bottom left (rows 0..3 are notes 48, 44,
    /// 40, 36 up); columns, stop and stop-all on notes past the pads.
    fn grid() -> PadGrid {
        PadGrid {
            device: "pads".into(),
            channel: Some(10),
            column_notes: vec![60, 61],
            stop_notes: vec![64],
            stop_all: Some(68),
            ..PadGrid::default()
        }
    }

    fn note(hub: &ControlHub, device: &str, channel: u8, note: u8, on: bool) {
        hub.push_midi(
            device,
            if on {
                Message::NoteOn {
                    channel,
                    note,
                    velocity: 100,
                }
            } else {
                Message::NoteOff { channel, note }
            },
        );
    }

    #[test]
    fn pads_launch_and_stop_the_stages_clips() {
        let hub = ControlHub::default();
        let mut run = PadGridRun::default();
        run.set(&hub, Some(&grid()));
        let d = deck();
        // Row 0 is the top layer (node 3); its second pad is note 49.
        note(&hub, "My Pads 1", 10, 49, true);
        note(&hub, "My Pads 1", 10, 49, false);
        note(&hub, "My Pads 1", 9, 48, true); // another channel
        note(&hub, "keys", 10, 48, true); // another device
        note(&hub, "my pads", 10, 60, true); // column 1
        note(&hub, "my pads", 10, 64, true); // stop the top layer
        note(&hub, "my pads", 10, 68, true); // stop all
        note(&hub, "my pads", 10, 47, true); // row 1 (node 2), clip 4
        note(&hub, "my pads", 10, 36, true); // row 3: the deck has no fourth layer
        let mut got = Vec::new();
        run.commands(&hub, Some(&d), |c| got.push(c));
        assert_eq!(
            got,
            [
                StageCommand::Press {
                    layer: NodeId(3),
                    slot: 1
                },
                StageCommand::Release {
                    layer: NodeId(3),
                    slot: 1
                },
                StageCommand::Column(0),
                StageCommand::Stop { layer: NodeId(3) },
                StageCommand::StopAll,
                StageCommand::Press {
                    layer: NodeId(2),
                    slot: 3
                },
            ]
        );
        // Drained: nothing twice.
        got.clear();
        run.commands(&hub, Some(&d), |c| got.push(c));
        assert!(got.is_empty());
    }

    #[test]
    fn pads_light_what_plays_and_send_only_changes() {
        let hub = ControlHub::default();
        let mut run = PadGridRun::default();
        run.set(&hub, Some(&grid()));
        run.detach();
        let d = deck();
        let status = |slot: Option<usize>, queued: Option<Option<usize>>| LayerStatus {
            playing: slot,
            from: None,
            queued,
        };
        // The top layer plays slot 0 and has slot 2 queued.
        let top = |l: &Layer| (l.node == NodeId(3)).then(|| status(Some(0), Some(Some(2))));
        run.lights(Some(&d), top);
        let sent = run.out.as_ref().unwrap().sent();
        let velocity = |note: u8| sent.iter().find(|m| m[1] == note).map(|m| (m[0], m[2]));
        assert_eq!(velocity(48), Some((0x99, 127)), "playing");
        assert_eq!(velocity(49), Some((0x99, 0)), "empty");
        assert_eq!(velocity(50), Some((0x99, 64)), "queued");
        assert_eq!(
            velocity(64),
            Some((0x99, 32)),
            "its stop pad: something plays"
        );
        assert_eq!(velocity(60), Some((0x99, 32)), "column 1 has clips");
        assert_eq!(velocity(61), Some((0x99, 0)), "column 2 has none");
        assert_eq!(velocity(68), Some((0x99, 32)), "stop all");
        // Row 2 is the bottom layer (node 1): clips in slots 0 and 3.
        assert_eq!(velocity(40), Some((0x99, 32)), "a clip");
        assert_eq!(velocity(41), Some((0x99, 0)), "no clip");
        assert_eq!(velocity(43), Some((0x99, 32)), "a clip");
        // Row 3: no layer, dark.
        assert_eq!(velocity(36), Some((0x99, 0)));
        // Nothing changed: nothing sent.
        run.lights(Some(&d), top);
        assert!(run.out.as_ref().unwrap().sent().is_empty());
        // The queued launch lands: two pads change.
        run.lights(Some(&d), |l| {
            (l.node == NodeId(3)).then(|| status(Some(2), None))
        });
        let changed = run.out.as_ref().unwrap().sent();
        assert_eq!(changed.len(), 2, "{changed:?}");
    }

    /// Steady frames allocate nothing (rule 2): pads pressed, lights
    /// checked against a connected output.
    #[test]
    fn steady_pad_frames_allocate_nothing() {
        let hub = ControlHub::default();
        let mut run = PadGridRun::default();
        run.set(&hub, Some(&grid()));
        run.detach();
        let d = deck();
        let status = |l: &Layer| {
            (l.node == NodeId(3)).then_some(LayerStatus {
                playing: Some(0),
                from: None,
                queued: None,
            })
        };
        let mut commands = Vec::with_capacity(64);
        let mut allocations = 0;
        for f in 0..60u8 {
            // Arriving notes are the input thread's (it logs them).
            note(&hub, "pads", 10, 48 + f % 4, f % 2 == 0);
            let n = crate::stage::tests::count(|| {
                commands.clear();
                run.commands(&hub, Some(&d), |c| commands.push(c));
                run.lights(Some(&d), status);
            });
            if f >= 5 {
                allocations += n;
            }
        }
        assert_eq!(allocations, 0, "in 55 pad frames");
    }

    /// A note that is two things (a pad, and a column note) is lit once,
    /// as the pad: it does not flicker; and a changed grid turns the old
    /// one's lights off.
    #[test]
    fn a_note_is_lit_once_and_old_lights_go_off() {
        let hub = ControlHub::default();
        let mut run = PadGridRun::default();
        let mut g = grid();
        g.column_notes = vec![48];
        run.set(&hub, Some(&g));
        run.detach();
        let d = deck();
        let top = |l: &Layer| {
            (l.node == NodeId(3)).then_some(LayerStatus {
                playing: Some(0),
                from: None,
                queued: None,
            })
        };
        run.lights(Some(&d), top);
        let first = run.out.as_ref().unwrap().sent();
        assert_eq!(first.iter().filter(|m| m[1] == 48).count(), 1);
        for _ in 0..3 {
            run.lights(Some(&d), top);
            assert!(run.out.as_ref().unwrap().sent().is_empty(), "no flicker");
        }
        // Another layout on the same device: every light it had on goes
        // off (velocity 0 on its channel).
        let lit = first.iter().filter(|m| m[2] > 0).count();
        let mut moved = g.clone();
        moved.first = 80;
        run.set(&hub, Some(&moved));
        let off = run.out.as_ref().unwrap().sent();
        assert_eq!(off.len(), lit, "{off:?}");
        assert!(off.iter().all(|m| m[0] == 0x99 && m[2] == 0));
    }
}
