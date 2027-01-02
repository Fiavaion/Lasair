//! Top-level application state and panel contents.

use std::time::Instant;

use crate::session::Session;
use egui::{Key, KeyboardShortcut, Modifiers, RichText, Ui};
use lsr_core::graph::{Edit, Endpoint, Node, NodeId, Param, Wire};
use lsr_core::registry::{Availability, OpFamily};
use lsr_core::{CapabilityFlag, PlatformInfo, Registry};
use lsr_gpu::engine::{Engine, EngineConfig, OpLibrary};
use serde_json::json;

use crate::dock::{Area, DockState, TabViewer};
use crate::help::{NEW, OPEN, REDO, REDO_Y, SAVE, SAVE_AS, SETTINGS, UNDO};
use crate::patch::PatchEditor;
use crate::project::{Action, ProjectState};
use crate::smoke::{Smoke, SmokeArgs};

/// A file shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileKey {
    New,
    Open,
    Save,
    SaveAs,
}

/// Flags shown in the Platform panel so the capability mechanism is visible
/// before any flagged operator exists (PRD A7, A19).
const SAMPLE_FLAGS: [&str; 7] = [
    "win",
    "mac",
    "win+nvidia",
    "mac+apple",
    "nvidia",
    "win+sdk:kinect",
    "sdk:ndi",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Patch,
    Stage,
    /// Output windows: slices, warps, masks, soft edges (FR-S6).
    Outputs,
    Timeline,
    Parameters,
    Viewer,
    Operators,
    Platform,
    /// The Python console (docs/textport.md); closed by default.
    Textport,
    /// Interactive quests (docs/learn.md); closed by default.
    Learn,
    /// Prompt to network and "explain" (FR-G4); closed by default.
    Assistant,
    /// The shipped Packs and the example projects (FR-P7).
    Palette,
}

/// How the shell was launched (`lasair run`, `docs/run.md`).
#[derive(Debug)]
pub struct Shell {
    /// Show mode: only the viewer, full screen, no cursor.
    pub kiosk: bool,
    /// Start in perform mode (`--perform`): the project's Panel alone.
    pub perform: bool,
    /// Open the Panel's own window (`--panel-window`).
    pub panel_window: bool,
    /// Beats for the supervisor while the UI draws frames.
    pub heartbeat: Option<crate::heartbeat::Heartbeat>,
    /// `--allow-python-ops` (`lasair run --allow-python-ops`): the opened
    /// project's Python runs without asking, for unattended shows.
    pub allow_python: bool,
    /// The user's settings, read before the window opened (`main.rs`
    /// placed it from them); the defaults in smoke runs.
    pub settings: crate::settings::UiSettings,
    /// The first instant of `main`, for smoke mode's start-up time.
    pub launched: Instant,
    /// Shared with the event handler that opens the output windows
    /// (`output_windows.rs`).
    pub outputs: crate::output_windows::OutputHub,
}

pub struct LasairApp {
    shell: Shell,
    dock: DockState<Tab>,
    panels: Panels,
    smoke: Option<Smoke>,
    /// A show test in progress (`--show-test`, `show_test`).
    show_test: Option<crate::show_test::ShowTest>,
    start: Instant,
    /// The latest uncaptured GPU error, shown until dismissed.
    gpu_error: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    project: ProjectState,
    /// Window title last sent, to send it only on change.
    title: String,
    /// The user confirmed quitting with unsaved changes.
    quitting: bool,
    /// The window or the app was asked to close, and [`Self::quit_frame`]
    /// has not answered yet (see [`Self::closing_logic`]).
    closing: bool,
    /// Nothing objects to closing: the window's next close request ends
    /// the app.
    may_close: bool,
    /// A crash report of an earlier session, to offer once (`crash_log`).
    crash_report: Option<std::path::PathBuf>,
    /// Perform mode (FR-P6): the project's Panel alone on the screen.
    perform: Option<Perform>,
    /// View > Panel Window.
    panel_window: crate::panel_window::PanelWindow,
    /// What was asked for while a take of the Stage ran, and whether the
    /// take was seen to have ended (`take_frame`).
    held: Option<(Action, bool)>,
    /// A file shortcut pressed while a text field had focus, and the
    /// frames to wait before it runs (see `shortcuts`).
    deferred: Option<(FileKey, u8)>,
    /// UI scale and wire labels, per user (docs/accessibility.md).
    settings: crate::settings::UiSettings,
    /// View > Accessibility.
    accessibility: bool,
    /// Autosave and crash recovery (off in smoke runs and kiosk mode).
    autosave: crate::autosave::Autosave,
    /// A recent project being opened, and `ProjectState::opened` before:
    /// dropped from the list if it does not open because it is gone.
    recent_open: Option<(std::path::PathBuf, u64)>,
    /// The Help menu's windows.
    help: crate::help::Help,
    /// File > Settings.
    settings_window: crate::settings_window::SettingsWindow,
    /// The frame-rate and dropped-frame readout.
    frame_stats: crate::frame_stats::FrameStats,
    /// Stopping billed cloud pods before the window closes.
    quit_stop: crate::quit_stop::QuitStop,
    /// Keeps the window layout in the user settings.
    layout: crate::layout::LayoutKeeper,
}

/// Perform mode while it is on.
#[derive(Debug, Clone, Copy)]
struct Perform {
    since: Instant,
    /// The window was full screen before, so it stays so afterwards.
    was_fullscreen: bool,
}

/// What perform mode and the Panel window say without a Panel.
pub const NO_PANEL: &str = "This project has no Panel. Add a Panel (CMP) to the patch and wire \
     widgets into it.";

/// How long perform mode says how to leave it.
const PERFORM_HINT: std::time::Duration = std::time::Duration::from_secs(4);

/// Everything the tabs render, split from the dock so both can be borrowed.
struct Panels {
    platform: PlatformInfo,
    adapter: Option<lsr_gpu::AdapterReport>,
    engine: Option<Session>,
    patch: PatchEditor,
    /// Node shown in the viewer: the selection, or the last selected node.
    viewed: Option<NodeId>,
    viewer: crate::viewer::TextureViewer,
    /// Where the viewed image was drawn this frame (for Input Devices).
    image_rect: Option<egui::Rect>,
    /// Wheel notches accumulated over the viewed image.
    wheel: f32,
    canvas_rect: egui::Rect,
    history: crate::channels::ChannelHistory,
    /// The time the engine cooked last, in seconds.
    time: f64,
    textport: crate::textport::TextportPanel,
    stage: crate::stage::StagePanel,
    /// The Panel drawn in the Viewer and in perform mode (`panel.rs`).
    panel: crate::panel::PanelView,
    /// MIDI/OSC mappings, learn and OSCQuery.
    control: crate::mappings::Control,
    timeline: crate::timeline::TimelinePanel,
    /// Undo of the timeline and mappings, in one order with node edits.
    meta_undo: crate::meta_undo::MetaHistory,
    /// Nodes cooked every frame besides the viewed one (reused).
    extra: Vec<NodeId>,
    /// Recording the viewed image to a movie (FR-S10).
    record: crate::record::RecordPanel,
    outputs: crate::outputs::OutputsPanel,
    /// The model manager window (FR-A12).
    models: crate::models_panel::ModelsPanel,
    /// Sovereign mode, spend cap and AI Hosts (FR-A2, FR-A7, FR-A8).
    ai_hosts: crate::ai_hosts::AiHostsPanel,
    /// Learn mode: quests that check themselves against the project.
    learn: crate::learn::LearnPanel,
    palette: crate::palette::Palette,
    /// Compare with a folder or Git revision (FR-F2).
    diff: crate::diff_view::DiffView,
    make_pack: crate::make_pack::MakePack,
    /// The Generated WGSL window (FR-K3, FR-K5).
    generated: crate::generated::Generated,
    /// Three-way merge and conflict resolution (FR-F3).
    merge: crate::merge::MergePanel,
    /// The assistant: prompt to network, explain (FR-G4).
    assistant: crate::assistant::AssistantPanel,
}

