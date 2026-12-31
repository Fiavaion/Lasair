//! Named colours for what the app paints itself (the Patch canvas, wires,
//! comments, the output mapping editor, and the coloured text and marks of
//! the other views), in a dark and a light set chosen from
//! `ui.visuals().dark_mode`. Widgets keep egui's own visuals, but for the
//! colours of plain and weak text ([`readable_text`]).
//!
//! Every text colour here is checked against the fill it is drawn on for
//! WCAG 2 contrast (4.5:1 for normal text) in both sets; see the tests.
//! Wire colours are the colour-blind-safe set in `crate::wires`, the same
//! in both sets; on the light canvas each wire and socket gets a dark
//! casing so it keeps 3:1 against the background.

use egui::{Color32, Ui};
use lsr_core::registry::{OpFamily, WireType};

/// Colours of the views other files paint, named here so the whole app
/// reads one theme.
#[derive(Debug, Clone, Copy)]
pub struct ViewColours {
    /// Channel plot lines (`channels.rs`), in order.
    pub channels: [Color32; 6],
    /// Merge view: a resolved item (`merge.rs`).
    pub ok: Color32,
    /// Project diff (`diff_view.rs`).
    pub diff_added: Color32,
    pub diff_removed: Color32,
    pub diff_changed: Color32,
    pub diff_same: Color32,
    pub diff_line: Color32,
    /// Control mappings (`mappings.rs`): learning, and mapped.
    pub learn_active: Color32,
    pub learn_mapped: Color32,
    /// AI host routes (`ai_hosts.rs`): local only, and cloud; text on them.
    pub route_local: Color32,
    pub route_cloud: Color32,
    pub on_route: Color32,
    /// Model licence badges (`models_panel.rs`); text on them.
    pub licence_safe: Color32,
    pub licence_restricted: Color32,
    pub licence_noncommercial: Color32,
    pub on_licence: Color32,
    /// Stage clip states (`stage.rs`).
    pub clip_playing: Color32,
    pub clip_queued: Color32,
    /// A clip's label on either fill.
    pub on_clip: Color32,
    /// Timeline (`timeline.rs`).
    pub playhead: Color32,
    pub marker: Color32,
    pub cue: Color32,
    pub meter: Color32,
    pub shadow: Color32,
    pub keyframe_outline: Color32,
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    /// The canvas background and its grid.
    pub canvas: Color32,
    pub grid: Color32,
    pub grid_major: Color32,
    /// Quiet text on the canvas (zoom level, empty-patch hint).
    pub weak_text: Color32,
    /// Error text on the canvas or a panel (the canvas status line).
    pub error_text: Color32,
    /// Warning text and outlines on a panel or a badge.
    pub warning_text: Color32,

    /// Node body, outline and the text on the body.
    pub node_body: Color32,
    pub node_border: Color32,
    pub node_text: Color32,
    pub node_weak_text: Color32,
    /// Header fill by operator family, in [`FAMILIES`] order.
    pub headers: [Color32; 8],
    /// The node name on its header.
    pub header_text: Color32,

    /// Selected nodes and comments, the keyboard focus ring, the wire
    /// being made.
    pub selection: Color32,
    /// The box of a box selection.
    pub selection_fill: Color32,
    /// The active node (the one the panels show).
    pub active: Color32,
    /// A node in error: outline and mark; the mark's text.
    pub error: Color32,
    pub on_error: Color32,

    /// Wire and socket colour by type, in `crate::wires::ALL` order.
    pub wires: [Color32; 6],
    /// Drawn under every wire and around every socket where the wire
    /// colours alone are too light for the canvas; transparent for none.
    pub wire_casing: Color32,

    /// Comment boxes.
    pub comment_body: Color32,
    pub comment_header: Color32,
    pub comment_border: Color32,
    pub comment_grip: Color32,
    pub comment_text: Color32,
    pub comment_weak_text: Color32,

    /// The overview in the canvas corner and its view rectangle.
    pub minimap_bg: Color32,
    pub minimap_view: Color32,
    /// The key hint box on the focused canvas.
    pub hint_bg: Color32,
    pub hint_text: Color32,

    /// Output mapping editor: the preview's backdrop, the selected
    /// slice's grid and handles, other slices, masks, the ring around a
    /// handle (it sits on any picture), the keyboard-selected handle.
    pub preview_bg: Color32,
    pub warp_selected: Color32,
    pub warp_other: Color32,
    pub warp_mask: Color32,
    pub warp_outline: Color32,
    pub warp_focus: Color32,
    pub views: ViewColours,
}

