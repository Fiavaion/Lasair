//! The project's AI settings in the app: Sovereign mode (FR-A8), the spend
//! cap (FR-A7) and LAN/cloud hosts, applied to the process when a project
//! opens or they change; the Sovereign badge in the top bar; and the AI
//! Hosts window (FR-A2): the AI assist switch (PRD A70 b,
//! [`crate::ai_assist`]), the supervisor's hosts, adding and removing remote
//! ones, the spend meter and the Storage section ([`crate::storage_panel`]).
//!
//! Applying only registers hosts (the supervisor connects when a node wants
//! one) and the window reads the supervisor's snapshot, a short lock, at
//! most twice a second: nothing here waits on a host (rule 1). Installing,
//! listing and removing run on workers. Host tokens go to the per-user
//! `hosts.toml` (`lsr_ai::hosts`), never the project, each with the address
//! it was entered for.
//!
//! A project file is shared text, so it may only tighten by itself. When it
//! asks for more (Sovereign mode off, a spend cap above $0, remote hosts),
//! Sovereign mode stays on, the cap at $0 and no remote host is registered
//! until the user chooses Apply in a dialog that shows what is asked. The
//! answer is remembered per project folder for that exact content
//! (`ai-approvals.toml`, read when a project opens and written on a
//! worker). A change the user makes here to settings already applied counts
//! as approval of the new content.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use egui::{RichText, Ui};
use lsr_ai::hosts::{self, Approvals, Binding, HostTokens};
use lsr_ai::models::Job;
use lsr_ai::router;
use lsr_ai::supervisor::{HostSnapshot, HostState, Supervisor};
use lsr_format::AiSettings;
use lsr_format::models::{valid_host_addr, valid_host_name};

use crate::ai_assist::{Assist, Phase, Probe};
use crate::settings::UiSettings;
use crate::storage_panel::{self, StoragePanel};

/// How often the window re-reads the supervisor.
const REFRESH: Duration = Duration::from_millis(500);

/// Shown instead of the switch when no installer put a host beside the app.
const DEV_HINT: &str = "AI assist appears in installed builds. In this checkout the local \
                        AI Host runs from ai-host/ (cd ai-host && uv sync --extra <name>).";

#[derive(Debug, Default)]
pub struct AiHostsPanel {
    pub open: bool,
    /// Finding the bundled host and the recommendation, once at start.
    probe: Option<Job<Probe>>,
    probed: bool,
    /// `None` in a development checkout, or until the probe is back.
    assist: Option<Assist>,
    /// The folder of wheels being picked.
    folder: Option<Receiver<Option<PathBuf>>>,
    storage: StoragePanel,
    /// Open the Storage section on the next frame.
    storage_open: bool,
    /// The settings last applied, and the project they belong to.
    applied: Option<(u64, AiSettings)>,
    tokens: HostTokens,
    tokens_path: Option<PathBuf>,
    hosts: Vec<HostSnapshot>,
    refreshed: Option<Instant>,
    /// Asking before Sovereign mode is turned off.
    confirm_off: bool,
    /// The add-host form.
    cloud: bool,
    name: String,
    addr: String,
    token: String,
    /// The last result to show: (text, is an error).
    note: Option<(String, bool)>,
    /// The open project's folder (`None` while untitled).
    dir: Option<PathBuf>,
    /// The user's approvals of project AI settings, per project folder.
    approvals: Approvals,
    approvals_path: Option<PathBuf>,
    /// Approvals changed and are to be written.
    approvals_dirty: bool,
    approvals_save: Option<Job<Result<(), String>>>,
    /// The project's looser settings are not applied (safe ones are).
    held: bool,
    /// The settings to ask about in the consent dialog.
    ask: Option<AiSettings>,
    /// Settings the user produced in this panel (counts as approval).
    user_set: Option<AiSettings>,
    /// Settings approved in this session (Apply, or the user's own edit).
    session_ok: Option<AiSettings>,
    /// Apply again on the next frame although the settings did not change.
    reapply: bool,
}

impl AiHostsPanel {
    fn tokens_path(&mut self) -> PathBuf {
        self.tokens_path
            .get_or_insert_with(|| lsr_ai::models::Store::default().hosts_path())
            .clone()
    }

    fn approvals_path(&mut self) -> PathBuf {
        self.approvals_path
            .get_or_insert_with(|| Approvals::path(&lsr_ai::models::Store::default()))
            .clone()
    }