impl LasairApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        smoke: Option<SmokeArgs>,
        show_test: Option<crate::show_test::ShowTestArgs>,
        open: Option<std::path::PathBuf>,
        oscquery: bool,
        mut shell: Shell,
    ) -> Self {
        // Nobody answers in a smoke run or a show test.
        let unattended = smoke.is_some() || show_test.is_some();
        let rs = cc.wgpu_render_state.as_ref();
        let info = rs.map(|rs| rs.adapter.get_info());
        let platform = info
            .as_ref()
            .map_or_else(PlatformInfo::host, lsr_gpu::platform_info);
        let adapter = info.as_ref().map(lsr_gpu::AdapterReport::from_info);
        log::info!("platform: {platform:?}");
        if smoke.is_some() {
            println!(
                "{}",
                serde_json::json!({ "platform": platform, "adapter": adapter })
            );
        }

        // A GPU error (out of memory, a driver fault) must not end a show:
        // log it and show it, instead of wgpu's default panic.
        let gpu_error: std::sync::Arc<std::sync::Mutex<Option<String>>> = Default::default();
        if let Some(rs) = rs {
            let slot = gpu_error.clone();
            rs.device
                .on_uncaptured_error(std::sync::Arc::new(move |e: wgpu::Error| {
                    log::error!("GPU error: {e}");
                    if let Ok(mut s) = slot.lock() {
                        *s = Some(e.to_string());
                    }
                }));
        }

        // The engine shares eframe's device, so the viewer shows engine
        // textures directly.
        let mut engine = rs.map(|rs| {
            let mut library = OpLibrary::default();
            lsr_ops_img::library(&mut library);
            lsr_ops_sig::library(&mut library);
            lsr_ops_pnt::library(&mut library);
            lsr_ops_mat::library(&mut library);
            lsr_ops_dat::library(&mut library);
            lsr_py::script::library(&mut library);
            lsr_ops_msh::library(&mut library);
            lsr_ops_cmp::library(&mut library);
            lsr_ops_ai::library(&mut library);
            let mut registry = builtin_registry();
            load_isf(&mut registry, &mut library);
            let mut engine = Engine::new(
                rs.device.clone(),
                rs.queue.clone(),
                registry,
                library,
                EngineConfig {
                    width: 1280,
                    height: 720,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                },
            );
            // Expressions outside the native subset run here (PRD A22).
            match lsr_py::expr::PyExprHost::start() {
                Ok(host) => engine.set_python(Box::new(host)),
                Err(e) => log::warn!("Python expressions unavailable: {e}"),
            }
            // A node added to a running show does not hold a frame while
            // its shader compiles (audit R7).
            engine.set_background_builds(true);
            Session::new(engine)
        });
        let mut viewed = engine.as_mut().and_then(demo_patch);
        let mut project = ProjectState::untitled(
            engine
                .as_ref()
                .map_or(&lsr_core::graph::Network::default(), |e| e.network()),
        );
        // Nothing is allowed until a project's Python is.
        lsr_py::allow::clear();
        lsr_core::writes::clear();
        // Nobody answers in a smoke run or a show: no autosave, no
        // recovery. Started with no project, an untitled autosave left by
        // a crash is offered.
        let autosave = if unattended || shell.kiosk || engine.is_none() {
            crate::autosave::Autosave::off()
        } else {
            crate::autosave::Autosave::user(open.is_none())
        };
        let started_with_project = open.is_some();
        if let (Some(engine), Some(dir)) = (engine.as_mut(), open) {
            viewed = project.run(engine, Action::OpenDir(dir));
            // An example's copy has a folder and is no titled project.
            if shell.allow_python && engine.project_dir().is_some() {
                project.allow_python(lsr_py::allow::items(
                    engine.cooked_network(),
                    engine.registry(),
                ));
            }
            if let Some((msg, true)) = &project.message {
                log::error!("{msg}");
                if unattended {
                    // Smoke runs and show tests must fail loudly on a
                    // project that does not load.
                    eprintln!("error: {msg}");
                    std::process::exit(if show_test.is_some() { 2 } else { 1 });
                }
            }
        }

        // Smoke runs use the defaults and leave the user's settings alone.
        let settings = std::mem::take(&mut shell.settings);
        cc.egui_ctx.set_zoom_factor(settings.scale);
        crate::theme::readable_text(&cc.egui_ctx);

        // The layout is kept between runs, except in shows and smoke runs.
        let keep_layout = !unattended && !shell.kiosk;
        let mut dock = if keep_layout {
            if settings.window.is_some_and(|w| w.position.is_some()) {
                crate::layout::keep_on_screen(cc, settings.scale);
            }
            crate::layout::restore_dock(settings.dock.as_ref())
        } else {
            crate::layout::default_dock()
        };
        let layout = crate::layout::LayoutKeeper::new(keep_layout, &dock);
        let quit_stop = crate::quit_stop::QuitStop::new(
            std::sync::Arc::new(crate::quit_stop::Runpod),
            !keep_layout,
        );
        let mut ai_hosts = crate::ai_hosts::AiHostsPanel::default();
        if smoke.is_some() {
            // Smoke runs draw the Assistant and the AI Hosts window with its
            // Storage section too (closed by default), so CI proves they
            // render over a live engine.
            dock.open(Area::Left, Tab::Assistant);
            match smoke.as_ref().and_then(|s| s.tab.as_deref()) {
                // A screenshot of one tab, with no window over it.
                Some(name) => {
                    if !dock.focus(|t| crate::layout::tab_id(t) == name) {
                        eprintln!("error: --tab {name}: no open tab has that id");
                        std::process::exit(2);
                    }
                }
                None => ai_hosts.show_storage(),
            }
        }
        if show_test.is_some() {
            // The operator's view of a show.
            dock.focus(|t| crate::layout::tab_id(t) == "stage");
        }
        let launched = shell.launched;
        // The show runs on its own thread from here on (A78), timed from
        // the same instant as the editor's clock; it wakes the editor when
        // a report has news.
        let start = Instant::now();
        let engine = engine.map(|e| {
            let ctx = cc.egui_ctx.clone();
            let mut e = e.on_thread(start, move || crate::wake::editor(&ctx));
            // The output windows: the main thread makes their surfaces
            // from the editor's GPU and the show presents to them.
            if let Some(rs) = rs {
                let ctx = cc.egui_ctx.clone();
                shell.outputs.attach(
                    rs.instance.clone(),
                    rs.adapter.clone(),
                    move || crate::wake::editor(&ctx),
                    e.show_waker(),
                );
                e.set_outputs(shell.outputs.clone());
            }
            e
        });
        let outputs = crate::outputs::OutputsPanel::new(shell.outputs.clone());
        // `--perform`: in perform mode from the first frame. The window
        // opened full screen for it (`main.rs`), and leaves that with it
        // unless it is a kiosk's.
        let perform = shell.perform.then(|| Perform {
            since: Instant::now(),
            was_fullscreen: shell.kiosk,
        });
        let panel_window = crate::panel_window::PanelWindow::new(shell.panel_window);
        if let Some(window) = cc.winit_window() {
            shell.outputs.editor_window(window.id());
        }
        // Not in unattended runs, a kiosk or perform mode: there nobody
        // would answer.
        let greet = !unattended
            && !shell.kiosk
            && !shell.perform
            && !started_with_project
            && !settings.welcomed;
        let crash_report = (!unattended && !shell.kiosk)
            .then(crate::crash_log::pending_report)
            .flatten();
        Self {
            shell,
            dock,
            gpu_error,
            panels: Panels {
                platform,
                adapter,
                engine,
                patch: PatchEditor::with_selection(viewed).frame_all(),
                viewed,
                viewer: Default::default(),
                image_rect: None,
                wheel: 0.0,
                canvas_rect: egui::Rect::NOTHING,
                history: Default::default(),
                time: 0.0,
                textport: Default::default(),
                stage: Default::default(),
                panel: Default::default(),
                control: crate::mappings::Control::new(oscquery),
                timeline: Default::default(),
                meta_undo: Default::default(),
                extra: Vec::new(),
                record: Default::default(),
                outputs,
                models: Default::default(),
                ai_hosts,
                learn: Default::default(),
                palette: Default::default(),
                diff: Default::default(),
                make_pack: Default::default(),
                generated: Default::default(),
                merge: Default::default(),
                assistant: Default::default(),
            },
            smoke: smoke.map(|args| Smoke::new(args, launched)),
            show_test: show_test.map(crate::show_test::ShowTest::new),
            start,
            project,
            title: String::new(),
            quitting: false,
            closing: false,
            may_close: false,
            crash_report,
            perform,
            panel_window,
            held: None,
            deferred: None,
            settings,
            accessibility: false,
            autosave,
            recent_open: None,
            help: crate::help::Help::new(greet),
            settings_window: Default::default(),
            frame_stats: Default::default(),
            quit_stop,
            layout,
        }
    }
}

/// A small starting network so a new user sees the engine working:
/// Noise → Kaleidoscope → Level, animated by two LFOs bound to Noise `z`
/// and Kaleidoscope `rotation`. Returns the node to view.
fn demo_patch(engine: &mut Session) -> Option<NodeId> {
    let node = |engine: &mut Session, ty: &str, name: &str, x: f32| {
        let id = engine.alloc_id();
        let mut n = Node::new(id, ty, name);
        n.pos = [x, 80.0];
        (id, n)
    };
    let (noise, n1) = node(engine, "img.noise", "noise1", 40.0);
    let (kal, n2) = node(engine, "img.kaleidoscope", "kaleidoscope1", 240.0);
    let (lvl, n3) = node(engine, "img.level", "level1", 440.0);
    let (drift, mut n4) = node(engine, "sig.lfo", "drift", 40.0);
    let (spin, mut n5) = node(engine, "sig.lfo", "spin", 240.0);
    n4.pos[1] = 260.0;
    n5.pos[1] = 260.0;
    let wire = |a: NodeId, b: NodeId| Edit::Connect {
        wire: Wire::new(Endpoint::new(a, "out"), Endpoint::new(b, "in")),
    };
    let set = |node: NodeId, p: &str, v: serde_json::Value| Edit::SetParam {
        node,
        param: p.into(),
        value: Some(Param::constant(v)),
    };
    let edits = vec![
        Edit::AddNode { node: n1 },
        Edit::AddNode { node: n2 },
        Edit::AddNode { node: n3 },
        Edit::AddNode { node: n4 },
        Edit::AddNode { node: n5 },
        wire(noise, kal),
        wire(kal, lvl),
        set(noise, "scale", json!(3.0)),
        set(noise, "monochrome", json!(false)),
        set(kal, "segments", json!(8)),
        set(lvl, "contrast", json!(1.3)),
        // drift: a slow ramp moving through the noise; spin: a gentle sway.
        set(drift, "waveform", json!("ramp")),
        set(drift, "frequency", json!(0.02)),
        set(drift, "amplitude", json!(5.0)),
        set(spin, "frequency", json!(0.05)),
        set(spin, "amplitude", json!(45.0)),
        Edit::SetParam {
            node: noise,
            param: "z".into(),
            value: Some(Param::bound(json!(0.0), drift, "lfo")),
        },
        Edit::SetParam {
            node: kal,
            param: "rotation".into(),
            value: Some(Param::bound(json!(0.0), spin, "lfo")),
        },
    ];
    match engine.edit("demo patch", edits) {
        Ok(()) => Some(lvl),
        Err(e) => {
            log::warn!("demo patch failed: {e}");
            None
        }
    }
}

impl std::fmt::Debug for LasairApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LasairApp").finish_non_exhaustive()
    }
}

/// Brings the app's window in sight and to the front.
fn bring_up(ctx: &egui::Context) {
    if ctx.input(|i| i.viewport().minimized == Some(true)) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    }
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
}

impl eframe::App for LasairApp {
    /// Stop the AI Hosts and keep the layout. A clean quit leaves no
    /// autosave behind. Billed cloud pods were stopped before the window
    /// closed (`crate::quit_stop`); only a window gone without a close
    /// request makes a last, short attempt here.
    fn on_exit(&mut self) {
        // The show ends next and is waited for: should this thread still
        // hold the gate (a configure that came just before), the show
        // would wait for it, and the two for each other.
        lsr_gpu::gate::editor::done();
        self.autosave.finish();
        self.layout.finish(&self.settings);
        self.quit_stop.last_attempt(crate::quit_stop::EXIT_WAIT);
        lsr_ai::supervisor::Supervisor::global().shutdown();
        crate::crash_log::clean_exit();
        // A show test that was closed before its end did not pass: without
        // this the app would end as a clean quit does, with status 0.
        if self.show_test.as_ref().is_some_and(|t| !t.done()) {
            eprintln!(
                "show-test: FAILED: the app was closed before the test ended; no report was \
                 written"
            );
            std::process::exit(1);
        }
    }

