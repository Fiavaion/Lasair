//! The mappings' running half (PRD A78, FR-S5): the OSC and MIDI inputs,
//! the runtime that turns what arrives into live values each frame, and
//! the OSCQuery server. It runs in the show, so a control keeps moving its
//! parameter whatever the editor does. The Mappings window (`mappings.rs`)
//! sends the project's mappings and a few switches as [`ControlCommand`]s
//! and reads a [`ControlReport`].
//!
//! One thing is shared with the editor instead of reported: the
//! [`ControlHub`] the inputs deliver to. It is the inbox the I/O threads
//! already share; the editor arms a learn on it, collects what was learned
//! (the mappings are its document) and reads the input monitor from it.
//!
//! Nothing listens until it is wanted: the OSC input opens while the
//! project has an OSC mapping, a learn waits, OSCQuery is on, or the user
//! turned **Listen** on; OSCQuery only while it is on. Both listen on every
//! interface unless the user chose "this computer only". Sockets are bound,
//! servers started and stopped on worker threads; the show only polls for
//! the result.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lsr_format::Mappings;
use lsr_format::mappings::{Source, Target};
use lsr_gpu::engine::Engine;
use lsr_io::mapping::{self, ControlHub, MappingRuntime};
use lsr_io::osc::OscListener;
use lsr_io::oscquery::{self, OscQueryServer, ServerOptions};

/// What the Mappings window tells the running half.
pub enum ControlCommand {
    /// The hub the editor made, to receive on from now.
    Hub(ControlHub),
    /// The project's mappings, and its name (which OSCQuery announces).
    /// `fresh`: they belong to another project, so the old one's live
    /// values must not land on nodes that happen to share an ID.
    Mappings {
        doc: Box<Mappings>,
        name: String,
        fresh: bool,
    },
    Settings(ControlSettings),
    /// Start the OSCQuery server again after it failed.
    Retry,
    /// Open the MIDI inputs plugged in since.
    Rescan,
}

/// The switches that are not the project's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ControlSettings {
    /// Receive OSC and answer OSCQuery on this computer only.
    pub local: bool,
    /// Listen for OSC without an OSC mapping (to watch the monitor).
    pub listen: bool,
    /// The Mappings window is shown (MIDI inputs open for its monitor).
    pub window: bool,
    /// `--oscquery`: advertise even if the project does not ask to.
    pub force_oscquery: bool,
}

/// The OSCQuery server, as the window shows it.
#[derive(Debug, Default, PartialEq)]
pub enum QueryStatus {
    #[default]
    Off,
    Starting,
    Failed(String),
    Running {
        local: bool,
        port: u16,
        mdns_error: Option<String>,
    },
}

/// The running half as of the last frame.
#[derive(Debug, Default)]
pub struct ControlReport {
    /// The OSC input: `None` not listening, `Some(None)` opening, then
    /// where it listens or why it cannot.
    pub osc: Option<Option<Result<SocketAddr, String>>>,
    pub query: QueryStatus,
    /// A changed OSCQuery port waits to settle before a server starts on
    /// it: the show needs a frame once it has ([`QUIET`]).
    pub waiting: bool,
    /// Open MIDI inputs and their errors.
    pub midi: Vec<(String, Option<String>)>,
    /// Per mapping that has written: its target and the output it last
    /// wrote ([`MappingRuntime::written`]). Saving stores these.
    pub written: Vec<(Target, f64)>,
    /// The pad grid's lights output, for the window to say where they go
    /// or why not; with the number of the grid it belongs to.
    pub pad_lights: (u64, Option<lsr_io::midi::OutHandle>),
    /// The bank the pad grid shows, while its page buttons have moved it.
    pub pad_bank: Option<crate::pad_grid::PadBank>,
}

/// Where a socket listens: the port, and whether on this computer only.
type Bind = (u16, bool);

