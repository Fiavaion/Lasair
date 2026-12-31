//! The window layout kept between runs (audit D3): the dock's tabs and
//! panel sizes and the main window's size, place and maximised state, in
//! the user settings (`[window]`, `[dock]` in `ui.toml`), never in a
//! project.
//!
//! Restored at start (`main.rs` gives the window its size and place, the
//! app its dock); a saved place that is on no screen any more is moved back
//! onto the main screen, and a layout that does not parse or names a tab
//! this version does not have gives the default layout, without a dialog.
//! Kept as the user changes it: each frame compares a few numbers; when
//! something changed and then stayed still for [`SETTLE`] (a drag or a
//! resize ended), the settings are written on a worker. Not in kiosk or
//! smoke runs.
//!
//! On macOS the window system reports "maximised" (zoomed) only when the
//! window opens, so there the zoomed window is kept as its size and place.

use std::time::{Duration, Instant};

use egui::{Context, Rect};

use crate::app::Tab;
use crate::dock::DockState;
use crate::settings::{DockLayout, UiSettings, WindowGeometry};

/// How long the layout must stay unchanged before it is written.
pub const SETTLE: Duration = Duration::from_secs(1);
/// The main window's size when nothing is saved, in points.
pub const DEFAULT_SIZE: [f32; 2] = [1440.0, 900.0];

/// The tabs every layout has; the `OPTIONAL` ones open from the View menu.
/// A new tab goes in one of the two (the tests count them).
const REQUIRED: [Tab; 8] = [
    Tab::Patch,
    Tab::Stage,
    Tab::Outputs,
    Tab::Timeline,
    Tab::Parameters,
    Tab::Viewer,
    Tab::Operators,
    Tab::Platform,
];
/// The Palette is in the default layout, and a layout saved before it
/// existed opens it from the View menu.
const OPTIONAL: [Tab; 4] = [Tab::Textport, Tab::Learn, Tab::Assistant, Tab::Palette];

/// A tab's id in the settings file (stable: never rename one).
pub fn tab_id(tab: &Tab) -> &'static str {
    match tab {
        Tab::Patch => "patch",
        Tab::Stage => "stage",
        Tab::Outputs => "outputs",
        Tab::Timeline => "timeline",
        Tab::Parameters => "parameters",
        Tab::Viewer => "viewer",
        Tab::Operators => "operators",
        Tab::Platform => "platform",
        Tab::Textport => "textport",
        Tab::Learn => "learn",
        Tab::Assistant => "assistant",
        Tab::Palette => "palette",
    }
}

fn parse_tab(id: &str) -> Option<Tab> {
    REQUIRED
        .iter()
        .chain(&OPTIONAL)
        .find(|t| tab_id(t) == id)
        .copied()
}

/// The layout a new user sees: the picture stays in sight above the
/// parameters that change it.
pub fn default_dock() -> DockState<Tab> {
    DockState::new(
        vec![Tab::Operators, Tab::Palette, Tab::Platform],
        vec![Tab::Viewer],
        vec![Tab::Timeline],
        vec![Tab::Patch, Tab::Stage, Tab::Outputs],
    )
    .with_lower(Vec::new(), vec![Tab::Parameters])
}

/// The saved dock, or the default one when there is none or it is not
/// whole (logged, no dialog).
pub fn restore_dock(saved: Option<&DockLayout>) -> DockState<Tab> {
    let Some(layout) = saved else {
        return default_dock();
    };
    DockState::from_layout(layout, parse_tab, &REQUIRED).unwrap_or_else(|| {
        log::info!("settings: the saved dock layout does not fit this version; using the default");
        default_dock()
    })
}

/// The window's place from what egui reports this frame (`inner` and
/// `outer` in points, `zoom` the interface scale), given what was kept:
/// a minimised or full-screen window keeps the last place, and a maximised
/// one keeps its size from before it was maximised.
pub fn observe(
    kept: Option<WindowGeometry>,
    inner: Option<Rect>,
    outer: Option<Rect>,
    maximized: bool,
    hidden: bool,
    zoom: f32,
) -> Option<WindowGeometry> {
    if hidden {
        return kept;
    }
    let round = |v: egui::Vec2| [(v.x * zoom).round(), (v.y * zoom).round()];
    let (Some(inner), Some(outer)) = (inner, outer) else {
        return kept;
    };
    let seen = WindowGeometry {
        size: round(inner.size()),
        position: Some(round(outer.min.to_vec2())),
        maximized: false,
    };
    if maximized {
        return Some(WindowGeometry {
            maximized: true,
            ..kept.unwrap_or(seen)
        });
    }
    Some(seen)
}