    /// Called before each `ui`, and alone while the window is minimised or
    /// covered: what must not wait for a window in sight.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.app_events_logic(ctx);
        self.closing_logic(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        // eframe has configured what it was going to, and paints when this
        // frame is over (`lsr_gpu::gate`).
        let _then_paints = crate::output_windows::frame(ui.ctx());
        let (now, animating) = (ui.input(|i| i.time), ui.ctx().requested_repaint_last_pass());
        self.frame_stats.tick(now, animating);
        // A show that died or is stuck no longer beats: the supervisor
        // restarts it, as it does a frozen editor.
        let engine = self.panels.engine.as_mut();
        let stopped = engine.as_ref().is_some_and(|e| e.show_stopped());
        let alive = engine.is_none_or(Session::show_alive);
        if stopped {
            self.panels.patch.status(
                "The show stopped after an internal error. Save the project and restart Lasair."
                    .to_owned(),
            );
        }
        if let Some(hb) = &self.shell.heartbeat {
            if alive {
                hb.tick();
            }
            // An idle show still draws, so it keeps beating; and a show
            // that was not alive is looked at again.
            ui.ctx()
                .request_repaint_after(crate::heartbeat::Heartbeat::IDLE_WAKE);
        }
        if self.shell.kiosk && self.perform.is_none() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
        }
        self.shortcuts(ui);
        self.take_frame(ui.ctx());
        self.project_frame(ui.ctx());
        self.quit_frame(ui.ctx());
        let (ai, opened) = (&self.project.meta.ai, self.project.opened);
        self.panels
            .ai_hosts
            .set_project_dir(self.project.dir.as_deref(), opened);
        self.panels.ai_hosts.frame(ai, opened, &mut self.settings);
        self.python_frame(ui.ctx());
        self.writes_frame(ui.ctx());
        self.autosave_frame(ui.ctx());
        self.crash_report_frame(ui.ctx());
        self.welcome_frame(ui.ctx());
        self.kernels_frame();
        if !self.shell.kiosk && self.perform.is_none() {
            egui::Panel::top("menu_bar").show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    ui.menu_button("File", |ui| self.file_menu(ui));
                    ui.menu_button("Edit", |ui| {
                        let p = &self.panels;
                        let (undo, redo) = p.meta_undo.labels(p.engine.as_ref());
                        let (undo, redo) = (undo.map(str::to_owned), redo.map(str::to_owned));
                        let u = ui.add_enabled(
                            undo.is_some(),
                            egui::Button::new(format!("Undo {}", undo.unwrap_or_default())),
                        );
                        let r = ui.add_enabled(
                            redo.is_some(),
                            egui::Button::new(format!("Redo {}", redo.unwrap_or_default())),
                        );
                        let p = &mut self.panels;
                        if let Some(e) = &mut p.engine {
                            if u.clicked() {
                                p.meta_undo.undo(e, &mut self.project);
                            }
                            if r.clicked() {
                                p.meta_undo.redo(e, &mut self.project);
                            }
                            ui.separator();
                            let why_not = crate::make_pack::refusal(e, &p.patch.selection);
                            if ui
                                .add_enabled(
                                    why_not.is_none(),
                                    egui::Button::new("Make Pack from Selection…"),
                                )
                                .on_hover_text(
                                    "The selected nodes become one reusable Pack node of this \
                                     project",
                                )
                                .on_disabled_hover_text(why_not.unwrap_or_default())
                                .clicked()
                            {
                                p.make_pack.open_for(e, &p.patch.selection);
                            }
                        }
                    });
                    ui.menu_button("View", |ui| {
                        for tab in [
                            Tab::Patch,
                            Tab::Stage,
                            Tab::Outputs,
                            Tab::Timeline,
                            Tab::Operators,
                            Tab::Viewer,
                            Tab::Parameters,
                            Tab::Platform,
                        ] {
                            if ui.button(tab_title(tab)).clicked() {
                                self.dock.focus(|t| *t == tab);
                            }
                        }
                        ui.separator();
                        if ui
                            .add(
                                egui::Button::new("Perform Mode")
                                    .shortcut_text(ui.ctx().format_shortcut(&crate::help::PERFORM)),
                            )
                            .on_hover_text(
                                "The project's Panel alone, full screen. Esc comes back.",
                            )
                            .clicked()
                        {
                            self.set_perform(ui.ctx(), true);
                        }
                        ui.checkbox(&mut self.panel_window.open, "Panel Window")
                            .on_hover_text(
                                "The project's Panel in a window of its own, for another \
                                 screen or beside the editor",
                            );
                        ui.separator();
                        if ui
                            .button("Accessibility")
                            .on_hover_text(
                                "Interface scale, wire labels, wire legend and keyboard keys",
                            )
                            .clicked()
                        {
                            self.accessibility = true;
                        }
                        if ui.button("Mappings").clicked() {
                            self.panels.control.open = true;
                        }
                        if ui
                            .button("Models")
                            .on_hover_text("AI models: licences, downloads and checks")
                            .clicked()
                        {
                            self.panels.models.open = true;
                        }
                        if ui
                            .button("AI Hosts")
                            .on_hover_text(
                                "AI assist, where AI nodes run, Sovereign mode and cloud spending",
                            )
                            .clicked()
                        {
                            self.panels.ai_hosts.open = true;
                        }
                        if ui
                            .button("Storage")
                            .on_hover_text("What Lasair keeps for you, with sizes; remove app data")
                            .clicked()
                        {
                            self.panels.ai_hosts.show_storage();
                        }
                        if ui
                            .button(tab_title(Tab::Palette))
                            .on_hover_text("The Packs that ship with Lasair, and the examples")
                            .clicked()
                        {
                            self.dock.open(Area::Left, Tab::Palette);
                        }
                        if ui
                            .button(tab_title(Tab::Learn))
                            .on_hover_text("Quests that teach Lasair and check your progress")
                            .clicked()
                        {
                            self.dock.open(Area::LeftLower, Tab::Learn);
                        }
                        if ui
                            .button("Diff")
                            .on_hover_text("Compare the open project with a folder or Git revision")
                            .clicked()
                        {
                            self.panels.diff.open = true;
                        }
                        if ui
                            .button("Merge")
                            .on_hover_text("Three-way merge, or resolve a conflicted project")
                            .clicked()
                        {
                            self.panels.merge.open = true;
                        }
                        if ui
                            .button(tab_title(Tab::Assistant))
                            .on_hover_text("Build or change the patch from a prompt, or explain it")
                            .clicked()
                        {
                            self.dock.open(Area::RightLower, Tab::Assistant);
                        }
                        if ui
                            .button(tab_title(Tab::Textport))
                            .on_hover_text("Python console over the open project")
                            .clicked()
                        {
                            self.dock.open(Area::Bottom, Tab::Textport);
                        }
                    });
                    ui.menu_button("Help", |ui| self.help.menu(ui));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.weak(format!("Lasair {}", lsr_core::VERSION));
                        ui.separator();
                        self.frame_stats.ui(ui);
                        let ai = &mut self.project.meta.ai;
                        self.panels.ai_hosts.badge(ui, ai);
                        if let Some((msg, error)) = self.project.message.clone() {
                            let short: String = msg.chars().take(80).collect();
                            ui.separator();
                            let label = if error {
                                ui.colored_label(crate::theme::Theme::of(ui).error_text, short)
                            } else {
                                ui.weak(short)
                            };
                            if label
                                .on_hover_text(format!("{msg}\n\nClick to dismiss."))
                                .clicked()
                            {
                                self.project.message = None;
                            }
                        }
                        let last = self.gpu_error.lock().ok().and_then(|g| g.clone());
                        if let Some(e) = last {
                            let short: String =
                                e.lines().next().unwrap_or("").chars().take(60).collect();
                            ui.separator();
                            if ui
                                .colored_label(
                                    crate::theme::Theme::of(ui).error_text,
                                    format!("GPU error: {short}"),
                                )
                                .on_hover_text(format!("{e}\n\nClick to dismiss."))
                                .clicked()
                                && let Ok(mut g) = self.gpu_error.lock()
                            {
                                *g = None;
                            }
                        }
                        ui.separator();
                        ui.weak(platform_summary(&self.panels.platform));
                    });
                });
            });
        }
        self.panels.image_rect = None;
        self.panels.patch.wire_labels = self.settings.wire_labels;
        crate::canvas::set_wheel_pans(ui.ctx(), self.settings.wheel_pans);
        if self.perform.is_some() {
            self.perform_ui(ui);
        } else if self.shell.kiosk {
            egui::CentralPanel::default().show(ui, |ui| self.panels.viewer_ui(ui));
        } else {
            self.dock.show(ui, &mut self.panels);
        }
        if std::mem::take(&mut self.panels.textport.close) {
            self.dock.close(|t| *t == Tab::Textport);
        }
        let now = Instant::now();
        self.layout
            .frame(ui.ctx(), &self.dock, &mut self.settings, now);
        let place = self.panel_window.show(
            ui.ctx(),
            frame.winit_window().map(|w| &**w),
            self.panels.engine.as_mut(),
            &mut self.panels.panel,
            self.settings.panel_window,
            self.shell.kiosk,
        );
        self.layout.panel_window(place, &mut self.settings, now);
        self.feed_input(ui.ctx());
        let p = &mut self.panels;
        if let Some(engine) = &mut p.engine {
            let (meta, opened) = (&mut self.project.meta, self.project.opened);
            p.control.frame(
                ui.ctx(),
                engine,
                &mut meta.mappings,
                &meta.name,
                opened,
                &mut p.meta_undo,
                self.settings.osc_local,
            );
        }
        // Perform mode shows the Panel only: the tool windows wait, open
        // or not, until it is left. Dialogs that need an answer still come.
        let tools = self.perform.is_none();
        if tools {
            p.control.window(
                ui.ctx(),
                p.engine.as_ref(),
                &mut self.project.meta.mappings,
                &mut p.meta_undo,
                &mut self.settings,
            );
        }
        let meta = &mut self.project.meta;
        if tools {
            p.models.window(ui.ctx(), &mut meta.ai, &meta.models);
            p.ai_hosts
                .window(ui.ctx(), &mut meta.ai, &mut self.settings);
        }
        // A show has nobody to answer: safe AI settings stay on (A76).
        if !self.shell.kiosk && self.smoke.is_none() && self.show_test.is_none() {
            p.ai_hosts.confirm(ui.ctx(), &mut meta.ai);
        }
        if tools {
            p.diff.window(ui.ctx(), p.engine.as_ref(), &self.project);
            p.make_pack
                .window(ui.ctx(), p.engine.as_mut(), &mut p.patch);
            p.generated.window(ui.ctx(), p.engine.as_ref());
            p.palette.window(ui.ctx(), p.engine.as_mut());
        }
        let merged = if tools {
            p.merge.window(ui.ctx(), p.engine.as_ref(), &self.project)
        } else {
            None
        };
        if let (Some(merged), Some(engine)) = (merged, p.engine.as_mut()) {
            p.merge.status = Some(
                match crate::merge::apply_to_open(
                    engine,
                    &mut self.project,
                    merged,
                    &mut p.meta_undo,
                ) {
                    Ok(()) => (
                        "Merged into the open project (Edit > Undo reverts the mappings and \
                         timeline, then the patch)."
                            .into(),
                        false,
                    ),
                    Err(e) => (e, true),
                },
            );
        }
        self.learn_frame(ui.ctx());
        if tools {
            crate::accessibility::window(ui.ctx(), &mut self.accessibility, &mut self.settings);
            self.help.windows(ui.ctx(), self.panels.adapter.as_ref());
            match self.settings_window.show(ui.ctx(), &mut self.settings) {
                crate::settings_window::Event::None => {}
                crate::settings_window::Event::OpenAiHosts => self.panels.ai_hosts.open = true,
                crate::settings_window::Event::ResetLayout => {
                    crate::layout::reset(ui.ctx(), &mut self.dock, &mut self.settings);
                }
            }
        }
        // Ctrl/Cmd +, - and 0 change the zoom at the end of a frame; keep it.
        self.settings.follow_zoom(ui.ctx().zoom_factor());
        let p = &mut self.panels;
        let beat = match &p.engine {
            Some(engine) if p.assistant.wants_beat() => {
                Some(crate::stage::show_beat(engine, p.time))
            }
            _ => None,
        };
        p.assistant.frame(
            ui.ctx(),
            p.engine.as_mut(),
            self.project.dir.as_deref(),
            beat,
        );
        self.cook_and_present(ui.ctx(), frame);
        self.textport_frame(ui.ctx());
        // Something was sent to the show after its frame: it needs another.
        if self.panels.engine.as_ref().is_some_and(Session::waiting) {
            ui.ctx().request_repaint();
        }
        if let Some(smoke) = &mut self.smoke {
            let show = self.panels.engine.as_ref().map(|e| {
                let outputs = e.outputs_report();
                crate::smoke::ShowState {
                    frames: e.frame(),
                    stopped: e.show_stopped(),
                    windows: outputs.windows.len(),
                    presents: outputs.presents(),
                }
            });
            let device = frame.wgpu_render_state().map(|rs| &rs.device);
            smoke.tick(ui.ctx(), device, show);
        }
        if let Some(test) = &mut self.show_test {
            let engine = self.panels.engine.as_ref();
            let dir = engine
                .and_then(|e| e.project_dir())
                .map(std::path::Path::to_owned);
            let name = dir.as_deref().and_then(|d| d.file_name()).map_or_else(
                || self.project.meta.name.clone(),
                |n| n.to_string_lossy().into_owned(),
            );
            let gpu = self.panels.adapter.as_ref().map_or_else(
                || "unknown".to_owned(),
                |a| format!("{} ({})", a.name, a.backend),
            );
            test.tick(
                ui.ctx(),
                self.panels.engine.as_mut(),
                &name,
                dir.as_deref(),
                &self.project.meta.mappings,
                self.project.meta.timeline.as_ref(),
                &gpu,
            );
        }
    }
}