fn socket_addr((port, local): Bind) -> SocketAddr {
    let ip = if local {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    SocketAddr::from((ip, port))
}

/// The OSC input.
struct Listening {
    at: Bind,
    listener: OscListener,
    /// What [`OscListener::bound`] said, once it said it.
    bound: Option<Result<SocketAddr, String>>,
}

/// How long a changed OSCQuery port must hold before the server starts on
/// it: dragging the port value starts one server, not one per value.
pub const QUIET: Duration = Duration::from_millis(300);

/// Starts an OSCQuery server (blocking: binds and announces).
type StartServer = fn(ServerOptions) -> std::io::Result<OscQueryServer>;

/// The OSCQuery server.
struct Query {
    at: Bind,
    state: QueryState,
    /// Set when this server is no longer wanted: a start still waiting
    /// for the port then does nothing (no bind, no announce).
    abandoned: Arc<AtomicBool>,
}

enum QueryState {
    /// A worker thread is binding and announcing.
    Starting(
        Receiver<std::io::Result<OscQueryServer>>,
        Option<JoinHandle<()>>,
    ),
    Running(OscQueryServer),
    Failed(String),
}

impl Drop for Query {
    /// Waits for a start in progress, so the port is free once this is
    /// gone (dropped on a worker thread, see [`retire`]).
    fn drop(&mut self) {
        self.abandoned.store(true, Ordering::Relaxed);
        if let QueryState::Starting(_, starter) = &mut self.state
            && let Some(t) = starter.take()
        {
            let _ = t.join();
        }
    }
}

/// Drops `old` on a worker thread (stopping a listener or server waits for
/// its threads) after the ones retired before it; `slot` keeps the handle,
/// so the next start on the port can wait until it is free. If no thread
/// can be started, `old` is leaked rather than stopped on this (the
/// show's) thread.
fn retire<T: Send + 'static>(old: T, slot: &mut Option<JoinHandle<()>>) {
    let previous = slot.take();
    let old = Arc::new(Mutex::new(Some(old)));
    let o = Arc::clone(&old);
    match std::thread::Builder::new()
        .name("lsr-mappings-stop".into())
        .spawn(move || {
            if let Some(t) = previous {
                let _ = t.join();
            }
            drop(o.lock().unwrap_or_else(|e| e.into_inner()).take());
        }) {
        Ok(t) => *slot = Some(t),
        Err(e) => {
            log::warn!("mappings: cannot start a thread to stop a listener ({e}); left running");
            std::mem::forget(old);
        }
    }
}

/// See the module docs.
pub struct ControlRun {
    rt: MappingRuntime,
    /// The project's mappings and name, as last sent.
    maps: Mappings,
    name: String,
    settings: ControlSettings,
    /// The OSC input, while something wants it.
    osc: Option<Listening>,
    /// The OSCQuery server, while it is on.
    query: Option<Query>,
    /// Threads stopping a replaced OSC input or OSCQuery server.
    osc_retiring: Option<JoinHandle<()>>,
    query_retiring: Option<JoinHandle<()>>,
    /// The OSCQuery port and "this computer only" last asked for, and
    /// since when (see [`QUIET`]).
    query_at: Option<(Bind, Instant)>,
    /// Starts OSCQuery servers ([`OscQueryServer::start`]; tests count).
    start_server: StartServer,
    /// Network structure the routes were built for.
    fingerprint: Option<u64>,
    midi_open: bool,
    /// See [`ControlReport::waiting`].
    waiting: bool,
    /// The Stage's pad grid (PRD A114).
    pads: crate::pad_grid::PadGridRun,
}

impl std::fmt::Debug for ControlRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlRun").finish_non_exhaustive()
    }
}

impl Default for ControlRun {
    fn default() -> Self {
        Self {
            rt: MappingRuntime::new(),
            maps: Mappings::default(),
            name: String::new(),
            settings: ControlSettings::default(),
            osc: None,
            query: None,
            osc_retiring: None,
            query_retiring: None,
            query_at: None,
            start_server: OscQueryServer::start,
            fingerprint: None,
            midi_open: false,
            waiting: false,
            pads: crate::pad_grid::PadGridRun::default(),
        }
    }
}

