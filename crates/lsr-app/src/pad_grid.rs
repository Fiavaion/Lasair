//! The Stage's pad grid (FR-S5, PRD A114): a controller's pads laid over
//! the Stage's clips, run in the show. Its notes arrive through the
//! mappings' hub ([`ControlHub::set_pads`]) and become the same
//! [`StageCommand`]s the Stage tab sends, so launch modes, quantise and
//! held flashes behave as with the mouse. The pads are lit from what the
//! layers play, through the device's MIDI output; only changes are sent.
//!
//! Rows are the Stage tab's layers, top first (from `layer_offset`);
//! columns its clips (from `column_offset`). The page buttons move that
//! bank: the page is live state, not saved and not an edit. Nothing here
//! allocates on a frame where no pad was pressed and no light changed.

use lsr_core::graph::NodeId;
use lsr_format::mappings::{PadButton, PadGrid};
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
    /// The velocity last sent for each note, then for each CC ([`light`]).
    sent: Vec<u8>,
    /// This frame's presses and releases (keeps its capacity).
    events: Vec<PadEvent>,
    /// Banks moved from the configured offsets, down and right.
    page: [i32; 2],
    /// See [`Self::paged`].
    paged: Option<PadBank>,
    /// By note, the clip its pad pressed and still holds: what its release
    /// lets go, wherever the bank is by then.
    held: Vec<Option<(NodeId, usize)>>,
    /// The grid changed while pads may be held: their releases may never
    /// be heard, so the next frame lets them go.
    let_go: bool,
}

/// The layers and clips the pads show: first and last, counted from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PadBank {
    pub layers: [usize; 2],
    pub clips: [usize; 2],
}

impl std::fmt::Display for PadBank {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let range = |f: &mut std::fmt::Formatter<'_>, what: &str, [a, b]: [usize; 2]| {
            if a == b {
                write!(f, "{what} {a}")
            } else {
                write!(f, "{what}s {a} to {b}")
            }
        };
        f.write_str("The pads show ")?;
        range(f, "layer", self.layers)?;
        f.write_str(" and ")?;
        range(f, "clip", self.clips)
    }
}

/// One way the bank moves: down the layers, or right along the clips.
#[derive(Debug, Clone, Copy)]
struct Axis {
    /// Where page 0 starts, as configured.
    offset: u16,
    /// What a page moves by.
    size: u8,
    /// How many layers or clips there are.
    count: usize,
}

impl Axis {
    /// The layers and the clips of `g` on a deck of `layers` layers.
    fn both(g: &PadGrid, layers: usize) -> [Self; 2] {
        [
            Self {
                offset: g.layer_offset,
                size: g.rows,
                count: layers,
            },
            Self {
                offset: g.column_offset,
                size: g.columns,
                count: SLOTS,
            },
        ]
    }

    /// The first layer or clip of `page`: never before the first.
    fn start(self, page: i32) -> usize {
        (i32::from(self.offset) + page * i32::from(self.size)).max(0) as usize
    }

    /// Whether there is a bank after (`forward`) or before `page`.
    fn more(self, page: i32, forward: bool) -> bool {
        if forward {
            self.start(page + 1) < self.count
        } else {
            self.start(page) > 0
        }
    }

    /// `page`, or the last one that still holds something (layers may have
    /// been deleted), but not before the configured one.
    fn within(self, mut page: i32) -> i32 {
        while page > 0 && self.start(page) >= self.count {
            page -= 1;
        }
        page
    }

    /// The first and last of `page`, counted from 1.
    fn shown(self, page: i32) -> [usize; 2] {
        let start = self.start(page);
        let end = (start + usize::from(self.size)).min(self.count);
        [start + 1, end.max(start + 1)]
    }
}

/// The page buttons: which axis each moves along, and whether forward.
fn page_buttons(g: &PadGrid) -> [(Option<PadButton>, usize, bool); 4] {
    [
        (g.page_up, 0, false),
        (g.page_down, 0, true),
        (g.page_left, 1, false),
        (g.page_right, 1, true),
    ]
}

/// Where `button`'s light is in [`PadGridRun::sent`].
fn light(button: PadButton) -> usize {
    match button {
        PadButton::Note(n) => usize::from(n),
        PadButton::Cc(n) => 128 + usize::from(n),
    }
}

