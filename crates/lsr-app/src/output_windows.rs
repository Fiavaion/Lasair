//! Output windows (FR-S6, PRD A78): one plain window per enabled
//! `cmp.window` node, with a GPU surface of its own that the show presents
//! to from its thread (`present.rs`). A window therefore keeps its picture
//! moving whatever the editor does, which a window drawn by the editor's
//! UI could not.
//!
//! Three parties share an [`OutputHub`]:
//! - the editor says which windows it wants ([`OutputHub::want`]) and
//!   hears of a window the user closed;
//! - the main thread's event handler ([`WindowHost`], wrapped around
//!   eframe's) opens, moves and closes the windows, as only it may, and
//!   makes each one's surface;
//! - the show takes the surfaces, presents to them and hands them back
//!   to be dropped.
//!
//! A window is dropped on the main thread, after the show has dropped its
//! surface: the surface holds the window.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use eframe::UserEvent;
use lsr_core::graph::NodeId;
use lsr_gpu::gate::editor as gate;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Fullscreen, Window, WindowId};

/// A window the editor wants, as its node's parameters say.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowSpec {
    pub node: NodeId,
    pub title: String,
    /// The inner size and the position, in points.
    pub size: [f32; 2],
    pub position: [f32; 2],
    /// Borderless fullscreen on display `display` (in the system's order).
    pub fullscreen: bool,
    pub display: usize,
}

/// What the main thread tells the show about a window.
pub enum ToShow {
    /// A new window's surface, with where it is ([`Place`]).
    Open {
        node: NodeId,
        surface: wgpu::Surface<'static>,
        place: Place,
    },
    /// The window was resized or moved to another display.
    Placed { node: NodeId, place: Place },
    /// The window is closing: drop its surface and say so
    /// ([`OutputHub::dropped`]).
    Close { node: NodeId },
}

/// What the show needs to know of where a window is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    /// The window's size in pixels.
    pub size: (u32, u32),
    /// The refresh rate of the display under it, in millihertz.
    pub display_mhz: Option<u32>,
    /// Where that display is on the desktop, which tells displays apart.
    pub display_at: Option<(i32, i32)>,
}

impl Place {
    fn of(window: &Window) -> Self {
        let size = window.inner_size();
        let display = window.current_monitor();
        Self {
            size: (size.width, size.height),
            display_mhz: display.as_ref().and_then(|m| m.refresh_rate_millihertz()),
            display_at: display.map(|m| m.position().into()),
        }
    }
}

/// A callback that wakes a thread.
type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Hub {
    /// The GPU instance surfaces are made from, and the adapter that says
    /// what they can do.
    gpu: Option<(wgpu::Instance, wgpu::Adapter)>,
    /// Editor to main thread.
    wanted: Vec<WindowSpec>,
    /// Bumped when `wanted` changes.
    version: u64,
    /// Main thread to show.
    to_show: Vec<ToShow>,
    /// Show to main thread: these windows' surfaces are gone.
    dropped: Vec<NodeId>,
    /// Main thread to editor: the user asked to close these windows.
    close_requested: Vec<NodeId>,
    /// The size in pixels of the display under each window.
    display_px: Vec<(NodeId, [u32; 2])>,
    /// The refresh rate of the main display, in millihertz.
    display_mhz: Option<u32>,
    /// The editor's window.
    editor: Option<WindowId>,
    wake_editor: Option<Waker>,
    wake_show: Option<std::thread::Thread>,
}

/// See the module docs.
#[derive(Clone, Default)]
pub struct OutputHub(Arc<Mutex<Hub>>);

impl std::fmt::Debug for OutputHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputHub").finish_non_exhaustive()
    }
}