impl ControlRun {
    /// Carries out one command.
    pub fn run(&mut self, engine: &mut Engine, command: ControlCommand) {
        match command {
            ControlCommand::Hub(hub) => {
                // Inputs opened on the old hub would deliver to nobody.
                if self.osc.is_some() {
                    retire(self.osc.take(), &mut self.osc_retiring);
                }
                self.rt = MappingRuntime::with_hub(hub);
                self.midi_open = false;
                self.fingerprint = None;
                // The pad grid listens on the new hub.
                self.pads = crate::pad_grid::PadGridRun::default();
                self.pads.set(self.rt.hub(), self.maps.pad_grid.as_ref());
            }
            ControlCommand::Mappings { doc, name, fresh } => {
                if fresh {
                    engine.clear_live();
                    self.rt.forget_written();
                    self.fingerprint = None;
                    self.pads.project_opened();
                }
                self.maps = *doc;
                self.name = name;
                self.pads.set(self.rt.hub(), self.maps.pad_grid.as_ref());
            }
            ControlCommand::Settings(settings) => self.settings = settings,
            ControlCommand::Retry => {
                // A failed server holds no socket: started again next frame.
                if matches!(
                    self.query.as_ref().map(|q| &q.state),
                    Some(QueryState::Failed(_))
                ) {
                    self.query = None;
                }
            }
            ControlCommand::Rescan => {
                self.rt.open_midi();
                self.midi_open = true;
            }
        }
    }

    /// The pad grid's presses since the last frame, as Stage commands for
    /// `deck` ([`crate::pad_grid::PadGridRun::commands`]).
    pub fn pad_commands(
        &mut self,
        deck: Option<&lsr_stage::Deck>,
        send: impl FnMut(crate::stage_run::StageCommand),
    ) {
        self.pads.commands(self.rt.hub(), deck, send);
    }

    /// Lights the pad grid ([`crate::pad_grid::PadGridRun::lights`]).
    pub fn pad_lights(
        &mut self,
        deck: Option<&lsr_stage::Deck>,
        status: impl Fn(&lsr_stage::Layer) -> Option<lsr_stage::LayerStatus>,
    ) {
        self.pads.lights(deck, status);
    }

    /// A cue took `param` of `node`: see [`MappingRuntime::let_go`].
    pub fn let_go(&mut self, node: lsr_core::graph::NodeId, param: &str) {
        self.rt.let_go(node, param);
    }

    /// Once per frame, before the cook: I/O to match the project,
    /// OSCQuery, and the latest mapped values as live values.
    pub fn frame(&mut self, engine: &mut Engine) {
        self.osc_input();
        self.midi();
        self.waiting = self.oscquery_server();
        self.publish(engine);
        self.apply(engine);
    }

    /// The latest mapped values as live values. A parameter no mapping
    /// drives any more (deleted or retargeted) gets its live value cleared,
    /// unless another writer has set it since.
    fn apply(&mut self, engine: &mut Engine) {
        self.rt.update(
            &self.maps,
            |n, p| {
                mapping::resolve(
                    engine.network(),
                    engine.registry(),
                    n,
                    p,
                    engine.live_values().get(n, p),
                )
            },
            |n, p, i| engine.driven_component(n, p, i),
        );
        for (n, p, v) in self.rt.released() {
            engine.clear_live_if(n, p, v);
        }
        for (n, p, v) in self.rt.writes() {
            engine.set_live(n, p, Some(v));
        }
    }

