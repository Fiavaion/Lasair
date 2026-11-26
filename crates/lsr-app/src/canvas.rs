//! Canvas geometry shared by the Patch editor (FR-P1): the canvas↔screen
//! view transform, pan/zoom input and the background grid. Lasair owns its
//! node canvas rather than using a node-graph crate (RESEARCH §5.1).

use egui::{MouseWheelSource, MouseWheelUnit, Pos2, Rect, Response, Stroke, Ui, Vec2};

use crate::theme::Theme;

pub const MIN_ZOOM: f32 = 0.1;
pub const MAX_ZOOM: f32 = 4.0;
/// Grid spacing in canvas units.
const GRID: f32 = 32.0;
/// Every n-th grid line is drawn stronger.
const MAJOR_EVERY: i64 = 8;

/// Canvas-to-screen mapping: `screen = origin + offset + canvas * zoom`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub offset: Vec2,
    pub zoom: f32,
}

impl Default for View {
    fn default() -> Self {
        Self {
            offset: Vec2::ZERO,
            zoom: 1.0,
        }
    }
}

impl View {
    pub fn to_screen(self, origin: Pos2, canvas: Pos2) -> Pos2 {
        origin + self.offset + canvas.to_vec2() * self.zoom
    }

    pub fn to_canvas(self, origin: Pos2, screen: Pos2) -> Pos2 {
        ((screen - origin - self.offset) / self.zoom).to_pos2()
    }

    /// Multiplies the zoom by `factor` (clamped), keeping the canvas point
    /// under `anchor` fixed on screen.
    pub fn zoom_about(&mut self, origin: Pos2, anchor: Pos2, factor: f32) {
        let before = self.to_canvas(origin, anchor);
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.offset = anchor - origin - before.to_vec2() * self.zoom;
    }

    /// Frames `bounds` (canvas units) in a canvas of `size` with a margin,
    /// never zooming in past 100%.
    pub fn fit(&mut self, size: Vec2, bounds: Rect) {
        let margin = 40.0;
        let zoom = ((size.x - 2.0 * margin) / bounds.width().max(1.0))
            .min((size.y - 2.0 * margin) / bounds.height().max(1.0))
            .clamp(MIN_ZOOM, 1.0);
        self.zoom = zoom;
        self.offset = size / 2.0 - bounds.center().to_vec2() * zoom;
    }

    /// Pans on background drags (primary or middle); scrolls, pinches and
    /// wheel steps while `background` is hovered, as [`scroll_action`]
    /// decides, with the user's [`set_wheel_pans`] choice.
    pub fn handle_input(&mut self, ui: &Ui, background: &Response, origin: Pos2) {
        if background.dragged_by(egui::PointerButton::Middle)
            || background.dragged_by(egui::PointerButton::Primary)
        {
            self.offset += background.drag_delta();
        }
        let Some(pointer) = background.hover_pos() else {
            return;
        };
        // The last wheel event's unit: egui keeps smoothing a wheel step
        // over the frames after its event.
        let memory = background.id.with("lsr-wheel-unit");
        let mut wheel = ui.data(|d| d.get_temp::<MouseWheelUnit>(memory));
        let (zoom, scroll, source, ctrl) = ui.input(|i| {
            for e in &i.raw.events {
                if let egui::Event::MouseWheel { unit, .. } = e {
                    wheel = Some(*unit);
                }
            }
            (
                i.zoom_delta(),
                i.smooth_scroll_delta(),
                i.scroll_source().unwrap_or(MouseWheelSource::Unknown),
                i.modifiers.ctrl || i.modifiers.command,
            )
        });
        if let Some(unit) = wheel {
            ui.data_mut(|d| d.insert_temp(memory, unit));
        }
        let unit = wheel.unwrap_or(MouseWheelUnit::Line);
        let device = scroll_device(source, unit, wheel_pans(ui.ctx()));
        match scroll_action(zoom, scroll, device, ctrl) {
            Some(Scroll::Zoom(factor)) => self.zoom_about(origin, pointer, factor),
            Some(Scroll::Pan(by)) => self.offset += by,
            None => {}
        }
    }
}

fn wheel_pans_id() -> egui::Id {
    egui::Id::unique("lsr-wheel-pans")
}

/// The user's choice that a line-step wheel pans every canvas instead of
/// zooming (for Windows touchpads, which report line steps); off unless
/// set. The app sets it from its settings.
pub fn set_wheel_pans(ctx: &egui::Context, pans: bool) {
    // Called every frame: stored only when it changes (storing allocates).
    if wheel_pans(ctx) != pans {
        ctx.data_mut(|d| d.insert_temp(wheel_pans_id(), pans));
    }
}

fn wheel_pans(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp(wheel_pans_id())).unwrap_or(false)
}

