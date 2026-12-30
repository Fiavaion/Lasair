//! The Palette (FR-P7): the Packs that ship with Lasair and the user's own,
//! to add to the patch, and the example projects, to open.
//!
//! The Packs are read from the `packs` folder beside the program (in the
//! source tree while developing) and from `packs` in the settings folder.
//! Adding one puts an instance in the patch. A project carries its own copy
//! of every Pack it uses (PRD A41): the first instance copies the
//! definition into the project, and later ones use that copy.
//!
//! When the library has another version of a Pack than the project's copy,
//! the Palette says so and the Pack's nodes are marked on the canvas.
//! Updating is asked for here, shows what it will do to the instances
//! first, and is one undo step.

use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{RichText, Ui};
use lsr_core::graph::{Edit, Network, Node, NodeId};
use lsr_core::pack::{PackDef, PackSet, UpdateReport, Version};
use lsr_core::registry::Registry;
use lsr_format::Library;

use crate::patch::PatchEditor;
use crate::session::Session;

/// What the Palette read from disk.
#[derive(Default)]
struct Shelf {
    /// The newest version of each Pack, by label.
    packs: Vec<PackDef>,
    /// Example projects: name and folder.
    examples: Vec<(String, PathBuf)>,
    /// Pack folders that could not be read, with why.
    problems: Vec<String>,
}

impl Shelf {
    fn read() -> Self {
        let mut shelf = Shelf::default();
        let root = shipped();
        let packs = root.as_ref().map(|r| r.join("packs"));
        let own = crate::settings::config_dir()
            .map(|d| d.join("packs"))
            .filter(|d| d.is_dir());
        for dir in packs.into_iter().chain(own) {
            match Library::open(&dir) {
                // A Pack of the user's replaces a shipped one of its name.
                Ok(library) => {
                    for def in library.latest() {
                        shelf.packs.retain(|d| d.name != def.name);
                        shelf.packs.push(def.clone());
                    }
                }
                Err(e) => shelf.problems.push(format!("{}: {e}", dir.display())),
            }
        }
        shelf
            .packs
            .sort_by(|a, b| a.display_label().cmp(b.display_label()));
        if let Some(root) = root
            && let Ok(entries) = std::fs::read_dir(root.join("examples"))
        {
            shelf.examples = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "lasair") && p.is_dir())
                .filter_map(|p| Some((p.file_stem()?.to_str()?.to_owned(), p)))
                .collect();
            shelf.examples.sort();
        }
        shelf
    }
}

/// The folder whose `packs` and `examples` ship with Lasair: the one the
/// program is in or one above it (a release folder, or a checkout's build
/// folder), where an installer puts them (`Contents/Resources` of the
/// macOS app, `usr/share/lasair` of the AppImage), else the source tree
/// this was built from. It is the one with `packs`: a build folder has an
/// `examples` of its own. Not the working folder: a project folder has a
/// `packs` too.
pub fn shipped() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    shipped_from(exe.as_deref(), &source)
}

/// [`shipped`] for the program at `exe`, built from `source`.
fn shipped_from(exe: Option<&std::path::Path>, source: &std::path::Path) -> Option<PathBuf> {
    exe.iter()
        .flat_map(|e| e.ancestors().skip(1).take(5))
        .flat_map(|dir| {
            [
                dir.to_owned(),
                dir.join("Resources"),
                dir.join("share/lasair"),
            ]
        })
        .chain([source.to_owned()])
        .find(|root| root.join("packs").is_dir())
}

/// Adds an instance of `def` to the patch at `at` and returns the new
/// node. A project that has a Pack of that name uses its own copy,
/// whatever its version. Otherwise the definition is copied into the
/// project, with the Packs it contains (from `shelf`), in the same undo
/// step as the new node.
pub fn add_pack(
    engine: &mut Session,
    shelf: &[PackDef],
    def: &PackDef,
    at: [f32; 2],
) -> Result<NodeId, String> {
    let label = format!("add {}", def.display_label());
    if engine.packs().get(&def.name).is_some() {
        let id = engine.alloc_id();
        let node = instance(engine.network(), def, id, at);
        engine
            .edit(&label, [Edit::AddNode { node }])
            .map_err(|e| e.to_string())?;
        return Ok(id);
    }
    engine.change_project(&label, |net, packs, base| {
        copy_in(packs, shelf, def);
        let registry = packs.register(base).map_err(|e| e.to_string())?;
        let id = net.alloc_id();
        let node = instance(net, def, id, at);
        net.apply(&registry, Edit::AddNode { node })
            .map_err(|e| e.to_string())?;
        Ok(id)
    })
}