    /// Opens, moves or closes the OSC input: open while the project has an
    /// OSC mapping, a learn waits, OSCQuery is on (its addresses arrive
    /// there) or Listen is on. The socket is bound on the listener's
    /// thread; a failure shows until the port or "this computer only"
    /// changes. Allocates nothing on a frame where nothing changes.
    fn osc_input(&mut self) {
        let wanted = self.settings.listen
            || self.oscquery_on()
            || self.rt.hub().learning()
            || self
                .maps
                .mappings
                .iter()
                .any(|m| matches!(m.source, Source::Osc { .. }));
        let at = (self.maps.osc.port, self.settings.local);
        if self.osc.as_ref().is_some_and(|l| !wanted || l.at != at) {
            retire(self.osc.take(), &mut self.osc_retiring);
        }
        if wanted && self.osc.is_none() {
            let hub = self.rt.hub().clone();
            let wait = self.osc_retiring.take();
            let addr = socket_addr(at);
            let listener = OscListener::with_binder(
                move || {
                    // The input this one replaces lets go of the port first.
                    if let Some(t) = wait {
                        let _ = t.join();
                    }
                    UdpSocket::bind(addr)
                },
                move |address, args| hub.push_osc(address, args),
            );
            self.osc = Some(Listening {
                at,
                listener,
                bound: None,
            });
        }
        if let Some(l) = &mut self.osc
            && l.bound.is_none()
        {
            l.bound = l.listener.bound();
            if let Some(Err(e)) = &l.bound {
                log::warn!("OSC port {}: {e}", at.0);
            }
        }
    }

    /// Opens the MIDI inputs the project needs.
    fn midi(&mut self) {
        // MIDI inputs open once something needs them and stay open; on
        // Windows they are exclusive, so not before (docs/mappings.md).
        let wants_midi = self.settings.window
            || self.rt.hub().learning()
            || self.rt.hub().pad_armed()
            || self.pads.active()
            || self
                .maps
                .mappings
                .iter()
                .any(|m| matches!(m.source, Source::Midi { .. }));
        if wants_midi && !self.midi_open {
            self.rt.open_midi();
            self.midi_open = true;
        }
    }

    fn oscquery_on(&self) -> bool {
        self.maps.osc.oscquery || self.settings.force_oscquery
    }

    /// Starts, moves or stops the OSCQuery server, on worker threads. On
    /// this computer only it is not announced over mDNS (nothing on the
    /// network could reach it). A failure shows until the port or "this
    /// computer only" changes, or [`ControlCommand::Retry`]. A changed
    /// port starts a server once it has held for [`QUIET`] (the first one
    /// starts at once); returns whether a start is waiting for that.
    fn oscquery_server(&mut self) -> bool {
        let wanted = self.oscquery_on();
        let local = self.settings.local;
        let at = (self.maps.osc.oscquery_port, local);
        let now = Instant::now();
        match self.query_at {
            Some((a, _)) if a == at => {}
            Some(_) => self.query_at = Some((at, now)),
            None => self.query_at = Some((at, now.checked_sub(QUIET).unwrap_or(now))),
        }
        let settled = self
            .query_at
            .is_some_and(|(_, since)| now.duration_since(since) >= QUIET);
        if self.query.as_ref().is_some_and(|q| !wanted || q.at != at) {
            let old = self.query.take();
            if let Some(q) = &old {
                q.abandoned.store(true, Ordering::Relaxed);
            }
            retire(old, &mut self.query_retiring);
            self.rt.set_routes(Vec::new());
            self.fingerprint = None;
        }
        if wanted && self.query.is_none() && !settled {
            return true;
        }
        if wanted && self.query.is_none() {
            let name = &self.name;
            let opts = ServerOptions {
                name: if name.is_empty() { "Lasair" } else { name }.to_owned(),
                http_port: at.0,
                osc_port: self.maps.osc.port,
                loopback: local,
                mdns: !local,
            };
            let (tx, rx) = std::sync::mpsc::channel();
            let wait = self.query_retiring.take();
            let abandoned = Arc::new(AtomicBool::new(false));
            let (gone, start) = (Arc::clone(&abandoned), self.start_server);
            let spawned = std::thread::Builder::new()
                .name("lsr-oscquery-start".into())
                .spawn(move || {
                    if let Some(t) = wait {
                        let _ = t.join();
                    }
                    if gone.load(Ordering::Relaxed) {
                        return;
                    }
                    // Nobody waiting any more: the server is dropped here.
                    let _ = tx.send(start(opts));
                });
            let state = match spawned {
                Ok(t) => QueryState::Starting(rx, Some(t)),
                Err(e) => QueryState::Failed(format!("OSCQuery: cannot start a thread: {e}")),
            };
            self.query = Some(Query {
                at,
                state,
                abandoned,
            });
        }
        if let Some(q) = &mut self.query
            && let QueryState::Starting(rx, _) = &q.state
        {
            let next = match rx.try_recv() {
                Err(TryRecvError::Empty) => None,
                Ok(Ok(s)) => {
                    s.set_waker(self.rt.hub().waker());
                    self.fingerprint = None;
                    Some(QueryState::Running(s))
                }
                Ok(Err(e)) => Some(QueryState::Failed(format!("OSCQuery port {}: {e}", q.at.0))),
                Err(TryRecvError::Disconnected) => {
                    Some(QueryState::Failed("OSCQuery: the start failed".into()))
                }
            };
            if let Some(next) = next {
                if let QueryState::Failed(e) = &next {
                    log::warn!("{e}");
                }
                q.state = next;
            }
        }
        false
    }

