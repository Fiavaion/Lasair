//! File > Settings (audit F4): the per-user settings of `crate::settings`
//! in one window. A change applies at once and is written through
//! [`UiSettings::save`] (on a worker); the scale slider applies, and so is
//! written, when the drag ends, not on every frame of it.

use egui::{Context, Ui};

use crate::settings::{MAX_SCALE, MIN_SCALE, UiSettings};

/// What the window asks the app to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    None,
    /// Put the dock and the window back as a new user has them.
    ResetLayout,
    /// Open the AI Hosts window (the AI assist switch lives there).
    OpenAiHosts,
}

#[derive(Debug, Default)]
pub struct SettingsWindow {
    pub open: bool,
    /// The slider's value while it is dragged (applied when let go).
    scale: Option<f32>,
}

impl SettingsWindow {
    pub fn show(&mut self, ctx: &Context, settings: &mut UiSettings) -> Event {
        let mut event = Event::None;
        let mut open = self.open;
        egui::Window::new("Settings")
            .open(&mut open)
            .resizable(true)
            .default_width(460.0)
            .show(ctx, |ui| event = self.contents(ui, settings));
        self.open = open;
        event
    }

    fn contents(&mut self, ui: &mut Ui, settings: &mut UiSettings) -> Event {
        let mut event = Event::None;
        ui.heading("Interface");
        ui.horizontal(|ui| {
            ui.label("Scale");
            let mut v = self.scale.unwrap_or_else(|| ui.ctx().zoom_factor());
            let r = ui.add(
                egui::Slider::new(&mut v, MIN_SCALE.max(0.5)..=MAX_SCALE.min(3.0))
                    .step_by(0.05)
                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0))
                    .custom_parser(|s| {
                        s.trim()
                            .trim_end_matches('%')
                            .trim()
                            .parse::<f64>()
                            .ok()
                            .map(|p| p / 100.0)
                    }),
            );
            if r.dragged() {
                self.scale = Some(v);
            } else if r.changed() || r.drag_stopped() {
                // Ctrl/Cmd +/- follow the same path: the app keeps the
                // zoom it finds at the end of the frame (`follow_zoom`).
                self.scale = None;
                ui.ctx().set_zoom_factor(v);
            }
            if ui.button("100%").clicked() {
                self.scale = None;
                ui.ctx().set_zoom_factor(1.0);
            }
        });
        if self.scale.is_some() {
            ui.weak("Let go to apply.");
        }
        if ui
            .checkbox(&mut settings.wire_labels, "Label every wire with its type")
            .changed()
        {
            settings.save();
        }
        if ui
            .checkbox(&mut settings.wheel_pans, "Mouse wheel pans the canvas")
            .on_hover_text(
                "For touchpads that scroll like a wheel (most on Windows): a two-finger scroll \
                 then pans instead of zooming. Ctrl + scroll and a pinch still zoom.",
            )
            .changed()
        {
            settings.save();
        }
        ui.add_space(8.0);

        ui.heading("Network");
        if ui
            .checkbox(
                &mut settings.osc_local,
                "OSC and OSCQuery on this computer only",
            )
            .on_hover_text(
                "Receive OSC and answer OSCQuery on 127.0.0.1 only: phones and controllers on \
                 the network cannot reach them. Off: they can (the usual).",
            )
            .changed()
        {
            settings.save();
        }
        ui.add_space(8.0);

        ui.heading("AI assist");
        ui.horizontal_wrapped(|ui| {
            ui.label(match settings.ai_assist {
                Some(true) => "On.",
                Some(false) => "Off.",
                None => "Not chosen yet (on when the AI Host packages are installed).",
            });
            if ui
                .button("Open AI Hosts…")
                .on_hover_text("The switch installs or stops using the AI Host packages")
                .clicked()
            {
                event = Event::OpenAiHosts;
            }
        });
        ui.add_space(8.0);

        ui.heading("Recent projects");
        if settings.recent.is_empty() {
            ui.weak("None yet.");
        }
        let mut remove = None;
        for dir in &settings.recent {
            ui.horizontal(|ui| {
                if ui
                    .small_button("Remove")
                    .on_hover_text("Take it off File > Open Recent (the folder stays)")
                    .clicked()
                {
                    remove = Some(dir.clone());
                }
                ui.label(dir.display().to_string());
            });
        }
        if let Some(dir) = remove {
            settings.remove_recent(&dir);
        }
        if !settings.recent.is_empty() && ui.button("Clear all").clicked() {
            settings.clear_recent();
        }
        ui.add_space(8.0);

        ui.heading("Window layout");
        ui.weak("The panels and the window's size and place are kept between runs.");
        if ui
            .button("Reset window layout")
            .on_hover_text("The panels as a new user has them, and the default window size")
            .clicked()
        {
            event = Event::ResetLayout;
        }
        ui.add_space(8.0);
        ui.separator();
        match settings.path() {
            Some(p) => ui.weak(format!("Kept for your user account in {}", p.display())),
            None => ui.weak("Not kept: this run leaves your settings alone."),
        };
        event
    }
}