/// Whether a window (`[x, y, width, height]`, physical pixels) can be
/// reached on one of `monitors`: a piece of its title bar at least 100
/// pixels wide (or the whole width of a narrower window) and 16 high is on
/// a screen.
pub fn on_a_screen(window: [i32; 4], monitors: &[[i32; 4]]) -> bool {
    let [x, y, w, _] = window;
    let bar = [x, y, w, 32];
    let need_w = w.clamp(1, 100);
    monitors.iter().any(|m| {
        let ox = (bar[0] + bar[2]).min(m[0] + m[2]) - bar[0].max(m[0]);
        let oy = (bar[1] + bar[3]).min(m[1] + m[3]) - bar[1].max(m[1]);
        ox >= need_w && oy >= 16
    })
}

/// Moves the window back onto the main screen if the place it opened at
/// is on none (a screen was unplugged). Call once, at start.
pub fn keep_on_screen(cc: &eframe::CreationContext<'_>, zoom: f32) {
    let Some(window) = cc.winit_window() else {
        return;
    };
    let Ok(pos) = window.outer_position() else {
        return; // Wayland: the system places windows.
    };
    let size = window.outer_size();
    let monitors: Vec<[i32; 4]> = window
        .available_monitors()
        .map(|m| {
            let (p, s) = (m.position(), m.size());
            [p.x, p.y, s.width as i32, s.height as i32]
        })
        .collect();
    let rect = [pos.x, pos.y, size.width as i32, size.height as i32];
    if monitors.is_empty() || on_a_screen(rect, &monitors) {
        return;
    }
    let main = window
        .primary_monitor()
        .or_else(|| window.available_monitors().next());
    let Some(main) = main else { return };
    log::info!("the saved window place is on no screen; moving it to the main screen");
    let ppp = window.scale_factor() as f32 * zoom;
    let p = main.position();
    cc.egui_ctx
        .send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
            (p.x as f32 + 48.0) / ppp,
            (p.y as f32 + 48.0) / ppp,
        )));
}

/// Follows the layout and writes it to the settings when it settles.
#[derive(Debug)]
pub struct LayoutKeeper {
    on: bool,
    revision: u64,
    sizes: [f32; crate::dock::SIZES],
    /// When the layout last changed, while that change is not written.
    changed: Option<Instant>,
}

impl LayoutKeeper {
    /// `on` is false in kiosk and smoke runs: nothing is kept.
    pub fn new(on: bool, dock: &DockState<Tab>) -> Self {
        Self {
            on,
            revision: dock.revision(),
            sizes: dock.sizes(),
            changed: None,
        }
    }

    /// Keeps where the Panel window is, as [`Self::frame`] does the rest.
    pub fn panel_window(
        &mut self,
        place: Option<WindowGeometry>,
        settings: &mut UiSettings,
        now: Instant,
    ) {
        if self.on && place != settings.panel_window {
            settings.panel_window = place;
            self.changed = Some(now);
        }
    }

    /// Once per frame, after the dock is drawn.
    pub fn frame(
        &mut self,
        ctx: &Context,
        dock: &DockState<Tab>,
        settings: &mut UiSettings,
        now: Instant,
    ) {
        if !self.on {
            return;
        }
        let (inner, outer, maximized, hidden) = ctx.input(|i| {
            let v = i.viewport();
            (
                v.inner_rect,
                v.outer_rect,
                // Reported only at start on macOS (see the module notes).
                !cfg!(target_os = "macos") && v.maximized == Some(true),
                v.minimized == Some(true) || v.fullscreen == Some(true),
            )
        });
        let window = observe(
            settings.window,
            inner,
            outer,
            maximized,
            hidden,
            ctx.zoom_factor(),
        );
        let mut changed = window != settings.window;
        settings.window = window;
        if dock.revision() != self.revision || dock.sizes() != self.sizes {
            self.revision = dock.revision();
            self.sizes = dock.sizes();
            settings.dock = Some(dock.layout(tab_id));
            changed = true;
        }
        if changed {
            self.changed = Some(now);
        }
        if let Some(at) = self.changed {
            let waited = now.saturating_duration_since(at);
            if waited >= SETTLE {
                self.changed = None;
                settings.save();
            } else {
                ctx.request_repaint_after(SETTLE - waited);
            }
        }
    }

