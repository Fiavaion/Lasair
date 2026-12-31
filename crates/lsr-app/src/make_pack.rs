//! Make Pack (FR-P4): the selected nodes become a new Pack of the project
//! and one instance of it, in one undo step.
//!
//! The window asks for the Pack's name and which parameters of the
//! selected nodes to promote: those become the parameters of the Pack
//! node. The rest (sockets from the wires that cross the selection,
//! parameters that follow something outside it) is worked out by
//! `lsr_core::pack::make_pack`. Inside an unlocked Pack the new one is
//! nested in it (`PackSet::make_pack_inside`).

use std::collections::BTreeSet;

use egui::{RichText, Ui};
use lsr_core::graph::NodeId;
use lsr_core::pack::{ParamTarget, make_pack, valid_pack_name};

use crate::patch::PatchEditor;
use crate::session::Session;

/// Why Make Pack cannot be used where the canvas is now, if it cannot.
pub fn refusal(engine: &Session, selection: &BTreeSet<NodeId>) -> Option<&'static str> {
    if !engine.unlocks().is_empty() {
        Some("This Pack is locked. Unlock it first, with the button above the canvas.")
    } else if selection.is_empty() {
        Some("Select the nodes to make a Pack of first.")
    } else {
        None
    }
}

/// Replaces `selection`, nodes of the canvas, with an instance of a new
/// Pack `name` made of it, promoting `promote`. Returns the instance and
/// what the user should know (references from outside that no longer
/// resolve).
pub fn make(
    engine: &mut Session,
    selection: &BTreeSet<NodeId>,
    name: &str,
    label: &str,
    promote: &[ParamTarget],
) -> Result<(NodeId, Vec<String>), String> {
    let holder = engine.inside().map(|def| def.name.clone());
    engine.change_project(&format!("make Pack {name}"), |net, packs, base| {
        if packs.get(name).is_some() {
            return Err(format!("this project already has a Pack named `{name}`"));
        }
        if let Some(holder) = holder {
            let made = packs
                .make_pack_inside(&holder, base, selection, name, promote)
                .map_err(|e| e.to_string())?;
            if let Some(mut def) = packs.remove(name) {
                def.label = label.trim().to_owned();
                packs.insert(def);
            }
            return Ok(made);
        }
        let registry = packs.register(base).map_err(|e| e.to_string())?;
        let id = net.alloc_id();
        let made =
            make_pack(net, &registry, selection, name, promote, id).map_err(|e| e.to_string())?;
        let mut def = made.def;
        def.label = label.trim().to_owned();
        packs.insert(def);
        let registry = packs.register(base).map_err(|e| e.to_string())?;
        for edit in made.edits {
            net.apply(&registry, edit).map_err(|e| e.to_string())?;
        }
        Ok((id, made.warnings))
    })
}

/// The Make Pack window.
#[derive(Default)]
pub struct MakePack {
    open: bool,
    /// The nodes it was opened for.
    selection: BTreeSet<NodeId>,
    /// [`Session::scope_serial`] then: the IDs mean other nodes once the
    /// canvas is in another network.
    scope: u64,
    name: String,
    label: String,
    /// The parameters ticked.
    promote: BTreeSet<(NodeId, String)>,
    error: Option<String>,
}

impl MakePack {
    /// Opens the window for the nodes selected now.
    pub fn open_for(&mut self, engine: &Session, selection: &BTreeSet<NodeId>) {
        let free = (1..)
            .map(|n| format!("pack{n}"))
            .find(|n| engine.packs().get(n).is_none());
        *self = Self {
            open: true,
            selection: selection.clone(),
            scope: engine.scope_serial(),
            name: free.unwrap_or_default(),
            ..Self::default()
        };
    }