    /// Publishes the parameters to OSCQuery when the network changed or a
    /// request asks, and the routes OSC to them takes.
    fn publish(&mut self, engine: &Engine) {
        let Some(Query {
            state: QueryState::Running(server),
            ..
        }) = &self.query
        else {
            return;
        };
        let fp = oscquery::fingerprint(engine.network());
        let changed = self.fingerprint != Some(fp);
        if changed || server.wants_values() {
            let list = oscquery::advertise(engine.network(), engine.registry(), |n, p| {
                engine.live_values().get(n, p)
            });
            if changed {
                self.rt.set_routes(oscquery::routes(&list));
                self.fingerprint = Some(fp);
            }
            server.publish(list);
        }
    }

    /// Refills `out` in place: text is copied only when it changed, so a
    /// steady show allocates nothing for it.
    pub fn report(&self, out: &mut ControlReport) {
        if out.pad_lights.0 != self.pads.serial() {
            out.pad_lights = self.pads.output();
        }
        out.pad_bank = self.pads.paged();
        let osc = self.osc.as_ref().map(|l| &l.bound);
        if out.osc.as_ref() != osc {
            out.osc = osc.cloned();
        }
        let same = match (self.query.as_ref().map(|q| (q.at.1, &q.state)), &out.query) {
            (None, QueryStatus::Off) => true,
            (Some((_, QueryState::Starting(..))), QueryStatus::Starting) => true,
            (Some((_, QueryState::Failed(e))), QueryStatus::Failed(shown)) => e == shown,
            (
                Some((local, QueryState::Running(s))),
                QueryStatus::Running {
                    local: shown_local,
                    port,
                    mdns_error,
                },
            ) => {
                local == *shown_local
                    && s.port() == *port
                    && s.mdns_error() == mdns_error.as_deref()
            }
            _ => false,
        };
        if !same {
            out.query = match self.query.as_ref().map(|q| (q.at.1, &q.state)) {
                None => QueryStatus::Off,
                Some((_, QueryState::Starting(..))) => QueryStatus::Starting,
                Some((_, QueryState::Failed(e))) => QueryStatus::Failed(e.clone()),
                Some((local, QueryState::Running(s))) => QueryStatus::Running {
                    local,
                    port: s.port(),
                    mdns_error: s.mdns_error().map(str::to_owned),
                },
            };
        }
        out.waiting = self.waiting;
        let mut n = 0;
        self.rt.each_midi_input(|name, error| {
            match out.midi.get_mut(n) {
                Some((shown, shown_error)) => {
                    if shown.as_str() != name {
                        name.clone_into(shown);
                    }
                    if shown_error.as_deref() != error {
                        *shown_error = error.map(str::to_owned);
                    }
                }
                None => out.midi.push((name.to_owned(), error.map(str::to_owned))),
            }
            n += 1;
        });
        out.midi.truncate(n);
        let mut n = 0;
        for (target, y) in self.rt.written() {
            match out.written.get_mut(n) {
                Some((shown, value)) => {
                    if *shown != *target {
                        shown.clone_from(target);
                    }
                    *value = y;
                }
                None => out.written.push((target.clone(), y)),
            }
            n += 1;
        }
        out.written.truncate(n);
    }
}

#[cfg(test)]
mod tests {
    use lsr_core::graph::NodeId;
    use lsr_format::mappings::MidiControl;