/// What a scroll is taken to come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDevice {
    /// Fingers on a trackpad (or a Magic Mouse): scrolling pans.
    Trackpad,
    /// A stepped mouse wheel: scrolling zooms.
    Wheel,
}

/// The device behind a scroll. macOS says which it is (egui's
/// [`MouseWheelSource`]). Elsewhere the source is unknown: pixel deltas
/// come from trackpads, line steps from wheels, except that Windows
/// reports precision touchpads as line steps too (winit's `WM_MOUSEWHEEL`),
/// so `wheel_pans` lets the user say line steps should pan.
pub fn scroll_device(
    source: MouseWheelSource,
    unit: MouseWheelUnit,
    wheel_pans: bool,
) -> ScrollDevice {
    match source {
        MouseWheelSource::Trackpad | MouseWheelSource::Momentum => ScrollDevice::Trackpad,
        _ if wheel_pans => ScrollDevice::Trackpad,
        MouseWheelSource::Wheel => ScrollDevice::Wheel,
        _ => match unit {
            MouseWheelUnit::Point => ScrollDevice::Trackpad,
            MouseWheelUnit::Line | MouseWheelUnit::Page => ScrollDevice::Wheel,
        },
    }
}

/// What a frame's scrolling does to the view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scroll {
    /// Move the canvas by this many points.
    Pan(Vec2),
    /// Multiply the zoom by this, about the pointer.
    Zoom(f32),
}

/// Zoom per point of wheel scroll.
const WHEEL_ZOOM: f32 = 0.002;

/// The view change for a frame's input. `zoom` is egui's zoom delta: a
/// pinch, or Ctrl (Windows, Linux) / Cmd (macOS) + scroll, which egui
/// already turns into zoom. `scroll` is the remaining scroll in points
/// (egui turns Shift + wheel into a sideways scroll); `ctrl` is Ctrl or
/// Cmd held, so Ctrl + scroll zooms on macOS too. A trackpad pans; a wheel
/// zooms, except a sideways-only scroll (Shift + wheel, a tilting wheel),
/// which pans.
pub fn scroll_action(zoom: f32, scroll: Vec2, device: ScrollDevice, ctrl: bool) -> Option<Scroll> {
    if zoom != 1.0 {
        return Some(Scroll::Zoom(zoom));
    }
    if scroll == Vec2::ZERO {
        return None;
    }
    if ctrl {
        return Some(Scroll::Zoom(((scroll.x + scroll.y) * WHEEL_ZOOM).exp()));
    }
    Some(match device {
        ScrollDevice::Trackpad => Scroll::Pan(scroll),
        ScrollDevice::Wheel if scroll.y == 0.0 => Scroll::Pan(scroll),
        ScrollDevice::Wheel => Scroll::Zoom((scroll.y * WHEEL_ZOOM).exp()),
    })
}

