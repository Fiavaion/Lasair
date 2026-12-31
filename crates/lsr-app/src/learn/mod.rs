//! Learn mode (FR-L1): interactive quests whose steps check themselves
//! against the live project. Quests are text files in `learn/quests/`
//! (docs/learn.md); a step's check is a pure function of a read-only
//! [`Snapshot`], evaluated a few times a second.

pub mod check;
pub mod markdown;
pub mod progress;
pub mod quest;

use std::path::PathBuf;

use crate::session::Session;
use egui::{RichText, Ui};
use lsr_core::graph::{Network, NodeId};
use lsr_core::pack::PackSet;
use lsr_stage::Stage;

use crate::project::ProjectState;
use check::{CookInfo, Snapshot};
use progress::Progress;
use quest::Quest;

/// Seconds between evaluations of the open quest's current step.
const TICK: f64 = 0.4;

/// What the panel asks the app to do (the panel does not own the project).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Start an empty scratch project.
    NewProject,
    /// Open this example project folder.
    OpenExample(PathBuf),
}

pub struct LearnPanel {
    quests: Vec<Quest>,
    progress: Progress,
    /// The quest shown, as an index into `quests`.
    open: Option<usize>,
    /// Steps of the open quest that are done.
    done: usize,
    /// The open quest has not begun, or not gone on after it was opened:
    /// nothing is checked until the student has the project it starts from,
    /// or says to use the open one. A patch that happens to have the nodes
    /// would tick the steps by itself.
    waiting: bool,
    /// The project was asked for; the quest begins when it has opened, and
    /// not with another that opens after the question was cancelled.
    asked: bool,
    /// [`ProjectState::opened`] at the last frame.
    opened: u64,
    show_hint: bool,
    last_tick: f64,
    request: Option<Request>,
    /// A line of feedback (an example that could not be found, a save that
    /// failed).
    note: Option<String>,
}

impl std::fmt::Debug for LearnPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LearnPanel")
            .field("quests", &self.quests.len())
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl Default for LearnPanel {
    fn default() -> Self {
        let progress = Progress::user_file().map_or_else(Progress::in_memory, Progress::load);
        Self::with(quest::shipped(), progress)
    }
}

impl LearnPanel {
    pub fn with(quests: Vec<Quest>, progress: Progress) -> Self {
        Self {
            quests,
            progress,
            open: None,
            done: 0,
            waiting: false,
            asked: false,
            opened: 0,
            show_hint: false,
            last_tick: f64::NEG_INFINITY,
            request: None,
            note: None,
        }
    }

    pub fn take_request(&mut self) -> Option<Request> {
        self.request.take()
    }

    /// The step the open quest waits on, if a quest is open and unfinished.
    fn current(&self) -> Option<&quest::Step> {
        self.open
            .filter(|_| !self.waiting)
            .and_then(|q| self.quests.get(q))
            .and_then(|q| q.steps.get(self.done))
    }

    /// Whether the app should build a snapshot now, and whether that
    /// snapshot needs the Stage model.
    pub fn wants_tick(&self, now: f64) -> Option<bool> {
        let step = self.current()?;
        (now - self.last_tick >= TICK).then(|| step.check.needs_stage())
    }

    /// Evaluates the open quest's current step against `snapshot`.
    pub fn tick(&mut self, now: f64, snapshot: &Snapshot<'_>) {
        self.last_tick = now;
        let Some(q) = self.open else { return };
        let quest = &self.quests[q];
        // A following step that needs the Stage model, which was not read
        // for this tick, waits for the next one.
        let mut done = self.done;
        progress::advance(quest, &mut done, snapshot);
        if done != self.done {
            self.done = done;
            self.show_hint = false;
            if self.progress.set(&quest.id, done)
                && let Err(e) = self.progress.save()
            {
                log::warn!("learn: could not save progress: {e}");
                self.note = Some(format!("Could not save your progress: {e}"));
            }
        }
    }

    /// Once per frame: evaluates the open quest's step when it is time.
    /// Reads the project, never writes it, and does nothing while no quest
    /// is open. `held`: what was asked for waits for the Stage's take.
    pub fn frame(&mut self, now: f64, engine: &Session, project: &ProjectState, held: bool) {
        self.follow(project.opened, held || project.waits());
        let Some(need_stage) = self.wants_tick(now) else {
            return;
        };
        let packs = pack_instances(engine.network(), engine.packs());
        // With what plays: Stage launches are live values (A80).
        let stage = need_stage.then(|| {
            let mut stage = Stage::read(engine.network(), engine.registry());
            let live = engine.live_values();
            stage.follow_live(|n| live.get(n, "target").and_then(lsr_stage::target_of));
            stage
        });
        let cook = EngineCook(engine);
        let snapshot = Snapshot {
            network: engine.network(),
            registry: engine.registry(),
            cook: &cook,
            stage: stage.as_ref(),
            mappings: &project.meta.mappings,
            pack_instances: &packs,
            // An example's copy has one before it is saved.
            project_dir: engine.project_dir(),
        };
        self.tick(now, &snapshot);
    }

