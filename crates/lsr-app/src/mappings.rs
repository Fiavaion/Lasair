//! MIDI/OSC mappings in the app (FR-S5, docs/mappings.md): the runtime
//! applied each frame, learn from the Parameters panel, the Mappings
//! window (list, edit, delete, live input monitor) and OSCQuery.
//!
//! The project's mappings live in `ProjectState::meta.mappings` (saved as
//! `mappings.toml`); this module holds what runs: the I/O, learn state and
//! the window. Mapped values are live values (A54): not edits, not saved.
//! Saving stores what each mapping last wrote as its parameter's value
//! ([`Control::stored_values`]), so a show reopens where it was left.
//! Learning, editing and deleting a mapping are undo steps
//! ([`MetaHistory`]); a drag or typing in one field is one step.
//!
//! Nothing listens until it is wanted: the OSC input opens while the
//! project has an OSC mapping, a learn waits, OSCQuery is on, or the user
//! turned **Listen** on; OSCQuery only while it is on. Both listen on every
//! interface unless the user chose "this computer only"
//! ([`UiSettings::osc_local`]). Sockets are bound, servers started and
//! stopped on worker threads; the UI thread only polls for the result.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::session::Session;
use egui::{RichText, Ui};
use lsr_core::graph::{Edit, NodeId, Param};
use lsr_core::registry::ParamSchema;
use lsr_format::Mappings;
use lsr_format::mappings::{Curve, Mode, Source, Target};
use lsr_io::mapping::{self, MappingRuntime, Waker};
use lsr_io::osc::OscListener;
use lsr_io::oscquery::{self, OscQueryServer, ServerOptions};

use crate::meta_undo::{Gesture, MetaHistory};
use crate::settings::UiSettings;

/// A change made in the Mappings window: its undo label and gesture.
type Change = (&'static str, Option<Gesture>);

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
const QUIET: Duration = Duration::from_millis(300);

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
/// can be started, `old` is leaked rather than stopped on this (the UI)
/// thread.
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

/// What runs for the open project's mappings.
pub struct Control {
    rt: MappingRuntime,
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
    /// `ProjectState::opened` last seen.
    opened: Option<u64>,
    midi_open: bool,
    /// `--oscquery`: advertise even if the project does not ask to.
    force_oscquery: bool,
    /// Listen for OSC without an OSC mapping (to watch the monitor); for
    /// this session only.
    pub listen: bool,
    /// The Mappings window is shown.
    pub open: bool,
    /// Asks egui for a frame (set on the first frame).
    waker: Option<Waker>,
}

impl std::fmt::Debug for Control {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Control").finish_non_exhaustive()
    }
}

impl Control {
    pub fn new(force_oscquery: bool) -> Self {
        Self {
            rt: MappingRuntime::new(),
            osc: None,
            query: None,
            osc_retiring: None,
            query_retiring: None,
            query_at: None,
            start_server: OscQueryServer::start,
            fingerprint: None,
            opened: None,
            midi_open: false,
            force_oscquery,
            listen: false,
            open: false,
            waker: None,
        }
    }

    /// Once per frame, before the cook: I/O to match the project (on this
    /// computer only when `local`), learn (an undo step in `history`),
    /// OSCQuery, and the latest mapped values as live values.
    #[allow(clippy::too_many_arguments)]
    pub fn frame(
        &mut self,
        ctx: &egui::Context,
        engine: &mut Session,
        maps: &mut Mappings,
        name: &str,
        opened: u64,
        history: &mut MetaHistory,
        local: bool,
    ) {
        if self.waker.is_none() {
            let c = ctx.clone();
            let waker = Waker(std::sync::Arc::new(move || c.request_repaint()));
            self.rt.hub().set_waker(Some(waker.clone()));
            self.waker = Some(waker);
        }
        if self.opened != Some(opened) {
            // Another project: the old one's live values must not land on
            // nodes that happen to share an ID.
            self.opened = Some(opened);
            engine.clear_live();
            self.rt.forget_written();
            self.rt.cancel_learn();
            self.fingerprint = None;
        }
        history.follow(opened, maps);
        self.osc_input(maps, local);
        self.midi(maps);
        if self.oscquery_server(maps, name, local) {
            // A changed port waits to settle: come back when it has.
            ctx.request_repaint_after(QUIET);
        }
        self.publish(engine);
        if self
            .rt
            .learn_into(maps, |t| {
                param_schema(engine, t.node, &t.param).map(|p| p.kind)
            })
            .is_some()
        {
            history.mappings_changed("Learn mapping", None, maps);
            self.open = true;
        }
        self.apply(engine, maps);
    }