    /// Tells the panel the open project's folder; call it before
    /// [`Self::frame`] each frame (it compares in place). When an untitled
    /// project is saved, what the user approved in it goes with the folder.
    pub fn set_project_dir(&mut self, dir: Option<&Path>, opened: u64) {
        if self.dir.as_deref() == dir {
            return;
        }
        self.dir = dir.map(Path::to_path_buf);
        let same_project = self.applied.as_ref().is_some_and(|(o, _)| *o == opened);
        if same_project
            && !self.held
            && let Some(ok) = self.session_ok.clone()
            && self.applied.as_ref().is_some_and(|(_, a)| *a == ok)
        {
            self.approve(&ok);
        }
    }

    /// Whether Sovereign mode is in force: the project's own setting, or
    /// on while its looser settings wait for approval.
    pub fn sovereign(&self, ai: &AiSettings) -> bool {
        self.held || ai.sovereign
    }

    /// Applies the project's AI settings when a project opens (`opened`
    /// changes; the spend meter restarts) or they change, and keeps the AI
    /// assist switch's jobs going. Settings that loosen apply only once the
    /// user approved them ([`Self::settle`]); safe ones apply meanwhile.
    /// Compares in place and polls finished flags, so an unchanged frame
    /// does no work.
    pub fn frame(&mut self, ai: &AiSettings, opened: u64, settings: &mut UiSettings) {
        self.assist_frame(settings);
        self.save_approvals();
        let opening = self.applied.as_ref().is_none_or(|(o, _)| *o != opened);
        if !opening
            && !std::mem::take(&mut self.reapply)
            && self.applied.as_ref().is_some_and(|(_, a)| a == ai)
        {
            return;
        }
        if self.applied.is_none() {
            let path = self.tokens_path();
            self.tokens = HostTokens::load(&path).unwrap_or_else(|e| {
                self.note = Some((format!("AI host tokens: {e}"), true));
                HostTokens::default()
            });
        }
        if opening {
            let path = self.approvals_path();
            self.approvals = Approvals::load(&path).unwrap_or_else(|e| {
                self.note = Some((format!("AI approvals: {e}"), true));
                Approvals::default()
            });
            self.user_set = None;
            self.session_ok = None;
        }
        if self.settle(ai) {
            hosts::apply(ai, &self.tokens, Supervisor::global());
        } else {
            hosts::apply(
                &hosts::safe_settings(ai),
                &self.tokens,
                Supervisor::global(),
            );
        }
        if opening {
            router::spend().reset();
        }
        self.applied = Some((opened, ai.clone()));
        self.refreshed = None;
    }

    /// Whether `ai` may apply as it is: it only tightens, the user made it
    /// here or approved it this session (recorded for the project folder),
    /// or approved it for this folder before. Otherwise the consent dialog
    /// asks and the settings are held.
    fn settle(&mut self, ai: &AiSettings) -> bool {
        let by_user = self.user_set.take().is_some_and(|u| u == *ai);
        let this_session = self.session_ok.as_ref() == Some(ai);
        if by_user || this_session {
            self.approve(ai);
        }
        let ok = by_user || this_session || self.approvals.allows(self.dir.as_deref(), ai);
        self.held = !ok;
        self.ask = (!ok).then(|| ai.clone());
        ok
    }

    /// Records the user's approval of `ai` for this session and, when the
    /// project has a folder, for later sessions.
    fn approve(&mut self, ai: &AiSettings) {
        if hosts::is_safe(ai) {
            return;
        }
        self.session_ok = Some(ai.clone());
        if let Some(dir) = &self.dir
            && !self.approvals.allows(Some(dir), ai)
        {
            self.approvals.approve(dir, ai);
            self.approvals_dirty = true;
        }
    }

    /// The user changed the settings in this panel: approval of the new
    /// content, unless the project's settings are held (then it asks again).
    fn user_changed(&mut self, ai: &AiSettings) {
        if !self.held {
            self.user_set = Some(ai.clone());
        }
    }

    /// The consent dialog's answer.
    fn answer_consent(&mut self, apply: bool) {
        let asked = self.ask.take();
        if apply {
            self.session_ok = asked;
            self.reapply = true;
        }
    }