/// The message that sets the light at `at` ([`light`]) on `channel` (from 0).
fn light_message(at: usize, channel: u8, velocity: u8) -> [u8; 3] {
    let status = if at < 128 { 0x90 } else { 0xB0 };
    [status | channel, (at % 128) as u8, velocity]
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
        self.sent.resize(256, UNSENT);
        self.events.reserve(256);
        self.page = [0; 2];
        self.held.resize(128, None);
        self.let_go = true;
    }

    /// Another project was opened: the bank is the configured one again,
    /// and the pads held belong to the old project's deck.
    pub fn project_opened(&mut self) {
        self.page = [0; 2];
        self.held.fill(None);
    }

    /// The bank the pads show, while it is not the configured one.
    pub fn paged(&self) -> Option<PadBank> {
        self.paged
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
        let release = |(layer, slot)| StageCommand::Release { layer, slot };
        if std::mem::take(&mut self.let_go) {
            for held in self.held.iter_mut().filter_map(Option::take) {
                send(release(held));
            }
        }
        self.paged = None;
        let Some(g) = &self.grid else { return };
        hub.drain_pads(&mut self.events);
        let axes = Axis::both(g, deck.map_or(0, |d| d.layers.len()));
        if deck.is_some() {
            for (page, axis) in self.page.iter_mut().zip(axes) {
                *page = axis.within(*page);
            }
        }
        for e in &self.events {
            let pad = match e.button {
                PadButton::Note(n) => g.pad(n).map(|at| (usize::from(n), at)),
                PadButton::Cc(_) => None,
            };
            if let Some((note, _)) = pad
                && let Some(held) = self.held[note].take()
            {
                send(release(held));
            }
            // Only pads act on release.
            let (Some(deck), true) = (deck, e.pressed) else {
                continue;
            };
            let first_slot = axes[1].start(self.page[1]);
            let layer = |row: usize| row_layer(deck, axes[0].start(self.page[0]) + row);
            let is = |b: &PadButton| *b == e.button;
            if let Some((note, (row, column))) = pad {
                let slot = first_slot + column;
                if let Some(l) = layer(row).filter(|_| slot < SLOTS) {
                    self.held[note] = Some((l.node, slot));
                    send(StageCommand::Press {
                        layer: l.node,
                        slot,
                    });
                }
            } else if let Some(i) = g.column_notes.iter().position(is) {
                let column = first_slot + i;
                if column < SLOTS {
                    send(StageCommand::Column(column));
                }
            } else if let Some(i) = g.stop_notes.iter().position(is) {
                if let Some(l) = layer(i) {
                    send(StageCommand::Stop { layer: l.node });
                }
            } else if g.stop_all.as_ref().is_some_and(is) {
                send(StageCommand::StopAll);
            } else if let Some((_, axis, forward)) = page_buttons(g)
                .into_iter()
                .find(|(b, ..)| b.as_ref().is_some_and(is))
                && axes[axis].more(self.page[axis], forward)
            {
                self.page[axis] += if forward { 1 } else { -1 };
            }
        }
        if deck.is_some() && self.page != [0; 2] {
            self.paged = Some(PadBank {
                layers: axes[0].shown(self.page[0]),
                clips: axes[1].shown(self.page[1]),
            });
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
        // Each button is lit once a frame, by the first thing it is, in the
        // order a press resolves it: pads, then column, stop, stop-all and
        // page buttons. One that is two things does not flicker between them.
        let mut lit = [false; 256];
        let mut send = |button: PadButton, velocity: u8, sent: &mut [u8]| {
            let at = light(button);
            if !std::mem::replace(&mut lit[at], true) && sent[at] != velocity {
                sent[at] = velocity;
                out.send(light_message(at, channel, velocity));
            }
        };
        let axes = Axis::both(g, deck.map_or(0, |d| d.layers.len()));
        let first_layer = axes[0].start(self.page[0]);
        let first_slot = axes[1].start(self.page[1]);
        let current = deck.and_then(Deck::current_column);
        for row in 0..usize::from(g.rows) {
            let layer = deck.and_then(|d| row_layer(d, first_layer + row));
            let st = layer.and_then(&status);
            for column in 0..usize::from(g.columns) {
                let Some(note) = g.note(row, column) else {
                    continue;
                };
                let slot = first_slot + column;
                let v = match (layer, st) {
                    _ if slot >= SLOTS => lights.empty,
                    (Some(_), Some(s)) if s.playing == Some(slot) => lights.playing,
                    (Some(_), Some(s)) if s.queued == Some(Some(slot)) => lights.queued,
                    (Some(l), _) if l.clip(slot).is_some() => lights.clip,
                    _ => lights.empty,
                };
                send(PadButton::Note(note), v, &mut self.sent);
            }
        }
        for (i, &button) in g.column_notes.iter().enumerate() {
            let slot = first_slot + i;
            let any = deck.is_some_and(|d| d.layers.iter().any(|l| l.clip(slot).is_some()));
            let v = if current == Some(slot) {
                lights.playing
            } else if any {
                lights.clip
            } else {
                lights.empty
            };
            send(button, v, &mut self.sent);
        }
        for (row, &button) in g.stop_notes.iter().enumerate() {
            let layer = deck.and_then(|d| row_layer(d, first_layer + row));
            let playing = layer.and_then(&status).is_some_and(|s| s.playing.is_some());
            send(
                button,
                if playing { lights.clip } else { lights.empty },
                &mut self.sent,
            );
        }
        if let Some(button) = g.stop_all {
            send(button, lights.clip, &mut self.sent);
        }
        for (button, axis, forward) in page_buttons(g) {
            if let Some(button) = button {
                let more = deck.is_some() && axes[axis].more(self.page[axis], forward);
                send(
                    button,
                    if more { lights.clip } else { lights.empty },
                    &mut self.sent,
                );
            }
        }
    }

    /// Turns off every light this grid lit.
    fn all_off(&mut self) {
        let (Some(g), Some(out)) = (&self.grid, &self.out) else {
            return;
        };
        let channel = g.channel.unwrap_or(1) - 1;
        for (at, v) in self.sent.iter_mut().enumerate() {
            if *v != UNSENT && *v != 0 {
                out.send(light_message(at, channel, 0));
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
            column_notes: vec![PadButton::Note(60), PadButton::Note(61)],
            stop_notes: vec![PadButton::Note(64)],
            stop_all: Some(PadButton::Note(68)),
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
    /// checked against a connected output, the page moving.
    #[test]
    fn steady_pad_frames_allocate_nothing() {
        let hub = ControlHub::default();
        let mut run = PadGridRun::default();
        run.set(&hub, Some(&paged()));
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
            cc(&hub, 105 - f / 2 % 2, 127 * (f % 2));
            let n = crate::stage::tests::count(|| {
                commands.clear();
                run.commands(&hub, Some(&d), |c| commands.push(c));
            });
            // The test's output keeps what it is sent, so the frame that
            // sends a page's lights is not counted, the next one is.
            run.lights(Some(&d), status);
            let n = n + crate::stage::tests::count(|| run.lights(Some(&d), status));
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
        g.column_notes = vec![PadButton::Note(48)];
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

    /// The deck and grid, with two rows and four clips to a page, and
    /// page buttons on CCs 104 to 107 (up, down, left, right).
    fn paged() -> PadGrid {
        PadGrid {
            rows: 2,
            page_up: Some(PadButton::Cc(104)),
            page_down: Some(PadButton::Cc(105)),
            page_left: Some(PadButton::Cc(106)),
            page_right: Some(PadButton::Cc(107)),
            ..grid()
        }
    }

    fn cc(hub: &ControlHub, controller: u8, value: u8) {
        let message = Message::Control {
            channel: 10,
            controller,
            value,
        };
        hub.push_midi("pads", message);
    }

    /// A page button pressed and let go, and what the frame after it sends.
    fn page(run: &mut PadGridRun, hub: &ControlHub, d: &Deck, controller: u8) {
        cc(hub, controller, 127);
        cc(hub, controller, 0);
        run.commands(hub, Some(d), |c| {
            panic!("a page button sends nothing: {c:?}")
        });
    }

    fn commands(run: &mut PadGridRun, hub: &ControlHub, d: &Deck) -> Vec<StageCommand> {
        let mut got = Vec::new();
        run.commands(hub, Some(d), |c| got.push(c));
        got
    }

    #[test]
    fn page_buttons_move_the_bank_within_the_deck() {
        let hub = ControlHub::default();
        let mut run = PadGridRun::default();
        run.set(&hub, Some(&paged()));
        let d = deck();
        page(&mut run, &hub, &d, 104);
        page(&mut run, &hub, &d, 106);
        assert_eq!(run.paged(), None, "nothing before the first");
        // Three layers in rows of two: the second page is the last.
        for _ in 0..3 {
            page(&mut run, &hub, &d, 105);
        }
        for _ in 0..9 {
            page(&mut run, &hub, &d, 107);
        }
        let bank = run.paged().unwrap();
        assert_eq!((bank.layers, bank.clips), ([3, 3], [13, 16]));
        assert_eq!(bank.to_string(), "The pads show layer 3 and clips 13 to 16");
        // Pads, column and stop buttons all play that bank.
        note(&hub, "pads", 10, 48, true);
        note(&hub, "pads", 10, 60, true);
        note(&hub, "pads", 10, 64, true);
        let layer = NodeId(1);
        assert_eq!(
            commands(&mut run, &hub, &d),
            [
                StageCommand::Press { layer, slot: 12 },
                StageCommand::Column(12),
                StageCommand::Stop { layer },
            ]
        );
        // A layer deleted: back to the last page that holds one.
        let mut fewer = d.clone();
        fewer.layers.pop();
        run.commands(&hub, Some(&fewer), |_| {});
        assert_eq!(run.paged().unwrap().layers, [1, 2]);
        // The same settings again keep the page, others reset it, as does
        // another project.
        run.set(&hub, Some(&paged()));
        run.commands(&hub, Some(&d), |_| {});
        assert!(run.paged().is_some());
        run.project_opened();
        run.commands(&hub, Some(&d), |_| {});
        assert_eq!(run.paged(), None);
        page(&mut run, &hub, &d, 105);
        assert!(run.paged().is_some());
        run.set(&hub, Some(&grid()));
        run.commands(&hub, Some(&d), |_| {});
        assert_eq!(run.paged(), None);
    }

    /// Offsets that are no whole number of pages: paging back stops at the
    /// first layer, and paging on again returns to the configured bank.
    #[test]
    fn paging_back_past_the_offset_stops_at_the_first() {
        let axis = Axis {
            offset: 1,
            size: 2,
            count: 4,
        };
        assert_eq!([-1, 0, 1].map(|p| axis.start(p)), [0, 1, 3]);
        assert!(axis.more(0, false) && !axis.more(-1, false));
        assert!(axis.more(-1, true) && axis.more(0, true) && !axis.more(1, true));
        assert_eq!(axis.shown(1), [4, 4]);
    }

    #[test]
    fn a_cc_button_is_pressed_once_as_it_rises_from_0() {
        let hub = ControlHub::default();
        let mut run = PadGridRun::default();
        let mut g = paged();
        g.stop_all = Some(PadButton::Cc(20));
        run.set(&hub, Some(&g));
        let d = deck();
        cc(&hub, 20, 0);
        assert_eq!(commands(&mut run, &hub, &d), []);
        for value in [1, 90, 127, 3] {
            cc(&hub, 20, value);
        }
        assert_eq!(commands(&mut run, &hub, &d), [StageCommand::StopAll]);
        cc(&hub, 20, 0);
        assert_eq!(commands(&mut run, &hub, &d), []);
        cc(&hub, 20, 127);
        assert_eq!(commands(&mut run, &hub, &d), [StageCommand::StopAll]);
        // The note of that number is another button.
        note(&hub, "pads", 10, 20, true);
        assert_eq!(commands(&mut run, &hub, &d), []);
    }

    /// A held flash does not stick: its pad's release lets go the clip it
    /// pressed after a page change, and changed settings let it go.
    #[test]
    fn a_pad_lets_go_the_clip_it_pressed() {
        let hub = ControlHub::default();
        let mut run = PadGridRun::default();
        run.set(&hub, Some(&paged()));
        let d = deck();
        let (layer, slot) = (NodeId(3), 2);
        let (press, release) = (
            StageCommand::Press { layer, slot },
            StageCommand::Release { layer, slot },
        );
        note(&hub, "pads", 10, 50, true);
        cc(&hub, 105, 127);
        cc(&hub, 107, 127);
        assert_eq!(commands(&mut run, &hub, &d), [press]);
        note(&hub, "pads", 10, 50, false);
        assert_eq!(commands(&mut run, &hub, &d), [release]);

        run.project_opened();
        note(&hub, "pads", 10, 50, true);
        assert_eq!(commands(&mut run, &hub, &d), [press]);
        run.set(&hub, None);
        assert_eq!(commands(&mut run, &hub, &d), [release]);
        assert_eq!(commands(&mut run, &hub, &d), []);
    }

    #[test]
    fn a_page_change_lights_the_new_bank_and_its_buttons() {
        let hub = ControlHub::default();
        let mut run = PadGridRun::default();
        run.set(&hub, Some(&paged()));
        run.detach();
        let d = deck();
        let sent = |run: &mut PadGridRun| {
            run.lights(Some(&d), |_| None);
            run.out.as_ref().unwrap().sent()
        };
        let first = sent(&mut run);
        for (n, v) in [(104, 0), (105, 32), (106, 0), (107, 32)] {
            assert!(first.contains(&[0xB9, n, v]), "cc{n}: {first:?}");
        }
        assert!(first.contains(&[0x99, 48, 32]) && first.contains(&[0x99, 50, 32]));
        assert!(first.contains(&[0x99, 51, 0]));
        // Down: the bottom layer (clips 1 and 4) is the first row now.
        page(&mut run, &hub, &d, 105);
        let mut changed = sent(&mut run);
        changed.sort_unstable();
        assert_eq!(
            changed,
            [
                [0x99, 50, 0],
                [0x99, 51, 32],
                [0xB9, 104, 32],
                [0xB9, 105, 0]
            ]
        );
        assert!(sent(&mut run).is_empty(), "nothing changed");
        // Another grid: the CC lights go off as CCs.
        run.set(&hub, Some(&grid()));
        let off = run.out.as_ref().unwrap().sent();
        assert!(off.contains(&[0xB9, 104, 0]) && off.contains(&[0xB9, 107, 0]));
        assert!(off.iter().all(|m| m[2] == 0));
    }
}