    /// The latest mapped values as live values. A parameter no mapping
    /// drives any more (deleted or retargeted) gets its live value cleared,
    /// unless another writer has set it since.
    fn apply(&mut self, engine: &mut Session, maps: &Mappings) {
        self.rt.update(
            maps,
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

    /// Edits storing what each mapping last wrote as its parameter's value
    /// (only the components mappings drive), for saving: a show reopens
    /// where the controls left it. Bindings and expressions stay;
    /// parameters no mapping has written, and live values from the
    /// timeline or OSCQuery, are left alone.
    pub fn stored_values(&self, engine: &Session) -> Vec<Edit> {
        store_edits(engine, self.rt.written())
    }

    /// Opens, moves or closes the OSC input: open while the project has an
    /// OSC mapping, a learn waits, OSCQuery is on (its addresses arrive
    /// there) or [`Self::listen`] is on. The socket is bound on the
    /// listener's thread; a failure shows until the port or `local`
    /// changes. Allocates nothing on a frame where nothing changes.
    fn osc_input(&mut self, maps: &Mappings, local: bool) {
        let wanted = self.listen
            || self.oscquery_on(maps)
            || self.rt.armed().is_some()
            || maps
                .mappings
                .iter()
                .any(|m| matches!(m.source, Source::Osc { .. }));
        let at = (maps.osc.port, local);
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
    fn midi(&mut self, maps: &Mappings) {
        // MIDI inputs open once something needs them and stay open; on
        // Windows they are exclusive, so not before (docs/mappings.md).
        let wants_midi = self.open
            || self.rt.armed().is_some()
            || maps
                .mappings
                .iter()
                .any(|m| matches!(m.source, Source::Midi { .. }));
        if wants_midi && !self.midi_open {
            self.rt.open_midi();
            self.midi_open = true;
        }
    }

    fn oscquery_on(&self, maps: &Mappings) -> bool {
        maps.osc.oscquery || self.force_oscquery
    }

    /// Starts, moves or stops the OSCQuery server, on worker threads. On
    /// this computer only it is not announced over mDNS (nothing on the
    /// network could reach it). A failure shows until the port or `local`
    /// changes, or **retry**. A changed port starts a server once it has
    /// held for [`QUIET`] (the first one starts at once); returns whether
    /// a start is waiting for that.
    fn oscquery_server(&mut self, maps: &Mappings, name: &str, local: bool) -> bool {
        let wanted = self.oscquery_on(maps);
        let at = (maps.osc.oscquery_port, local);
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
            let opts = ServerOptions {
                name: if name.is_empty() { "Lasair" } else { name }.to_owned(),
                http_port: at.0,
                osc_port: maps.osc.port,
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
                    s.set_waker(self.waker.clone());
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
    fn publish(&mut self, engine: &Session) {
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

    /// The parameter waiting for a control, if any.
    fn armed(&self) -> Option<Target> {
        self.rt.armed()
    }

    /// Adds learn to a parameter's label (right-click) and marks mapped
    /// and armed parameters. Called by the Parameters panel.
    pub fn param_label(&mut self, label: &egui::Response, node: NodeId, p: &ParamSchema) {
        if !mapping::mappable(&p.kind) {
            return;
        }
        let armed = self.armed().filter(|t| t.node == node && t.param == p.name);
        let mapped: Vec<String> = self
            .rt
            .targets()
            .filter(|t| t.node == node && t.param == p.name)
            .map(|t| match t.component {
                Some(c) => format!("component {c}"),
                None => "mapped".to_owned(),
            })
            .collect();
        let ui_painter = label.ctx.layer_painter(label.layer_id);
        if armed.is_some() || !mapped.is_empty() {
            let theme =
                crate::theme::Theme::for_dark_mode(label.ctx.global_style().visuals.dark_mode);
            let colour = if armed.is_some() {
                theme.views.learn_active
            } else {
                theme.views.learn_mapped
            };
            ui_painter.circle_filled(label.rect.left_center() - egui::vec2(5.0, 0.0), 2.5, colour);
        }
        let n = mapping::components(&p.kind);
        let label = if armed.is_some() {
            label
                .clone()
                .on_hover_text("Waiting for a MIDI or OSC control… (right-click to cancel)")
        } else if !mapped.is_empty() {
            label
                .clone()
                .on_hover_text(format!("MIDI/OSC: {}", mapped.join(", ")))
        } else {
            label.clone()
        };
        label.context_menu(|ui| {
            if armed.is_some() {
                if ui.button("Cancel learn").clicked() {
                    self.rt.cancel_learn();
                    ui.close();
                }
                return;
            }
            let arm = |ui: &mut Ui, text: String, component: Option<usize>| {
                if ui
                    .button(text)
                    .on_hover_text("Move a MIDI control or send OSC to map it here")
                    .clicked()
                {
                    self.rt.arm(Target {
                        node,
                        param: p.name.clone(),
                        component,
                    });
                    ui.close();
                }
            };
            if n == 0 {
                arm(ui, "Learn MIDI/OSC".to_owned(), None);
            } else {
                const NAMES: [&str; 4] = ["x / red", "y / green", "z / blue", "w / alpha"];
                for (c, name) in NAMES.iter().enumerate().take(n) {
                    arm(ui, format!("Learn {name}"), Some(c));
                }
                arm(ui, "Learn all components".to_owned(), None);
            }
            if ui.button("Mappings…").clicked() {
                self.open = true;
                ui.close();
            }
        });
    }

    /// The Mappings window: settings, the list (edit, delete) and the
    /// live input monitor. Each change to the project's settings is an
    /// undo step in `history`; "this computer only" is the user's
    /// (`settings`), saved there.
    pub fn window(
        &mut self,
        ctx: &egui::Context,
        engine: Option<&Session>,
        maps: &mut Mappings,
        history: &mut MetaHistory,
        settings: &mut UiSettings,
    ) {
        let mut open = self.open;
        let mut change = None;
        egui::Window::new("Mappings")
            .open(&mut open)
            .default_size([620.0, 480.0])
            .show(ctx, |ui| {
                change = self.window_ui(ui, engine, maps, settings)
            });
        if let Some((label, gesture)) = change {
            history.mappings_changed(label, gesture, maps);
        }
        self.open = open;
        if open {
            // The monitor updates as messages arrive.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    /// The window's contents; returns the change made this frame.
    fn window_ui(
        &mut self,
        ui: &mut Ui,
        engine: Option<&Session>,
        maps: &mut Mappings,
        settings: &mut UiSettings,
    ) -> Option<Change> {
        let mut change = self.status_ui(ui, maps, settings);
        ui.separator();
        if let Some(t) = self.armed() {
            ui.horizontal(|ui| {
                ui.colored_label(
                    crate::theme::Theme::of(ui).views.learn_active,
                    format!("Learning {}: move a control…", target_label(engine, &t)),
                );
                if ui.button("Cancel").clicked() {
                    self.rt.cancel_learn();
                }
            });
        }
        ui.strong(format!("{} mappings", maps.mappings.len()));
        let mut remove = None;
        egui::ScrollArea::vertical()
            .id_salt("lsr-mappings-list")
            .max_height(260.0)
            .show(ui, |ui| {
                for m in &mut maps.mappings {
                    ui.push_id(m.id, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(m.source.label());
                            ui.weak("→");
                            let target = target_label(engine, &m.target);
                            let missing =
                                engine.is_some_and(|e| e.network().node(m.target.node).is_none());
                            if missing {
                                ui.colored_label(crate::theme::Theme::of(ui).error_text, target)
                                    .on_hover_text("This node is not in the patch");
                            } else {
                                ui.label(target);
                            }
                            if ui.small_button("delete").clicked() {
                                remove = Some(m.id);
                            }
                        });
                        ui.horizontal(|ui| {
                            let (curve, mode) = (m.curve, m.mode);
                            ui.weak("in");
                            let mut range =
                                ui.add(egui::DragValue::new(&mut m.input[0]).speed(0.1));
                            range |= ui.add(egui::DragValue::new(&mut m.input[1]).speed(0.1));
                            ui.weak("out");
                            range |= ui.add(egui::DragValue::new(&mut m.output[0]).speed(0.01));
                            range |= ui.add(egui::DragValue::new(&mut m.output[1]).speed(0.01));
                            if range.changed() {
                                change = Some(("Edit mapping range", Some(("map range", m.id))));
                            }
                            curve_ui(ui, m.id, &mut m.curve);
                            if m.curve != curve {
                                change = Some(("Edit mapping curve", Some(("map curve", m.id))));
                            }
                            egui::ComboBox::from_id_salt(("lsr-map-mode", m.id))
                                .selected_text(m.mode.name())
                                .show_ui(ui, |ui| {
                                    for mode in Mode::ALL {
                                        ui.selectable_value(&mut m.mode, mode, mode.name());
                                    }
                                });
                            if m.mode != mode {
                                change = Some(("Edit mapping mode", None));
                            }
                            if ui
                                .checkbox(&mut m.pickup, "pick-up")
                                .on_hover_text(
                                    "Soft takeover: wait until the control reaches the value",
                                )
                                .changed()
                            {
                                change = Some(("Edit mapping pick-up", None));
                            }
                        });
                    });
                    ui.separator();
                }
            });
        if let Some(id) = remove {
            maps.remove(id);
            change = Some(("Delete mapping", None));
        }
        ui.separator();
        self.monitor_ui(ui);
        change
    }

    /// Ports, where OSC is received, OSCQuery and MIDI inputs; returns the
    /// change made to the project.
    fn status_ui(
        &mut self,
        ui: &mut Ui,
        maps: &mut Mappings,
        settings: &mut UiSettings,
    ) -> Option<Change> {
        let red = crate::theme::Theme::of(ui).error_text;
        let mut change = None;
        ui.horizontal(|ui| {
            ui.label("OSC port");
            if ui
                .add(egui::DragValue::new(&mut maps.osc.port).range(1..=65535))
                .changed()
            {
                change = Some(("OSC port", Some(("osc port", 0))));
            }
            match self.osc.as_ref().map(|l| &l.bound) {
                None => ui.weak("not listening (no OSC mapping, learn or Listen)"),
                Some(None) => ui.weak("opening…"),
                Some(Some(Ok(a))) => ui.weak(listening_text(*a)),
                Some(Some(Err(e))) => ui.colored_label(red, format!("cannot listen: {e}")),
            };
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.listen, "Listen").on_hover_text(
                "Receive OSC now, without an OSC mapping (to watch the input monitor). \
                 This session only.",
            );
            if ui
                .checkbox(&mut settings.osc_local, "This computer only")
                .on_hover_text(
                    "Receive OSC and answer OSCQuery on 127.0.0.1 only: phones and \
                     controllers on the network cannot reach them. Off: they can (the \
                     usual). Your setting, not saved in the project.",
                )
                .changed()
            {
                settings.save();
            }
        });
        ui.horizontal(|ui| {
            if ui
                .checkbox(&mut maps.osc.oscquery, "OSCQuery")
                .on_hover_text("Advertise every parameter over HTTP JSON and mDNS (_oscjson._tcp)")
                .changed()
            {
                change = Some(("OSCQuery", None));
            }
            ui.label("HTTP port");
            if ui
                .add(egui::DragValue::new(&mut maps.osc.oscquery_port).range(1..=65535))
                .changed()
            {
                change = Some(("OSCQuery port", Some(("oscquery port", 0))));
            }
            if self.force_oscquery {
                ui.weak("(on: --oscquery)");
            }
            let mut retry = false;
            match self.query.as_ref().map(|q| (q.at.1, &q.state)) {
                // On, but the port is still changing (see `QUIET`).
                None if self.oscquery_on(maps) => {
                    ui.weak("starting…");
                }
                None => {}
                Some((_, QueryState::Starting(..))) => {
                    ui.weak("starting…");
                }
                Some((_, QueryState::Failed(e))) => {
                    ui.colored_label(red, e);
                    retry = ui.small_button("retry").clicked();
                }
                Some((local, QueryState::Running(s))) => {
                    let ip = if local {
                        Ipv4Addr::LOCALHOST
                    } else {
                        Ipv4Addr::UNSPECIFIED
                    };
                    ui.weak(listening_text(SocketAddr::from((ip, s.port()))));
                    if let Some(e) = s.mdns_error() {
                        ui.colored_label(red, format!("mDNS: {e}"));
                    }
                }
            }
            if retry {
                // Holds no socket: started again next frame.
                self.query = None;
            }
        });
        let inputs = self.rt.midi_inputs();
        ui.horizontal_wrapped(|ui| {
            ui.label("MIDI in:");
            if inputs.is_empty() {
                ui.weak("none");
            }
            for (name, error) in &inputs {
                match error {
                    Some(e) => ui
                        .colored_label(crate::theme::Theme::of(ui).error_text, name)
                        .on_hover_text(e),
                    None => ui.label(name),
                };
            }
            if ui
                .small_button("rescan")
                .on_hover_text("Open MIDI inputs plugged in since")
                .clicked()
            {
                self.rt.open_midi();
                self.midi_open = true;
            }
        });
        change
    }

    fn monitor_ui(&self, ui: &mut Ui) {
        let log = self.rt.monitor();
        ui.horizontal(|ui| {
            ui.strong("Input monitor");
            ui.weak(format!("{} messages", self.rt.hub().received()));
        });
        egui::ScrollArea::vertical()
            .id_salt("lsr-mappings-monitor")
            .stick_to_bottom(true)
            .max_height(160.0)
            .show(ui, |ui| {
                if log.is_empty() {
                    ui.weak("Move a MIDI control or send OSC to see it here.");
                }
                let now = std::time::Instant::now();
                for e in &log {
                    let age = now.saturating_duration_since(e.at).as_secs_f32();
                    ui.label(RichText::new(format!("{age:>6.1}s  {}", e.text)).monospace());
                }
            });
    }
}

/// Where a socket listens, in words.
fn listening_text(a: SocketAddr) -> String {
    if a.ip().is_unspecified() {
        format!(
            "listening on every network interface, port {} ({a})",
            a.port()
        )
    } else {
        format!("listening on {a} (this computer only)")
    }
}

fn curve_ui(ui: &mut Ui, id: u64, curve: &mut Curve) {
    let name = match curve {
        Curve::Linear => "linear",
        Curve::Exp(_) => "exp",
        Curve::Step(_) => "step",
    };
    egui::ComboBox::from_id_salt(("lsr-map-curve", id))
        .selected_text(name)
        .show_ui(ui, |ui| {
            if ui.selectable_label(name == "linear", "linear").clicked() {
                *curve = Curve::Linear;
            }
            if ui.selectable_label(name == "exp", "exponential").clicked() && name != "exp" {
                *curve = Curve::Exp(2.0);
            }
            if ui.selectable_label(name == "step", "step").clicked() && name != "step" {
                *curve = Curve::Step(4);
            }
        });
    match curve {
        Curve::Exp(a) => {
            ui.add(egui::DragValue::new(a).speed(0.05).range(-20.0..=20.0))
                .on_hover_text("Amount: above 0 starts slow, below 0 starts fast");
        }
        Curve::Step(n) => {
            ui.add(egui::DragValue::new(n).range(2..=128))
                .on_hover_text("Levels");
        }
        Curve::Linear => {}
    }
}

fn param_schema(engine: &Session, node: NodeId, param: &str) -> Option<ParamSchema> {
    let n = engine.network().node(node)?;
    engine
        .registry()
        .get(&n.type_id)?
        .params
        .iter()
        .find(|p| p.name == param)
        .cloned()
}

fn target_label(engine: Option<&Session>, t: &Target) -> String {
    let node = engine
        .and_then(|e| e.network().node(t.node))
        .map_or_else(|| t.node.to_string(), |n| n.name.clone());
    match t.component {
        Some(c) => format!("{node}.{}[{c}]", t.param),
        None => format!("{node}.{}", t.param),
    }
}

/// Edits setting each target's stored value to what its mapping wrote,
/// component by component; unchanged values give no edit.
fn store_edits<'a>(
    engine: &Session,
    written: impl Iterator<Item = (&'a Target, f64)>,
) -> Vec<Edit> {
    let (net, reg) = (engine.network(), engine.registry());
    let mut values: Vec<(NodeId, &str, serde_json::Value)> = Vec::new();
    for (t, y) in written {
        let Some((kind, stored)) = mapping::resolve(net, reg, t.node, &t.param, None) else {
            continue;
        };
        let at = values
            .iter()
            .position(|(n, p, _)| *n == t.node && *p == t.param);
        let current = at.map_or(stored, |i| &values[i].2);
        let Some(v) = mapping::live_value(kind, current, t.component, y) else {
            continue;
        };
        match at {
            Some(i) => values[i].2 = v,
            None => values.push((t.node, &t.param, v)),
        }
    }
    values
        .into_iter()
        .filter_map(|(node, param, value)| {
            if net.param_value(reg, node, param) == Some(&value) {
                return None;
            }
            let mut p = net
                .node(node)?
                .params
                .get(param)
                .cloned()
                .unwrap_or_else(|| Param::constant(value.clone()));
            p.value = value;
            Some(Edit::SetParam {
                node,
                param: param.to_owned(),
                value: Some(p),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsr_core::registry::ParamKind;
    use lsr_format::mappings::MidiControl;

    /// What learn gives a parameter kind.
    fn learned_mode(kind: &ParamKind) -> Mode {
        let mut maps = Mappings::default();
        let rt = MappingRuntime::new();
        rt.arm(Target {
            node: NodeId(0),
            param: "p".into(),
            component: None,
        });
        rt.hub().push_midi(
            "d",
            lsr_io::midi::Message::Control {
                channel: 1,
                controller: 1,
                value: 1,
            },
        );
        rt.learn_into(&mut maps, |_| Some(kind.clone()));
        maps.mappings[0].mode
    }

    #[test]
    fn learn_picks_a_mode_for_the_parameter() {
        assert_eq!(learned_mode(&ParamKind::Toggle), Mode::Toggle);
        assert_eq!(learned_mode(&ParamKind::Pulse), Mode::Momentary);
        assert_eq!(
            learned_mode(&ParamKind::Float {
                min: None,
                max: None
            }),
            Mode::Absolute
        );
    }

    #[test]
    fn labels_name_the_node() {
        let t = Target {
            node: NodeId(4),
            param: "colour".into(),
            component: Some(2),
        };
        assert_eq!(target_label(None, &t), "n4.colour[2]");
        assert_eq!(
            Source::Midi {
                control: MidiControl::Cc(7),
                channel: Some(1),
                device: String::new()
            }
            .label(),
            "CC 7 ch1"
        );
    }

    fn add_constant(e: &mut Session, name: &str) -> NodeId {
        let id = e.alloc_id();
        e.edit(
            "add",
            [Edit::AddNode {
                node: lsr_core::graph::Node::new(id, "img.constant", name),
            }],
        )
        .unwrap();
        id
    }

    fn osc_map(maps: &mut Mappings, address: &str, node: NodeId, component: usize) -> u64 {
        maps.add(
            Source::Osc {
                address: address.into(),
                arg: 0,
            },
            Target {
                node,
                param: "colour".into(),
                component: Some(component),
            },
            [0.0, 1.0],
        )
    }

    /// One frame of the mappings, after `x` arrived on `address`.
    fn osc(c: &mut Control, e: &mut Session, maps: &Mappings, address: &str, x: f64) {
        // The hub matches against the mappings the last update synced.
        c.apply(e, maps);
        c.rt.hub().push_osc(address, &[x]);
        c.apply(e, maps);
    }

    fn colour(e: &Session, id: NodeId) -> serde_json::Value {
        e.network()
            .param_value(e.registry(), id, "colour")
            .unwrap()
            .clone()
    }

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
        let mut c = Control::new(false);
        c.open = true;
        c.osc_input(&maps, true);
        c.oscquery_server(&maps, "Show", true);
        assert!(c.osc.is_none(), "no OSC socket");
        assert!(c.query.is_none(), "no OSCQuery server");
        // Listen turns it on, and off again.
        c.listen = true;
        c.osc_input(&maps, true);
        assert!(c.osc.is_some());
        c.listen = false;
        c.osc_input(&maps, true);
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

    fn running(c: &Control) -> bool {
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
        let mut c = Control::new(false);
        c.start_server = counting_start;
        let step = |c: &mut Control, maps: &Mappings| c.oscquery_server(maps, "t", true);
        assert!(!step(&mut c, &maps), "the first start does not wait");
        assert!(wait_for(|| {
            step(&mut c, &maps);
            running(&c)
        }));
        assert_eq!(STARTS.load(Ordering::SeqCst), 1);

        for p in 1..=50 {
            maps.osc.oscquery_port = 40_000 + p;
            assert!(step(&mut c, &maps), "waits for the port to settle");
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
        assert!(!step(&mut c, &maps));
        assert!(matches!(
            c.query.as_ref().map(|q| &q.state),
            Some(QueryState::Starting(..))
        ));
        maps.osc.oscquery_port = 41_000;
        assert!(step(&mut c, &maps));
        assert!(wait_for(|| {
            step(&mut c, &maps);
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
        osc_map(&mut maps, "/red", NodeId(1), 0);
        maps.osc.port = 0;
        let mut c = Control::new(false);
        c.osc_input(&maps, true);
        assert!(
            wait_for(|| {
                c.osc_input(&maps, true);
                c.osc.as_ref().is_some_and(|l| l.bound.is_some())
            }),
            "binds"
        );
        let addr = c.osc.as_ref().unwrap().bound.clone().unwrap().unwrap();
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST, "this computer only");
        assert!(listening_text(addr).contains("this computer only"));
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

    /// Saving stores what the mapping wrote, only in the component it
    /// drives (not a timeline's or OSCQuery's live value), and only once
    /// the files were written.
    #[test]
    fn saving_stores_only_what_mappings_wrote() {
        use serde_json::json;
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let id = add_constant(&mut e, "constant1");
        let stored = colour(&e, id);
        let s = stored.as_array().unwrap().clone();
        let mut state = crate::project::ProjectState::untitled(e.network());
        state.meta.name = "Mapped".into();
        osc_map(&mut state.meta.mappings, "/red", id, 0);
        let maps = state.meta.mappings.clone();
        let mut c = Control::new(false);
        osc(&mut c, &mut e, &maps, "/red", 0.5);
        assert_eq!(
            e.live_values().get(id, "colour"),
            Some(&json!([0.5, s[1], s[2], s[3]]))
        );
        // Another writer (the timeline, OSCQuery) moves component 1.
        e.set_live(id, "colour", Some(&json!([0.5, 0.9, s[2], s[3]])));

        // A save that fails edits nothing.
        let blocker = std::env::temp_dir().join(format!("lsr-app-blocker-{}", std::process::id()));
        std::fs::write(&blocker, "file").unwrap();
        let before = e.network().clone();
        let store = c.stored_values(&e);
        assert_eq!(store.len(), 1, "one parameter to store");
        state.save_to(&mut e, &blocker.join("x.lasair"), store);
        assert_eq!(state.message.as_ref().map(|m| m.1), Some(true));
        assert_eq!(e.network(), &before, "no stored-value edit");
        std::fs::remove_file(&blocker).ok();

        let dir =
            std::env::temp_dir().join(format!("lsr-app-mapped-{}.lasair", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = c.stored_values(&e);
        state.save_to(&mut e, &dir, store);
        assert_eq!(
            state.message.as_ref().map(|m| m.1),
            Some(false),
            "{:?}",
            state.message
        );
        assert!(!state.dirty(&e));
        let want = json!([0.5, s[1], s[2], s[3]]);
        assert_eq!(colour(&e, id), want, "the patch has it");
        let project = lsr_format::load(&dir).unwrap();
        assert_eq!(project.mappings, state.meta.mappings);
        let node = project.main().unwrap().node(id).unwrap();
        assert_eq!(node.params["colour"].value, want, "the file has it");
        assert!(
            e.live_values().get(id, "colour").is_some(),
            "still live after saving"
        );
        // Nothing written by a mapping: nothing to store.
        assert!(Control::new(false).stored_values(&e).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A deleted or retargeted mapping releases its parameter (or it
    /// would stay frozen), unless another mapping still drives it or
    /// another writer has set it since.
    #[test]
    fn removing_a_mapping_releases_its_parameter() {
        use serde_json::json;
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let a = add_constant(&mut e, "constant1");
        let b = add_constant(&mut e, "constant2");
        let mut maps = Mappings::default();
        let red = osc_map(&mut maps, "/red", a, 0);
        let green = osc_map(&mut maps, "/green", a, 1);
        let mut c = Control::new(false);
        osc(&mut c, &mut e, &maps, "/red", 0.5);
        osc(&mut c, &mut e, &maps, "/green", 0.25);
        assert!(e.live_values().get(a, "colour").is_some());

        maps.remove(green);
        c.apply(&mut e, &maps);
        assert!(
            e.live_values().get(a, "colour").is_some(),
            "another mapping still drives it"
        );

        // Retargeted to another node: the first one is released.
        maps.mappings[0].target.node = b;
        c.apply(&mut e, &maps);
        assert_eq!(e.live_values().get(a, "colour"), None, "retargeted");
        osc(&mut c, &mut e, &maps, "/red", 0.75);
        assert!(e.live_values().get(b, "colour").is_some());

        // Another writer set it since: deleting the mapping leaves that.
        let theirs = json!([0.1, 0.2, 0.3, 1.0]);
        e.set_live(b, "colour", Some(&theirs));
        maps.remove(red);
        c.apply(&mut e, &maps);
        assert_eq!(e.live_values().get(b, "colour"), Some(&theirs));

        // Deleted with its value still live: released.
        let blue = osc_map(&mut maps, "/blue", a, 2);
        osc(&mut c, &mut e, &maps, "/blue", 1.0);
        assert!(e.live_values().get(a, "colour").is_some());
        maps.remove(blue);
        c.apply(&mut e, &maps);
        assert_eq!(e.live_values().get(a, "colour"), None, "deleted");
    }
}