fn instance(net: &Network, def: &PackDef, id: NodeId, at: [f32; 2]) -> Node {
    let mut node = Node::new(id, def.type_id(), net.unique_name(&def.name));
    node.pos = [at[0].round(), at[1].round()];
    node
}

/// Copies `def` into `packs`, and from `shelf` the Packs it contains that
/// the project does not have.
fn copy_in(packs: &mut PackSet, shelf: &[PackDef], def: &PackDef) {
    let mut todo = vec![def];
    while let Some(d) = todo.pop() {
        if packs.get(&d.name).is_some() {
            continue;
        }
        packs.insert(d.clone());
        let inside = d.dependencies();
        todo.extend(shelf.iter().filter(|s| inside.contains(s.name.as_str())));
    }
}

/// Replaces the project's copy of Pack `new.name` with `new`, fitting
/// every instance to it (`PackSet::update`). The Packs `new` contains
/// that the project lacks come from `shelf`.
fn update_change(
    new: PackDef,
    shelf: Vec<PackDef>,
) -> impl FnOnce(&mut Network, &mut PackSet, &Registry) -> Result<UpdateReport, String> {
    move |net, packs, base| {
        for name in new.dependencies() {
            if packs.get(name).is_none()
                && let Some(inner) = shelf.iter().find(|d| d.name == name)
            {
                copy_in(packs, &shelf, inner);
            }
        }
        let mut nets = BTreeMap::from([(lsr_format::MAIN.to_owned(), std::mem::take(net))]);
        let report = packs
            .update(new, base, &mut nets)
            .map_err(|e| e.to_string())?;
        *net = nets.remove(lsr_format::MAIN).unwrap_or_default();
        Ok(report)
    }
}

/// What [`update`] would do, with nothing changed.
pub fn preview_update(
    engine: &Session,
    shelf: &[PackDef],
    new: &PackDef,
) -> Result<UpdateReport, String> {
    engine.preview_project(update_change(new.clone(), shelf.to_vec()))
}

/// Updates the project's copy of a Pack to `new` as one undo step, and
/// reports the interface changes and what happened to each instance.
pub fn update(
    engine: &mut Session,
    shelf: &[PackDef],
    new: &PackDef,
) -> Result<UpdateReport, String> {
    let label = format!("update {}", new.display_label());
    engine.change_project(&label, update_change(new.clone(), shelf.to_vec()))
}

/// An update the user asked for and has not confirmed.
struct Pending {
    def: PackDef,
    /// What it will do, or why it cannot be done.
    report: Result<UpdateReport, String>,
}

#[derive(Default)]
pub struct Palette {
    /// Read when the Palette is first shown, and again on Reload.
    shelf: Option<Shelf>,
    query: String,
    /// An example the user asked to open ([`Self::take_open`]).
    open: Option<PathBuf>,
    /// Why the last Pack could not be added, or what an update did.
    note: Option<String>,
    /// The Packs the library has a newer version of than the project
    /// ([`Self::newer`]), and the session revision they were found at.
    newer: (Option<u64>, BTreeMap<String, Version>),
    pending: Option<Pending>,
}

impl Palette {
    /// The Packs of the project that the library has a newer version of:
    /// operator type → that version. Read again when the project changes;
    /// nothing is read from disk for a project without Packs.
    pub fn newer(&mut self, engine: &Session) -> &BTreeMap<String, Version> {
        if engine.packs().is_empty() {
            self.newer = (None, BTreeMap::new());
        } else if self.newer.0 != Some(engine.revision()) || self.shelf.is_none() {
            let shelf = self.shelf.get_or_insert_with(Shelf::read);
            let found = shelf.packs.iter().filter_map(|d| {
                let mine = engine.packs().get(&d.name)?;
                (d.version > mine.version).then(|| (d.type_id(), d.version))
            });
            self.newer = (Some(engine.revision()), found.collect());
        }
        &self.newer.1
    }