impl OutputHub {
    /// Every holder leaves the lists whole, so a panic elsewhere while
    /// holding the lock spoils nothing.
    fn lock(&self) -> MutexGuard<'_, Hub> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The editor's GPU, and how to wake the editor and the show when
    /// something is left here for them.
    pub fn attach(
        &self,
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        wake_editor: impl Fn() + Send + Sync + 'static,
        wake_show: Option<std::thread::Thread>,
    ) {
        let mut hub = self.lock();
        hub.gpu = Some((instance, adapter));
        hub.wake_editor = Some(Arc::new(wake_editor));
        hub.wake_show = wake_show;
    }

    // The editor's side.

    /// Which window is the editor's, of those eframe has.
    pub fn editor_window(&self, id: WindowId) {
        self.lock().editor = Some(id);
    }

    /// The windows wanted now, in the order the first of them paces the
    /// show. Nothing happens while they stay the same.
    pub fn want(&self, specs: &[WindowSpec]) {
        let mut hub = self.lock();
        if hub.wanted != specs {
            hub.wanted.clear();
            hub.wanted.extend_from_slice(specs);
            hub.version += 1;
        }
    }

    /// The windows the user asked to close since the last call.
    pub fn take_close_requests(&self) -> Vec<NodeId> {
        std::mem::take(&mut self.lock().close_requested)
    }

    /// The size in pixels of the display under `node`'s window, once it
    /// is open.
    pub fn display_px(&self, node: NodeId) -> Option<[u32; 2]> {
        let hub = self.lock();
        hub.display_px.iter().find(|d| d.0 == node).map(|d| d.1)
    }

    // The show's side.

    /// Moves what the main thread left for the show into `inbox` (which
    /// must be empty; the two lists change places, so nothing is
    /// allocated), and returns the main display's rate in millihertz.
    pub fn take_for_show(&self, inbox: &mut Vec<ToShow>) -> Option<u32> {
        let mut hub = self.lock();
        if !hub.to_show.is_empty() {
            std::mem::swap(&mut hub.to_show, inbox);
        }
        hub.display_mhz
    }

    /// The adapter that says what a surface can do.
    pub fn adapter(&self) -> Option<wgpu::Adapter> {
        self.lock().gpu.as_ref().map(|g| g.1.clone())
    }

    /// The show dropped `node`'s surface: its window may go.
    pub fn dropped(&self, node: NodeId) {
        let wake = {
            let mut hub = self.lock();
            hub.dropped.push(node);
            hub.wake_editor.clone()
        };
        // An editor frame brings the main thread round to its windows.
        if let Some(wake) = wake {
            wake();
        }
    }

    // The main thread's side.

    fn tell_show(&self, message: ToShow) {
        let mut hub = self.lock();
        hub.to_show.push(message);
        if let Some(show) = &hub.wake_show {
            show.unpark();
        }
    }

    fn close_requested(&self, node: NodeId) {
        let wake = {
            let mut hub = self.lock();
            if !hub.close_requested.contains(&node) {
                hub.close_requested.push(node);
            }
            hub.wake_editor.clone()
        };
        if let Some(wake) = wake {
            wake();
        }
    }

    fn set_display_px(&self, node: NodeId, px: Option<[u32; 2]>) {
        let mut hub = self.lock();
        hub.display_px.retain(|d| d.0 != node);
        if let Some(px) = px {
            hub.display_px.push((node, px));
        }
    }
}

/// An output window as the main thread has it.
struct Open {
    spec: WindowSpec,
    window: Arc<Window>,
    /// What the show was last told ([`ToShow::Placed`]).
    place: Place,
    /// Hidden and waiting for the show to drop its surface.
    closing: bool,
}

/// The app's event handler: eframe's, and the output windows beside it.
pub struct WindowHost<'a> {
    eframe: eframe::EframeWinitApplication<'a>,
    hub: OutputHub,
    windows: Vec<Open>,
    /// The [`Hub::version`] the windows were last made to match; `None`
    /// to look again whatever it is.
    seen: Option<u64>,
    /// The window of eframe's that is being resized ([`configures`]).
    resizing: Option<WindowId>,
}