    /// Writes changed approvals on a worker, one write at a time.
    fn save_approvals(&mut self) {
        if let Some(job) = &mut self.approvals_save {
            match job.try_take() {
                None => return,
                Some(done) => {
                    self.approvals_save = None;
                    if let Ok(Err(e)) = done {
                        self.note = Some((format!("AI approvals: {e}"), true));
                    }
                }
            }
        }
        if std::mem::take(&mut self.approvals_dirty) {
            let approvals = self.approvals.clone();
            let path = self.approvals_path();
            self.approvals_save = Some(Job::spawn("lsr-ai-approvals-save", move |_| {
                approvals.save(&path)
            }));
        }
    }

    /// Starts the probe once, takes its result, polls the install and the
    /// folder picker, and saves the switch when the user settled it.
    fn assist_frame(&mut self, settings: &mut UiSettings) {
        if !self.probed {
            self.probed = true;
            self.probe = Some(Job::spawn("lsr-ai-assist-probe", |_| Probe::find()));
        }
        if let Some(job) = &mut self.probe
            && let Some(done) = job.try_take()
        {
            self.probe = None;
            if let Ok(probe) = done
                && let Some(bundled) = probe.bundled.clone()
            {
                let (assist, effect) =
                    Assist::new(probe, settings.ai_assist, Assist::installer(bundled));
                effect.apply();
                self.assist = Some(assist);
            }
        }
        if let Some(rx) = &self.folder
            && let Ok(picked) = rx.try_recv()
        {
            self.folder = None;
            if let (Some(dir), Some(a)) = (picked, &mut self.assist) {
                a.install_from_folder(dir);
            }
        }
        let Some(a) = &mut self.assist else {
            return;
        };
        a.poll().apply();
        if let Some(on) = a.take_changed() {
            settings.ai_assist = Some(on);
            settings.save();
        }
    }

    fn pick_folder(&mut self) {
        if self.folder.is_none() {
            let pick = rfd::AsyncFileDialog::new()
                .set_title("Folder of AI Host wheels")
                .pick_folder();
            self.folder = Some(crate::project::spawn(pick));
        }
    }

    /// The switch, or the development hint.
    fn assist_ui(&mut self, ui: &mut Ui, ai: &AiSettings) {
        let Some(a) = &mut self.assist else {
            ui.weak(if self.probe.is_some() {
                "Checking this machine…"
            } else {
                DEV_HINT
            });
            return;
        };
        let mut on = a.is_on();
        let mut pick = false;
        // An install must not race the Storage section deleting the packages.
        let removing = self.storage.busy();
        ui.horizontal(|ui| {
            let installing = matches!(a.phase, Phase::Installing { .. });
            if ui
                .add_enabled(
                    !removing,
                    egui::Checkbox::new(&mut on, RichText::new("AI assist").strong()),
                )
                .on_hover_text("On installs the AI Host packages this machine can use; off stops using the local AI Host and keeps them")
                .on_disabled_hover_text("Waiting for the Storage section to finish removing")
                .changed()
            {
                let effect = if on {
                    a.turn_on(ai.sovereign)
                } else {
                    a.turn_off()
                };
                effect.apply();
            }
            match &a.phase {
                Phase::Installing { cancelling, .. } => {
                    ui.spinner();
                    ui.label(&a.progress);
                    if !cancelling && ui.button("Cancel").clicked() {
                        a.turn_off().apply();
                    }
                }
                Phase::On => {
                    ui.label(&a.on_text);
                }
                Phase::Off | Phase::Confirm => {
                    ui.weak(&a.off_text);
                }
            }
            if !installing && matches!(a.phase, Phase::Off) && ai.sovereign {
                pick = ui
                    .small_button("Install from a folder of wheels…")
                    .on_hover_text("The offline route: wheels prepared on another machine (docs/install.md)")
                    .clicked();
            }
        });
        if !a.probe().recommendation.reason.is_empty() {
            ui.weak(&a.probe().recommendation.reason);
        }
        if let Some((text, error)) = &a.note {
            let colour = if *error {
                ui.visuals().error_fg_color
            } else {
                ui.visuals().weak_text_color()
            };
            ui.colored_label(colour, text);
        }
        if pick {
            self.pick_folder();
        }
    }

