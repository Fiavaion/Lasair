//! Transport buttons drawn as shapes (audit F4): play, pause, stop, the
//! next cue and loop. Each has a hover text and an accessible label, and a
//! toggle's state shows by shape as well as colour (a bar under the icon
//! when it is on), and in its label ("Loop: on").

use egui::{Color32, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2, pos2, vec2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Play,
    Pause,
    Stop,
    /// Fire the next cue: a triangle against a bar.
    Next,
    Loop,
    /// Record: a disc.
    Record,
}

/// The button size, in points (text-button height, a little wider).
const SIZE: Vec2 = vec2(28.0, 22.0);

/// A transport button: `label` is what a screen reader says, `hover` the
/// tooltip.
pub fn button(ui: &mut Ui, icon: Icon, label: &str, hover: &str) -> Response {
    draw(ui, icon, None, label).on_hover_text(hover)
}

/// A toggle drawn as `icon`; on shows a bar under it and "on" in its label.
pub fn toggle(ui: &mut Ui, icon: Icon, on: &mut bool, label: &str, hover: &str) -> Response {
    let state = if *on { "on" } else { "off" };
    let mut r = draw(ui, icon, Some(*on), &format!("{label}: {state}"))
        .on_hover_text(format!("{hover} (now {state})"));
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    r
}

fn draw(ui: &mut Ui, icon: Icon, selected: Option<bool>, label: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(SIZE, Sense::click());
    let enabled = ui.is_enabled();
    response.widget_info(|| match selected {
        Some(on) => egui::WidgetInfo::selected(egui::Role::CheckBox, enabled, on, label),
        None => egui::WidgetInfo::labeled(egui::Role::Button, enabled, label),
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let on = selected == Some(true);
    let visuals = ui.style().interact_selectable(&response, on);
    let painter = ui.painter();
    painter.rect(
        rect.expand(visuals.expansion),
        visuals.corner_radius,
        visuals.weak_bg_fill,
        visuals.bg_stroke,
        egui::StrokeKind::Inside,
    );
    let colour = visuals.fg_stroke.color;
    let glyph = Rect::from_center_size(rect.center() - vec2(0.0, 1.0), vec2(10.0, 10.0));
    for shape in shapes(icon, glyph, colour) {
        painter.add(shape);
    }
    if on {
        let y = rect.bottom() - 3.0;
        painter.line_segment(
            [pos2(rect.left() + 7.0, y), pos2(rect.right() - 7.0, y)],
            Stroke::new(2.0, colour),
        );
    }
    response
}

/// The icon's shapes inside `r` (a 10 × 10 point square).
fn shapes(icon: Icon, r: Rect, c: Color32) -> Vec<Shape> {
    let fill = |pts: Vec<Pos2>| Shape::convex_polygon(pts, c, Stroke::NONE);
    match icon {
        Icon::Play => vec![fill(vec![
            r.left_top() + vec2(1.0, 0.0),
            r.right_center(),
            r.left_bottom() + vec2(1.0, 0.0),
        ])],
        Icon::Pause => {
            let w = r.width() * 0.34;
            vec![
                Shape::rect_filled(
                    Rect::from_min_size(r.left_top() + vec2(0.5, 0.0), vec2(w, r.height())),
                    0.0,
                    c,
                ),
                Shape::rect_filled(
                    Rect::from_min_size(pos2(r.right() - w - 0.5, r.top()), vec2(w, r.height())),
                    0.0,
                    c,
                ),
            ]
        }
        Icon::Stop => vec![Shape::rect_filled(r.shrink(0.5), 1.0, c)],
        Icon::Record => vec![Shape::circle_filled(r.center(), 4.5, c)],
        Icon::Next => vec![
            fill(vec![
                r.left_top(),
                pos2(r.right() - 3.0, r.center().y),
                r.left_bottom(),
            ]),
            Shape::rect_filled(
                Rect::from_min_max(pos2(r.right() - 2.5, r.top()), r.right_bottom()),
                0.0,
                c,
            ),
        ],
        Icon::Loop => {
            // Two arcs of a circle with an arrowhead on the upper one.
            let (centre, radius) = (r.center(), r.width() * 0.5);
            let arc = |from: f32, to: f32| {
                let n = 12;
                (0..=n)
                    .map(|i| {
                        let a = from + (to - from) * i as f32 / n as f32;
                        centre + radius * Vec2::angled(a)
                    })
                    .collect::<Vec<_>>()
            };
            let stroke = Stroke::new(1.6, c);
            let pi = std::f32::consts::PI;
            let upper = arc(pi * 1.1, pi * 1.9);
            let lower = arc(pi * 0.1, pi * 0.9);
            let tip = *upper.last().expect("arc points");
            let head = fill(vec![
                tip + vec2(-3.5, -2.5),
                tip + vec2(2.5, 0.5),
                tip + vec2(-2.0, 3.0),
            ]);
            let lower_tip = *lower.last().expect("arc points");
            let lower_head = fill(vec![
                lower_tip + vec2(3.5, 2.5),
                lower_tip + vec2(-2.5, -0.5),
                lower_tip + vec2(2.0, -3.0),
            ]);
            vec![
                Shape::line(upper, stroke),
                Shape::line(lower, stroke),
                head,
                lower_head,
            ]
        }
    }
}