impl LasairApp {
    fn file_menu(&mut self, ui: &mut Ui) {
        let has_engine = self.panels.engine.is_some();
        let item = |ui: &mut Ui, text: &str, shortcut: &KeyboardShortcut| {
            ui.add_enabled(
                has_engine,
                egui::Button::new(text).shortcut_text(ui.ctx().format_shortcut(shortcut)),
            )
            .clicked()
        };
        if item(ui, "New Project", &NEW) {
            self.request(Action::New);
        }
        if item(ui, "Open Project…", &OPEN) {
            self.request(Action::Open);
        }
        let mut pick = None;
        let mut clear = false;
        let recent = &self.settings.recent;
        ui.add_enabled_ui(has_engine && !recent.is_empty(), |ui| {
            ui.menu_button("Open Recent", |ui| {
                for dir in recent {
                    let name = dir
                        .file_name()
                        .map_or_else(|| dir.to_string_lossy(), |n| n.to_string_lossy());
                    // No look at the disk while drawing: a folder that is
                    // gone fails to open, and then leaves the list.
                    if ui
                        .button(name)
                        .on_hover_text(dir.display().to_string())
                        .clicked()
                    {
                        pick = Some(dir.clone());
                    }
                }
                ui.separator();
                clear = ui.button("Clear Recent").clicked();
            });
        });
        if let Some(dir) = pick {
            self.recent_open = Some((dir.clone(), self.project.opened));
            self.request(Action::OpenDir(dir));
        }
        if clear {
            self.settings.clear_recent();
        }
        ui.separator();
        if item(ui, "Save", &SAVE) {
            self.save();
        }
        if item(ui, "Save As…", &SAVE_AS) {
            self.project.save_as();
        }
        let network = self
            .panels
            .engine
            .as_ref()
            .map_or_else(Vec::new, crate::project::blocked_python);
        let blocked = crate::project::must_ask(self.project.python.as_ref(), &network);
        if ui
            .add_enabled(blocked, egui::Button::new("Allow Python…"))
            .on_hover_text(
                "Run this project's Python: its operators (ops/*.py), Script nodes and Python \
                 expressions (docs/python-ops.md)",
            )
            .clicked()
        {
            self.project.python_ask = true;
        }
        if ui
            .add_enabled(
                !lsr_core::writes::blocked().is_empty(),
                egui::Button::new("Allow File Writes…"),
            )
            .on_hover_text(
                "Let this project's nodes write the files outside the project folder that \
                 they were refused (File Out, Mesh File Out)",
            )
            .clicked()
        {
            self.project.write_ask = true;
        }
        if ui
            .add_enabled(has_engine, egui::Button::new("Import ComfyUI Workflow…"))
            .on_hover_text(
                "Add a ComfyUI workflow (API format) to this project as an operator; reads the node list from a ComfyUI server at 127.0.0.1:8188 (docs/comfy.md)",
            )
            .clicked()
        {
            self.project.import_comfy();
        }
        ui.separator();
        if ui
            .add(egui::Button::new("Settings…").shortcut_text(ui.ctx().format_shortcut(&SETTINGS)))
            .clicked()
        {
            self.settings_window.open = true;
        }
        ui.separator();
        if ui.button("Quit").clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn request(&mut self, action: Action) {
        if let Some(engine) = &mut self.panels.engine {
            if engine.taking() {
                // The take first: it is not in the document yet.
                engine.transport(crate::show::TransportCommand::RecordStage(false));
                self.held = Some((action, false));
                return;
            }
            let view = self.project.request(engine, action);
            self.show_loaded(view);
        }
    }

    fn save(&mut self) {
        if let Some(engine) = &mut self.panels.engine {
            let (stage, panel) = (&self.panels.stage, &self.panels.panel);
            self.project
                .save(engine, |e| crate::panel::stored_values(stage, panel, e));
            self.panels.stage.saved_in(self.project.store_step());
            self.panels.panel.saved_in(self.project.store_step());
        }
    }

    /// After a load: view and select `view`, forget the old selection.
    fn show_loaded(&mut self, view: Option<NodeId>) {
        let loaded = self.project.confirm.is_none()
            && self.panels.engine.as_ref().is_some_and(|e| {
                self.panels
                    .viewed
                    .is_none_or(|v| e.network().node(v).is_none())
                    || view.is_some()
            });
        if loaded {
            self.panels.patch = PatchEditor::with_selection(view).frame_all();
            self.panels.viewed = view;
        }
    }

    /// A take of the Stage under way is not in the document yet, so
    /// nothing would ask about it when the project is left. Before New,
    /// Open or Quit the take is ended and waited for; what was asked for
    /// is then done as if asked now, with the take among the unsaved
    /// changes (PRD A98).
    fn take_frame(&mut self, ctx: &egui::Context) {
        let attended = self.asks_closing();
        let Some(engine) = &mut self.panels.engine else {
            return;
        };
        if self.held.is_none() {
            if !(self.closing && attended && engine.taking()) {
                return;
            }
            engine.transport(crate::show::TransportCommand::RecordStage(false));
            self.held = Some((Action::Quit, false));
        }
        ctx.request_repaint();
        let Some((action, ended)) = self.held.take() else {
            return;
        };
        if engine.taking() {
            self.held = Some((action, false));
        } else if !ended {
            // The Timeline tab writes the take at its next frame.
            self.held = Some((action, true));
        } else if action == Action::Quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            self.request(action);
        }
    }