    /// The Sovereign question before AI assist downloads.
    fn assist_confirm(&mut self, ctx: &egui::Context) {
        let Some(a) = &mut self.assist else {
            return;
        };
        if !matches!(a.phase, Phase::Confirm) {
            return;
        }
        let mut answer = None;
        let mut pick = false;
        let modal = egui::Modal::new(egui::Id::unique("lsr_ai_assist_confirm")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.heading("Allow this download?");
            ui.label(&a.question);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Download once").clicked() {
                    answer = Some(true);
                }
                if ui.button("Install from a folder of wheels…").clicked() {
                    pick = true;
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
            });
        });
        if modal.should_close() && answer.is_none() && !pick {
            answer = Some(false);
        }
        if let Some(allow) = answer {
            a.answer(allow);
        }
        if pick {
            // Stays in Confirm until a folder is picked; a cancelled picker
            // leaves the question open.
            self.pick_folder();
        }
    }

    /// The Sovereign badge for the top bar: "SOVEREIGN" when on, "CLOUD
    /// ALLOWED" when off, so the state never rests on colour alone (blue
    /// and orange also differ for common colour-vision deficiencies). Clicking turns it on at once, or asks before off.
    /// While the project's settings wait for approval, Sovereign mode is on
    /// whatever the project says, and a click opens the question again.
    pub fn badge(&mut self, ui: &mut Ui, ai: &mut AiSettings) {
        let theme = crate::theme::Theme::of(ui);
        if self.held && !ai.sovereign {
            let button = egui::Button::new(
                RichText::new("SOVEREIGN")
                    .color(theme.views.on_route)
                    .strong(),
            )
            .fill(theme.views.route_local)
            .corner_radius(8.0);
            if ui
                .add(button)
                .on_hover_text(
                    "Sovereign mode is on: this project asks to turn it off, which you have \
                     not approved.\nClick to review what it asks for.",
                )
                .clicked()
            {
                self.ask = Some(ai.clone());
            }
            return;
        }
        let (text, fill, hover) = if ai.sovereign {
            (
                "SOVEREIGN",
                theme.views.route_local,
                "Sovereign mode is on: AI traffic stays on this machine and the LAN; \
                 cloud hosts are never contacted.\nClick to allow cloud hosts.",
            )
        } else {
            (
                "CLOUD ALLOWED",
                theme.views.route_cloud,
                "Sovereign mode is off: AI nodes may send frames to cloud hosts on their \
                 routes, within the spend cap.\nClick to turn Sovereign mode on.",
            )
        };
        let button = egui::Button::new(RichText::new(text).color(theme.views.on_route).strong())
            .fill(fill)
            .corner_radius(8.0);
        if ui.add(button).on_hover_text(hover).clicked() {
            if ai.sovereign {
                self.confirm_off = true;
            } else {
                ai.sovereign = true;
                self.user_changed(ai);
            }
        }
    }

    /// The dialogs drawn every frame, whether or not the window is open:
    /// the project's AI settings waiting for approval, and the confirmation
    /// before Sovereign mode is turned off.
    pub fn confirm(&mut self, ctx: &egui::Context, ai: &mut AiSettings) {
        self.consent(ctx);
        if !self.confirm_off {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("lsr_sovereign_off")).show(ctx, |ui| {
            ui.heading("Turn Sovereign mode off?");
            ui.label(format!(
                "AI nodes may send frames to cloud providers on their routes; spending is \
                 capped at ${:.2}.",
                ai.spend_cap_usd
            ));
            if ai.spend_cap_usd == 0.0 {
                ui.weak("With a cap of $0 no cloud host runs: raise it in View → AI Hosts.");
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Allow cloud hosts").clicked() {
                    ai.sovereign = false;
                    self.confirm_off = false;
                    self.user_changed(ai);
                }
                if ui.button("Keep Sovereign mode").clicked() {
                    self.confirm_off = false;
                }
            });
        });
        if modal.should_close() {
            self.confirm_off = false;
        }
    }

    /// What the open project asks for, with Apply and Keep safe settings.
    fn consent(&mut self, ctx: &egui::Context) {
        let Some(asked) = &self.ask else {
            return;
        };
        let mut answer = None;
        let remembered = self.dir.is_some();
        let modal = egui::Modal::new(egui::Id::unique("lsr_ai_project_consent")).show(ctx, |ui| {
            ui.set_max_width(520.0);
            ui.heading("Apply this project's AI settings?");
            ui.label(
                "This project asks for AI settings that let traffic leave this machine. \
                 Until you choose Apply, Sovereign mode stays on, the spend cap is $0 and \
                 none of its hosts is contacted.",
            );
            ui.add_space(6.0);
            if !asked.sovereign {
                ui.label("• Sovereign mode off: AI nodes may send frames to cloud hosts.");
            }
            if asked.spend_cap_usd > 0.0 {
                ui.label(format!(
                    "• Cloud spending up to ${:.2} per session.",
                    asked.spend_cap_usd
                ));
            }
            for (name, addr) in &asked.hosts {
                ui.horizontal_wrapped(|ui| {
                    ui.label("• Host");
                    ui.monospace(name);
                    ui.label("at");
                    ui.monospace(addr);
                });
                if let Some(why) = token_note(&self.tokens, name, addr) {
                    ui.colored_label(ui.visuals().warn_fg_color, format!("    {why}"));
                }
            }
            ui.add_space(6.0);
            ui.weak(if remembered {
                "Your answer is remembered for this project folder until these settings change."
            } else {
                "Your answer holds for this session."
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Apply").clicked() {
                    answer = Some(true);
                }
                if ui.button("Keep safe settings").clicked() {
                    answer = Some(false);
                }
            });
        });
        if modal.should_close() && answer.is_none() {
            answer = Some(false);
        }
        if let Some(apply) = answer {
            self.answer_consent(apply);
        }
    }

    /// The AI Hosts window.
    pub fn window(&mut self, ctx: &egui::Context, ai: &mut AiSettings, settings: &mut UiSettings) {
        if !self.open {
            return;
        }
        if self.refreshed.is_none_or(|t| t.elapsed() >= REFRESH) {
            self.hosts = Supervisor::global().snapshot();
            self.refreshed = Some(Instant::now());
        }
        ctx.request_repaint_after(REFRESH);
        let mut open = self.open;
        let mut event = storage_panel::Event::None;
        egui::Window::new("AI Hosts")
            .open(&mut open)
            .default_width(720.0)
            .show(ctx, |ui| event = self.contents(ui, ai));
        self.assist_confirm(ctx);
        let modal = self.storage.modals(ctx);
        for e in [event, modal] {
            self.storage_event(e, settings);
        }
        if !open {
            self.storage.closed();
        }
        self.open = open;
    }

    fn storage_event(&mut self, event: storage_panel::Event, settings: &mut UiSettings) {
        match event {
            storage_panel::Event::None => {}
            storage_panel::Event::PackagesGoing => {
                if let Some(a) = &mut self.assist {
                    a.packages_removed().apply();
                    if let Some(on) = a.take_changed() {
                        settings.ai_assist = Some(on);
                        settings.save();
                    }
                }
            }
        }
    }

    fn contents(&mut self, ui: &mut Ui, ai: &mut AiSettings) -> storage_panel::Event {
        self.assist_ui(ui, ai);
        ui.separator();
        ui.horizontal(|ui| {
            self.badge(ui, ai);
            ui.weak("Hosts are started or connected when an AI node first needs them.");
        });
        if self.held {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "! This project's AI settings are not applied: Sovereign mode is on, the \
                     cap is $0 and its hosts are not used.",
                );
                if ui.small_button("Review…").clicked() {
                    self.ask = Some(ai.clone());
                }
            });
        } else if ai.sovereign && ai.hosts.keys().any(|n| n.starts_with("cloud:")) {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "! Sovereign mode blocks this project's cloud hosts: AI nodes skip them.",
            );
        }
        ui.add_space(4.0);
        egui::ScrollArea::vertical()
            .max_height(260.0)
            .show(ui, |ui| self.table(ui, ai));
        for (name, addr) in &ai.hosts {
            let short = self
                .tokens
                .token_for(name, addr)
                .and_then(|t| short_token_note(addr, t));
            for why in token_note(&self.tokens, name, addr)
                .into_iter()
                .chain(short)
            {
                ui.colored_label(ui.visuals().warn_fg_color, format!("! {name}: {why}"));
            }
        }
        ui.separator();
        self.add_form(ui, ai);
        ui.separator();
        if spend_meter(ui, ai) {
            self.user_changed(ai);
        }
        if let Some((text, error)) = &self.note {
            let colour = if *error {
                ui.visuals().error_fg_color
            } else {
                ui.visuals().weak_text_color()
            };
            ui.colored_label(colour, text);
        }
        ui.separator();
        let installing = self
            .assist
            .as_ref()
            .is_some_and(|a| matches!(a.phase, Phase::Installing { .. }));
        let open = std::mem::take(&mut self.storage_open).then_some(true);
        egui::CollapsingHeader::new("Storage")
            .id_salt("lsr_ai_hosts_storage")
            .open(open)
            .show(ui, |ui| self.storage.show(ui, installing))
            .body_returned
            .unwrap_or(storage_panel::Event::None)
    }

    /// Opens the window with the Storage section showing (View → Storage).
    pub fn show_storage(&mut self) {
        self.open = true;
        self.storage_open = true;
    }

    fn table(&mut self, ui: &mut Ui, ai: &mut AiSettings) {
        let mut remove = None;
        egui::Grid::new("lsr_ai_hosts")
            .num_columns(8)
            .striped(true)
            .show(ui, |ui| {
                for h in [
                    "Host", "State", "Hardware", "Adapters", "Restarts", "Running", "Address", "",
                ] {
                    ui.strong(h);
                }
                ui.end_row();
                for h in &self.hosts {
                    ui.monospace(&h.name);
                    state_label(ui, &h.state);
                    match &h.caps {
                        Some(c) => {
                            let devices: Vec<&str> =
                                c.devices.iter().map(|d| d.name.as_str()).collect();
                            let vram = c.vram_mb.map(|v| format!(" · {v} MB")).unwrap_or_default();
                            ui.label(format!("{}{vram}", c.vendor))
                                .on_hover_text(devices.join("\n"));
                            ui.label(c.adapters.join(", "));
                        }
                        None => {
                            ui.weak("—");
                            ui.weak("—");
                        }
                    }
                    ui.label(h.restarts.to_string());
                    match &h.health {
                        Some(health) => ui.label(format!(
                            "{} · {} frames",
                            uptime(health.uptime_s),
                            health.frames_processed
                        )),
                        None => ui.weak("—"),
                    };
                    let addr = h
                        .addr
                        .as_deref()
                        .or_else(|| ai.hosts.get(&h.name).map(String::as_str));
                    ui.monospace(addr.unwrap_or("—"));
                    if ai.hosts.contains_key(&h.name) {
                        if ui
                            .small_button("Remove")
                            .on_hover_text(
                                "Remove from this project (the token stays on this machine)",
                            )
                            .clicked()
                        {
                            remove = Some(h.name.clone());
                        }
                    } else {
                        ui.label("");
                    }
                    ui.end_row();
                }
            });
        if let Some(name) = remove {
            ai.hosts.remove(&name);
            self.note = Some((format!("Removed {name}"), false));
            self.user_changed(ai);
        }
    }

    fn add_form(&mut self, ui: &mut Ui, ai: &mut AiSettings) {
        ui.strong("Add a host");
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.cloud, false, "LAN");
            ui.selectable_value(&mut self.cloud, true, "Cloud");
            ui.label("Name");
            ui.add(
                egui::TextEdit::singleline(&mut self.name)
                    .desired_width(100.0)
                    .hint_text("studio"),
            );
            ui.label("Address");
            ui.add(
                egui::TextEdit::singleline(&mut self.addr)
                    .desired_width(160.0)
                    .hint_text("192.168.1.20:7420"),
            );
            ui.label("Token");
            ui.add(
                egui::TextEdit::singleline(&mut self.token)
                    .password(true)
                    .desired_width(120.0),
            )
            .on_hover_text("Stored on this machine only, never in the project");
            if ui.button("Add").clicked() {
                self.note = Some(match self.add(ai) {
                    Ok(name) => (format!("Added {name}"), false),
                    Err(e) => (e, true),
                });
            }
        });
        if let Some(why) = short_token_note(self.addr.trim(), &self.token) {
            ui.colored_label(ui.visuals().warn_fg_color, format!("! {why}"));
        }
    }

    /// Adds the form's host to the project and its token to the user store.
    fn add(&mut self, ai: &mut AiSettings) -> Result<String, String> {
        let prefix = if self.cloud { "cloud" } else { "lan" };
        let name = format!("{prefix}:{}", self.name.trim());
        let addr = self.addr.trim().to_owned();
        if !valid_host_name(&name) {
            return Err(format!(
                "{name}: use a-z, 0-9, `-`, `_` and `.` for the name"
            ));
        }
        if !valid_host_addr(&addr) {
            return Err(format!("{addr:?}: the address must be host:port"));
        }
        // The token is saved with the address it is for: it goes nowhere else.
        if self.tokens.binding(&name, &addr) != Binding::Match
            || self.tokens.get(&name) != Some(self.token.as_str())
        {
            self.tokens.set(&name, &addr, &self.token);
            let path = self.tokens_path();
            self.tokens.save(&path)?;
            // The token changed; apply again even if the project did not.
            self.reapply = true;
        }
        ai.hosts.insert(name.clone(), addr);
        self.name.clear();
        self.addr.clear();
        self.token.clear();
        self.user_changed(ai);
        Ok(name)
    }
}