/// How long the editor's thread waits for the show to end its frame
/// before eframe configures a surface (`lsr_gpu::gate`). A frame of the
/// show's lasts one refresh of its display.
pub(crate) const PATIENCE: Duration = Duration::from_millis(100);

/// How long the editor's thread waits for its turn on the GPU device
/// before it goes ahead beside the show (`lsr_gpu::gate`). The show has
/// the turn for its cook, which lasts a millisecond or two in a show that
/// keeps its rate; a cook that takes longer must not slow the editor
/// down to the show's rate (PRD A78).
pub(crate) const TURN: Duration = Duration::from_millis(5);

/// Starts the editor's frame at the gate; the first call of
/// `LasairApp::ui`. eframe has configured what it was going to. When the
/// result is dropped, at the end of the app's frame, eframe paints: the
/// editor's turn on the device, but for the wait for its display in the
/// middle, which [`Painting`] marks.
pub fn frame(ctx: &egui::Context) -> gate::ThenPaints {
    let then_paints = gate::frame(TURN);
    paint_mark(ctx, Painting::Editor);
    then_paints
}

/// The window beside the editor's opens: not covered, as far as is known.
pub(crate) fn extra_opens() {
    EXTRA_COVERED.store(false, Ordering::Relaxed);
}

/// Has eframe call `painting` when it paints the window `ctx` draws now.
pub(crate) fn paint_mark(ctx: &egui::Context, painting: Painting) {
    // On the lowest layer, so that all eframe draws comes after it. A
    // pixel wide at least, at any zoom: what covers no pixel is not called.
    let side = (1.0 / ctx.pixels_per_point()).max(1.0);
    let mark = egui::Rect::from_min_size(ctx.viewport_rect().min, egui::Vec2::splat(side));
    ctx.layer_painter(egui::LayerId::background()).add(
        eframe::egui_wgpu::Callback::new_paint_callback(mark, painting),
    );
}

/// The editor's window is covered whole, as the system last said. eframe
/// then gets no picture to draw into and does not wait for one: it ends
/// the frame by submitting what it uploaded, without drawing.
static COVERED: AtomicBool = AtomicBool::new(false);
/// The same of the window beside it ([`Painting::Extra`]).
static EXTRA_COVERED: AtomicBool = AtomicBool::new(false);

/// Draws nothing. eframe calls it at the two points of its painting the
/// gate needs to know: after the frame's uploads, before the wait for the
/// display, and at the start of the drawing after that wait.
pub(crate) enum Painting {
    /// The editor's window.
    Editor,
    /// A window beside it, painted within the editor's frame
    /// (`panel_window.rs`).
    Extra,
}

impl eframe::egui_wgpu::CallbackTrait for Painting {
    fn finish_prepare(
        &self,
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        _encoder: &mut wgpu::CommandEncoder,
        _resources: &mut eframe::egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        // A covered window has no wait and no drawing, so `paint` is not
        // called: the section stays for the submit that ends the frame.
        let covered = match self {
            Self::Editor => &COVERED,
            Self::Extra => &EXTRA_COVERED,
        };
        if !covered.load(Ordering::Relaxed) {
            gate::waits();
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        _pass: &mut wgpu::RenderPass<'static>,
        _resources: &eframe::egui_wgpu::CallbackResources,
    ) {
        gate::draws(TURN);
    }
}

impl<'a> WindowHost<'a> {
    pub fn new(eframe: eframe::EframeWinitApplication<'a>, hub: OutputHub) -> Self {
        Self {
            eframe,
            hub,
            windows: Vec::new(),
            seen: None,
            resizing: None,
        }
    }