    /// At exit: writes a change that had not settled yet (on this thread,
    /// as the app is closing and a worker could be cut off).
    pub fn finish(&mut self, settings: &UiSettings) {
        if self.on && self.changed.take().is_some() {
            settings.save_now();
        }
    }
}

/// Settings > Reset window layout: the default dock now, and the default
/// window size; the next start uses the system's placement.
pub fn reset(ctx: &Context, dock: &mut DockState<Tab>, settings: &mut UiSettings) {
    *dock = default_dock();
    settings.window = None;
    settings.panel_window = None;
    settings.dock = None;
    settings.save();
    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
    let zoom = ctx.zoom_factor();
    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
        DEFAULT_SIZE[0] / zoom,
        DEFAULT_SIZE[1] / zoom,
    )));
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};

    #[test]
    fn every_tab_has_one_id_and_parses_back() {
        let all: Vec<Tab> = REQUIRED.iter().chain(&OPTIONAL).copied().collect();
        for t in &all {
            assert_eq!(parse_tab(tab_id(t)), Some(*t));
        }
        let mut ids: Vec<&str> = all.iter().map(tab_id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 12, "every tab once: {ids:?}");
        assert_eq!(parse_tab("Patch"), None, "ids are exact");
    }

    #[test]
    fn the_default_layout_survives_the_settings_file() {
        let dock = default_dock();
        let layout = dock.layout(tab_id);
        let mut s = UiSettings::default();
        s.dock = Some(layout);
        let dir = std::env::temp_dir().join(format!("lsr-layout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ui.toml");
        std::fs::write(&path, s.to_toml()).unwrap();
        let back = UiSettings::load(path);
        let restored = restore_dock(back.dock.as_ref());
        assert_eq!(restored.layout(tab_id), dock.layout(tab_id));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A layout from a later version (an unknown tab) or with a tab
    /// missing is the default layout.
    #[test]
    fn a_malformed_or_unknown_layout_loads_as_the_default() {
        let default = default_dock().layout(tab_id);
        let mut unknown = default.clone();
        unknown.areas[0].push("spectrum".into());
        assert_eq!(restore_dock(Some(&unknown)).layout(tab_id), default);
        let mut missing = default.clone();
        missing.areas[3].retain(|t| t != "patch");
        assert_eq!(restore_dock(Some(&missing)).layout(tab_id), default);
        assert_eq!(restore_dock(None).layout(tab_id), default);
        // The optional tabs may be open in a saved layout.
        let mut learn = default.clone();
        learn.areas[1].push("learn".into());
        assert_eq!(restore_dock(Some(&learn)).layout(tab_id), learn);
    }

    #[test]
    fn the_window_place_is_kept_in_logical_pixels() {
        let inner = Some(Rect::from_min_size(pos2(110.0, 140.0), vec2(700.0, 450.0)));
        let outer = Some(Rect::from_min_size(pos2(100.0, 100.0), vec2(720.0, 500.0)));
        // At a 200% interface scale egui's points are half the size.
        let g = observe(None, inner, outer, false, false, 2.0).unwrap();
        assert_eq!(g.size, [1400.0, 900.0]);
        assert_eq!(g.position, Some([200.0, 200.0]));
        assert!(!g.maximized);
        // Maximised: the size from before is kept, with the flag.
        let max = Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0)));
        let m = observe(Some(g), max, max, true, false, 1.0).unwrap();
        assert_eq!(
            (m.size, m.position, m.maximized),
            (g.size, g.position, true)
        );
        // Minimised or full screen: nothing changes.
        assert_eq!(observe(Some(g), max, max, false, true, 1.0), Some(g));
        assert_eq!(observe(None, None, None, false, false, 1.0), None);
    }

    #[test]
    fn a_window_on_no_screen_is_noticed() {
        let main = [0, 0, 1920, 1080];
        let left = [-1280, 0, 1280, 1024];
        assert!(on_a_screen([100, 100, 1440, 900], &[main]));
        assert!(on_a_screen([-1200, 50, 800, 600], &[main, left]));
        // The second screen was unplugged.
        assert!(!on_a_screen([-1200, 50, 800, 600], &[main]));
        // Only a sliver of the title bar shows: not reachable.
        assert!(!on_a_screen([1900, 100, 800, 600], &[main]));
        // The title bar above the top of the screen.
        assert!(!on_a_screen([100, -600, 800, 600], &[main]));
        assert!(on_a_screen([100, -10, 800, 600], &[main]));
    }
}