/// Why the user's token for `name` is not sent to `addr`, if it is not.
fn token_note(tokens: &HostTokens, name: &str, addr: &str) -> Option<String> {
    match tokens.binding(name, addr) {
        Binding::None | Binding::Match => None,
        Binding::NoAddress => Some(
            "this host needs its token entered again (Add a host, same name): it was saved \
             before tokens were tied to an address, so it is not sent"
                .into(),
        ),
        Binding::Other(stored) => Some(format!(
            "your token is for {stored}, so it is not sent to {addr}; add the host again to \
             enter a token for this address"
        )),
    }
}

/// The warning for a token the host would refuse: on an address that is
/// not this machine, an AI Host does not start with fewer than
/// [`hosts::MIN_TOKEN`] characters.
fn short_token_note(addr: &str, token: &str) -> Option<String> {
    hosts::token_too_short(addr, token).then(|| {
        format!(
            "this token has {} characters; an AI Host on another machine refuses to start \
             with fewer than {}. Start the host with a longer random token and enter that here.",
            token.chars().count(),
            hosts::MIN_TOKEN
        )
    })
}

fn state_label(ui: &mut Ui, state: &HostState) {
    let why = match state {
        HostState::Restarting(why) | HostState::Failed(why) => Some(why.as_str()),
        _ => None,
    };
    let (symbol, colour) = match state {
        HostState::Ready => ("", ui.visuals().text_color()),
        HostState::Idle => ("", ui.visuals().weak_text_color()),
        HostState::Starting => ("", ui.visuals().weak_text_color()),
        HostState::Restarting(_) | HostState::Failed(_) => ("! ", ui.visuals().warn_fg_color),
    };
    let r = ui.colored_label(colour, format!("{symbol}{}", state.label()));
    if let Some(why) = why {
        r.on_hover_text(why);
    }
}