    /// Dialog results, the window title, closing with unsaved changes, and
    /// the "discard changes?" prompt.
    fn project_frame(&mut self, ctx: &egui::Context) {
        let Some(engine) = &mut self.panels.engine else {
            return;
        };
        let (stage, panel) = (&self.panels.stage, &self.panels.panel);
        let view = self
            .project
            .poll(engine, |e| crate::panel::stored_values(stage, panel, e));
        // A Save As may just have stored what plays.
        self.panels.stage.saved_in(self.project.store_step());
        self.panels.panel.saved_in(self.project.store_step());
        if let Some(view) = view {
            self.show_loaded(Some(view));
        }
        // An untitled project was saved first: now do what was asked.
        if let Some(action) = self.project.take_after_save() {
            self.finish(ctx, action);
            return;
        }
        let engine = self.panels.engine.as_mut().expect("checked above");
        let sovereign = self.panels.ai_hosts.sovereign(&self.project.meta.ai);
        let title = self.project.title(Some(engine), sovereign);
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        let dirty = self.project.dirty(engine);
        let asks = self.asks_closing();
        if self.closing && dirty && self.held.is_none() && asks {
            self.project.confirm = Some(Action::Quit);
        }
        let Some(action) = self.project.confirm.clone() else {
            return;
        };
        let name = self.project.meta.name.clone();
        // An untitled project asks where to save first.
        let titled = self.project.dir.is_some();
        let mut choice = None;
        let modal = egui::Modal::new(egui::Id::unique("discard_changes")).show(ctx, |ui| {
            ui.heading("Unsaved changes");
            ui.label(format!("“{name}” has changes that are not saved."));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(if titled { "Save" } else { "Save…" }).clicked() {
                    choice = Some(true);
                }
                if ui.button("Discard changes").clicked() {
                    choice = Some(false);
                }
                if ui.button("Cancel").clicked() {
                    self.project.confirm = None;
                }
            });
        });
        if modal.should_close() {
            self.project.confirm = None;
        }
        let Some(save) = choice else {
            return;
        };
        if save {
            if !titled {
                // The folder dialog answers later: `action` waits for it.
                self.project.confirm = None;
                self.project.save_then(action);
                return;
            }
            self.save();
            if self
                .project
                .message
                .as_ref()
                .is_some_and(|(_, error)| *error)
            {
                self.project.confirm = None;
                return;
            }
        }
        self.finish(ctx, action);
    }

    /// Carries out `action` once unsaved changes are saved or given up.
    fn finish(&mut self, ctx: &egui::Context, action: Action) {
        if action == Action::Quit {
            self.project.confirm = None;
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if let Some(engine) = &mut self.panels.engine {
            let view = self.project.run(engine, action);
            self.show_loaded(view);
        }
    }

    /// The open project's kernel operators: hot reload of saved
    /// `kernels/*.atk` files (FR-K4). Parameter values whose name and kind
    /// still fit the new schema are kept.
    /// Learn mode: starts what the panel asked for, and checks the open
    /// quest's step against the project a few times a second.
    fn learn_frame(&mut self, ctx: &egui::Context) {
        match self.panels.learn.take_request() {
            Some(crate::learn::Request::NewProject) => self.request(Action::New),
            Some(crate::learn::Request::OpenExample(dir)) => self.request(Action::OpenDir(dir)),
            None => {}
        }
        if let Some(dir) = self.panels.palette.take_open() {
            self.request(Action::OpenDir(dir));
        }
        let Some(engine) = self.panels.engine.as_ref() else {
            return;
        };
        let now = self.start.elapsed().as_secs_f64();
        let learn = &mut self.panels.learn;
        learn.frame(now, engine, &self.project, self.held.is_some());
        if learn.is_active() {
            ctx.request_repaint_after(std::time::Duration::from_millis(400));
        }
    }

    fn kernels_frame(&mut self) {
        let (Some(engine), Some(kernels)) = (&mut self.panels.engine, &mut self.project.kernels)
        else {
            return;
        };
        // The watcher thread read and compiled the files; this applies them.
        let Some(reload) = engine.extend(|r, l| kernels.poll(r, l)) else {
            return;
        };
        engine.operators_changed();
        let (edits, notes) = lsr_ops_pnt::project::stale_edits(engine.network(), engine.registry());
        let mut message = match reload.errors.first() {
            Some(e) => (e.to_string(), true),
            None => (format!("Reloaded {}", reload.files.join(", ")), false),
        };
        if !edits.is_empty() {
            match engine.edit("Reload kernels", edits) {
                Ok(()) => message.0 += &format!(" ({})", notes.join("; ")),
                Err(e) => message = (format!("Reloading kernels: {e}"), true),
            }
        }
        self.project.message = Some(message);
    }

    /// The open project's Python operators: hot reload of saved files
    /// (FR-K4), and asking before they run (docs/python-ops.md).
    fn python_frame(&mut self, ctx: &egui::Context) {
        if let (Some(engine), Some(python)) = (&mut self.panels.engine, &mut self.project.python)
            // The watcher thread read the files; this applies them (no disk).
            && let Some(reload) = engine.extend(|r, l| python.poll(r, l))
        {
            engine.operators_changed();
            let (edits, notes) = lsr_py::ops::stale_edits(engine.network(), engine.registry());
            let mut message = match reload.errors.first() {
                Some(e) => (e.to_string(), true),
                None => (format!("Reloaded {}", reload.files.join(", ")), false),
            };
            if !edits.is_empty() {
                match engine.edit("Reload Python operators", edits) {
                    Ok(()) => message.0 += &format!(" ({})", notes.join("; ")),
                    Err(e) => message = (format!("Reloading Python operators: {e}"), true),
                }
            }
            self.project.message = Some(message);
        }
        if !self.project.python_ask || self.smoke.is_some() || self.show_test.is_some() {
            return;
        }
        let (items, scripts): (Vec<lsr_py::allow::Item>, Vec<String>) =
            match self.panels.engine.as_ref() {
                Some(e) => {
                    let items = crate::project::blocked_python(e);
                    let shown = items
                        .iter()
                        .map(|i| i.describe(|id| e.display(id)))
                        .collect();
                    (items, shown)
                }
                None => (Vec::new(), Vec::new()),
            };
        let files: Vec<String> = self
            .project
            .python
            .iter()
            .flat_map(|p| p.files())
            .map(|f| format!("{}/{}.py", lsr_py::ops::OPS_DIR, f.stem))
            .chain(scripts)
            .collect();
        // The ops/ files as the dialog showed them: a hot reload while it
        // is open must not be allowed (or remembered) by a click meant for
        // the files before it.
        let hash = self
            .project
            .python
            .as_ref()
            .map_or_else(String::new, |p| p.hash().to_owned());
        let (seen_id, note_id) = (
            egui::Id::unique("allow_python_ops_seen"),
            egui::Id::unique("allow_python_ops_changed"),
        );
        let seen: Option<String> = ctx.data(|d| d.get_temp(seen_id));
        let changed = seen.as_ref().is_some_and(|s| *s != hash);
        if seen.is_none() || changed {
            ctx.data_mut(|d| d.insert_temp(seen_id, hash));
        }
        if changed {
            ctx.data_mut(|d| d.insert_temp(note_id, true));
        }
        let note = ctx.data(|d| d.get_temp::<bool>(note_id)).unwrap_or(false);
        let mut choice = None;
        let modal = egui::Modal::new(egui::Id::unique("allow_python_ops")).show(ctx, |ui| {
            ui.heading("Run this project's Python?");
            ui.label(
                "This project contains Python: operators, Script nodes or parameter \
                 expressions. They are programs: once they run they can do anything your user \
                 account can (read and change files, use the network). Lasair does not \
                 sandbox them. Allow them only if you trust where the project came from.",
            );
            ui.add_space(4.0);
            // Everything that will run, in full.
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    for f in &files {
                        ui.monospace(f);
                    }
                });
            ui.add_space(4.0);
            ui.weak(
                "Until you allow them, their nodes do not cook and Python expressions keep \
                 their parameters' stored values. \"Remember\" applies to the ops/ files \
                 exactly as they are (any change asks again); Script nodes and expressions ask \
                 on every open.",
            );
            if note {
                ui.add_space(4.0);
                ui.colored_label(
                    crate::theme::Theme::of(ui).warning_text,
                    "The ops/ files changed while this was open. Check them, then choose again.",
                );
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Allow and remember").clicked() {
                    choice = Some(true);
                }
                if ui.button("Allow this time").clicked() {
                    choice = Some(false);
                }
                if ui.button("Don't run").clicked() {
                    self.project.python_ask = false;
                }
            });
        });
        if modal.should_close() {
            self.project.python_ask = false;
        }
        if changed {
            // A click on this frame was for the files before the change.
            choice = None;
        }
        if choice.is_some() || !self.project.python_ask {
            ctx.data_mut(|d| {
                d.remove::<String>(seen_id);
                d.remove::<bool>(note_id);
            });
        }
        let Some(remember) = choice else { return };
        self.project.allow_python(items);
        if remember
            && let Some(python) = &self.project.python
            && !python.is_empty()
        {
            let stored = lsr_py::ops::TrustStore::user()
                .ok_or_else(|| "no settings folder".to_owned())
                .and_then(|s| {
                    s.remember(python.hash(), python.dir())
                        .map_err(|e| e.to_string())
                });
            if let Err(e) = stored {
                self.project.message = Some((format!("Could not remember the choice: {e}"), true));
            }
        }
    }

    /// Asks before a node writes a file outside the project folder (PRD
    /// A75): operators refuse such a write and list it in
    /// `lsr_core::writes`; this shows the list once per new refusal. Never
    /// in kiosk mode, where nobody can answer (`--allow-file-writes`).
    fn writes_frame(&mut self, ctx: &egui::Context) {
        let asking = lsr_core::writes::asking();
        if asking != self.project.writes_seen {
            self.project.writes_seen = asking;
            self.project.write_ask = true;
        }
        // One question at a time: Python first.
        if !self.project.write_ask
            || self.project.python_ask
            || self.smoke.is_some()
            || self.show_test.is_some()
            || self.shell.kiosk
        {
            return;
        }
        let blocked = lsr_core::writes::blocked();
        if blocked.is_empty() {
            self.project.write_ask = false;
            return;
        }
        let mut choice = None;
        let modal = egui::Modal::new(egui::Id::unique("allow_file_writes")).show(ctx, |ui| {
            ui.heading("Let this project write outside its folder?");
            ui.label(
                "Nodes in this project want to write the files below, which are not in the \
                 project folder. Writing can replace or add to files that are already there. \
                 Allow it only if you set these paths yourself or trust where the project \
                 came from.",
            );
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .max_height(240.0)
                .show(ui, |ui| {
                    for b in &blocked {
                        ui.monospace(crate::project::describe_write(b));
                    }
                });
            ui.add_space(4.0);
            ui.weak(
                "Until you allow them, those nodes show an error and write nothing. Files \
                 inside the project folder never ask. The choice lasts until the project is \
                 closed.",
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Allow these files").clicked() {
                    choice = Some(true);
                }
                if ui.button("Don't allow").clicked() {
                    choice = Some(false);
                }
            });
        });
        if modal.should_close() {
            choice.get_or_insert(false);
        }
        let Some(allow) = choice else { return };
        let paths = blocked.into_iter().map(|b| b.path);
        if allow {
            lsr_core::writes::allow(paths);
        } else {
            lsr_core::writes::refuse(paths);
        }
        self.project.write_ask = false;
    }

    /// Offers the crash report of an earlier session, once (no telemetry:
    /// it stays on this computer unless the user sends it).
    fn crash_report_frame(&mut self, ctx: &egui::Context) {
        // One question at a time, and not over perform mode.
        let p = &self.project;
        if self.perform.is_some()
            || p.python_ask
            || p.write_ask
            || p.confirm.is_some()
            || self.autosave.offer.is_some()
        {
            return;
        }
        let Some(path) = &self.crash_report else {
            return;
        };
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("crash_report")).show(ctx, |ui| {
            ui.heading("Lasair quit unexpectedly last time");
            ui.label(
                "A report of what happened was saved on this computer. Nothing was sent \
                 anywhere. To help fix it, read the report and attach it to an issue on the \
                 project's page.",
            );
            ui.weak(path.display().to_string());
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Show the report").clicked() {
                    answer = Some(true);
                }
                if ui.button("Close").clicked() {
                    answer = Some(false);
                }
            });
        });
        let Some(show) = answer else { return };
        if show {
            crate::crash_log::reveal(path);
        }
        crate::crash_log::report_seen(path);
        self.crash_report = None;
    }

    /// What the system asked of the app: a project to open, or to quit
    /// (`lsr_interop::app_events`), which goes the way of closing the
    /// window, with its questions. The window comes in sight for either.
    fn app_events_logic(&mut self, ctx: &egui::Context) {
        use lsr_interop::app_events;
        if let Some(dir) = app_events::take_opened()
            && !self.shell.kiosk
        {
            self.help.welcome = false;
            self.request(Action::OpenDir(dir));
            bring_up(ctx);
        }
        if app_events::take_quit() {
            self.closing = true;
        }
        app_events::set_may_quit(!self.holds_closing());
    }

    /// Whether closing has to wait: for an answer about unsaved work, for
    /// the Stage's take, or for billed pods to stop.
    fn holds_closing(&self) -> bool {
        let loses = self
            .panels
            .engine
            .as_ref()
            .is_some_and(|e| self.project.dirty(e) || e.taking());
        self.asks_closing() && loses || self.quit_stop.has_running()
    }

    /// Whether closing with unsaved work asks: once, and where someone can
    /// answer (not in a kiosk, a smoke run or a show test).
    fn asks_closing(&self) -> bool {
        !self.quitting && !self.shell.kiosk && self.smoke.is_none() && self.show_test.is_none()
    }

    /// A request to close is kept until [`Self::quit_frame`] has seen to
    /// it. eframe closes the window in the very pass that has the request
    /// unless it is cancelled there, and `ui`, with the questions, is not
    /// part of every pass: not while the window is minimised or covered.
    /// So then the window is brought back, and `ui` asked for.
    fn closing_logic(&mut self, ctx: &egui::Context) {
        let (asked, visible) = ctx.input(|i| {
            let window = i.viewport();
            (window.close_requested(), window.visible())
        });
        if asked && !self.may_close && self.holds_closing() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.closing = true;
        }
        if self.closing {
            bring_up(ctx);
        }
        if (self.closing || self.held.is_some()) && visible == Some(false) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
            ctx.request_repaint();
        }
    }

    /// The welcome (`crate::welcome`): at the first start, or from the Help
    /// menu.
    fn welcome_frame(&mut self, ctx: &egui::Context) {
        // One question at a time, and not over perform mode.
        let p = &self.project;
        if !self.help.welcome
            || self.perform.is_some()
            || p.python_ask
            || p.write_ask
            || p.confirm.is_some()
            || self.autosave.offer.is_some()
            || self.crash_report.is_some()
        {
            return;
        }
        let quest = self.panels.learn.first();
        let Some(choice) = crate::welcome::show(ctx, (&quest.title, quest.minutes)) else {
            return;
        };
        self.help.welcome = false;
        if !self.settings.welcomed {
            self.settings.welcomed = true;
            self.settings.save();
        }
        match choice {
            crate::welcome::Choice::Quest => {
                // What the steps name, in front.
                for tab in [Tab::Operators, Tab::Patch, Tab::Viewer, Tab::Parameters] {
                    self.dock.focus(|t| *t == tab);
                }
                self.dock.open(Area::LeftLower, Tab::Learn);
                self.panels.learn.start_first();
            }
            crate::welcome::Choice::Examples => self.dock.open(Area::Left, Tab::Palette),
            crate::welcome::Choice::Look => {}
        }
    }

    /// Autosave (`crate::autosave`), the recent projects, and the offer to
    /// recover what a crash left unsaved. The autosave is written on a
    /// worker thread: this only builds it. Recovered content goes through
    /// the same Python, file-write and AI approvals as an opened project.
    fn autosave_frame(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if let Some(dir) = self.autosave.track(&self.project, now) {
            self.settings.add_recent(&dir);
        }
        // A recent project that did not open (once any "unsaved changes?"
        // is answered): gone from the disk, so gone from the list. One
        // look at the disk, after the open failed, never while drawing.
        if self.project.confirm.is_none()
            && let Some((dir, opened)) = self.recent_open.take()
            && self.project.opened == opened
            && !dir.exists()
        {
            self.settings.remove_recent(&dir);
        }
        let Some(engine) = &mut self.panels.engine else {
            return;
        };
        self.autosave.poll(&mut self.project);
        let (stage, panel) = (&self.panels.stage, &self.panels.panel);
        self.autosave.tick(now, engine, &mut self.project, |e| {
            crate::panel::stored_values(stage, panel, e)
        });
        if let Some(wake) = self.autosave.wake(now) {
            ctx.request_repaint_after(wake);
        }
        // One question at a time: the others first.
        let p = &self.project;
        if p.python_ask || p.write_ask || p.confirm.is_some() {
            return;
        }
        let Some(found) = &self.autosave.offer else {
            return;
        };
        let name = match &found.source {
            crate::autosave::Source::Project(_) => &p.meta.name,
            crate::autosave::Source::Session(_) => &found.project.name,
        };
        let question = found.question(name);
        let mut recover = None;
        // Closing without an answer is not one: the dialog stays.
        egui::Modal::new(egui::Id::unique("recover_autosave")).show(ctx, |ui| {
            ui.heading("Recover unsaved changes?");
            ui.label(question);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Recover").clicked() {
                    recover = Some(true);
                }
                if ui.button("Discard").clicked() {
                    recover = Some(false);
                }
            });
        });
        let Some(recover) = recover else { return };
        let Some(found) = self.autosave.offer.take() else {
            return;
        };
        let answer = if !recover {
            crate::autosave::Answer::Discard
        } else {
            let folder = found.folder.as_deref();
            match self.project.recover(engine, found.project.clone(), folder) {
                Ok(view) => {
                    self.autosave.answered(
                        found,
                        crate::autosave::Answer::Recovered,
                        &self.project,
                        now,
                    );
                    self.show_loaded(view);
                    return;
                }
                Err(e) => {
                    self.project.message = Some((format!("Could not recover: {e}"), true));
                    crate::autosave::Answer::Keep
                }
            }
        };
        self.autosave.answered(found, answer, &self.project, now);
    }

    /// The textport's parameter changes, applied here as undoable edits,
    /// and its output (docs/textport.md). Never waits for Python.
    fn textport_frame(&mut self, ctx: &egui::Context) {
        let allowed = self.project.python.as_ref().is_some_and(|p| p.is_allowed());
        let p = &mut self.panels;
        let Some(engine) = &mut p.engine else {
            return;
        };
        let busy = p.textport.frame(
            engine,
            p.time,
            self.project.opened,
            self.project.dir.as_deref(),
            allowed,
        );
        if busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
    }

    /// Enters or leaves perform mode (FR-P6): the window goes full screen
    /// for it and back to what it was after. A smoke run keeps its window.
    fn set_perform(&mut self, ctx: &egui::Context, on: bool) {
        if on == self.perform.is_some() {
            return;
        }
        let resize = self.smoke.is_none();
        if on {
            let was_fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            self.perform = Some(Perform {
                since: Instant::now(),
                was_fullscreen,
            });
            if resize && !was_fullscreen {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            }
        } else if let Some(perform) = self.perform.take()
            && resize
            && !perform.was_fullscreen
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
    }

    /// Perform mode's frame: the project's Panel and nothing else.
    fn perform_ui(&mut self, ui: &mut Ui) {
        let p = &mut self.panels;
        let panel = p
            .engine
            .as_ref()
            .and_then(|e| lsr_ops_cmp::panel::perform(e.network(), e.registry()));
        let frame = egui::Frame::central_panel(ui.style()).inner_margin(24.0);
        egui::CentralPanel::default()
            .frame(frame)
            .show(ui, |ui| match (&mut p.engine, panel) {
                (Some(engine), Some(panel)) => p.panel.ui(ui, engine, panel, true),
                _ => placeholder(ui, NO_PANEL),
            });
        let left = self
            .perform
            .and_then(|p| PERFORM_HINT.checked_sub(p.since.elapsed()));
        if let Some(left) = left.filter(|_| !self.shell.kiosk) {
            egui::Area::new(egui::Id::unique("perform_hint"))
                .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -16.0])
                .interactable(false)
                .show(ui.ctx(), |ui| {
                    ui.weak("Esc leaves perform mode");
                });
            ui.ctx().request_repaint_after(left);
        }
    }

    fn shortcuts(&mut self, ui: &Ui) {
        // F6 / Shift+F6: keyboard focus to the next / previous panel.
        let f6 = ui.input_mut(|i| {
            if i.consume_key(Modifiers::SHIFT, Key::F6) {
                Some(false)
            } else if i.consume_key(Modifiers::NONE, Key::F6) {
                Some(true)
            } else {
                None
            }
        });
        if let Some(forward) = f6 {
            self.dock.focus_next_area(ui.ctx(), forward);
        }
        if ui.input_mut(|i| i.consume_shortcut(&SETTINGS)) {
            self.settings_window.open = true;
        }
        let on = self.perform.is_some();
        if let Some(to) = crate::panel::perform_keys(ui, &self.panels.panel, on, self.shell.kiosk) {
            self.set_perform(ui.ctx(), to);
        }
        // Perform mode shows the Panel only: the editor's keys (Save,
        // Open, New, Undo, Redo) wait for the editor, where what they do
        // and what they report can be seen.
        if self.panels.engine.is_none() || self.perform.is_some() {
            return;
        }
        // The file shortcuts work wherever the focus is. Longer shortcuts
        // first: Cmd+Shift+S also matches Cmd+S.
        let pressed = ui.input_mut(|i| {
            if i.consume_shortcut(&SAVE_AS) {
                Some(FileKey::SaveAs)
            } else if i.consume_shortcut(&SAVE) {
                Some(FileKey::Save)
            } else if i.consume_shortcut(&OPEN) {
                Some(FileKey::Open)
            } else if i.consume_shortcut(&NEW) {
                Some(FileKey::New)
            } else {
                None
            }
        });
        let typing = ui.ctx().text_edit_focused();
        let run = match (pressed, self.deferred.take()) {
            // A text field holds what was typed until it loses focus: take
            // the focus away and act a frame later, so a save includes it.
            (Some(key), _) if typing => {
                if let Some(id) = ui.ctx().memory(|m| m.focused()) {
                    ui.ctx().memory_mut(|m| m.surrender_focus(id));
                }
                self.deferred = Some((key, 1));
                ui.ctx().request_repaint();
                None
            }
            (Some(key), _) | (None, Some((key, 0))) => Some(key),
            (None, Some((key, frames))) => {
                self.deferred = Some((key, frames - 1));
                ui.ctx().request_repaint();
                None
            }
            (None, None) => None,
        };
        match run {
            Some(FileKey::SaveAs) => self.project.save_as(),
            Some(FileKey::Save) => self.save(),
            Some(FileKey::Open) => self.request(Action::Open),
            Some(FileKey::New) => self.request(Action::New),
            None => {}
        }
        // A focused text field keeps its own undo and redo keys; any other
        // focused control (a button, the canvas) does not take them.
        if typing {
            return;
        }
        let Some(engine) = &mut self.panels.engine else {
            return;
        };
        // Check the longer shortcut first: Cmd+Shift+Z also matches Cmd+Z.
        let history = &mut self.panels.meta_undo;
        if ui.input_mut(|i| i.consume_shortcut(&REDO) || i.consume_shortcut(&REDO_Y)) {
            history.redo(engine, &mut self.project);
        } else if ui.input_mut(|i| i.consume_shortcut(&UNDO)) {
            history.undo(engine, &mut self.project);
        }
    }

    /// Puts off a close while billed cloud pods are being stopped, shows
    /// that, and closes when they are (`crate::quit_stop`). An "unsaved
    /// changes?" question is answered first.
    fn quit_frame(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        // The take and the project's question come first.
        if std::mem::take(&mut self.closing)
            && self.project.confirm.is_none()
            && self.held.is_none()
            && !self.quit_stop.close_requested(now)
        {
            self.may_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.quit_stop.poll(now) {
            self.may_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.quit_stop.dialog(ctx, now);
    }

    /// Publishes the pointer (over the viewed image) and held keys for the
    /// Input Devices operator.
    fn feed_input(&mut self, ctx: &egui::Context) {
        let p = &mut self.panels;
        let typing = ctx.text_edit_focused();
        let (pos, buttons, scroll, keys) = ctx.input(|i| {
            let b = |btn| i.pointer.button_down(btn);
            (
                i.pointer.latest_pos(),
                [
                    b(egui::PointerButton::Primary),
                    b(egui::PointerButton::Middle),
                    b(egui::PointerButton::Secondary),
                ],
                i.smooth_scroll_delta.y,
                fed_keys(typing, i.keys_down.iter().copied()),
            )
        });
        let mut pointer = lsr_io::input::pointer().unwrap_or_default();
        pointer.inside = false;
        if let (Some(pos), Some(rect)) = (pos, p.image_rect) {
            let uv = (pos - rect.min) / rect.size();
            pointer.x = uv.x.clamp(0.0, 1.0);
            pointer.y = (1.0f32 - uv.y).clamp(0.0, 1.0);
            pointer.inside = rect.contains(pos);
            if pointer.inside {
                // About one unit per wheel notch.
                p.wheel += scroll / 50.0;
            }
        }
        pointer.buttons = if pointer.inside { buttons } else { [false; 3] };
        pointer.wheel = p.wheel;
        lsr_io::input::set_pointer(pointer);
        lsr_io::input::set_keys(keys);
    }

    /// Cooks the viewed node and hands its texture to egui.
    fn cook_and_present(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let p = &mut self.panels;
        let Some(engine) = &mut p.engine else { return };
        // The Pack nodes the library has a newer version of are marked.
        let newer = p.palette.newer(engine);
        if p.patch.updates != *newer {
            p.patch.updates.clone_from(newer);
        }
        // The viewed node is kept by its ID in the cooked network: the
        // selection may be a node inside a Pack.
        p.patch.follow_scope(engine);
        if let Some(sel) = p
            .patch
            .selected
            .filter(|s| engine.canvas().node(*s).is_some())
        {
            p.viewed = Some(engine.cooked_id(sel));
        }
        if p.viewed.is_some_and(|v| engine.display(v).is_none()) {
            p.viewed = None;
        }
        let viewed = p.viewed;
        p.time = self.start.elapsed().as_secs_f64();
        let (tl, opened) = (&mut self.project.meta.timeline, self.project.opened);
        p.timeline.frame(engine, tl, opened, &mut p.meta_undo);
        p.meta_undo.end_frame(ctx, engine);
        p.stage.frame(engine);
        p.panel.frame(engine);
        p.extra.clear();
        p.extra.extend_from_slice(p.outputs.prepare(engine));
        // While the Panel is shown it cooks, so its readouts are live.
        if self.perform.is_some() || self.panel_window.open {
            p.extra.extend(lsr_ops_cmp::panel::perform(
                engine.network(),
                engine.registry(),
            ));
        }
        let cooked = engine.run_frame(viewed, &p.extra, p.time);
        if let Some(e) = engine.cook_error() {
            p.patch.status(e.to_owned());
        }
        if let Some(rs) = frame.wgpu_render_state() {
            p.outputs.present(engine, rs);
            p.stage.present(engine, rs);
        }
        p.outputs.windows(engine);
        // Something changed or is animating (a playing timeline, a Stage
        // one-shot or flash waiting to return, the autopilot): keep frames
        // coming, whether or not anything is viewed.
        let playing = crate::timeline::TimelinePanel::playing(engine);
        if cooked > 0 || playing || crate::stage::StagePanel::wants_frames(engine) {
            ctx.request_repaint();
        }
        let Some(viewed) = viewed else {
            return;
        };
        if let Some(ch) = engine.channels(viewed) {
            if cooked > 0 || p.history.is_empty() {
                p.history.push(viewed, ch);
            }
            return;
        }
        engine.set_viewer(p.viewer.mode, p.viewer.ev);
        // The show drew the picture; egui is given it when it is another
        // texture. One of a node viewed before is left for a frame.
        if let Some(rs) = frame.wgpu_render_state()
            && let Some((_, picture)) = engine
                .viewed_picture()
                .filter(|(n, _)| *n == engine.shown(viewed))
        {
            p.viewer
                .follow(&rs.device, &mut rs.renderer.write(), picture);
        }
        if crate::record::RecordPanel::is_recording(engine) {
            // Every frame is a frame of the movie.
            ctx.request_repaint();
        }
    }
}

/// The keys published to Input Devices: none while a text field has the
/// keyboard (typing is not a performance input, audit F8). Keys held when
/// a field takes focus read as released while it has it, so none sticks
/// down; one still held when the field lets go reads as down again.
fn fed_keys(typing: bool, held: impl Iterator<Item = Key>) -> Vec<&'static str> {
    if typing {
        return Vec::new();
    }
    held.map(|k| k.name()).collect()
}