/// Paints the background and grid in `ui`'s theme.
pub fn paint_grid(ui: &Ui, painter: &egui::Painter, rect: Rect, origin: Pos2, view: View) {
    let theme = Theme::of(ui);
    painter.rect_filled(rect, 0.0, theme.canvas);
    let step = GRID * view.zoom;
    if step < 6.0 {
        return;
    }
    let (base, major) = (theme.grid, theme.grid_major);
    let min = view.to_canvas(origin, rect.min);
    let max = view.to_canvas(origin, rect.max);
    for i in (min.x / GRID).floor() as i64..=(max.x / GRID).ceil() as i64 {
        let x = view.to_screen(origin, Pos2::new(i as f32 * GRID, 0.0)).x;
        let colour = if i.rem_euclid(MAJOR_EVERY) == 0 {
            major
        } else {
            base
        };
        painter.vline(x, rect.y_range(), Stroke::new(1.0, colour));
    }
    for i in (min.y / GRID).floor() as i64..=(max.y / GRID).ceil() as i64 {
        let y = view.to_screen(origin, Pos2::new(0.0, i as f32 * GRID)).y;
        let colour = if i.rem_euclid(MAJOR_EVERY) == 0 {
            major
        } else {
            base
        };
        painter.hline(rect.x_range(), y, Stroke::new(1.0, colour));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Pos2, b: Pos2) -> bool {
        (a - b).length() < 1e-3
    }

    #[test]
    fn screen_canvas_round_trip() {
        let view = View {
            offset: Vec2::new(13.0, -7.0),
            zoom: 1.75,
        };
        let origin = Pos2::new(400.0, 300.0);
        let p = Pos2::new(-21.5, 88.0);
        assert!(close(view.to_canvas(origin, view.to_screen(origin, p)), p));
    }

    #[test]
    fn zoom_keeps_anchor_fixed() {
        let mut view = View {
            offset: Vec2::new(40.0, 10.0),
            zoom: 1.0,
        };
        let origin = Pos2::new(500.0, 400.0);
        let anchor = Pos2::new(620.0, 333.0);
        let under = view.to_canvas(origin, anchor);
        view.zoom_about(origin, anchor, 2.5);
        assert_eq!(view.zoom, 2.5);
        assert!(close(view.to_screen(origin, under), anchor));
    }

    #[test]
    fn zoom_is_clamped() {
        let mut view = View::default();
        view.zoom_about(Pos2::ZERO, Pos2::ZERO, 1000.0);
        assert_eq!(view.zoom, MAX_ZOOM);
        view.zoom_about(Pos2::ZERO, Pos2::ZERO, 1e-6);
        assert_eq!(view.zoom, MIN_ZOOM);
    }

    #[test]
    fn fit_frames_the_bounds() {
        let mut view = View::default();
        let size = Vec2::new(800.0, 600.0);
        let bounds = Rect::from_min_max(Pos2::new(-100.0, 0.0), Pos2::new(1500.0, 400.0));
        view.fit(size, bounds);
        let origin = Pos2::ZERO;
        let (a, b) = (
            view.to_screen(origin, bounds.min),
            view.to_screen(origin, bounds.max),
        );
        assert!(
            (a.x - 40.0).abs() < 0.01 && (b.x - 760.0).abs() < 0.01,
            "{a:?} {b:?}"
        );
        assert!(a.y > 40.0 && b.y < 560.0);
        // A small patch is centred at 100%, not magnified.
        view.fit(
            size,
            Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 50.0)),
        );
        assert_eq!(view.zoom, 1.0);
        assert_eq!(
            view.to_screen(origin, Pos2::new(50.0, 25.0)),
            Pos2::new(400.0, 300.0)
        );
    }

    #[test]
    fn scroll_device_follows_the_platform_report() {
        use MouseWheelSource as S;
        use MouseWheelUnit as U;
        // macOS reports the source.
        assert_eq!(
            scroll_device(S::Trackpad, U::Point, false),
            ScrollDevice::Trackpad
        );
        assert_eq!(
            scroll_device(S::Momentum, U::Point, false),
            ScrollDevice::Trackpad
        );
        assert_eq!(scroll_device(S::Wheel, U::Line, false), ScrollDevice::Wheel);
        // Elsewhere: pixel deltas are a trackpad, line steps a wheel...
        assert_eq!(
            scroll_device(S::Unknown, U::Point, false),
            ScrollDevice::Trackpad
        );
        assert_eq!(
            scroll_device(S::Unknown, U::Line, false),
            ScrollDevice::Wheel
        );
        assert_eq!(
            scroll_device(S::Unknown, U::Page, false),
            ScrollDevice::Wheel
        );
        // ...unless the user says line steps pan (Windows touchpads).
        assert_eq!(
            scroll_device(S::Unknown, U::Line, true),
            ScrollDevice::Trackpad
        );
        assert_eq!(
            scroll_device(S::Wheel, U::Line, true),
            ScrollDevice::Trackpad
        );
    }

    #[test]
    fn trackpads_pan_wheels_zoom_pinches_always_zoom() {
        let down = Vec2::new(0.0, -30.0);
        let side = Vec2::new(-30.0, 0.0);
        let diagonal = Vec2::new(12.0, -5.0);
        // Two-finger scroll pans, in any direction.
        assert_eq!(
            scroll_action(1.0, down, ScrollDevice::Trackpad, false),
            Some(Scroll::Pan(down))
        );
        assert_eq!(
            scroll_action(1.0, diagonal, ScrollDevice::Trackpad, false),
            Some(Scroll::Pan(diagonal))
        );
        // A stepped wheel zooms: scrolling down (negative) zooms out.
        match scroll_action(1.0, down, ScrollDevice::Wheel, false) {
            Some(Scroll::Zoom(f)) => assert!(f < 1.0, "{f}"),
            other => panic!("{other:?}"),
        }
        // Shift + wheel arrives sideways: it pans.
        assert_eq!(
            scroll_action(1.0, side, ScrollDevice::Wheel, false),
            Some(Scroll::Pan(side))
        );
        // A pinch or Ctrl/Cmd + scroll zooms on any device, ignoring scroll.
        for device in [ScrollDevice::Trackpad, ScrollDevice::Wheel] {
            assert_eq!(
                scroll_action(1.1, down, device, false),
                Some(Scroll::Zoom(1.1))
            );
            assert_eq!(scroll_action(1.0, Vec2::ZERO, device, false), None);
            // Ctrl + scroll that egui left as scroll (Ctrl on macOS) zooms.
            match scroll_action(1.0, down, device, true) {
                Some(Scroll::Zoom(f)) => assert!(f < 1.0, "{f}"),
                other => panic!("{other:?}"),
            }
        }
    }
}