    /// Begins the quest when the project it asked for has opened (`opened`,
    /// [`ProjectState::opened`], went up). Once nothing is waited for and
    /// none has, it is not coming: it was cancelled, or did not open.
    fn follow(&mut self, opened: u64, waits: bool) {
        if opened != self.opened {
            self.opened = opened;
            if std::mem::take(&mut self.asked) {
                self.begin();
            }
        } else if self.request.is_none() && !waits {
            self.asked = false;
        }
    }

    /// Whether the panel wants frames even when nothing else changes, so
    /// its ticks appear while the student works.
    pub fn is_active(&self) -> bool {
        self.current().is_some()
    }

    fn open_quest(&mut self, index: usize) {
        let quest = &self.quests[index];
        self.open = Some(index);
        // A version with more steps may have written the progress.
        self.done = self.progress.done(&quest.id).min(quest.steps.len());
        self.waiting = self.done < quest.steps.len();
        self.asked = false;
        self.show_hint = false;
        self.last_tick = f64::NEG_INFINITY;
        self.note = None;
    }

    /// The open quest's steps are checked from here on.
    fn begin(&mut self) {
        self.waiting = false;
        self.last_tick = f64::NEG_INFINITY;
    }

    /// The first quest, in its new project: what the welcome starts. One
    /// that was begun before is shown as it stands: going on or starting
    /// again is the student's choice.
    pub fn start_first(&mut self) {
        self.open_quest(0);
        if self.done == 0 {
            self.ask_project(0);
        }
    }

    /// The first quest, for the welcome to announce.
    pub fn first(&self) -> &Quest {
        &self.quests[0]
    }

    fn restart(&mut self, index: usize) {
        self.done = 0;
        self.waiting = true;
        self.show_hint = false;
        if self.progress.set(&self.quests[index].id, 0) {
            let _ = self.progress.save();
        }
    }

    /// Asks the app for the project the quest starts from.
    fn ask_project(&mut self, index: usize) {
        self.note = None;
        self.request = Some(match &self.quests[index].start {
            Some(rel) => match resolve_example(rel) {
                Some(p) => Request::OpenExample(p),
                None => {
                    self.note = Some(format!(
                        "Could not find {rel}. Open it with File, Open Project, then press Use \
                         the open project."
                    ));
                    return;
                }
            },
            None => Request::NewProject,
        });
        self.asked = self.waiting;
    }