fn tab_title(tab: Tab) -> &'static str {
    match tab {
        Tab::Patch => "Patch",
        Tab::Stage => "Stage",
        Tab::Outputs => "Outputs",
        Tab::Timeline => "Timeline",
        Tab::Parameters => "Parameters",
        Tab::Viewer => "Viewer",
        Tab::Operators => "Operators",
        Tab::Platform => "Platform",
        Tab::Textport => "Textport",
        Tab::Learn => "Learn",
        Tab::Assistant => "Assistant",
        Tab::Palette => "Palette",
    }
}

fn platform_summary(p: &PlatformInfo) -> String {
    match &p.gpu_name {
        Some(gpu) => format!(
            "{} · {} · {}",
            p.os,
            gpu,
            p.gpu_backend.as_deref().unwrap_or("?")
        ),
        None => format!("{} · no GPU info", p.os),
    }
}

impl TabViewer for Panels {
    type Tab = Tab;

    fn title(&self, tab: &Tab) -> String {
        tab_title(*tab).to_owned()
    }

    fn ui(&mut self, ui: &mut Ui, tab: &mut Tab) {
        // A selection made in another network (before a Pack was entered
        // or left) names no node here, whichever panel is drawn first.
        if let Some(engine) = &self.engine {
            self.patch.follow_scope(engine);
        }
        match tab {
            Tab::Patch => match &mut self.engine {
                Some(engine) => {
                    self.canvas_rect = ui.available_rect_before_wrap();
                    self.patch.ui(ui, engine, &self.platform);
                }
                None => placeholder(ui, "No GPU device: the engine is unavailable."),
            },
            Tab::Stage => match &mut self.engine {
                Some(engine) => {
                    self.stage.ui(ui, engine, self.time);
                    if let Some(id) = self.stage.select.take() {
                        // A node of the project's own network: out of any
                        // Pack first.
                        engine.leave_to(0);
                        self.patch.follow_scope(engine);
                        self.patch.select_only(Some(id));
                    }
                }
                None => placeholder(ui, "No GPU device: the engine is unavailable."),
            },
            Tab::Timeline => {
                // A track names a node of the project's own network.
                let top = self.engine.as_ref().is_some_and(|e| e.depth() == 0);
                let selected = self.patch.selected.filter(|_| top);
                self.timeline.ui(ui, self.engine.as_mut(), selected);
            }
            Tab::Outputs => match &mut self.engine {
                Some(engine) => self.outputs.ui(ui, engine),
                None => placeholder(ui, "No GPU device: the engine is unavailable."),
            },
            Tab::Parameters => match (&mut self.engine, self.patch.selected) {
                (Some(engine), Some(node)) => {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        if let Some(e) = crate::params::ui(
                            ui,
                            engine,
                            node,
                            &mut self.control,
                            &mut self.generated,
                        ) {
                            self.patch.status(e);
                        }
                    });
                }
                _ => placeholder(ui, "Select a node to edit its parameters."),
            },
            Tab::Viewer => self.viewer_ui(ui),
            Tab::Operators => self.operators_ui(ui),
            Tab::Platform => self.platform_ui(ui),
            Tab::Textport => self.textport.ui(ui, self.engine.as_ref()),
            Tab::Learn => self.learn.ui(ui),
            Tab::Assistant => self.assistant_ui(ui),
            Tab::Palette => {
                let at = if self.canvas_rect.is_positive() {
                    self.patch.centre(self.canvas_rect)
                } else {
                    egui::pos2(100.0, 100.0)
                };
                self.palette
                    .ui(ui, self.engine.as_mut(), &mut self.patch, [at.x, at.y]);
            }
        }
    }
}

