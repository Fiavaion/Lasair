//! The project's Panel in a window of its own beside the editor (FR-P6):
//! View > Panel Window, or `--panel-window`. It shows the Panel perform
//! mode shows (`panel.rs`), in the same large widgets, while the editor
//! stays as it is: on a second screen it is the performer's, and beside a
//! kiosk's Viewer it is the show's controls.
//!
//! The window is one of egui's, drawn within the editor's frame: eframe
//! opens it, configures its surface and paints it from
//! `show_viewport_immediate`. So the GPU's gate (`lsr_gpu::gate`) is held
//! here as it is around the editor's own painting (`output_windows.rs`).

use egui::{ViewportBuilder, ViewportId};
use lsr_gpu::gate::editor as gate;

use crate::output_windows::{PATIENCE, Painting, TURN, extra_opens, paint_mark};
use crate::panel::PanelView;
use crate::session::Session;
use crate::settings::WindowGeometry;

/// The window's size when nothing is kept, in points.
const DEFAULT_SIZE: [f32; 2] = [720.0, 480.0];

/// Passes of the editor's after which its window is on the screen: eframe
/// shows it once the first has been painted.
const EDITOR_UP: u64 = 3;

/// See the module docs.
#[derive(Debug, Default)]
pub struct PanelWindow {
    pub open: bool,
    /// How it was opened: the same for as long as it is open, as a change
    /// would move the window back.
    opened: Option<ViewportBuilder>,
}

impl PanelWindow {
    pub fn new(open: bool) -> Self {
        Self { open, opened: None }
    }

    fn id() -> ViewportId {
        ViewportId::from_hash_of("lsr-panel-window")
    }

    /// Draws the window while it is open; call within the editor's frame.
    /// Opens it at `kept`, if that is on one of the screens of `main` (the
    /// editor's window), and returns where it is now, to keep. A kiosk's
    /// (`kiosk`) does not close: nothing there could open it again.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        main: Option<&winit::window::Window>,
        mut engine: Option<&mut Session>,
        view: &mut PanelView,
        kept: Option<WindowGeometry>,
        kiosk: bool,
    ) -> Option<WindowGeometry> {
        if !self.open {
            self.opened = None;
            return kept;
        }
        let opening = self.opened.is_none();
        if opening && ctx.cumulative_pass_nr() < EDITOR_UP {
            // `--panel-window`: the editor's own window would come up over
            // it, and a covered window is given nothing to draw into.
            ctx.request_repaint();
            return kept;
        }
        let builder = self
            .opened
            .get_or_insert_with(|| builder(kept, main, ctx.zoom_factor()))
            .clone();
        // However this ends, the gate is free again (egui panics if the
        // system gives no window, and the show would wait for ever).
        let _free = Free;
        if opening {
            // eframe makes the window and configures its surface first.
            extra_opens();
            gate::configures(PATIENCE);
        }
        let (mut place, mut close) = (kept, false);
        ctx.show_viewport_immediate(Self::id(), builder, |ui, class| {
            gate::done();
            paint_mark(ui.ctx(), Painting::Extra);
            draw(ui, engine.as_deref_mut(), view);
            if class == egui::ViewportClass::EmbeddedWindow {
                return;
            }
            ui.input(|i| {
                let v = i.viewport();
                close = v.close_requested();
                place = crate::layout::observe(
                    kept,
                    v.inner_rect,
                    v.outer_rect,
                    false,
                    v.minimized == Some(true) || v.fullscreen == Some(true),
                    i.pixels_per_point() / v.native_pixels_per_point.unwrap_or(1.0),
                );
            });
            // eframe paints when this returns: a section for the uploads,
            // up to the wait for the display, and one for the drawing.
            gate::draws(TURN);
        });
        if close && !kiosk {
            self.open = false;
            self.opened = None;
        }
        place
    }
}

/// Lets go of the gate when dropped.
struct Free;

impl Drop for Free {
    fn drop(&mut self) {
        gate::done();
    }
}

/// The project's Panel, or how to get one.
fn draw(ui: &mut egui::Ui, engine: Option<&mut Session>, view: &mut PanelView) {
    let panel = engine
        .as_ref()
        .and_then(|e| lsr_ops_cmp::panel::perform(e.network(), e.registry()));
    let frame = egui::Frame::central_panel(ui.style()).inner_margin(16.0);
    egui::CentralPanel::default()
        .frame(frame)
        .show(ui, |ui| match (engine, panel) {
            (Some(engine), Some(panel)) => view.ui(ui, engine, panel, true),
            _ => crate::app::placeholder(ui, crate::app::NO_PANEL),
        });
}