/// Operator families in [`Theme::headers`] order.
pub const FAMILIES: [OpFamily; 8] = [
    OpFamily::Img,
    OpFamily::Sig,
    OpFamily::Pnt,
    OpFamily::Msh,
    OpFamily::Mat,
    OpFamily::Dat,
    OpFamily::Cmp,
    OpFamily::Ai,
];

const fn alpha(level: u8, a: u8) -> Color32 {
    // Premultiplied grey `level` at opacity `a`.
    let v = (level as u16 * a as u16 / 255) as u8;
    Color32::from_rgba_premultiplied(v, v, v, a)
}

/// The Okabe–Ito colours `crate::wires` documents: sky blue, yellow, blue,
/// orange, vermillion, grey.
const WIRES: [Color32; 6] = [
    Color32::from_rgb(86, 180, 233),
    Color32::from_rgb(240, 228, 66),
    Color32::from_rgb(0, 114, 178),
    Color32::from_rgb(230, 159, 0),
    Color32::from_rgb(213, 94, 0),
    Color32::from_rgb(187, 187, 187),
];

pub const DARK: Theme = Theme {
    canvas: Color32::from_gray(10),
    grid: alpha(255, 10),
    grid_major: alpha(255, 24),
    weak_text: Color32::from_gray(140),
    error_text: Color32::from_rgb(230, 80, 80),
    warning_text: Color32::from_rgb(230, 160, 60),

    node_body: Color32::from_gray(27),
    node_border: Color32::from_gray(60),
    node_text: Color32::from_gray(210),
    node_weak_text: Color32::from_gray(150),
    headers: [
        Color32::from_rgb(92, 64, 140),
        Color32::from_rgb(48, 110, 72),
        Color32::from_rgb(40, 90, 140),
        Color32::from_rgb(40, 110, 120),
        Color32::from_rgb(130, 60, 60),
        Color32::from_rgb(120, 100, 40),
        Color32::from_rgb(80, 80, 80),
        Color32::from_rgb(140, 70, 110),
    ],
    header_text: Color32::WHITE,

    selection: Color32::from_rgb(192, 222, 255),
    selection_fill: Color32::from_rgba_premultiplied(0, 23, 32, 64),
    active: Color32::WHITE,
    error: Color32::from_rgb(215, 50, 50),
    on_error: Color32::WHITE,

    wires: WIRES,
    wire_casing: Color32::TRANSPARENT,

    comment_body: Color32::from_rgba_premultiplied(30, 36, 46, 70),
    comment_header: alpha(255, 14),
    comment_border: alpha(255, 40),
    comment_grip: alpha(255, 80),
    comment_text: Color32::from_gray(220),
    comment_weak_text: Color32::from_gray(160),

    minimap_bg: Color32::from_rgba_premultiplied(23, 23, 23, 217),
    minimap_view: Color32::WHITE,
    hint_bg: Color32::from_rgba_premultiplied(24, 24, 24, 230),
    hint_text: Color32::WHITE,

    preview_bg: Color32::BLACK,
    warp_selected: Color32::from_rgb(255, 200, 40),
    warp_other: Color32::from_rgb(120, 160, 220),
    warp_mask: Color32::from_rgb(240, 90, 160),
    warp_outline: Color32::BLACK,
    warp_focus: Color32::WHITE,

    views: ViewColours {
        channels: [
            Color32::from_rgb(110, 210, 140),
            Color32::from_rgb(240, 170, 80),
            Color32::from_rgb(110, 170, 255),
            Color32::from_rgb(240, 110, 150),
            Color32::from_rgb(200, 200, 110),
            Color32::from_rgb(170, 130, 255),
        ],
        ok: Color32::from_rgb(90, 170, 110),
        diff_added: Color32::from_rgb(60, 170, 90),
        diff_removed: Color32::from_rgb(226, 92, 92),
        diff_changed: Color32::from_rgb(235, 165, 40),
        diff_same: Color32::from_gray(140),
        diff_line: Color32::from_gray(150),
        learn_active: Color32::from_rgb(240, 170, 40),
        learn_mapped: Color32::from_rgb(90, 170, 240),
        route_local: Color32::from_rgb(40, 90, 170),
        route_cloud: Color32::from_rgb(170, 100, 20),
        on_route: Color32::WHITE,
        licence_safe: Color32::from_rgb(0, 158, 115),
        licence_restricted: Color32::from_rgb(230, 159, 0),
        licence_noncommercial: Color32::from_rgb(213, 94, 0),
        on_licence: Color32::BLACK,
        clip_playing: Color32::from_rgb(40, 120, 60),
        clip_queued: Color32::from_rgb(150, 110, 20),
        on_clip: Color32::WHITE,
        playhead: Color32::from_rgb(240, 90, 70),
        marker: Color32::from_rgb(240, 190, 70),
        cue: Color32::from_rgb(90, 180, 240),
        meter: Color32::from_rgb(120, 200, 120),
        shadow: Color32::from_black_alpha(80),
        keyframe_outline: Color32::BLACK,
    },
};