impl Panels {
    fn assistant_ui(&mut self, ui: &mut Ui) {
        let Some(engine) = &self.engine else {
            placeholder(ui, "No GPU device: the engine is unavailable.");
            return;
        };
        let net = engine.network();
        let selected = self
            .patch
            .selected
            .filter(|_| engine.depth() == 0)
            .and_then(|id| net.node(id))
            .map(|n| (n.id, n.name.clone()));
        let errors: Vec<String> = net
            .nodes()
            .filter_map(|n| Some(format!("{}: {}", n.name, engine.error(n.id)?)))
            .collect();
        self.assistant.ui(ui, selected, &errors);
    }

    fn viewer_ui(&mut self, ui: &mut Ui) {
        // A Panel is viewed as its interface, live (FR-P6).
        if let (Some(engine), Some(viewed)) = (&mut self.engine, self.viewed)
            && crate::panel::is_panel(engine, viewed)
        {
            let name = engine.display(viewed).unwrap_or_else(|| "?".to_owned());
            ui.horizontal(|ui| {
                ui.strong(name);
                ui.weak("Panel · View > Perform Mode shows it alone");
            });
            ui.separator();
            self.panel.ui(ui, engine, viewed, false);
            return;
        }
        if let (Some(engine), Some(viewed)) = (&self.engine, self.viewed)
            && let Some(ch) = engine.channels(viewed)
        {
            let name = engine.display(viewed).unwrap_or_else(|| "?".to_owned());
            let name = name.as_str();
            ui.horizontal(|ui| {
                ui.strong(name);
                ui.weak(match ch.len() {
                    1 => "1 channel".to_owned(),
                    n => format!("{n} channels"),
                });
            });
            self.history.ui(ui, ch);
            return;
        }
        if let (Some(engine), Some(viewed)) = (&self.engine, self.viewed)
            && let Some(dat) = engine.dat(viewed)
        {
            let name = engine.display(viewed).unwrap_or_else(|| "?".to_owned());
            let name = name.as_str();
            crate::dat_view::ui(ui, name, dat, engine.error(viewed), engine.status(viewed));
            return;
        }
        let (Some(engine), Some(viewed), Some(tex)) =
            (&mut self.engine, self.viewed, self.viewer.texture_id)
        else {
            placeholder(ui, "Select a node to view its output.");
            return;
        };
        let name = engine.display(viewed).unwrap_or_else(|| "?".to_owned());
        // The viewed node's own size (operators may change resolution).
        let (w, h, format) = engine
            .viewed_picture()
            .filter(|(n, _)| *n == engine.shown(viewed))
            .map_or_else(
                || {
                    let c = engine.config();
                    (c.width, c.height, c.format)
                },
                |(_, p)| p.source,
            );
        ui.horizontal(|ui| {
            ui.strong(name);
            ui.weak(format!("{w}×{h} {format:?}"));
            if let Some(e) = engine.error(viewed) {
                ui.colored_label(crate::theme::Theme::of(ui).error_text, e);
            }
        });
        ui.horizontal(|ui| {
            self.viewer.toolbar(ui);
            ui.separator();
            self.record.toolbar(ui, engine);
        });
        let avail = ui.available_size();
        let aspect = w as f32 / h.max(1) as f32;
        let size = if avail.x / avail.y.max(1.0) > aspect {
            egui::vec2(avail.y * aspect, avail.y)
        } else {
            egui::vec2(avail.x, avail.x / aspect)
        };
        ui.centered_and_justified(|ui| {
            let r = ui.add(
                egui::Image::new((tex, size))
                    .fit_to_exact_size(size)
                    .sense(egui::Sense::hover()),
            );
            self.image_rect = Some(r.rect);
            if let Some(p) = r.hover_pos() {
                let uv = (p - r.rect.min) / r.rect.size();
                let (x, y) = (
                    (uv.x * w as f32).floor() as i64,
                    (uv.y * h as f32).floor() as i64,
                );
                r.on_hover_text_at_pointer(format!(
                    "pixel {x}, {y}  ·  uv {:.3}, {:.3}",
                    uv.x, uv.y
                ));
            }
        });
    }

