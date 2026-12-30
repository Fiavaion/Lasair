//! The Generated WGSL window: the whole module Lasair makes from the code of
//! a Compute node (FR-K5), a WGSL node or a Pixels Kernel node (FR-K3), to
//! read and copy.
//!
//! It stays on the node it was opened for. The text is made again only when
//! the node's code, file or tile changes, and nothing is made while the
//! window is closed. A shader file is read by a thread of its own.
//!
//! Not here: ISF nodes, whose module is made by a compiler that wants the
//! GPU's limits, and Points kernels, whose module depends on the attributes
//! that reach the node.

use egui::RichText;
use lsr_core::graph::NodeId;
use lsr_kernel::{CompileOptions, Target};
use lsr_ops_img::watch::{Watcher, watch};
use lsr_ops_img::{compute, kernel, wgsl};

use crate::session::Session;

/// What makes the module.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Maker {
    Compute,
    Wgsl,
    Pixels,
}

fn maker(type_id: &str) -> Option<Maker> {
    match type_id {
        "img.compute" => Some(Maker::Compute),
        "img.wgsl" => Some(Maker::Wgsl),
        "img.kernel" => Some(Maker::Pixels),
        _ => None,
    }
}

/// Whether nodes of this type have a module to show.
pub fn available(type_id: &str) -> bool {
    maker(type_id).is_some()
}

/// A generated module, ready to draw.
#[derive(Debug, PartialEq)]
struct Module {
    wgsl: String,
    /// The line numbers, one per line of `wgsl`.
    numbers: String,
    /// How the lines the node's errors name relate to these.
    note: String,
}

/// The note where the user's code stands in the module as it is.
fn starts_at(first: usize) -> String {
    format!(
        "The node's errors count the lines of your own code. Its line 1 is line {first} here, so \
         add {} to the line an error names.",
        first - 1
    )
}

fn make(maker: Maker, source: &str, tile: &str) -> Result<Module, String> {
    let (wgsl, note) = match maker {
        Maker::Compute => {
            // How large a buffer may be is for the node's compiler to say.
            let plan = compute::parse(source, u64::MAX)?;
            let (wgsl, first) = compute::generate(&plan, source, compute::tile(tile));
            (wgsl, starts_at(first))
        }
        Maker::Wgsl => {
            let (wgsl, first) = wgsl::generate(source);
            (wgsl, starts_at(first))
        }
        Maker::Pixels => {
            let mut options = CompileOptions::new(Target::Pixels);
            // The node checks the module; one that fails is worth reading.
            options.validate = false;
            let compiled = lsr_kernel::compile(source, &options)
                .map_err(|errors| kernel::render_errors(&errors, source))?;
            let note = "The node's errors count the lines of the kernel you wrote, not the \
                        lines here.";
            (compiled.wgsl, note.to_owned())
        }
    };
    let lines = wgsl.lines().count();
    let width = lines.to_string().len();
    let numbers: Vec<String> = (1..=lines).map(|n| format!("{n:>width$}")).collect();
    Ok(Module {
        numbers: numbers.join("\n"),
        wgsl,
        note,
    })
}

/// The node shown, and what its module was made from.
#[derive(Debug)]
struct View {
    /// In the cooked network of the project loaded as `generation`.
    node: NodeId,
    generation: u64,
    made_from: Option<(Maker, String, String, String)>,
    /// `None` until a file has been read.
    module: Option<Result<Module, String>>,
    watcher: Option<Watcher<Module>>,
}

impl View {
    /// Follows the node. False when it is gone.
    fn update(&mut self, engine: &Session) -> bool {
        let net = engine.cooked_network();
        let maker = net.node(self.node).and_then(|n| maker(&n.type_id));
        let Some(maker) = maker.filter(|_| engine.generation() == self.generation) else {
            return false;
        };
        let value = |param| {
            net.param_value(engine.registry(), self.node, param)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
        };
        let (code, file, tile) = (value("code"), value("file"), value("tile"));
        // With a file the code is not used, so an edit of it makes nothing.
        let code = if file.is_empty() { code } else { "" };
        let same = self
            .made_from
            .as_ref()
            .is_some_and(|(m, c, f, t)| *m == maker && c == code && f == file && t == tile);
        if !same {
            self.made_from = Some((maker, code.into(), file.into(), tile.into()));
            if file.is_empty() {
                self.watcher = None;
                self.module = Some(make(maker, code, tile));
            } else {
                // `join` keeps an absolute path as it is.
                let path = engine
                    .project_dir()
                    .map_or_else(|| file.into(), |dir| dir.join(file));
                let tile = tile.to_owned();
                self.module = None;
                self.watcher = Some(watch(
                    file.to_owned(),
                    path,
                    "lsr-generated-watch",
                    move |text| make(maker, text, &tile),
                ));
            }
        }
        if let Some(w) = &self.watcher {
            while let Ok(module) = w.rx.try_recv() {
                self.module = Some(module);
            }
        }
        true
    }
}

/// The window; closed by default.
#[derive(Debug, Default)]
pub struct Generated {
    view: Option<View>,
}

impl Generated {
    /// Opens the window for `node`, an ID of the cooked network.
    pub fn open(&mut self, engine: &Session, node: NodeId) {
        self.view = Some(View {
            node,
            generation: engine.generation(),
            made_from: None,
            module: None,
            watcher: None,
        });
    }