    pub fn ui(&mut self, ui: &mut Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| match self.open {
                None => self.list_ui(ui),
                Some(q) => self.quest_ui(ui, q),
            });
    }

    fn list_ui(&mut self, ui: &mut Ui) {
        ui.heading("Learn");
        ui.label(
            "Short quests that teach Lasair by doing. Each step watches your project and ticks \
             itself when you have done it.",
        );
        let finished = self
            .quests
            .iter()
            .filter(|q| self.progress.is_complete(q))
            .count();
        ui.weak(format!(
            "{finished} of {} quests finished",
            self.quests.len()
        ));
        ui.separator();
        let mut chosen = None;
        for (i, q) in self.quests.iter().enumerate() {
            let done = self.progress.done(&q.id).min(q.steps.len());
            ui.horizontal(|ui| {
                mark(
                    ui,
                    if done == q.steps.len() {
                        Mark::Done
                    } else {
                        Mark::Todo
                    },
                );
                if ui.link(RichText::new(&q.title).strong()).clicked() {
                    chosen = Some(i);
                }
            });
            ui.indent(("quest", i), |ui| {
                ui.label(&q.summary);
                ui.weak(format!(
                    "{} min · {} steps · {done} done",
                    q.minutes,
                    q.steps.len()
                ));
                if !q.prerequisites.is_empty() {
                    ui.weak(format!("Do first: {}", self.titles_of(&q.prerequisites)));
                }
            });
            ui.add_space(4.0);
        }
        if let Some(i) = chosen {
            self.open_quest(i);
        }
    }

    /// Titles of the quests with these slugs.
    fn titles_of(&self, slugs: &[String]) -> String {
        slugs
            .iter()
            .map(|s| {
                self.quests
                    .iter()
                    .find(|q| q.slug() == s)
                    .map_or(s.as_str(), |q| q.title.as_str())
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn quest_ui(&mut self, ui: &mut Ui, index: usize) {
        let quest = self.quests[index].clone();
        if ui.button("< All quests").clicked() {
            self.open = None;
            return;
        }
        ui.heading(&quest.title);
        ui.label(&quest.summary);
        ui.weak(format!("About {} minutes", quest.minutes));
        let total = quest.steps.len();
        ui.add(
            egui::ProgressBar::new(self.done as f32 / total as f32)
                .text(format!("{} of {total} steps", self.done)),
        );
        ui.horizontal_wrapped(|ui| {
            let (label, tip) = match &quest.start {
                Some(_) => (
                    "Open the example project",
                    "Opens the project this quest starts from",
                ),
                None => (
                    "Start in a new project",
                    "Starts an empty project (you are asked before unsaved work is lost)",
                ),
            };
            if ui.button(label).on_hover_text(tip).clicked() {
                self.ask_project(index);
            }
            if self.waiting {
                if ui
                    .button("Use the open project")
                    .on_hover_text("Steps the open project already meets are ticked at once")
                    .clicked()
                {
                    self.begin();
                }
            } else if ui
                .button("Restart quest")
                .on_hover_text("Forget your progress in this quest")
                .clicked()
            {
                self.restart(index);
            }
        });
        if let Some(note) = &self.note {
            ui.colored_label(crate::theme::Theme::of(ui).warning_text, note);
        }
        ui.separator();
        for (i, step) in quest.steps.iter().enumerate() {
            let n = i + 1;
            if i < self.done {
                ui.horizontal(|ui| {
                    mark(ui, Mark::Done);
                    ui.label(format!("{n}. {}", step.title));
                });
            } else if i == self.done && !self.waiting {
                ui.horizontal(|ui| {
                    mark(ui, Mark::Now);
                    ui.label(RichText::new(format!("{n}. {}", step.title)).strong());
                });
                ui.indent(("step", i), |ui| {
                    markdown::show(ui, &step.text);
                    if let Some(hint) = &step.hint {
                        ui.checkbox(&mut self.show_hint, "Show a hint");
                        if self.show_hint {
                            ui.group(|ui| markdown::show(ui, hint));
                        }
                    }
                    ui.weak("Waiting for you to do this...");
                });
            } else {
                ui.horizontal(|ui| {
                    mark(ui, Mark::Todo);
                    ui.weak(format!("{n}. {}", step.title));
                });
            }
        }
        if self.done >= total {
            ui.separator();
            ui.label(RichText::new("Quest finished. Well done.").strong());
            if let Some(next) = (index + 1 < self.quests.len()).then_some(index + 1)
                && ui
                    .button(format!("Next: {}", self.quests[next].title))
                    .clicked()
            {
                self.open_quest(next);
            }
        }
    }
}

/// The engine's cook counts and errors, as checks see them.
struct EngineCook<'a>(&'a Session);

impl CookInfo for EngineCook<'_> {
    fn cooks(&self, node: NodeId) -> u64 {
        self.0.stat(node).map_or(0, |s| s.cooks)
    }

    fn error(&self, node: NodeId) -> Option<&str> {
        self.0.error(node)
    }
}

/// The names of the Packs a project's patch has an instance of, sorted. An
/// instance is one node whose type is a Pack the project carries.
pub fn pack_instances(net: &Network, packs: &PackSet) -> Vec<String> {
    let found: std::collections::BTreeSet<&str> = net
        .nodes()
        .filter_map(|n| packs.for_type(&n.type_id))
        .map(|def| def.name.as_str())
        .collect();
    found.into_iter().map(str::to_owned).collect()
}

#[derive(Clone, Copy)]
enum Mark {
    Done,
    Now,
    Todo,
}

/// A small drawn mark: the default fonts have no check mark or arrow.
fn mark(ui: &mut Ui, kind: Mark) {
    use egui::{Role, Sense, Shape, Stroke, WidgetInfo, vec2};
    let size = ui.text_style_height(&egui::TextStyle::Body);
    let (rect, response) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let (label, colour) = match kind {
        Mark::Done => ("done", crate::theme::Theme::of(ui).views.ok),
        Mark::Now => ("current step", ui.visuals().strong_text_color()),
        Mark::Todo => ("not yet", ui.visuals().weak_text_color()),
    };
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, label));
    let (c, r) = (rect.center(), size * 0.32);
    let painter = ui.painter();
    match kind {
        Mark::Done => {
            painter.add(Shape::line(
                vec![
                    c + vec2(-r, 0.0),
                    c + vec2(-r * 0.3, r * 0.75),
                    c + vec2(r, -r * 0.75),
                ],
                Stroke::new(2.0, colour),
            ));
        }
        Mark::Now => {
            painter.add(Shape::convex_polygon(
                vec![
                    c + vec2(-r * 0.6, -r),
                    c + vec2(-r * 0.6, r),
                    c + vec2(r, 0.0),
                ],
                colour,
                Stroke::NONE,
            ));
        }
        Mark::Todo => {
            painter.circle_stroke(c, r, Stroke::new(1.0, colour));
        }
    }
}

/// Finds an example project that ships with Lasair
/// ([`crate::palette::shipped`]).
pub fn resolve_example(rel: &str) -> Option<PathBuf> {
    crate::palette::shipped()
        .map(|root| root.join(rel))
        .filter(|p| p.is_dir())
}

#[cfg(test)]
mod tests;