    fn operators_ui(&mut self, ui: &mut Ui) {
        let Some(engine) = &mut self.engine else {
            placeholder(ui, "No GPU device: the engine is unavailable.");
            return;
        };
        ui.weak("Click to add to the patch (or press Tab over the canvas).");
        let mut add = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (group, ops) in palette_groups(engine.registry()) {
                ui.collapsing(format!("{group} ({})", ops.len()), |ui| {
                    for op in ops {
                        let label = match Registry::availability(op, &self.platform) {
                            Availability::Native if group == PROJECT_GROUP => {
                                RichText::new(format!("{}  ({})", op.label, op.family))
                            }
                            Availability::Native => RichText::new(&op.label),
                            Availability::Fallback { flag, .. } => {
                                RichText::new(format!("{}  [{flag}]", op.label))
                            }
                        };
                        if ui
                            .selectable_label(false, label)
                            .on_hover_text(format!("{}\n{}", op.summary, op.type_id))
                            .clicked()
                        {
                            add = Some(op.type_id.clone());
                        }
                    }
                });
            }
        });
        if let Some(type_id) = add {
            let at = if self.canvas_rect.is_positive() {
                self.patch.centre(self.canvas_rect)
            } else {
                egui::pos2(100.0, 100.0)
            };
            self.patch.add_node(engine, &type_id, at);
        }
    }

    fn platform_ui(&self, ui: &mut Ui) {
        let p = &self.platform;
        egui::Grid::new("platform_grid")
            .num_columns(2)
            .striped(true)
            .show(ui, |ui| {
                ui.label("OS");
                ui.label(format!("{} ({:?})", p.os, p.arch));
                ui.end_row();
                ui.label("GPU vendor");
                ui.label(p.gpu_vendor.to_string());
                ui.end_row();
                if let Some(a) = &self.adapter {
                    ui.label("Adapter");
                    ui.label(&a.name);
                    ui.end_row();
                    ui.label("Backend");
                    ui.label(format!("{} ({})", a.backend, a.device_type));
                    ui.end_row();
                    ui.label("Driver");
                    ui.label(format!("{} {}", a.driver, a.driver_info));
                    ui.end_row();
                }
                ui.label("SDKs");
                ui.label(if p.sdks.is_empty() {
                    "none detected".to_owned()
                } else {
                    p.sdks.iter().cloned().collect::<Vec<_>>().join(", ")
                });
                ui.end_row();
            });
        ui.add_space(8.0);
        ui.strong("Capability flags on this machine");
        egui::Grid::new("flags_grid").num_columns(2).show(ui, |ui| {
            for s in SAMPLE_FLAGS {
                let flag: CapabilityFlag = s.parse().expect("sample flags are valid");
                ui.monospace(s);
                if flag.is_satisfied_by(p) {
                    ui.colored_label(ui.visuals().widgets.active.fg_stroke.color, "available");
                } else {
                    ui.weak("fallback");
                }
                ui.end_row();
            }
        });
    }
}

/// The palette group of operators the open project defines.
const PROJECT_GROUP: &str = "Project";

/// The operator palette's groups: built-in operators by family, then the
/// open project's own operators (Python, docs/python-ops.md) as "Project".
/// Empty groups are left out.
fn palette_groups(registry: &Registry) -> Vec<(String, Vec<&lsr_core::registry::OperatorSchema>)> {
    let mut groups: Vec<(String, Vec<_>)> = OpFamily::ALL
        .iter()
        .map(|&family| {
            let ops = registry
                .family(family)
                .filter(|op| registry.provenance(&op.type_id).is_none())
                .collect();
            (family.to_string(), ops)
        })
        .collect();
    groups.push((
        PROJECT_GROUP.to_owned(),
        registry
            .iter()
            .filter(|op| registry.provenance(&op.type_id).is_some())
            .collect(),
    ));
    groups.retain(|(_, ops)| !ops.is_empty());
    groups
}

pub(crate) fn placeholder(ui: &mut Ui, text: &str) {
    ui.centered_and_justified(|ui| ui.weak(text));
}

/// Imports ISF shaders from the directories in `LASAIR_ISF_PATH` (FR-K6)
/// as `img.isf_*` operators. Project-local `shaders/` folders follow the
/// project format (PRD A11).
fn load_isf(registry: &mut Registry, library: &mut OpLibrary) {
    let Some(path) = std::env::var_os("LASAIR_ISF_PATH") else {
        return;
    };
    for dir in std::env::split_paths(&path) {
        match lsr_ops_img::isf::load_dir(&dir) {
            Ok((defs, failed)) => {
                let ids = lsr_ops_img::isf::register(defs, registry, library);
                log::info!("ISF: {} operators from {}", ids.len(), dir.display());
                for (name, err) in failed {
                    log::warn!("ISF: {name} not imported: {err}");
                }
            }
            Err(e) => log::warn!("ISF: cannot read {}: {e}", dir.display()),
        }
    }
}

pub(crate) fn builtin_registry() -> Registry {
    let mut registry = Registry::default();
    lsr_ops_img::register(&mut registry);
    lsr_ops_sig::register(&mut registry);
    lsr_ops_pnt::register(&mut registry);
    lsr_ops_msh::register(&mut registry);
    lsr_ops_mat::register(&mut registry);
    lsr_ops_dat::register(&mut registry);
    lsr_ops_cmp::register(&mut registry);
    lsr_ops_ai::register(&mut registry);
    registry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_keys_do_not_reach_input_devices() {
        let held = || [Key::A, Key::Space].into_iter();
        assert_eq!(fed_keys(false, held()), ["A", "Space"]);
        // A field took focus with A and Space down: both read as released.
        assert!(fed_keys(true, held()).is_empty());
        // The field let go and Space is still down: it reads as down.
        assert_eq!(fed_keys(false, [Key::Space].into_iter()), ["Space"]);
    }

    /// A project's Python operators show under "Project", not with the
    /// built-in operators of their family.
    #[test]
    fn project_operators_have_their_own_palette_group() {
        let mut registry = builtin_registry();
        let builtin: Vec<String> = palette_groups(&registry)
            .into_iter()
            .map(|(g, _)| g)
            .collect();
        assert!(!builtin.contains(&PROJECT_GROUP.to_owned()));
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/python-ops.lasair");
        let mut python = lsr_py::ops::PythonOps::open(&dir);
        python.register(&mut registry, &mut OpLibrary::default());
        let groups = palette_groups(&registry);
        let (name, project) = groups.last().unwrap();
        assert_eq!(name, PROJECT_GROUP);
        let ids: Vec<&str> = project.iter().map(|s| s.type_id.as_str()).collect();
        assert_eq!(
            ids,
            ["py.motion.counter", "py.motion.wobble", "py.pattern.rings"]
        );
        let sig = groups.iter().find(|(g, _)| g == "SIG").unwrap();
        assert!(sig.1.iter().all(|s| !s.type_id.starts_with("py.")));
        // The Tab search finds them too (it searches the whole registry).
        let hits = crate::patch::search(&registry, "rings");
        assert_eq!(hits[0].type_id, "py.pattern.rings");
    }
}