    /// Draws the window while it is open. The new instance is selected in
    /// `patch`.
    pub fn window(
        &mut self,
        ctx: &egui::Context,
        engine: Option<&mut Session>,
        patch: &mut PatchEditor,
    ) {
        let Some(engine) = engine else {
            return;
        };
        self.open &= self.scope == engine.scope_serial();
        if !self.open {
            return;
        }
        let mut open = true;
        let mut go = false;
        egui::Window::new("Make Pack")
            .open(&mut open)
            .collapsible(false)
            .default_width(360.0)
            .show(ctx, |ui| go = self.form(ui, engine));
        self.open &= open;
        if !go {
            return;
        }
        let promote: Vec<ParamTarget> = self
            .promote
            .iter()
            .map(|(node, param)| ParamTarget::new(*node, param))
            .collect();
        match make(engine, &self.selection, &self.name, &self.label, &promote) {
            Ok((id, warnings)) => {
                patch.select_only(Some(id));
                if !warnings.is_empty() {
                    patch.status(warnings.join("; "));
                }
                self.open = false;
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// The window's contents. True when the user asked for the Pack.
    fn form(&mut self, ui: &mut Ui, engine: &Session) -> bool {
        let net = engine.canvas();
        let count = self
            .selection
            .iter()
            .filter(|id| net.node(**id).is_some())
            .count();
        ui.label(format!(
            "The {count} selected nodes become one Pack node. The Pack is saved with this \
             project and can be added again from the Palette."
        ));
        egui::Grid::new("lsr-make-pack")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label("Name");
                ui.text_edit_singleline(&mut self.name)
                    .on_hover_text("Lower-case letters, digits and _, starting with a letter");
                ui.end_row();
                ui.label("Label");
                ui.add(egui::TextEdit::singleline(&mut self.label).hint_text("shown on the node"));
                ui.end_row();
            });
        let problem = if !valid_pack_name(&self.name) {
            Some("A name is lower-case letters, digits and _, and starts with a letter.")
        } else if engine.packs().get(&self.name).is_some() {
            Some("This project already has a Pack of that name.")
        } else if count == 0 {
            Some("The selected nodes are gone.")
        } else {
            None
        };
        ui.separator();
        ui.label(RichText::new("Parameters of the Pack node").strong());
        ui.weak("Tick the parameters you want to set from outside.");
        egui::ScrollArea::vertical()
            .max_height(260.0)
            .show(ui, |ui| {
                for id in &self.selection {
                    let Some(node) = net.node(*id) else {
                        continue;
                    };
                    let Some(schema) = engine.registry().get(&node.type_id) else {
                        continue;
                    };
                    // Lasair sets an internal one itself, on the node.
                    let params = || schema.params.iter().filter(|p| !p.internal);
                    if params().next().is_none() {
                        continue;
                    }
                    egui::CollapsingHeader::new(&node.name)
                        .id_salt(("lsr-make-pack-node", id.0))
                        .default_open(self.selection.len() <= 4)
                        .show(ui, |ui| {
                            for p in params() {
                                let key = (*id, p.name.clone());
                                let mut on = self.promote.contains(&key);
                                if ui
                                    .checkbox(
                                        &mut on,
                                        crate::params::label(
                                            &crate::params::names(
                                                ui.ctx(),
                                                engine,
                                                engine.cooked_id(*id),
                                            ),
                                            p,
                                        ),
                                    )
                                    .on_hover_text(&p.help)
                                    .changed()
                                {
                                    if on {
                                        self.promote.insert(key);
                                    } else {
                                        self.promote.remove(&key);
                                    }
                                }
                            }
                        });
                }
            });
        ui.separator();
        if let Some(text) = problem.or(self.error.as_deref()) {
            ui.colored_label(ui.visuals().warn_fg_color, text);
        }
        ui.horizontal(|ui| {
            let make = ui.add_enabled(problem.is_none(), egui::Button::new("Make Pack"));
            if ui.button("Cancel").clicked() {
                self.open = false;
            }
            make.clicked()
        })
        .inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsr_core::graph::{Edit, Endpoint, Network, Node, Param, Wire};
    use serde_json::json;

    /// The operator types and parameters of a network, sorted: what cooks,
    /// whatever the nodes are called.
    fn cooks(net: &Network) -> Vec<String> {
        let mut out: Vec<String> = net
            .nodes()
            .map(|n| {
                let values: Vec<String> = n
                    .params
                    .iter()
                    .map(|(k, p)| format!("{k}={}", p.value))
                    .collect();
                format!("{} {}", n.type_id, values.join(" "))
            })
            .collect();
        out.sort();
        out
    }

    /// Noise → Blur → Level; Blur and Level become a Pack with Blur's
    /// size promoted. The show cooks the same operators wired the same
    /// way, the project saves and loads with the Pack, and one undo gives
    /// the nodes back.
    #[test]
    fn a_selection_becomes_a_pack_and_undo_gives_the_nodes_back() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        let mut edits = Vec::new();
        let mut ids = Vec::new();
        for (ty, name) in [
            ("img.noise", "noise1"),
            ("img.blur", "blur1"),
            ("img.level", "level1"),
        ] {
            let id = s.alloc_id();
            edits.push(Edit::AddNode {
                node: Node::new(id, ty, name),
            });
            ids.push(id);
        }
        for pair in ids.windows(2) {
            edits.push(Edit::Connect {
                wire: Wire::new(Endpoint::new(pair[0], "out"), Endpoint::new(pair[1], "in")),
            });
        }
        edits.push(Edit::SetParam {
            node: ids[1],
            param: "size".into(),
            value: Some(Param::constant(json!(7.0))),
        });
        s.edit("build", edits).unwrap();
        s.cook_frame_with(Some(ids[2]), &[], 0.0).unwrap();
        let before = s.network().clone();
        let cooked = cooks(s.engine().network());
        let wires = s.engine().network().wires().count();

        let selection: BTreeSet<NodeId> = ids[1..].iter().copied().collect();
        let promote = [ParamTarget::new(ids[1], "size")];
        let (pack, warnings) = make(&mut s, &selection, "soften", "Soften", &promote).unwrap();
        assert_eq!(warnings, Vec::<String>::new());
        assert_eq!(s.history().undo_label(), Some("make Pack soften"));
        assert_eq!(s.network().len(), 2, "noise and the Pack node");
        let def = s.packs().get("soften").expect("in the project");
        assert!(!def.locked && def.label == "Soften");
        assert_eq!(def.params.len(), 1);
        assert_eq!(s.param_number(pack, "size", false), Some(7.0));
        s.cook_frame_with(Some(pack), &[], 0.1).unwrap();
        assert_eq!(s.error(pack), None);
        assert_eq!(cooks(s.engine().network()), cooked);
        assert_eq!(s.engine().network().wires().count(), wires);

        // The name is taken now; nothing changes when it is asked again.
        let again = make(&mut s, &BTreeSet::from([ids[0]]), "soften", "", &[]);
        assert!(again.unwrap_err().contains("already has a Pack"));
        assert_eq!(s.network().len(), 2);

        // Saved and loaded, it is the same project (rule 8).
        let dir = std::env::temp_dir().join(format!("lsr-make-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut project = lsr_format::Project::with_main("made", s.network().clone());
        project.packs = s.packs().clone();
        lsr_format::save(&dir, &project).unwrap();
        let loaded = lsr_format::load(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(loaded.packs, *s.packs());
        assert_eq!(loaded.networks[lsr_format::MAIN], *s.network());

        // The window draws for a selection, with its first free name.
        let mut window = MakePack::default();
        let mut patch = PatchEditor::default();
        window.open_for(&s, &BTreeSet::from([ids[0]]));
        assert_eq!(window.name, "pack1");
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            window.window(ui.ctx(), Some(&mut s), &mut patch);
        })
        .textures_delta
        .clear();
        assert!(window.open && window.error.is_none());
        assert_eq!(s.network().len(), 2, "nothing is made until asked");

        assert!(s.undo().unwrap());
        assert_eq!(s.network(), &before);
        assert!(s.packs().is_empty());
        s.cook_frame_with(Some(ids[2]), &[], 0.2).unwrap();
        assert_eq!(cooks(s.engine().network()), cooked);
        assert!(s.redo().unwrap());
        assert_eq!(s.network().len(), 2);
        assert!(s.packs().get("soften").is_some());
    }

    /// Every file of a project folder with its bytes.
    fn files(dir: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
        let mut out = std::collections::BTreeMap::new();
        let mut dirs = vec![dir.to_owned()];
        while let Some(at) = dirs.pop() {
            for entry in std::fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let name = path.strip_prefix(dir).unwrap().to_owned();
                    out.insert(name, std::fs::read(&path).unwrap());
                }
            }
        }
        out
    }