pub const LIGHT: Theme = Theme {
    canvas: Color32::from_gray(238),
    grid: Color32::from_black_alpha(14),
    grid_major: Color32::from_black_alpha(32),
    weak_text: Color32::from_gray(90),
    error_text: Color32::from_rgb(180, 30, 30),
    warning_text: Color32::from_rgb(150, 90, 0),

    node_body: Color32::from_gray(252),
    node_border: Color32::from_gray(150),
    node_text: Color32::from_gray(30),
    node_weak_text: Color32::from_gray(90),
    headers: [
        Color32::from_rgb(214, 200, 238),
        Color32::from_rgb(196, 228, 204),
        Color32::from_rgb(196, 216, 238),
        Color32::from_rgb(194, 228, 230),
        Color32::from_rgb(238, 204, 204),
        Color32::from_rgb(234, 222, 186),
        Color32::from_rgb(214, 214, 214),
        Color32::from_rgb(236, 204, 224),
    ],
    header_text: Color32::from_gray(20),

    selection: Color32::from_rgb(0, 83, 125),
    selection_fill: Color32::from_rgba_premultiplied(36, 52, 64, 64),
    active: Color32::BLACK,
    error: Color32::from_rgb(200, 30, 30),
    on_error: Color32::WHITE,

    wires: WIRES,
    wire_casing: Color32::from_black_alpha(150),

    comment_body: Color32::from_rgba_premultiplied(14, 20, 28, 40),
    comment_header: Color32::from_black_alpha(12),
    comment_border: Color32::from_black_alpha(60),
    comment_grip: Color32::from_black_alpha(110),
    comment_text: Color32::from_gray(25),
    comment_weak_text: Color32::from_gray(70),

    minimap_bg: Color32::from_rgba_premultiplied(213, 213, 213, 217),
    minimap_view: Color32::BLACK,
    hint_bg: Color32::from_rgba_premultiplied(227, 227, 227, 230),
    hint_text: Color32::from_gray(20),

    preview_bg: Color32::BLACK,
    warp_selected: Color32::from_rgb(255, 200, 40),
    warp_other: Color32::from_rgb(120, 160, 220),
    warp_mask: Color32::from_rgb(240, 90, 160),
    warp_outline: Color32::BLACK,
    warp_focus: Color32::WHITE,

    views: ViewColours {
        channels: [
            Color32::from_rgb(26, 125, 62),
            Color32::from_rgb(160, 92, 0),
            Color32::from_rgb(30, 100, 210),
            Color32::from_rgb(200, 40, 100),
            Color32::from_rgb(112, 112, 26),
            Color32::from_rgb(110, 60, 200),
        ],
        ok: Color32::from_rgb(30, 120, 60),
        diff_added: Color32::from_rgb(20, 120, 50),
        diff_removed: Color32::from_rgb(180, 30, 30),
        diff_changed: Color32::from_rgb(160, 95, 0),
        diff_same: Color32::from_gray(100),
        diff_line: Color32::from_gray(120),
        learn_active: Color32::from_rgb(158, 92, 0),
        learn_mapped: Color32::from_rgb(20, 100, 180),
        route_local: Color32::from_rgb(40, 90, 170),
        route_cloud: Color32::from_rgb(150, 85, 10),
        on_route: Color32::WHITE,
        licence_safe: Color32::from_rgb(0, 158, 115),
        licence_restricted: Color32::from_rgb(230, 159, 0),
        licence_noncommercial: Color32::from_rgb(213, 94, 0),
        on_licence: Color32::BLACK,
        clip_playing: Color32::from_rgb(140, 210, 150),
        clip_queued: Color32::from_rgb(235, 205, 120),
        on_clip: Color32::from_gray(20),
        playhead: Color32::from_rgb(210, 50, 30),
        marker: Color32::from_rgb(148, 100, 0),
        cue: Color32::from_rgb(20, 110, 190),
        meter: Color32::from_rgb(40, 150, 40),
        shadow: Color32::from_black_alpha(40),
        keyframe_outline: Color32::BLACK,
    },
};