    pub fn window(&mut self, ctx: &egui::Context, engine: Option<&Session>) {
        let (Some(view), Some(engine)) = (&mut self.view, engine) else {
            return;
        };
        if !view.update(engine) {
            self.view = None;
            return;
        }
        if view.watcher.is_some() {
            // Look for a saved file also while nothing else moves.
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        let mut open = true;
        egui::Window::new("Generated WGSL")
            .open(&mut open)
            .default_size([720.0, 520.0])
            .show(ctx, |ui| {
                let name = engine.display(view.node).unwrap_or_default();
                let module = match &view.module {
                    Some(Ok(module)) => module,
                    Some(Err(e)) => {
                        ui.strong(name);
                        ui.label("There is nothing to show until this is put right:");
                        ui.colored_label(crate::theme::Theme::of(ui).error_text, e);
                        return;
                    }
                    None => {
                        ui.strong(name);
                        ui.weak("Reading the file…");
                        return;
                    }
                };
                ui.horizontal(|ui| {
                    ui.strong(name);
                    if ui.button("Copy").clicked() {
                        ui.ctx().copy_text(module.wgsl.clone());
                    }
                });
                ui.label(&module.note);
                ui.separator();
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            let text = |s: &str| RichText::new(s).monospace();
                            // Not selectable, so a selection is code only.
                            let numbers = egui::Label::new(text(&module.numbers).weak());
                            ui.add(numbers.selectable(false).extend());
                            let code = egui::Label::new(text(&module.wgsl));
                            ui.add(code.selectable(true).extend());
                        });
                    });
            });
        if !open {
            self.view = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use lsr_core::graph::{Edit, Node, Param};
    use serde_json::json;

    use super::*;

    const CODE: &str = "#bind output dst\nfn kernel(id: vec2u) {\n    // here\n}\n";

    #[test]
    fn the_note_places_the_users_lines() {
        let m = make(Maker::Compute, CODE, "16x16").unwrap();
        let at = m.wgsl.lines().position(|l| l == "    // here").unwrap() + 1;
        // Line 3 of the code.
        assert!(
            m.note.contains(&format!("add {} to", at - 3)),
            "{} {at}",
            m.note
        );
        assert!(m.wgsl.contains("TILE_X: u32 = 16u"));
        assert_eq!(m.numbers.lines().count(), m.wgsl.lines().count());
        let e = make(Maker::Compute, "#bind outptu dst", "8x8").unwrap_err();
        assert!(e.starts_with("line 1, col 7"), "{e}");
        let m = make(Maker::Wgsl, "// one\nreturn p1();", "").unwrap();
        let at = m.wgsl.lines().position(|l| l == "return p1();").unwrap() + 1;
        assert!(m.note.contains(&format!("add {} to", at - 2)), "{}", m.note);
        let m = make(Maker::Pixels, "@Cd = vec4(1, 0, 0, 1);", "").unwrap();
        assert!(m.wgsl.contains("@fragment"), "{}", m.wgsl);
        assert!(make(Maker::Pixels, "@Cd = ;", "").is_err());
    }

    /// The module is made when the window opens and when the source
    /// changes, not every frame, and the window goes with its node.
    #[test]
    fn the_window_follows_its_node() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let node = e.alloc_id();
        let mut sim = Node::new(node, "img.compute", "sim");
        sim.params
            .insert("code".into(), Param::constant(json!(CODE)));
        e.edit("add", [Edit::AddNode { node: sim }]).unwrap();
        let ctx = egui::Context::default();
        let frame = |g: &mut Generated, e: &Session| {
            ctx.run_ui(egui::RawInput::default(), |ui| g.window(ui.ctx(), Some(e)))
                .textures_delta
                .clear();
        };
        let wgsl = |g: &Generated| match &g.view.as_ref().unwrap().module {
            Some(Ok(m)) => (m.wgsl.as_ptr(), m.wgsl.clone()),
            other => panic!("{other:?}"),
        };
        let mut g = Generated::default();
        frame(&mut g, &e);
        assert!(g.view.is_none(), "closed until asked for");
        g.open(&e, node);
        frame(&mut g, &e);
        let first = wgsl(&g);
        frame(&mut g, &e);
        assert_eq!(wgsl(&g).0, first.0, "not made again");
        let set = Edit::SetParam {
            node,
            param: "code".into(),
            value: Some(Param::constant(json!(CODE.replace("here", "there")))),
        };
        e.edit("set", [set]).unwrap();
        frame(&mut g, &e);
        assert!(wgsl(&g).1.contains("// there"));
        e.edit("remove", [Edit::RemoveNode { id: node }]).unwrap();
        frame(&mut g, &e);
        assert!(g.view.is_none(), "the node is gone");
    }

    #[test]
    fn a_files_module_is_read_off_this_thread() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let file = std::env::temp_dir().join(format!("lsr-generated-{}.wgsl", std::process::id()));
        std::fs::write(&file, CODE).unwrap();
        let node = e.alloc_id();
        let mut sim = Node::new(node, "img.compute", "sim");
        let path = file.to_string_lossy();
        sim.params
            .insert("file".into(), Param::constant(json!(path)));
        e.edit("add", [Edit::AddNode { node: sim }]).unwrap();
        let mut g = Generated::default();
        g.open(&e, node);
        let view = g.view.as_mut().unwrap();
        let start = std::time::Instant::now();
        while view.module.is_none() && start.elapsed().as_secs() < 20 {
            assert!(view.update(&e));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::fs::remove_file(&file).unwrap();
        let module = view.module.as_ref().expect("read").as_ref().unwrap();
        assert!(module.wgsl.contains("// here"));
    }
}