    /// Cooks both nodes until the first fails or not, as asked: shaders
    /// compile in the background.
    fn cook_until(s: &mut Session, nodes: [NodeId; 2], fails: bool) {
        for frame in 0..500 {
            // A frame with a failed node is an error of the cook too.
            let _ = s.cook_frame_with(Some(nodes[0]), &nodes[1..], f64::from(frame) / 60.0);
            if s.error(nodes[0]).is_some() == fails {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("still {:?} after five seconds", s.error(nodes[0]));
    }

    /// A shader and a Level in a Pack, twice; inside it the shader becomes
    /// a Pack of its own. Its error shows on the nested instance's node.
    /// With both locked, Unlock deep inside copies both for this instance
    /// alone. Each is one undo step, which keeps the canvas's place, and
    /// the project saves and loads byte for byte.
    #[test]
    fn a_pack_is_made_inside_another_and_unlocked_there() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        let (shader, level) = (s.alloc_id(), s.alloc_id());
        let add = |id, ty: &str, name: &str| Edit::AddNode {
            node: Node::new(id, ty, name),
        };
        let wire = Wire::new(Endpoint::new(shader, "out"), Endpoint::new(level, "in"));
        let code = |text: &str| Edit::SetParam {
            node: shader,
            param: "code".into(),
            value: Some(Param::constant(json!(text))),
        };
        s.edit(
            "build",
            [
                add(shader, "img.wgsl", "shader1"),
                add(level, "img.level", "level1"),
                Edit::Connect { wire },
                code("this is no shader"),
            ],
        )
        .unwrap();
        let both = BTreeSet::from([shader, level]);
        assert!(refusal(&s, &BTreeSet::new()).is_some());
        assert_eq!(refusal(&s, &both), None);
        let promote = [ParamTarget::new(shader, "p1")];
        let (outer, _) = make(&mut s, &both, "outer", "Outer", &promote).unwrap();
        let twin = s.alloc_id();
        s.edit("add", [add(twin, "cmp.pack_outer", "twin1")])
            .unwrap();

        // Inside it, the shader becomes a Pack; the window is about the
        // canvas it was opened on.
        let mut window = MakePack::default();
        let mut patch = PatchEditor::default();
        let ctx = egui::Context::default();
        let mut draw = |window: &mut MakePack, s: &mut Session| {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                window.window(ui.ctx(), Some(&mut *s), &mut patch);
            })
            .textures_delta
            .clear();
        };
        window.open_for(&s, &BTreeSet::from([outer]));
        assert!(s.enter(outer));
        draw(&mut window, &mut s);
        assert!(!window.open, "its nodes are not on this canvas");
        let inside = s.canvas().node_by_name("shader1").unwrap().id;
        let selection = BTreeSet::from([inside]);
        window.open_for(&s, &selection);
        draw(&mut window, &mut s);
        assert!(window.open);
        let before = (s.network().clone(), s.packs().clone());
        let (deep, warnings) = make(&mut s, &selection, "deep", "Deep", &[]).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!((s.depth(), s.canvas().len()), (1, 2));
        assert_eq!(s.inside().unwrap().name, "outer");
        assert_eq!(s.packs().get("deep").unwrap().display_label(), "Deep");
        assert_eq!(s.network(), &before.0, "only the Pack changed");