    use super::*;

    fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if cond() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }

    /// The running half with these mappings, on this computer only.
    fn local(maps: &Mappings) -> ControlRun {
        ControlRun {
            maps: maps.clone(),
            name: "t".into(),
            settings: ControlSettings {
                local: true,
                ..ControlSettings::default()
            },
            ..ControlRun::default()
        }
    }

    /// CLAUDE.md rule 2: a control moving every frame, and the running
    /// half and its report allocate nothing after warm-up. On a number
    /// parameter: the runtime builds a new list for each value it writes
    /// to a vector or colour (`lsr_io::mapping::live_value`), one
    /// allocation per moved control per frame, which is older than this
    /// module and still to fix.
    #[test]
    fn steady_control_frames_allocate_nothing() {
        use lsr_core::graph::{Edit, Node};
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let id = e.alloc_id();
        let node = Node::new(id, "img.mixer", "deck");
        e.edit("add", [Edit::AddNode { node }]).unwrap();
        let mut maps = Mappings::default();
        maps.add(
            Source::Osc {
                address: "/red".into(),
                arg: 0,
            },
            Target {
                node: id,
                param: "master".into(),
                component: None,
            },
            [0.0, 1.0],
        );
        maps.osc.port = 0;
        // A runner of its own on the session's engine: the cook that
        // follows it in a show frame is not what is measured.
        let hub = ControlHub::default();
        let mut c = local(&maps);
        c.run(e.engine_mut(), ControlCommand::Hub(hub.clone()));
        let mut report = ControlReport::default();
        // The OSC port opens on its own thread, which a busy computer may
        // run late: part of the warm-up, so wait for it before counting.
        assert!(
            wait_for(|| {
                c.frame(e.engine_mut());
                c.report(&mut report);
                matches!(report.osc, Some(Some(_)))
            }),
            "the OSC port opens"
        );
        let mut allocations = 0;
        for f in 0..150 {
            // Pushing logs a line for the monitor, which allocates: that
            // happens on an input's thread, not in the frame.
            hub.push_osc("/red", &[f64::from(f) / 150.0]);
            let n = crate::stage::tests::count(|| {
                c.frame(e.engine_mut());
                c.report(&mut report);
            });
            if f >= 30 {
                allocations += n;
            }
        }
        assert_eq!(allocations, 0, "in 120 frames of the running mappings");
        assert_eq!(report.written.len(), 1, "the mapping writes");
        assert!(matches!(report.osc, Some(Some(Ok(_)))), "{:?}", report.osc);
        let live = e.engine_mut().live_values().get(id, "master").cloned();
        assert_eq!(live, Some(serde_json::json!(149.0 / 150.0)));
    }

    /// The Mappings window open, a MIDI mapping, OSCQuery off, Listen off:
    /// no OSC socket and no OSCQuery server.
    #[test]
    fn nothing_listens_without_an_osc_mapping() {
        let mut maps = Mappings::default();
        maps.add(
            Source::Midi {
                control: MidiControl::Cc(7),
                channel: None,
                device: String::new(),
            },
            Target {
                node: NodeId(1),
                param: "gain".into(),
                component: None,
            },
            [0.0, 127.0],
        );
        let mut c = local(&maps);
        c.settings.window = true;
        c.osc_input();
        c.oscquery_server();
        assert!(c.osc.is_none(), "no OSC socket");
        assert!(c.query.is_none(), "no OSCQuery server");
        let mut report = ControlReport::default();
        c.report(&mut report);
        assert_eq!(report.osc, None);
        assert_eq!(report.query, QueryStatus::Off);
        // Listen turns it on, and off again.
        c.settings.listen = true;
        c.osc_input();
        assert!(c.osc.is_some());
        c.settings.listen = false;
        c.osc_input();
        assert!(c.osc.is_none());
    }

    /// OSCQuery servers started through [`counting_start`].
    static STARTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// Counts, then starts on a free loopback port without mDNS.
    fn counting_start(opts: ServerOptions) -> std::io::Result<OscQueryServer> {
        STARTS.fetch_add(1, Ordering::SeqCst);
        OscQueryServer::start(ServerOptions {
            http_port: 0,
            loopback: true,
            mdns: false,
            ..opts
        })
    }

    fn running(c: &ControlRun) -> bool {
        matches!(
            c.query.as_ref().map(|q| &q.state),
            Some(QueryState::Running(_))
        )
    }

    /// Dragging the OSCQuery port through 50 values starts one server once
    /// it settles, not one per value; a start abandoned while it waits for
    /// the port never starts (so never binds or announces).
    #[test]
    fn a_port_drag_starts_one_oscquery_server() {
        let mut maps = Mappings::default();
        maps.osc.oscquery = true;
        maps.osc.oscquery_port = 40_000;
        let mut c = local(&maps);
        c.start_server = counting_start;
        assert!(!c.oscquery_server(), "the first start does not wait");
        assert!(wait_for(|| {
            c.oscquery_server();
            running(&c)
        }));
        assert_eq!(STARTS.load(Ordering::SeqCst), 1);
        let mut report = ControlReport::default();
        c.report(&mut report);
        assert!(
            matches!(report.query, QueryStatus::Running { local: true, .. }),
            "{:?}",
            report.query
        );

        for p in 1..=50 {
            c.maps.osc.oscquery_port = 40_000 + p;
            assert!(c.oscquery_server(), "waits for the port to settle");
        }
        assert!(c.query.is_none(), "the old server is stopped at once");
        assert_eq!(STARTS.load(Ordering::SeqCst), 1, "nothing started mid-drag");

        // A start that is still waiting for the port when the port changes
        // again is abandoned. (A slow stop holds the port meanwhile.)
        let before = c.query_retiring.take();
        c.query_retiring = Some(std::thread::spawn(move || {
            if let Some(t) = before {
                let _ = t.join();
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }));
        std::thread::sleep(QUIET + std::time::Duration::from_millis(50));
        assert!(!c.oscquery_server());
        assert!(matches!(
            c.query.as_ref().map(|q| &q.state),
            Some(QueryState::Starting(..))
        ));
        c.report(&mut report);
        assert_eq!(report.query, QueryStatus::Starting);
        c.maps.osc.oscquery_port = 41_000;
        assert!(c.oscquery_server());
        assert!(wait_for(|| {
            c.oscquery_server();
            running(&c)
        }));
        assert_eq!(
            STARTS.load(Ordering::SeqCst),
            2,
            "one start after the drag; the abandoned one never ran"
        );
    }

    /// A project that has an OSC mapping receives OSC once opened, on
    /// 127.0.0.1 with "this computer only"; the bind happens on another
    /// thread, and polling it again changes nothing.
    #[test]
    fn a_project_with_an_osc_mapping_receives_after_opening() {
        let mut maps = Mappings::default();
        maps.add(
            Source::Osc {
                address: "/red".into(),
                arg: 0,
            },
            Target {
                node: NodeId(1),
                param: "colour".into(),
                component: Some(0),
            },
            [0.0, 1.0],
        );
        maps.osc.port = 0;
        let mut c = local(&maps);
        c.osc_input();
        assert!(
            wait_for(|| {
                c.osc_input();
                c.osc.as_ref().is_some_and(|l| l.bound.is_some())
            }),
            "binds"
        );
        let mut report = ControlReport::default();
        c.report(&mut report);
        let addr = report.osc.clone().unwrap().unwrap().unwrap();
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST, "this computer only");
        // `/red ,f 0.5`: padded strings, then a big-endian float.
        let mut msg = b"/red\0\0\0\0,f\0\0".to_vec();
        msg.extend_from_slice(&0.5f32.to_be_bytes());
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        sock.send_to(&msg, addr).unwrap();
        assert!(
            wait_for(|| c.rt.hub().received() == 1),
            "the message arrives"
        );
        assert!(
            c.rt.monitor()
                .iter()
                .any(|e| e.text.starts_with("OSC /red")),
            "{:?}",
            c.rt.monitor().iter().map(|e| &e.text).collect::<Vec<_>>()
        );
    }
}