impl Theme {
    /// The set for `ui`'s visuals: light when egui is in light mode.
    pub fn of(ui: &Ui) -> &'static Theme {
        Self::for_dark_mode(ui.visuals().dark_mode)
    }

    pub fn for_dark_mode(dark: bool) -> &'static Theme {
        if dark { &DARK } else { &LIGHT }
    }

    pub fn header(&self, f: OpFamily) -> Color32 {
        let i = FAMILIES.iter().position(|x| *x == f).unwrap_or(0);
        self.headers[i]
    }

    pub fn wire(&self, w: WireType) -> Color32 {
        let i = crate::wires::ALL.iter().position(|x| *x == w).unwrap_or(0);
        self.wires[i]
    }
}

/// WCAG 2 relative luminance of an opaque colour.
pub fn luminance(c: Color32) -> f32 {
    let lin = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

/// Makes the interface's text readable: egui's weak text, which the help
/// lines use, has about 3:1 contrast in both modes. Plain text in dark mode
/// goes up with it, so the two still differ.
pub fn readable_text(ctx: &egui::Context) {
    for (mode, plain, weak) in [(egui::Theme::Dark, 185, 138), (egui::Theme::Light, 60, 100)] {
        ctx.style_mut_of(mode, |style| {
            let v = &mut style.visuals;
            v.widgets.noninteractive.fg_stroke.color = Color32::from_gray(plain);
            v.weak_text_color = Some(Color32::from_gray(weak));
        });
    }
}

/// WCAG 2 contrast ratio of two opaque colours (1 to 21).
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `top` (premultiplied, maybe translucent) composited over `under`.
    fn over(under: Color32, top: Color32) -> Color32 {
        under.blend(top)
    }

    /// Every text colour reaches 4.5:1 (WCAG AA, normal text) on the fill
    /// it is drawn on, in both sets. Translucent fills are composited over
    /// what lies under them.
    #[test]
    fn text_is_legible_on_every_themed_fill() {
        for (name, t, panel) in [
            ("dark", &DARK, egui::Visuals::dark().panel_fill),
            ("light", &LIGHT, egui::Visuals::light().panel_fill),
        ] {
            let comment = over(t.canvas, t.comment_body);
            let comment_title = over(comment, t.comment_header);
            let mut pairs = vec![
                ("weak text on canvas", t.weak_text, t.canvas),
                ("status on canvas", t.error_text, t.canvas),
                ("error text on panel", t.error_text, panel),
                ("warning text on panel", t.warning_text, panel),
                ("socket names on node", t.node_text, t.node_body),
                ("operator on node", t.node_weak_text, t.node_body),
                ("error mark", t.on_error, t.error),
                ("comment title", t.comment_text, comment_title),
                ("comment body", t.comment_weak_text, comment),
                ("key hint", t.hint_text, over(t.canvas, t.hint_bg)),
            ];
            for (f, h) in FAMILIES.iter().zip(t.headers) {
                pairs.push((family_name(*f), t.header_text, h));
            }
            for w in crate::wires::ALL {
                pairs.push((
                    crate::wires::tag(w),
                    crate::wires::text_on(t.wire(w)),
                    t.wire(w),
                ));
            }
            for (what, text, fill) in pairs {
                let r = contrast(text, fill);
                assert!(r >= 4.5, "{name}: {what}: {r:.2}:1");
            }
        }
    }

    /// The coloured text of the other views reaches 4.5:1 on the panel
    /// and on the darkest and lightest backgrounds views paint (timeline
    /// tracks, channel plots), and labels on coloured fills on their fill.
    #[test]
    fn view_text_is_legible() {
        for (name, t, v) in [
            ("dark", &DARK, egui::Visuals::dark()),
            ("light", &LIGHT, egui::Visuals::light()),
        ] {
            let c = &t.views;
            let mut text = vec![
                ("ok", c.ok),
                ("diff added", c.diff_added),
                ("diff removed", c.diff_removed),
                ("diff changed", c.diff_changed),
                ("diff same", c.diff_same),
                ("learning", c.learn_active),
                ("mapped", c.learn_mapped),
                ("marker name", c.marker),
                ("cue name", c.cue),
                ("error text", t.error_text),
                ("warning text", t.warning_text),
            ];
            text.extend(c.channels.iter().map(|ch| ("channel name", *ch)));
            for (what, colour) in text {
                for (on, bg) in [("panel", v.panel_fill), ("track", v.extreme_bg_color)] {
                    let r = contrast(colour, bg);
                    assert!(r >= 4.5, "{name}: {what} on {on}: {r:.2}:1");
                }
            }
            for (what, on, fill) in [
                ("local route", c.on_route, c.route_local),
                ("cloud route", c.on_route, c.route_cloud),
                ("safe licence", c.on_licence, c.licence_safe),
                ("restricted licence", c.on_licence, c.licence_restricted),
                (
                    "non-commercial licence",
                    c.on_licence,
                    c.licence_noncommercial,
                ),
                ("playing clip", c.on_clip, c.clip_playing),
                ("queued clip", c.on_clip, c.clip_queued),
            ] {
                let r = contrast(on, fill);
                assert!(r >= 4.5, "{name}: {what}: {r:.2}:1");
            }
            // The preview's focus ring and handles, on the preview.
            for (what, mark) in [("focus ring", t.warp_focus), ("handle", t.warp_selected)] {
                let r = contrast(mark, t.preview_bg);
                assert!(r >= 3.0, "{name}: {what}: {r:.2}:1");
            }
        }
    }

    fn family_name(f: OpFamily) -> &'static str {
        match f {
            OpFamily::Img => "IMG header",
            OpFamily::Sig => "SIG header",
            OpFamily::Pnt => "PNT header",
            OpFamily::Msh => "MSH header",
            OpFamily::Mat => "MAT header",
            OpFamily::Dat => "DAT header",
            OpFamily::Cmp => "CMP header",
            OpFamily::Ai => "AI header",
        }
    }

    /// Non-text marks reach 3:1 (WCAG 2 non-text contrast) against what
    /// they are drawn on: wires (or their casing) against the canvas, the
    /// error and selection outlines against the canvas and the node body.
    #[test]
    fn marks_stand_out_from_the_canvas() {
        for (name, t) in [("dark", &DARK), ("light", &LIGHT)] {
            for w in crate::wires::ALL {
                let edge = if t.wire_casing == Color32::TRANSPARENT {
                    t.wire(w)
                } else {
                    over(t.canvas, t.wire_casing)
                };
                let r = contrast(edge, t.canvas);
                assert!(r >= 3.0, "{name}: {w:?} wire: {r:.2}:1");
            }
            for (what, c) in [("error", t.error), ("selection", t.selection)] {
                for (on, bg) in [("canvas", t.canvas), ("node", t.node_body)] {
                    let r = contrast(c, bg);
                    assert!(r >= 3.0, "{name}: {what} on {on}: {r:.2}:1");
                }
            }
        }
    }

    #[test]
    fn the_set_follows_dark_mode() {
        assert_eq!(Theme::for_dark_mode(true).canvas, DARK.canvas);
        assert_eq!(Theme::for_dark_mode(false).canvas, LIGHT.canvas);
        assert_eq!(DARK.header(OpFamily::Ai), DARK.headers[7]);
        assert_eq!(LIGHT.wire(WireType::Mat), WIRES[4]);
    }

    /// Labels and help lines on every fill the panels and windows have.
    #[test]
    fn interface_text_has_contrast_in_both_modes() {
        let ctx = egui::Context::default();
        readable_text(&ctx);
        for mode in [egui::Theme::Dark, egui::Theme::Light] {
            let v = ctx.style_of(mode).visuals.clone();
            for fill in [v.panel_fill, v.window_fill, v.extreme_bg_color] {
                let (plain, weak) = (
                    contrast(v.text_color(), fill),
                    contrast(v.weak_text_color(), fill),
                );
                assert!(weak >= 4.5, "{mode:?}: weak text {weak:.2} on {fill:?}");
                assert!(plain > weak + 1.0, "{mode:?}: {plain:.2} and {weak:.2}");
            }
        }
    }
}