        // The failure inside shows on the nested node, and on the one
        // around it outside; the Level beside it has none.
        cook_until(&mut s, [outer, twin], true);
        let level = s.canvas().node_by_name("level1").unwrap().id;
        assert!(s.error(s.cooked_id(deep)).is_some());
        assert_eq!(s.error(s.cooked_id(level)), None);
        assert!(s.error(outer).is_some());

        // One undo gives the nodes back, also from inside the new Pack.
        assert!(s.enter(deep));
        assert!(s.undo().unwrap());
        assert_eq!((s.network(), s.packs()), (&before.0, &before.1));
        assert_eq!((s.depth(), s.inside().unwrap().name.as_str()), (1, "outer"));
        assert!(s.redo().unwrap());
        assert_eq!((s.depth(), s.canvas().len()), (1, 2));

        // The same project with both Packs locked.
        let (net, mut packs) = (s.network().clone(), s.packs().clone());
        for name in ["outer", "deep"] {
            let mut def = packs.remove(name).unwrap();
            def.locked = true;
            packs.insert(def);
        }
        s.load_project(net.clone(), packs.clone()).unwrap();
        assert!(s.enter(outer) && s.enter(deep));
        assert!(refusal(&s, &selection).unwrap().contains("locked"));
        assert!(make(&mut s, &selection, "no", "", &[]).is_err());
        let names =
            |s: &Session| -> Vec<String> { s.unlocks().iter().map(|d| d.name.clone()).collect() };
        assert_eq!(names(&s), ["outer", "deep"]);
        let expansion = s.expansion();
        let cooked = s.cooked_network().clone();
        s.unlock_entered().unwrap();
        assert_eq!(s.history().undo_label(), Some("unlock deep"));
        assert_eq!((s.depth(), names(&s).len()), (2, 0));
        assert_eq!(s.inside().unwrap().name, "deep_local1");
        assert_eq!(s.network().node(twin), net.node(twin), "still locked");
        // Mappings, tracks and results go on: they name the same nodes.
        assert_eq!(s.expansion(), expansion);
        assert_eq!(s.cooked_network(), &cooked);