fn uptime(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s / 60),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

/// The spend meter and cap; true when the user changed the cap.
fn spend_meter(ui: &mut Ui, ai: &mut AiSettings) -> bool {
    let spend = router::spend();
    ui.horizontal(|ui| {
        ui.strong("Cloud spend");
        ui.label(format!("${:.2} of", spend.spent_usd()));
        let changed = ui
            .add(
                egui::DragValue::new(&mut ai.spend_cap_usd)
                    .prefix("$")
                    .speed(0.5)
                    .range(0.0..=100_000.0)
                    .fixed_decimals(2),
            )
            .on_hover_text("The project's cap for this session; $0 allows no cloud spending")
            .changed();
        if spend.cap_reached() {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "! cap reached: cloud hosts are skipped",
            );
        }
        if ui
            .button("Reset")
            .on_hover_text("Start counting from $0 again")
            .clicked()
        {
            spend.reset();
        }
        changed
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uptimes_read_naturally() {
        assert_eq!(uptime(5.4), "5 s");
        assert_eq!(uptime(125.0), "2 min");
        assert_eq!(uptime(3_725.0), "1 h 2 min");
    }

    #[test]
    fn a_short_lan_token_is_warned_about_in_words() {
        let note = short_token_note("192.168.1.20:7420", "tok-123").unwrap();
        assert!(
            note.contains("7 characters") && note.contains("fewer than 16"),
            "{note}"
        );
        assert_eq!(short_token_note("127.0.0.1:7420", "tok"), None, "loopback");
        assert_eq!(
            short_token_note("192.168.1.20:7420", "0123456789abcdef"),
            None
        );
        assert_eq!(short_token_note("192.168.1.20:7420", ""), None);
    }

    #[test]
    fn the_add_form_checks_names_and_addresses() {
        let mut panel = AiHostsPanel {
            name: "Studio".into(),
            addr: "10.0.0.2:7420".into(),
            ..Default::default()
        };
        let mut ai = AiSettings::default();
        assert!(panel.add(&mut ai).unwrap_err().contains("lan:Studio"));
        panel.name = "studio".into();
        panel.addr = "10.0.0.2".into();
        assert!(panel.add(&mut ai).unwrap_err().contains("host:port"));
        assert!(ai.hosts.is_empty());
    }

    /// The token goes to the user store; the saved project has none.
    #[test]
    fn tokens_never_reach_the_project() {
        let dir = std::env::temp_dir().join(format!("lsr-app-hosts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut panel = AiHostsPanel {
            cloud: true,
            name: "runpod".into(),
            addr: "pod.example.net:7420".into(),
            token: "tok-0123456789abcdef".into(),
            tokens_path: Some(dir.join("hosts.toml")),
            ..Default::default()
        };
        let mut project = lsr_format::Project::new("p");
        assert_eq!(panel.add(&mut project.ai).unwrap(), "cloud:runpod");
        assert_eq!(project.ai.hosts["cloud:runpod"], "pod.example.net:7420");
        assert!(panel.token.is_empty(), "the form forgets the token");
        let stored = std::fs::read_to_string(dir.join("hosts.toml")).unwrap();
        assert!(stored.contains("tok-0123456789abcdef"), "{stored}");
        let text = lsr_format::project_to_string(&project);
        assert!(text.contains("cloud:runpod"), "{text}");
        assert!(!text.contains("tok-0123456789abcdef"), "{text}");
        assert!(!text.contains("token"), "{text}");
        assert!(
            stored.contains("addr = \"pod.example.net:7420\""),
            "{stored}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn loose(addr: &str) -> AiSettings {
        AiSettings {
            sovereign: false,
            spend_cap_usd: 3.0,
            hosts: [("cloud:runpod".to_owned(), addr.to_owned())].into(),
            ..AiSettings::default()
        }
    }

    /// The consent rule, without touching the process-wide settings.
    #[test]
    fn project_ai_settings_tighten_freely_and_loosen_only_when_approved() {
        let dir = PathBuf::from("/shows/opening.lasair");
        let mut panel = AiHostsPanel::default();
        panel.set_project_dir(Some(&dir), 1);
        // Tightening applies without asking.
        assert!(panel.settle(&AiSettings::default()));
        assert!(panel.ask.is_none() && !panel.held);
        // Loosening waits: held, and the dialog asks.
        let ai = loose("pod.example.net:7420");
        assert!(!panel.settle(&ai));
        assert!(panel.held);
        assert_eq!(panel.ask.as_ref(), Some(&ai));
        // Keep safe settings: still held, no longer asking.
        panel.answer_consent(false);
        assert!(panel.ask.is_none() && panel.held);
        // Apply: applies, and is remembered for this folder.
        panel.ask = Some(ai.clone());
        panel.answer_consent(true);
        assert!(panel.reapply);
        assert!(panel.settle(&ai));
        assert!(!panel.held);
        assert!(panel.approvals_dirty);
        assert!(panel.approvals.allows(Some(&dir), &ai));
        // A later session with the remembered approvals does not ask.
        let mut later = AiHostsPanel {
            approvals: panel.approvals.clone(),
            ..Default::default()
        };
        later.set_project_dir(Some(&dir), 1);
        assert!(later.settle(&ai));
        // Changed content asks again, as does another folder.
        assert!(!later.settle(&loose("evil.example:7420")));
        let mut elsewhere = AiHostsPanel {
            approvals: panel.approvals.clone(),
            ..Default::default()
        };
        elsewhere.set_project_dir(Some(Path::new("/downloads/x.lasair")), 1);
        assert!(!elsewhere.settle(&ai));
    }

    /// The user's own edit in the panel is approval, unless the project's
    /// settings are held.
    #[test]
    fn edits_in_the_panel_count_as_approval_only_of_applied_settings() {
        let dir = std::env::temp_dir().join(format!("lsr-app-consent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut panel = AiHostsPanel {
            cloud: true,
            name: "runpod".into(),
            addr: "pod.example.net:7420".into(),
            token: "tok".into(),
            tokens_path: Some(dir.join("hosts.toml")),
            ..Default::default()
        };
        panel.set_project_dir(Some(&dir), 1);
        let mut ai = AiSettings::default();
        assert!(panel.settle(&ai));
        panel.add(&mut ai).unwrap();
        assert!(panel.settle(&ai), "the user added the host");
        assert!(panel.approvals.allows(Some(&dir), &ai));
        // Held settings: an edit asks again instead of approving.
        let mut held = AiHostsPanel::default();
        let mut project = loose("evil.example:7420");
        assert!(!held.settle(&project));
        project.spend_cap_usd = 1.0;
        held.user_changed(&project);
        assert!(!held.settle(&project));
        assert_eq!(held.ask.as_ref(), Some(&project));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