    /// Makes the windows match what the editor wants.
    fn sync(&mut self, event_loop: &ActiveEventLoop) {
        let (wanted, gpu) = {
            let mut hub = self.hub.lock();
            // Windows whose surfaces are gone are dropped, here on the
            // main thread.
            for node in std::mem::take(&mut hub.dropped) {
                self.windows.retain(|w| !(w.closing && w.spec.node == node));
                hub.display_px.retain(|d| d.0 != node);
                self.seen = None;
            }
            if hub.display_mhz.is_none() {
                hub.display_mhz = event_loop
                    .primary_monitor()
                    .or_else(|| event_loop.available_monitors().next())
                    .and_then(|m| m.refresh_rate_millihertz());
            }
            if self.seen == Some(hub.version) {
                return;
            }
            self.seen = Some(hub.version);
            (hub.wanted.clone(), hub.gpu.clone())
        };
        for open in &mut self.windows {
            if !open.closing && !wanted.iter().any(|s| s.node == open.spec.node) {
                // Gone from the screen at once; the window itself goes
                // when the show has let go of its surface.
                open.window.set_visible(false);
                open.closing = true;
                let node = open.spec.node;
                self.hub.tell_show(ToShow::Close { node });
            }
        }
        for spec in wanted {
            match self.windows.iter_mut().find(|w| w.spec.node == spec.node) {
                // Wanted again while still closing: opened once the old
                // window is gone.
                Some(open) if open.closing => self.seen = None,
                Some(open) => apply(event_loop, open, spec),
                None => {
                    let Some((instance, _)) = &gpu else { continue };
                    match open(event_loop, instance, &spec) {
                        Ok((window, surface)) => {
                            let place = Place::of(&window);
                            self.hub.set_display_px(spec.node, display_px(&window));
                            self.hub.tell_show(ToShow::Open {
                                node: spec.node,
                                surface,
                                place,
                            });
                            self.windows.push(Open {
                                spec,
                                window,
                                place,
                                closing: false,
                            });
                        }
                        // Tried again when what is wanted changes.
                        Err(e) => log::error!("output window \"{}\": {e}", spec.title),
                    }
                }
            }
        }
    }