        // An edit there mends this instance and leaves the twin.
        let id = s.canvas().nodes().next().unwrap().id;
        let mended = Edit::SetParam {
            node: id,
            param: "code".into(),
            value: None,
        };
        cook_until(&mut s, [outer, twin], true);
        s.edit_here("mend", [mended]).unwrap();
        cook_until(&mut s, [outer, twin], false);
        cook_until(&mut s, [twin, outer], true);
        assert_eq!(s.error(outer), None);

        // Saved, loaded and saved again: the same bytes (rule 8).
        let tmp = std::env::temp_dir().join(format!("lsr-nested-packs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let mut project = lsr_format::Project::with_main("nested", s.network().clone());
        project.packs = s.packs().clone();
        lsr_format::save(&tmp.join("a"), &project).unwrap();
        let loaded = lsr_format::load(&tmp.join("a")).unwrap();
        assert_eq!(loaded.packs, *s.packs());
        assert_eq!(loaded.networks[lsr_format::MAIN], *s.network());
        lsr_format::save(&tmp.join("b"), &loaded).unwrap();
        assert_eq!(files(&tmp.join("a")), files(&tmp.join("b")));
        std::fs::remove_dir_all(&tmp).unwrap();

        // Undone, the canvas is in the locked Packs at the same place.
        assert!(s.undo().unwrap());
        assert!(s.undo().unwrap());
        assert_eq!((s.network(), s.packs()), (&net, &packs));
        assert_eq!((s.depth(), s.inside().unwrap().name.as_str()), (2, "deep"));
        assert!(s.redo().unwrap());
        assert_eq!(s.depth(), 2);
        assert_eq!(s.inside().unwrap().name, "deep_local1");
    }

    /// Inside a Pack the window shows the names of the Pack's own shaders,
    /// not those of a project node with the same ID.
    #[test]
    fn inside_a_pack_parameters_have_the_packs_names() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        let add = |s: &mut Session, name: &str, param: &str| {
            let id = s.alloc_id();
            let mut node = Node::new(id, "img.compute", name);
            let code = format!(
                "#bind output dst\n#bind param p1 {param} f32\nfn kernel(id: vec2u) {{}}\n"
            );
            node.params
                .insert("code".into(), Param::constant(json!(code)));
            s.edit("add", [Edit::AddNode { node }]).unwrap();
            id
        };
        let inner = add(&mut s, "sim", "speed");
        let (pack, _) = make(&mut s, &BTreeSet::from([inner]), "sims", "", &[]).unwrap();
        // A project node for every ID a node of the Pack may have.
        while add(&mut s, "other", "rate").0 < inner.0 + 2 {}
        assert!(s.enter(pack));
        let inside: BTreeSet<NodeId> = s.canvas().nodes().map(|n| n.id).collect();
        let mut window = MakePack {
            selection: inside,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut texts = String::new();
        for _ in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                window.form(ui, &s);
            });
            out.textures_delta.clear();
            texts = format!("{:?}", out.shapes);
        }
        assert!(texts.contains("speed"), "its own name");
        assert!(!texts.contains("rate\""), "not the project node's");
    }
}