/// The window as it opens. `kept` is in the system's points; egui's are
/// `zoom` of those.
fn builder(
    kept: Option<WindowGeometry>,
    main: Option<&winit::window::Window>,
    zoom: f32,
) -> ViewportBuilder {
    let size = kept.map_or(DEFAULT_SIZE, |w| w.size);
    let builder = ViewportBuilder::default()
        .with_title("Lasair Panel")
        .with_inner_size([size[0] / zoom, size[1] / zoom])
        .with_min_inner_size([240.0 / zoom, 160.0 / zoom]);
    let position = kept
        .and_then(|w| w.position)
        .filter(|p| main.is_some_and(|main| on_a_screen(main, *p, size)));
    match position {
        Some([x, y]) => builder.with_position([x / zoom, y / zoom]),
        None => builder,
    }
}

/// Whether a window at `position` can be reached on one of the screens
/// there are now, all in the system's points.
fn on_a_screen(main: &winit::window::Window, position: [f32; 2], size: [f32; 2]) -> bool {
    let screens: Vec<[i32; 4]> = main
        .available_monitors()
        .map(|m| {
            let scale = m.scale_factor();
            let (p, s) = (
                m.position().to_logical::<i32>(scale),
                m.size().to_logical::<i32>(scale),
            );
            [p.x, p.y, s.width, s.height]
        })
        .collect();
    let [x, y] = position.map(|v| v as i32);
    crate::layout::on_a_screen([x, y, size[0] as i32, size[1] as i32], &screens)
}

#[cfg(test)]
mod tests {
    use lsr_core::graph::{Edit, Node};

    use super::*;

    /// egui without a system's windows draws it inside the editor's: what
    /// it shows can be read there.
    fn frame(window: &mut PanelWindow, engine: &mut Session, view: &mut PanelView) -> String {
        let ctx = egui::Context::default();
        let kept = Some(WindowGeometry {
            size: [500.0, 400.0],
            position: None,
            maximized: false,
        });
        let mut text = String::new();
        // A window of egui's is measured first and drawn the frame after.
        for _ in 0..EDITOR_UP + 3 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let place = window.show(ui.ctx(), None, Some(engine), view, kept, false);
                assert_eq!(place, kept, "what is kept stays");
            });
            out.textures_delta.clear();
            text.clear();
            for clipped in &out.shapes {
                if let egui::Shape::Text(t) = &clipped.shape {
                    text += t.galley.text();
                    text.push('\n');
                }
            }
        }
        text
    }

    #[test]
    fn it_shows_the_projects_panel_while_it_is_open() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (mut window, mut view) = (PanelWindow::default(), PanelView::default());
        assert_eq!(frame(&mut window, &mut e, &mut view), "", "closed");
        window.open = true;
        let text = frame(&mut window, &mut e, &mut view);
        assert!(text.contains("no Panel"), "{text}");
        let panel = e.alloc_id();
        let mut node = Node::new(panel, "cmp.panel", "panel1");
        let title = lsr_core::graph::Param::constant(serde_json::json!("My desk"));
        node.params.insert("title".into(), title);
        e.edit("add", [Edit::AddNode { node }]).unwrap();
        let text = frame(&mut window, &mut e, &mut view);
        assert!(text.contains("My desk"), "{text}");
        window.open = false;
        assert_eq!(frame(&mut window, &mut e, &mut view), "", "closed again");
        assert!(window.opened.is_none(), "opened anew next time");
    }

    #[test]
    fn it_opens_where_it_was_left_unless_no_screen_is_there() {
        let kept = WindowGeometry {
            size: [600.0, 300.0],
            position: Some([2000.0, 40.0]),
            maximized: false,
        };
        // Points of egui's at 200% are two of the system's.
        let b = builder(Some(kept), None, 2.0);
        assert_eq!(b.inner_size, Some(egui::vec2(300.0, 150.0)));
        assert_eq!(b.position, None, "no screen is known");
        let b = builder(None, None, 1.0);
        assert_eq!(b.inner_size, Some(DEFAULT_SIZE.into()));
    }
}