    /// The window that shows what an update will do and asks to go on.
    pub fn window(&mut self, ctx: &egui::Context, engine: Option<&mut Session>) {
        let (Some(pending), Some(engine)) = (&self.pending, engine) else {
            return;
        };
        let mut open = true;
        let mut go = false;
        let mut cancel = false;
        egui::Window::new("Update Pack")
            .open(&mut open)
            .collapsible(false)
            .default_width(420.0)
            .show(ctx, |ui| {
                match &pending.report {
                    Ok(report) => {
                        ui.label(
                            RichText::new(format!(
                                "{}: {} → {}",
                                pending.def.display_label(),
                                report.from,
                                report.to
                            ))
                            .strong(),
                        );
                        if report.breaking() {
                            ui.colored_label(
                                crate::theme::Theme::of(ui).warning_text,
                                "A breaking update: the Pack's interface may have changed. \
                                 Check its instances afterwards.",
                            );
                        }
                        if report.changes.is_empty() && report.instances.is_empty() {
                            ui.label(
                                "The interface is the same and every instance keeps its values.",
                            );
                        }
                        egui::ScrollArea::vertical()
                            .max_height(240.0)
                            .show(ui, |ui| {
                                for change in &report.changes {
                                    ui.monospace(change.to_string());
                                }
                                for line in &report.instances {
                                    ui.label(line);
                                }
                            });
                        ui.weak("Every instance in this project changes. One undo takes it back.");
                    }
                    Err(e) => {
                        ui.colored_label(crate::theme::Theme::of(ui).error_text, e);
                    }
                }
                ui.separator();
                ui.horizontal(|ui| {
                    go = ui
                        .add_enabled(pending.report.is_ok(), egui::Button::new("Update"))
                        .clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if go {
            let shelf = self.shelf.as_ref().map_or(&[][..], |s| &s.packs);
            self.note = Some(match update(engine, shelf, &pending.def) {
                Ok(report) => format!(
                    "{} is now version {}.",
                    pending.def.display_label(),
                    report.to
                ),
                Err(e) => format!("{} was not updated: {e}", pending.def.display_label()),
            });
        }
        if go || cancel || !open {
            self.pending = None;
        }
    }

    /// The example project the user asked to open, once.
    pub fn take_open(&mut self) -> Option<PathBuf> {
        self.open.take()
    }

    /// Draws the Palette. A Pack that is added goes to canvas position
    /// `at` of `patch` and is selected.
    pub fn ui(
        &mut self,
        ui: &mut Ui,
        engine: Option<&mut Session>,
        patch: &mut PatchEditor,
        at: [f32; 2],
    ) {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Search…")
                    .desired_width(140.0),
            );
            if ui
                .small_button("Reload")
                .on_hover_text("Read the Pack and example folders again")
                .clicked()
            {
                self.shelf = None;
                self.newer.0 = None;
            }
        });
        let shelf = self.shelf.get_or_insert_with(Shelf::read);
        for problem in &shelf.problems {
            ui.colored_label(ui.visuals().warn_fg_color, problem);
        }
        if let Some(note) = &self.note {
            ui.colored_label(ui.visuals().warn_fg_color, note);
        }
        let query = self.query.trim().to_lowercase();
        let wanted = |texts: &[&str]| {
            query.is_empty() || texts.iter().any(|t| t.to_lowercase().contains(&query))
        };
        let mut add = None;
        let mut change = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // The project's own Packs (made here, or unlocked copies).
                let own: Vec<&PackDef> = engine
                    .as_ref()
                    .map(|e| e.packs().iter())
                    .into_iter()
                    .flatten()
                    .filter(|d| shelf.packs.iter().all(|s| s.name != d.name))
                    .filter(|d| wanted(&[d.display_label(), &d.name, &d.summary]))
                    .collect();
                if !own.is_empty() {
                    egui::CollapsingHeader::new(format!("This project ({})", own.len()))
                        .id_salt("lsr-palette-own")
                        .default_open(true)
                        .show(ui, |ui| {
                            for def in own {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(def.display_label()).strong());
                                    ui.weak(def.version.to_string());
                                    if ui
                                        .small_button("Add")
                                        .on_hover_text("Add an instance of this Pack to the patch")
                                        .clicked()
                                    {
                                        add = Some(def.clone());
                                    }
                                });
                                if !def.summary.is_empty() {
                                    ui.label(&def.summary);
                                }
                            }
                        });
                }
                let packs: Vec<&PackDef> = shelf
                    .packs
                    .iter()
                    .filter(|d| wanted(&[d.display_label(), &d.name, &d.summary]))
                    .collect();
                egui::CollapsingHeader::new(format!("Packs ({})", packs.len()))
                    .id_salt("lsr-palette-packs")
                    .default_open(true)
                    .show(ui, |ui| {
                        if shelf.packs.is_empty() {
                            ui.weak("No Packs were found beside the program.");
                        }
                        let project = engine.as_ref().map(|e| e.packs());
                        for def in packs {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(def.display_label()).strong());
                                ui.weak(def.version.to_string());
                                if ui
                                    .add_enabled(engine.is_some(), egui::Button::new("Add").small())
                                    .on_hover_text("Add an instance of this Pack to the patch")
                                    .clicked()
                                {
                                    add = Some(def.clone());
                                }
                            });
                            if let Some(mine) = project.and_then(|p| p.get(&def.name)) {
                                if mine.version == def.version {
                                    ui.weak("In this project.");
                                } else {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.weak(format!(
                                            "This project has version {}; Add uses that copy.",
                                            mine.version
                                        ));
                                        let verb = if def.version > mine.version {
                                            "Update"
                                        } else {
                                            "Change"
                                        };
                                        if ui
                                            .small_button(format!("{verb} to {}…", def.version))
                                            .on_hover_text(
                                                "Shows what changes for the instances first",
                                            )
                                            .clicked()
                                        {
                                            change = Some(def.clone());
                                        }
                                    });
                                }
                            }
                            ui.label(&def.summary);
                            if !def.help.trim().is_empty() {
                                egui::CollapsingHeader::new("Help")
                                    .id_salt(("lsr-palette-help", &def.name))
                                    .show(ui, |ui| crate::learn::markdown::show(ui, &def.help));
                            }
                            ui.add_space(6.0);
                        }
                    });
                let examples: Vec<&(String, PathBuf)> = shelf
                    .examples
                    .iter()
                    .filter(|(name, _)| wanted(&[name]))
                    .collect();
                egui::CollapsingHeader::new(format!("Examples ({})", examples.len()))
                    .id_salt("lsr-palette-examples")
                    .show(ui, |ui| {
                        for (name, dir) in examples {
                            if ui
                                .link(name)
                                .on_hover_text("Open this example project")
                                .clicked()
                            {
                                self.open = Some(dir.clone());
                            }
                        }
                    });
            });
        if let (Some(def), Some(engine)) = (change, engine.as_deref()) {
            let report = preview_update(engine, &shelf.packs, &def);
            self.pending = Some(Pending { def, report });
        }
        if let (Some(def), Some(engine)) = (add, engine) {
            // Inside a Pack the instance goes into that Pack, which can
            // hold only Packs the project already has.
            if engine.depth() > 0 {
                self.note = match engine.packs().get(&def.name) {
                    Some(_) => {
                        patch.add_node(engine, &def.type_id(), egui::pos2(at[0], at[1]));
                        None
                    }
                    None => Some(format!(
                        "{} is not in this project yet. Add it to the project's own network \
                         once; then it can be used inside a Pack.",
                        def.display_label()
                    )),
                };
                return;
            }
            match add_pack(engine, &shelf.packs, &def, at) {
                Ok(id) => {
                    patch.select_only(Some(id));
                    self.note = None;
                }
                Err(e) => {
                    self.note = Some(format!("{} was not added: {e}", def.display_label()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shelf_packs() -> Vec<PackDef> {
        let shelf = Shelf::read();
        assert_eq!(shelf.problems, Vec::<String>::new());
        shelf.packs
    }

    fn instances(s: &Session) -> usize {
        s.network()
            .nodes()
            .filter(|n| s.packs().for_type(&n.type_id).is_some())
            .count()
    }

    /// What the show has is the document expanded afresh.
    fn follows(s: &mut Session) {
        s.settle();
        let want = match s.packs().is_empty() {
            true => s.network().clone(),
            false => {
                s.packs()
                    .flatten(s.network(), s.registry())
                    .unwrap()
                    .network
            }
        };
        // Not the ID counters: the show's copy has had the IDs of the
        // nodes inside Packs, and allocates none.
        let parts = |n: &Network| {
            let nodes: Vec<Node> = n.nodes().cloned().collect();
            (nodes, n.wires().collect::<Vec<_>>())
        };
        assert_eq!(parts(s.engine().network()), parts(&want));
    }

    /// The Palette finds the shipped Packs and the examples from a
    /// checkout, and every example project is listed.
    #[test]
    fn the_packs_are_found_where_the_installers_put_them() {
        let root = std::env::temp_dir().join(format!("lsr-shipped-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let nowhere = root.join("no-source");
        for (exe, packs) in [
            (
                "mac/Lasair.app/Contents/MacOS/lasair-app",
                "mac/Lasair.app/Contents/Resources",
            ),
            ("linux/usr/bin/lasair-app", "linux/usr/share/lasair"),
            ("folder/lasair-app", "folder"),
        ] {
            std::fs::create_dir_all(root.join(packs).join("packs")).unwrap();
            let found = shipped_from(Some(&root.join(exe)), &nowhere);
            assert_eq!(found, Some(root.join(packs)), "{exe}");
        }
        assert_eq!(
            shipped_from(Some(&root.join("none/bin/app")), &nowhere),
            None
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_shelf_holds_the_shipped_packs_and_the_examples() {
        let shelf = Shelf::read();
        assert!(shelf.packs.len() >= 15, "{} Packs", shelf.packs.len());
        assert!(shelf.packs.iter().all(|d| !d.summary.is_empty()));
        assert!(shelf.examples.iter().any(|(n, _)| n == "pack-beat-flash"));
        assert!(shelf.examples.iter().all(|(_, dir)| dir.is_dir()));
    }

    /// The first instance copies the Pack into the project and the second
    /// uses that copy; each is one undo step, in order with the edits
    /// around them, and undoing the first takes the copy out again.
    #[test]
    fn adding_a_pack_copies_it_once_and_undo_takes_each_step_back() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        let shelf = shelf_packs();
        let def = shelf.iter().find(|d| d.name == "beat_flash").unwrap();
        let noise = s.alloc_id();
        let node = Node::new(noise, "img.noise", "noise1");
        s.edit("add noise", [Edit::AddNode { node }]).unwrap();

        let first = add_pack(&mut s, &shelf, def, [10.0, 20.0]).unwrap();
        assert_eq!(s.history().undo_label(), Some("add Beat Flash"));
        assert_eq!((s.packs().len(), instances(&s)), (1, 1));
        assert_eq!(s.network().node(first).unwrap().name, "beat_flash1");
        follows(&mut s);
        s.edit(
            "bpm",
            [Edit::SetParam {
                node: first,
                param: "bpm".into(),
                value: Some(lsr_core::graph::Param::constant(serde_json::json!(90.0))),
            }],
        )
        .unwrap();
        let second = add_pack(&mut s, &shelf, def, [10.0, 120.0]).unwrap();
        assert_eq!((s.packs().len(), instances(&s)), (1, 2));
        assert_eq!(s.network().node(second).unwrap().name, "beat_flash2");
        follows(&mut s);
        let whole = s.network().clone();

        for (label, packs, count) in [
            ("add Beat Flash", 1, 1),
            ("bpm", 1, 1),
            ("add Beat Flash", 0, 0),
            ("add noise", 0, 0),
        ] {
            assert_eq!(s.history().undo_label(), Some(label));
            assert!(s.undo().unwrap());
            if label == "add noise" {
                break;
            }
            assert_eq!((s.packs().len(), instances(&s)), (packs, count), "{label}");
            follows(&mut s);
        }
        assert!(!s.history().can_undo());
        for _ in 0..4 {
            assert!(s.redo().unwrap());
            follows(&mut s);
        }
        assert!(!s.history().can_redo());
        assert_eq!(s.network(), &whole);
        assert_eq!(s.packs().len(), 1);

        // A new edit after undoing the copy leaves nothing to redo.
        for _ in 0..3 {
            s.undo().unwrap();
        }
        assert!(s.packs().is_empty());
        s.edit(
            "move",
            [Edit::Move {
                node: noise,
                pos: [5.0, 5.0],
            }],
        )
        .unwrap();
        assert!(!s.history().can_redo());
        follows(&mut s);
    }

    /// The library has a newer Beat Flash than the project: the Palette
    /// knows, the update says what it will do before it is done, it fits
    /// the instance, and one undo takes it back. A breaking one is marked.
    #[test]
    fn an_update_says_what_it_does_and_one_undo_takes_it_back() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        crate::session::tests::with_example(&mut s, "pack-beat-flash.lasair");
        let flash1 = s.network().node_by_name("flash1").unwrap().id;
        let mine = s.packs().get("beat_flash").unwrap().clone();
        assert_eq!(s.param_number(flash1, "bpm", false), Some(128.0));

        // 1.1.0 narrows BPM to 100: the instance's 128 no longer fits.
        let mut minor = mine.clone();
        minor.version = Version::new(1, 1, 0);
        minor.params[0].max = Some(100.0);
        minor.params[0].default = serde_json::json!(90.0);
        let mut palette = Palette {
            shelf: Some(Shelf {
                packs: vec![minor.clone()],
                ..Shelf::default()
            }),
            ..Palette::default()
        };
        assert_eq!(
            palette.newer(&s),
            &BTreeMap::from([("cmp.pack_beat_flash".to_owned(), minor.version)])
        );

        let before = (s.network().clone(), s.packs().clone());
        let preview = preview_update(&s, &[], &minor).unwrap();
        assert_eq!(
            (s.network(), s.packs()),
            (&before.0, &before.1),
            "only a look"
        );
        assert!(!preview.breaking());
        assert!(
            preview
                .instances
                .iter()
                .any(|l| l.contains("flash1") && l.contains("bpm")),
            "{preview}"
        );
        let report = update(&mut s, &[], &minor).unwrap();
        assert_eq!(report, preview);
        assert_eq!(s.history().undo_label(), Some("update Beat Flash"));
        assert_eq!(s.packs().get("beat_flash").unwrap().version, minor.version);
        assert_eq!(s.param_number(flash1, "bpm", false), Some(100.0));
        follows(&mut s);
        assert!(palette.newer(&s).is_empty(), "the project has it now");

        assert!(s.undo().unwrap());
        assert_eq!((s.network(), s.packs()), (&before.0, &before.1));
        assert_eq!(s.param_number(flash1, "bpm", false), Some(128.0));
        follows(&mut s);
        assert_eq!(palette.newer(&s).len(), 1);

        // 2.0.0 drops Decay: a breaking update, and it says so.
        let mut major = mine.clone();
        major.version = Version::new(2, 0, 0);
        major.params.retain(|p| p.name != "decay");
        let report = preview_update(&s, &[], &major).unwrap();
        assert!(report.breaking());
        assert!(
            report.to_string().contains("- parameter `decay`"),
            "{report}"
        );

        // The window draws what is pending, and does nothing until asked.
        palette.pending = Some(Pending {
            def: major,
            report: Ok(report),
        });
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            palette.window(ui.ctx(), Some(&mut s));
        })
        .textures_delta
        .clear();
        assert!(palette.pending.is_some());
        assert_eq!(s.packs().get("beat_flash").unwrap().version, mine.version);
    }

    /// Every shipped Pack can be added to an empty project and cooks there
    /// with nothing connected.
    #[test]
    fn the_shipped_packs_all_add_and_cook() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        // The families the test engine starts without.
        s.extend(|registry, library| {
            lsr_ops_pnt::register(registry);
            lsr_ops_pnt::library(library);
            lsr_ops_msh::register(registry);
            lsr_ops_msh::library(library);
            lsr_ops_mat::register(registry);
            lsr_ops_mat::library(library);
            lsr_ops_dat::register(registry);
            lsr_ops_dat::library(library);
        });
        let shelf = shelf_packs();
        let mut added = Vec::new();
        for (i, def) in shelf.iter().enumerate() {
            let at = [0.0, 100.0 * i as f32];
            added.push((def, add_pack(&mut s, &shelf, def, at).unwrap()));
        }
        assert_eq!(s.packs().len(), shelf.len());
        follows(&mut s);
        for (def, id) in added {
            for frame in 0..3 {
                s.run_frame(Some(id), &[], f64::from(frame) / 60.0);
            }
            assert_eq!(s.cook_error(), None, "{}", def.name);
            assert_eq!(s.error(id), None, "{}", def.name);
        }
    }
}