    /// An event of one of the output windows; `false` if `id` is not one.
    fn output_event(&mut self, id: WindowId, event: &WindowEvent) -> bool {
        let Some(open) = self.windows.iter_mut().find(|w| w.window.id() == id) else {
            return false;
        };
        let node = open.spec.node;
        match event {
            WindowEvent::Resized(_)
            | WindowEvent::Moved(_)
            | WindowEvent::ScaleFactorChanged { .. }
                if !open.closing =>
            {
                // A drag sends many of these: the show hears of one only
                // when the size or the display changed.
                let place = Place::of(&open.window);
                if place != open.place {
                    open.place = place;
                    self.hub.tell_show(ToShow::Placed { node, place });
                }
                self.hub.set_display_px(node, display_px(&open.window));
            }
            // The editor turns the node's Enabled off (an undoable edit),
            // and the window closes because it is no longer wanted.
            WindowEvent::CloseRequested => self.hub.close_requested(node),
            _ => {}
        }
        true
    }
}

/// Whether eframe answers `event`, of a window of its own, by
/// configuring the window's surface. As eframe 0.37 does
/// (`wgpu_integration.rs`, `on_window_event`): at every resize, and
/// at the first event of another kind after one, which ends the live
/// resize (on macOS a move belongs to it). A redraw is not such an
/// event: eframe paints it without looking at the resize (`run.rs`,
/// `window_event`). The show then holds its
/// frames back for the configure, which would fail if the show
/// submitted meanwhile (`lsr_gpu::gate`). Should eframe come to
/// configure at another moment, that configure can fail as all of
/// them could before.
fn configures(resizing: &mut Option<WindowId>, id: WindowId, event: &WindowEvent) -> bool {
    if matches!(event, WindowEvent::RedrawRequested) {
        return false;
    }
    // eframe may end the app at a close, and waits there for the show's
    // thread to end: with the gate held, the show would wait for the
    // gate, and the two for each other. A configure that fails at a
    // close costs nothing.
    if matches!(event, WindowEvent::CloseRequested | WindowEvent::Destroyed) {
        if *resizing == Some(id) {
            *resizing = None;
        }
        return false;
    }
    let goes_on = matches!(event, WindowEvent::Resized(_))
        || (cfg!(target_os = "macos") && matches!(event, WindowEvent::Moved(_)));
    let ends = !goes_on && *resizing == Some(id);
    if ends {
        *resizing = None;
    }
    // eframe goes by the window's size now, not the event's, and
    // configures nothing for a window without one (minimised). The
    // gate is taken all the same: for nothing then, and not for long.
    let resized = matches!(event, WindowEvent::Resized(_));
    if resized {
        *resizing = Some(id);
    }
    ends || resized
}

/// The size in pixels of the display under `window`.
fn display_px(window: &Window) -> Option<[u32; 2]> {
    let size = window.current_monitor()?.size();
    Some([size.width, size.height])
}

/// Borderless fullscreen on the display the node names; past the last
/// display, on the one the window is on.
fn fullscreen(event_loop: &ActiveEventLoop, spec: &WindowSpec) -> Option<Fullscreen> {
    spec.fullscreen.then(|| {
        let monitor = event_loop.available_monitors().nth(spec.display);
        if monitor.is_none() {
            log::warn!(
                "output window \"{}\": there is no display {}",
                spec.title,
                spec.display
            );
        }
        Fullscreen::Borderless(monitor)
    })
}

fn inner_size(spec: &WindowSpec) -> LogicalSize<f32> {
    LogicalSize::new(spec.size[0].max(64.0), spec.size[1].max(36.0))
}

/// Opens the window of `spec` and makes its surface (here, on the main
/// thread, as Metal requires).
fn open(
    event_loop: &ActiveEventLoop,
    instance: &wgpu::Instance,
    spec: &WindowSpec,
) -> Result<(Arc<Window>, wgpu::Surface<'static>), String> {
    let attributes = Window::default_attributes()
        .with_title(spec.title.clone())
        .with_inner_size(inner_size(spec))
        .with_position(LogicalPosition::new(spec.position[0], spec.position[1]))
        .with_fullscreen(fullscreen(event_loop, spec));
    let window = event_loop
        .create_window(attributes)
        .map_err(|e| e.to_string())?;
    let window = Arc::new(window);
    let surface = instance
        .create_surface(Arc::clone(&window))
        .map_err(|e| e.to_string())?;
    Ok((window, surface))
}

/// Makes an open window follow its node's parameters: only what changed
/// is set, so a window the user moved stays where it was put.
fn apply(event_loop: &ActiveEventLoop, open: &mut Open, spec: WindowSpec) {
    let (old, window) = (&open.spec, &open.window);
    if old.title != spec.title {
        window.set_title(&spec.title);
    }
    if (old.fullscreen, old.display) != (spec.fullscreen, spec.display) {
        window.set_fullscreen(fullscreen(event_loop, &spec));
    }
    if old.size != spec.size {
        let _ = window.request_inner_size(inner_size(&spec));
    }
    if old.position != spec.position {
        window.set_outer_position(LogicalPosition::new(spec.position[0], spec.position[1]));
    }
    open.spec = spec;
}

impl ApplicationHandler<UserEvent> for WindowHost<'_> {
    // eframe may run the app's frame and paint it in any of these. The
    // painting is in sections of the gate ([`frame`]), the last of which
    // ends when eframe has presented: when its handler returns, here.

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.eframe.resumed(event_loop);
        gate::done();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if !self.output_event(id, &event) {
            if let WindowEvent::Occluded(covered) = &event {
                let editors = self.hub.lock().editor.is_none_or(|editor| editor == id);
                let of = if editors { &COVERED } else { &EXTRA_COVERED };
                of.store(*covered, Ordering::Relaxed);
            }
            if configures(&mut self.resizing, id, &event) {
                gate::configures(PATIENCE);
            }
            self.eframe.window_event(event_loop, id, event);
            gate::done();
        }
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: winit::event::StartCause) {
        self.eframe.new_events(event_loop, cause);
        gate::done();
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        if crate::wake::taken(&event) {
            return;
        }
        self.eframe.user_event(event_loop, event);
        gate::done();
    }

    fn device_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        self.eframe.device_event(event_loop, id, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // After the editor's frame, which says what it wants.
        self.sync(event_loop);
        self.eframe.about_to_wait(event_loop);
        gate::done();
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        self.eframe.suspended(event_loop);
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        // eframe drops the app here, and with it the show and its
        // surfaces; the windows go with this handler, after them.
        self.eframe.exiting(event_loop);
        // Here, not after `run_app`, which does not return on macOS's Quit.
        lsr_io::link::leave();
        // The nodes went with the app: their workers take their sources off
        // the network and leave Syphon.
        lsr_ops_img::share_wait_for_workers(std::time::Duration::from_secs(1));
        lsr_io::ndi::leave();
    }

    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        self.eframe.memory_warning(event_loop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(node: u64, title: &str) -> WindowSpec {
        WindowSpec {
            node: NodeId(node),
            title: title.into(),
            size: [960.0, 540.0],
            position: [80.0, 80.0],
            fullscreen: false,
            display: 0,
        }
    }

    /// The main thread looks at its windows only when what is wanted
    /// changed, and the editor says what it wants every frame.
    #[test]
    fn wanting_the_same_windows_again_changes_nothing() {
        let hub = OutputHub::default();
        hub.want(&[spec(1, "a"), spec(2, "b")]);
        let version = hub.lock().version;
        hub.want(&[spec(1, "a"), spec(2, "b")]);
        assert_eq!(hub.lock().version, version);
        hub.want(&[spec(1, "a"), spec(2, "c")]);
        assert_eq!(hub.lock().version, version + 1);
        hub.want(&[]);
        assert_eq!(hub.lock().version, version + 2);
        assert!(hub.lock().wanted.is_empty());
    }

    /// eframe configures its window's surface at a resize and at the
    /// first other event after one; a redraw in between is neither.
    #[test]
    fn the_events_eframe_configures_at_are_told_apart() {
        use winit::dpi::{PhysicalPosition, PhysicalSize};
        let mut resizing = None;
        let mut configures =
            |id: u64, event: &WindowEvent| configures(&mut resizing, WindowId::from(id), event);
        let resized = WindowEvent::Resized(PhysicalSize::new(800, 600));
        let moved = WindowEvent::Moved(PhysicalPosition::new(4, 4));
        let other = WindowEvent::Focused(true);
        assert!(!configures(1, &other), "no resize is going on");
        assert!(configures(1, &resized));
        assert!(!configures(1, &WindowEvent::RedrawRequested));
        assert!(configures(1, &resized));
        assert!(!configures(1, &WindowEvent::RedrawRequested));
        // Another window's events do not end it.
        assert!(!configures(2, &other));
        // On macOS a move belongs to the resize.
        assert_eq!(configures(1, &moved), !cfg!(target_os = "macos"));
        if cfg!(target_os = "macos") {
            assert!(configures(1, &other), "the resize ends: configured again");
        }
        assert!(!configures(1, &other), "and only once");
        // A close during a resize: the gate is not taken, and the resize
        // is over.
        assert!(configures(1, &resized));
        assert!(!configures(1, &WindowEvent::CloseRequested));
        assert!(!configures(1, &other));
    }

    #[test]
    fn close_requests_and_display_sizes_reach_the_editor() {
        let hub = OutputHub::default();
        hub.close_requested(NodeId(3));
        hub.close_requested(NodeId(3));
        assert_eq!(hub.take_close_requests(), [NodeId(3)]);
        assert!(hub.take_close_requests().is_empty());
        assert_eq!(hub.display_px(NodeId(3)), None);
        hub.set_display_px(NodeId(3), Some([1920, 1080]));
        hub.set_display_px(NodeId(3), Some([3840, 2160]));
        assert_eq!(hub.display_px(NodeId(3)), Some([3840, 2160]));
        hub.set_display_px(NodeId(3), None);
        assert_eq!(hub.display_px(NodeId(3)), None);
    }
}
