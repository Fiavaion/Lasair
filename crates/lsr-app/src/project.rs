//! Opening and saving project folders (`*.lasair/`, PRD §5.5, A11).
//!
//! File dialogs block until the user answers, so they run on their own
//! thread and report back through a channel: the patch keeps cooking while
//! a dialog is open (rule 1).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use crate::session::Session;
use lsr_core::graph::{Edit, Network, NodeId, Param};
use lsr_core::pack::{PackDef, PackSet};
use lsr_core::registry::{ParamKind, WireType};
use lsr_format::Project;
use serde_json::Value;

type ModelPins = std::collections::BTreeMap<String, lsr_format::ModelPin>;

/// Something that would discard unsaved changes, waiting for confirmation.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    New,
    /// Show the Open dialog.
    Open,
    /// Open this folder.
    OpenDir(PathBuf),
    Quit,
}

#[derive(Debug)]
enum Dialog {
    Open(Receiver<Option<PathBuf>>),
    SaveAs(Receiver<Option<PathBuf>>),
    /// A ComfyUI workflow to import into the open project.
    ComfyWorkflow(Receiver<Option<PathBuf>>),
}

/// Whether the open project has Python that is not allowed to run: `ops/`
/// files not allowed, or network Python (`blocked`, from
/// [`lsr_py::allow::blocked`]: Python-tier expressions and Script code not
/// on the allow-list). Opening asks then, and File > Allow Python… is
/// enabled only then. The remembered hash covers `ops/` files, not network
/// code, so a project with network Python asks on every open.
pub fn must_ask(python: Option<&lsr_py::ops::PythonOps>, blocked: &[lsr_py::allow::Item]) -> bool {
    python.is_some_and(|p| !p.is_empty() && !p.is_allowed()) || !blocked.is_empty()
}

/// How the Allow File Writes dialog lists a refused write: the file that
/// would be written, after the name the project uses for it when a link
/// or `..` takes that somewhere else.
pub fn describe_write(b: &lsr_core::writes::Blocked) -> String {
    let refused = if b.refused { "  (not allowed)" } else { "" };
    match &b.named {
        Some(named) => format!("{} → {}{refused}", named.display(), b.path.display()),
        None => format!("{}{refused}", b.path.display()),
    }
}

/// Network Python in `engine` that is not allowed (what the dialog lists),
/// by the nodes that cook it: the Python inside a Pack is listed once for
/// each instance, as the engine asks for it.
pub fn blocked_python(engine: &Session) -> Vec<lsr_py::allow::Item> {
    lsr_py::allow::blocked(engine.cooked_network(), engine.registry())
}

/// A ComfyUI workflow import running on its own thread (it reads the
/// server's object_info).
type ComfyImport = Receiver<Result<lsr_ops_ai::comfy::Imported, String>>;

/// The open project and its unsaved-change state.
#[derive(Debug)]
pub struct ProjectState {
    /// Folder of the open project; `None` until an untitled one is saved.
    pub dir: Option<PathBuf>,
    /// Name, description, resolution and depth (networks live in the engine).
    pub meta: Project,
    /// The network as last opened or saved.
    saved: Network,
    /// The project's Packs as last opened or saved.
    saved_packs: PackSet,
    /// Whether the network or the Packs differed from those at an engine
    /// revision:
    /// the comparison walks the whole network, so it runs once per change,
    /// not once per frame. Cleared whenever `saved` is replaced.
    net_dirty: std::cell::Cell<Option<(u64, bool)>>,
    /// The undo step in which the last save stored live values
    /// ([`lsr_core::history::History::undo_stamp`]); see [`Self::store_step`].
    store_step: Option<u64>,
    /// The mappings as last opened or saved.
    saved_mappings: lsr_format::Mappings,
    /// The timeline as last opened or saved.
    saved_timeline: Option<lsr_format::TimelineDoc>,
    /// `[ai]` and `[[models]]` as last opened or saved.
    saved_ai: (lsr_format::AiSettings, ModelPins),
    dialog: Option<Dialog>,
    /// An action waiting for "discard unsaved changes?".
    pub confirm: Option<Action>,
    /// What to do once the Save As dialog of an untitled project has
    /// saved it (the user chose Save when asked about unsaved changes).
    /// Dropped when the dialog is cancelled or the save fails.
    after_save: Option<Action>,
    /// The last result to show the user: (text, is an error).
    pub message: Option<(String, bool)>,
    /// The open project's Python operators (`ops/*.py`, docs/python-ops.md).
    pub python: Option<lsr_py::ops::PythonOps>,
    /// Ask whether to run them (they are not allowed yet).
    pub python_ask: bool,
    /// Ask whether the project may write the files outside its folder that
    /// its nodes were refused (`lsr_core::writes`, PRD A75).
    pub write_ask: bool,
    /// `lsr_core::writes::asking` when it was last looked at.
    pub writes_seen: u64,
    /// The open project's kernel operators (`kernels/*.atk`,
    /// docs/kernel-dsl.md).
    pub kernels: Option<lsr_ops_pnt::project::ProjectKernels>,
    /// The open project's ComfyUI workflow operators (`comfy/*.json`,
    /// docs/comfy.md).
    pub comfy: Option<lsr_ops_ai::comfy::ProjectComfy>,
    comfy_import: Option<ComfyImport>,
    /// Counts projects opened or started; the textport starts afresh when
    /// it changes.
    pub opened: u64,
    /// Counts successful saves of this project; autosave removes its copy
    /// when it changes (`crate::autosave`).
    pub saves: u64,
}

impl ProjectState {
    /// Lets the open project's Python run: its `ops/` operators and the
    /// network Python in `items` (what the Allow dialog listed, or the
    /// whole project as opened for the app's `--allow-python-ops`). Script
    /// DATs and Python expressions run only on this explicit choice, never
    /// from the remembered hash (it covers ops/ files, not network code).
    pub fn allow_python(&mut self, items: Vec<lsr_py::allow::Item>) {
        if let Some(p) = &mut self.python {
            p.allow();
        }
        lsr_py::allow::allow(items);
        self.python_ask = false;
    }

    /// An untitled project holding `net`, counted as saved.
    pub fn untitled(net: &Network) -> Self {
        Self {
            dir: None,
            meta: Project::new("Untitled"),
            saved: net.clone(),
            saved_packs: PackSet::default(),
            net_dirty: Default::default(),
            store_step: None,
            saved_mappings: Default::default(),
            saved_timeline: None,
            saved_ai: Default::default(),
            dialog: None,
            confirm: None,
            after_save: None,
            message: None,
            python: None,
            python_ask: false,
            write_ask: false,
            writes_seen: lsr_core::writes::asking(),
            kernels: None,
            comfy: None,
            comfy_import: None,
            opened: 0,
            saves: 0,
        }
    }

    /// The stamp of the undo step in which the last save stored live values
    /// into the patch, if it stored any. The Stage tells that step, its
    /// undo and its redo from a real edit of a layer by it.
    pub fn store_step(&self) -> Option<u64> {
        self.store_step
    }

    pub fn dirty(&self, engine: &Session) -> bool {
        let revision = engine.revision();
        let network = match self.net_dirty.get() {
            Some((at, dirty)) if at == revision => dirty,
            _ => {
                let dirty = *engine.network() != self.saved || *engine.packs() != self.saved_packs;
                self.net_dirty.set(Some((revision, dirty)));
                dirty
            }
        };
        network
            || self.meta.mappings != self.saved_mappings
            || self.meta.timeline != self.saved_timeline
            || self.meta.ai != self.saved_ai.0
            || self.meta.models != self.saved_ai.1
    }

    /// The window title: project name, a dot when there are unsaved
    /// changes, and "Sovereign" while Sovereign mode is on (FR-A8).
    /// `sovereign` is the mode in force, which is on while the project's
    /// request to turn it off waits for approval (A76).
    pub fn title(&self, engine: Option<&Session>, sovereign: bool) -> String {
        let dot = if engine.is_some_and(|e| self.dirty(e)) {
            " •"
        } else {
            ""
        };
        let sovereign = if sovereign { " · Sovereign" } else { "" };
        format!("{}{dot}{sovereign} — Lasair", self.meta.name)
    }

    /// Runs `action`, or asks first when it would discard unsaved changes.
    /// Returns the node to view after a load.
    pub fn request(&mut self, engine: &mut Session, action: Action) -> Option<NodeId> {
        if self.dirty(engine) {
            self.confirm = Some(action);
            return None;
        }
        self.run(engine, action)
    }

    /// Runs `action` without asking. Returns the node to view after a load.
    pub fn run(&mut self, engine: &mut Session, action: Action) -> Option<NodeId> {
        self.confirm = None;
        match action {
            Action::New => {
                engine.set_project_dir(None);
                if let Err(e) = engine.load(Network::default()) {
                    self.message = Some((e.to_string(), true));
                    return None;
                }
                engine.extend(|r, _| {
                    lsr_py::ops::clear_custom(r);
                    lsr_ops_pnt::project::clear_custom(r);
                    lsr_ops_ai::comfy::clear_custom(r);
                });
                // An empty network: nothing allowed, nothing to allow.
                lsr_py::allow::clear();
                lsr_core::writes::clear();
                // An untitled project is 8 bits, as it would save.
                engine.set_depth(lsr_format::Depth::Eight);
                let opened = self.opened + 1;
                *self = Self::untitled(engine.network());
                self.opened = opened;
                None
            }
            Action::Open => {
                if self.dialog.is_none() {
                    let dialog =
                        rfd::AsyncFileDialog::new().set_title("Open project (a .lasair folder)");
                    // Where Lasair is installed macOS shows a project as
                    // one file, which a folder dialog does not let through.
                    #[cfg(target_os = "macos")]
                    let pick = dialog.pick_file_or_folder();
                    #[cfg(not(target_os = "macos"))]
                    let pick = dialog.pick_folder();
                    self.dialog = Some(Dialog::Open(spawn(pick)));
                }
                None
            }
            Action::OpenDir(dir) => {
                let dir = project_folder(dir);
                let example = match crate::examples::copy_of(&dir) {
                    Ok(copy) => copy,
                    Err(e) => {
                        let text = format!("{}: could not copy the example: {e}", dir.display());
                        self.message = Some((text, true));
                        return None;
                    }
                };
                match open(engine, example.as_deref().unwrap_or(&dir)) {
                    Ok(Opened {
                        project: meta,
                        view,
                        python,
                        kernels,
                        comfy,
                    }) => {
                        self.saved = engine.network().clone();
                        self.saved_packs = engine.packs().clone();
                        self.net_dirty.set(None);
                        self.message = Some((
                            match &example {
                                Some(_) => {
                                    "Opened a copy of the example. Save asks where to keep it."
                                        .to_owned()
                                }
                                None => format!("Opened {}", dir.display()),
                            },
                            false,
                        ));
                        if let Some(e) = comfy.errors().first() {
                            self.message = Some((e.to_string(), true));
                        }
                        if let Some(e) = kernels.errors().first() {
                            self.message = Some((e.to_string(), true));
                        }
                        if let Some(e) = python.errors().first() {
                            self.message = Some((e.to_string(), true));
                        }
                        // Script DATs and Python expressions are project Python
                        // too: they ask as well. Kept even without any, so a
                        // Python expression typed later can be allowed.
                        self.python_ask = must_ask(Some(&python), &blocked_python(engine));
                        self.python = Some(python);
                        self.saved_mappings = meta.mappings.clone();
                        self.saved_timeline = meta.timeline.clone();
                        self.saved_ai = (meta.ai.clone(), meta.models.clone());
                        self.kernels = (!kernels.is_empty()).then_some(kernels);
                        self.comfy = (!comfy.is_empty()).then_some(comfy);
                        self.meta = meta;
                        self.dir = example.is_none().then_some(dir);
                        self.opened += 1;
                        view
                    }
                    Err(e) => {
                        self.message = Some((e, true));
                        None
                    }
                }
            }
            // The caller closes the window.
            Action::Quit => None,
        }
    }

    /// Saves to the project folder, or asks for one first. `store` gives
    /// the edits that store mapped values ([`crate::mappings::Control::stored_values`]).
    pub fn save(&mut self, engine: &mut Session, store: impl FnOnce(&Session) -> Vec<Edit>) {
        match self.dir.clone() {
            Some(dir) => self.save_to(engine, &dir, store(engine)),
            None => self.save_as(),
        }
    }

    /// Asks where to save and, once that save succeeds, hands `action`
    /// back through [`Self::take_after_save`] (quit, new or open on an
    /// untitled project with unsaved changes).
    pub fn save_then(&mut self, action: Action) {
        if self.dialog.is_none() {
            self.save_as();
            self.after_save = Some(action);
        }
    }

    /// The action waiting for a save, once that save is done: `None`
    /// while the dialog is open, and for good if it was cancelled or the
    /// save failed.
    pub fn take_after_save(&mut self) -> Option<Action> {
        if self.dialog.is_some() {
            return None;
        }
        self.after_save.take()
    }

    /// Whether an action that was asked for may still happen: a question
    /// about unsaved changes, or a dialog, has not been answered.
    pub fn waits(&self) -> bool {
        self.confirm.is_some() || self.after_save.is_some() || self.dialog.is_some()
    }

    /// Asks where to save, then saves there.
    pub fn save_as(&mut self) {
        if self.dialog.is_some() {
            return;
        }
        let name = format!("{}.{}", file_stem(&self.meta.name), lsr_format::EXTENSION);
        let pick = rfd::AsyncFileDialog::new()
            .set_title("Save project as")
            .set_file_name(name)
            .save_file();
        self.dialog = Some(Dialog::SaveAs(spawn(pick)));
    }

    /// Saves with `store` applied to the saved network; only once the files
    /// are written does the patch take them too (one undo step), so a
    /// failed save edits nothing.
    pub(crate) fn save_to(&mut self, engine: &mut Session, dir: &Path, store: Vec<Edit>) {
        match save(engine, &self.meta, dir, &store) {
            Ok(()) => {
                // Mapped parameters keep what the controls set
                // (docs/mappings.md).
                if !store.is_empty() {
                    if let Err(e) = engine.edit("Store mapped values", store) {
                        self.message = Some((e.to_string(), true));
                        return;
                    }
                    self.store_step = engine.history().undo_stamp();
                }
                self.saved = engine.network().clone();
                self.saved_packs = engine.packs().clone();
                self.net_dirty.set(None);
                self.saved_mappings = self.meta.mappings.clone();
                self.saved_timeline = self.meta.timeline.clone();
                self.saved_ai = (self.meta.ai.clone(), self.meta.models.clone());
                self.dir = Some(dir.to_owned());
                self.saves += 1;
                self.message = Some((format!("Saved {}", dir.display()), false));
            }
            Err(e) => self.message = Some((e, true)),
        }
    }

    /// After a Save As that took the project's operators along: from here
    /// on the files in the new folder are the project's, and changes to
    /// them reload. They are the same files, so what was allowed stays
    /// allowed; with others that were in the folder already they are not
    /// the same, and it is asked again.
    fn follow_operators(&mut self, engine: &mut Session, dir: &Path) {
        let mut python = lsr_py::ops::PythonOps::open(dir);
        if let Some(old) = self.python.as_ref().filter(|old| old.is_allowed()) {
            if old.hash() == python.hash() {
                python.allow();
            } else if !python.is_empty() && !python.is_allowed() {
                self.python_ask = true;
            }
        }
        let mut kernels = lsr_ops_pnt::project::ProjectKernels::open(dir);
        let comfy = lsr_ops_ai::comfy::ProjectComfy::open(dir);
        engine.extend(|r, l| {
            python.register(r, l);
            kernels.register(r, l);
            comfy.register(r, l);
        });
        for watched in [
            (!python.is_empty()).then(|| python.watch()),
            Some(kernels.watch()),
        ] {
            if let Some(Err(e)) = watched {
                log::warn!("{}: operators will not hot-reload: {e}", dir.display());
            }
        }
        self.python = Some(python);
        self.kernels = (!kernels.is_empty()).then_some(kernels);
        self.comfy = (!comfy.is_empty()).then_some(comfy);
    }

    /// Asks for a ComfyUI workflow (API format) and imports it into the
    /// open project as operator `comfy.<name>` (docs/comfy.md). The server
    /// is ComfyUI's default address; `lasair comfy import --server` takes
    /// another.
    pub fn import_comfy(&mut self) {
        if self.dir.is_none() {
            self.message = Some((
                "Save the project first: an imported workflow is stored in its comfy/ folder"
                    .into(),
                true,
            ));
            return;
        }
        if self.dialog.is_some() || self.comfy_import.is_some() {
            return;
        }
        let pick = rfd::AsyncFileDialog::new()
            .set_title("Import ComfyUI workflow (API format, from Workflow > Export (API))")
            .add_filter("ComfyUI workflow (.json)", &["json"])
            .pick_file();
        self.dialog = Some(Dialog::ComfyWorkflow(spawn(pick)));
    }

    /// Registers the operators of a finished import, so the new one can be
    /// added to the patch.
    fn poll_comfy_import(&mut self, engine: &mut Session) {
        let Some(rx) = &self.comfy_import else { return };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("the import stopped".into()),
        };
        self.comfy_import = None;
        match (result, &self.dir) {
            (Ok(imported), Some(dir)) => {
                let comfy = lsr_ops_ai::comfy::ProjectComfy::open(dir);
                engine.extend(|r, l| comfy.register(r, l));
                self.message = Some(match comfy.errors().first() {
                    Some(e) => (e.to_string(), true),
                    None => (
                        format!(
                            "Imported {} ({} parameters, {} image inputs): add it to the patch like any operator",
                            imported.type_id, imported.params, imported.images
                        ),
                        false,
                    ),
                });
                self.comfy = Some(comfy);
            }
            (Ok(_), None) => {}
            (Err(e), _) => self.message = Some((format!("ComfyUI import: {e}"), true)),
        }
    }

    /// Handles a dialog that has been answered. Returns the node to view
    /// after an open.
    /// `store` is as for [`Self::save`].
    pub fn poll(
        &mut self,
        engine: &mut Session,
        store: impl FnOnce(&Session) -> Vec<Edit>,
    ) -> Option<NodeId> {
        self.poll_comfy_import(engine);
        let (rx, open) = match &self.dialog {
            Some(Dialog::Open(rx)) => (rx, true),
            Some(Dialog::SaveAs(rx)) => (rx, false),
            Some(Dialog::ComfyWorkflow(rx)) => {
                let picked = match rx.try_recv() {
                    Ok(picked) => picked,
                    Err(TryRecvError::Empty) => return None,
                    Err(TryRecvError::Disconnected) => None,
                };
                self.dialog = None;
                if let (Some(file), Some(dir)) = (picked, self.dir.clone()) {
                    self.start_comfy_import(file, dir);
                }
                return None;
            }
            None => return None,
        };
        let picked = match rx.try_recv() {
            Ok(picked) => picked,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => None,
        };
        self.dialog = None;
        let Some(path) = picked else {
            // Cancelled: whatever waited for this save does not happen.
            self.after_save = None;
            return None;
        };
        if open {
            return self.run(engine, Action::OpenDir(path));
        }
        self.save_new(engine, path, store);
        None
    }

    /// Saves to the new folder `path`, which becomes the project's.
    fn save_new(
        &mut self,
        engine: &mut Session,
        path: PathBuf,
        store: impl FnOnce(&Session) -> Vec<Edit>,
    ) {
        // A project is a folder named `<name>.lasair`.
        let dir = if path.extension().is_some_and(|e| e == lsr_format::EXTENSION) {
            path
        } else {
            path.with_extension(lsr_format::EXTENSION)
        };
        if !can_hold_project(&dir) {
            self.after_save = None;
            self.message = Some((
                format!(
                    "{} already holds other files: choose a new name or an existing project",
                    dir.display()
                ),
                true,
            ));
            return;
        }
        // Its files are copied along, and would be copied into themselves.
        if engine
            .project_dir()
            .is_some_and(|from| crate::examples::is_within(&dir, from))
        {
            self.after_save = None;
            self.message = Some((
                format!(
                    "{} is inside the open project's own folder: choose a place outside it",
                    dir.display()
                ),
                true,
            ));
            return;
        }
        if self.dir.is_none() || self.meta.name == "Untitled" {
            self.meta.name = dir
                .file_stem()
                .map_or_else(|| "Untitled".into(), |s| s.to_string_lossy().into_owned());
        }
        // Relative paths were relative to the old folder: make them
        // absolute before moving, so they still find their files.
        let mut left = Vec::new();
        let from = engine
            .project_dir()
            .filter(|from| *from != dir)
            .map(Path::to_owned);
        // An example's copy is not the user's folder: its media goes
        // along, and the paths stay as they are.
        let example = from.as_deref().is_some_and(crate::examples::is_copy);
        let mut operators = false;
        // What cannot be copied (the old folder may be gone) does not keep
        // the work from being saved.
        let mut lost = None;
        if let Some(from) = &from {
            match crate::examples::take_along(from, &dir, example) {
                Ok(any) => operators = any,
                Err(e) => {
                    lost = Some(format!(
                        "Saved, but not everything in {} could be copied along: {e}",
                        from.display()
                    ));
                }
            }
        }
        if example {
            engine.set_project_dir(Some(dir.clone()));
        } else if engine.project_dir() != Some(dir.as_path()) {
            let edits = absolute_paths(engine);
            if !edits.is_empty()
                && let Err(e) = engine.edit("Save As: absolute media paths", edits)
            {
                self.after_save = None;
                self.message = Some((e.to_string(), true));
                return;
            }
            // The same inside the project's Packs.
            let (packs, locked) = absolute_pack_paths(engine);
            left = locked;
            if !packs.is_empty()
                && let Err(e) =
                    engine.change_project("Save As: absolute media paths in Packs", |_, set, _| {
                        for def in packs {
                            set.insert(def);
                        }
                        Ok(())
                    })
            {
                self.after_save = None;
                self.message = Some((e, true));
                return;
            }
            engine.set_project_dir(Some(dir.clone()));
        }
        let store = store(engine);
        self.save_to(engine, &dir, store);
        if operators && self.dir.as_deref() == Some(dir.as_path()) {
            self.follow_operators(engine, &dir);
        }
        if !left.is_empty() && self.message.as_ref().is_some_and(|m| !m.1) {
            self.message = Some((
                format!(
                    "Saved. Media paths inside the locked Pack {} are relative to the \
                         project folder and were left as they are: they now look in {}",
                    left.join(", "),
                    dir.display()
                ),
                true,
            ));
        }
        if let Some(lost) = lost
            && self.message.as_ref().is_some_and(|m| !m.1)
        {
            // Left to be read before what waited for the save happens.
            self.after_save = None;
            self.message = Some((lost, true));
        }
        if self.dir.as_deref() != Some(dir.as_path()) || self.dirty(engine) {
            // Not saved: stay in the project.
            self.after_save = None;
        }
    }
}

impl ProjectState {
    /// Installs an autosave (`crate::autosave`): its network, mappings,
    /// timeline, `[ai]`, models and resolution, as the open project's
    /// unsaved changes. The project folder and the saved state stay as
    /// they are, so Save writes to the same folder. Nothing is allowed by
    /// this: Python not on the allow-list asks again, file writes stay
    /// behind `lsr_core::writes`, and the AI Hosts panel sees `[ai]`
    /// change as a project's settings, not the user's. `folder` is the
    /// example's copy an untitled project came from: its operators and
    /// media are there. Returns the node to view.
    pub(crate) fn recover(
        &mut self,
        engine: &mut Session,
        mut autosaved: Project,
        folder: Option<&Path>,
    ) -> Result<Option<NodeId>, String> {
        let net = autosaved
            .networks
            .remove(lsr_format::MAIN)
            .ok_or("the autosave has no main network")?;
        let folder = folder.filter(|_| self.dir.is_none());
        let previous = engine.project_dir().map(Path::to_owned);
        if let Some(folder) = folder {
            engine.extend(|r, l| lsr_ops_img::isf::register_project_shaders(folder, r, l));
            self.follow_operators(engine, folder);
            engine.set_project_dir(Some(folder.to_owned()));
        }
        let depth_before = engine.image_depth();
        engine.set_depth(autosaved.depth);
        if let Err(e) = engine.load_project(net, std::mem::take(&mut autosaved.packs)) {
            engine.set_depth(depth_before);
            engine.set_project_dir(previous);
            if folder.is_some() {
                // The untitled project that stays open has none.
                (self.python, self.kernels, self.comfy) = (None, None, None);
            }
            return Err(e);
        }
        let [w, h] = autosaved.resolution;
        engine.set_resolution(w, h);
        if self.dir.is_none() {
            self.meta.name = autosaved.name;
            self.meta.description = autosaved.description;
        }
        self.meta.resolution = autosaved.resolution;
        self.meta.depth = autosaved.depth;
        self.meta.mappings = autosaved.mappings;
        self.meta.timeline = autosaved.timeline;
        self.meta.ai = autosaved.ai;
        self.meta.models = autosaved.models;
        self.python_ask = must_ask(self.python.as_ref(), &blocked_python(engine));
        // The panels take the recovered timeline and mappings afresh.
        self.opened += 1;
        self.message = Some((
            "Recovered the unsaved changes: save to keep them".into(),
            false,
        ));
        Ok(output_node(engine))
    }

    /// Imports `file` into the project at `dir` on its own thread.
    fn start_comfy_import(&mut self, file: PathBuf, dir: PathBuf) {
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new()
            .name("lsr-comfy-import".into())
            .spawn(move || {
                let server = lsr_ops_ai::comfy::DEFAULT_SERVER;
                let _ = tx.send(lsr_ops_ai::comfy::import(&file, &dir, server, None));
            });
        match spawned {
            Ok(_) => {
                self.comfy_import = Some(rx);
                self.message = Some((
                    format!(
                        "Importing the workflow (reading {})…",
                        lsr_ops_ai::comfy::DEFAULT_SERVER
                    ),
                    false,
                ));
            }
            Err(e) => self.message = Some((format!("ComfyUI import: {e}"), true)),
        }
    }
}

/// Runs a dialog future on its own thread.
pub(crate) fn spawn<F>(dialog: F) -> Receiver<Option<PathBuf>>
where
    F: std::future::Future<Output = Option<rfd::FileHandle>> + Send + 'static,
{
    let (tx, rx) = channel();
    let spawned = std::thread::Builder::new()
        .name("lsr-file-dialog".into())
        .spawn(move || {
            let picked = pollster::block_on(dialog).map(|h| h.path().to_owned());
            let _ = tx.send(picked);
        });
    if let Err(e) = spawned {
        log::error!("cannot open a file dialog: {e}");
    }
    rx
}

/// A file-name-safe version of a project name.
fn file_stem(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.trim_matches('_').is_empty() {
        "untitled".into()
    } else {
        s
    }
}

/// A project [`open`] loaded.
#[derive(Debug)]
pub struct Opened {
    /// Its settings (networks live in the engine).
    pub project: Project,
    /// The node to show first.
    pub view: Option<NodeId>,
    /// Its Python operators: registered, watched for hot reload, and
    /// allowed to run only if the user allowed exactly these files before
    /// (docs/python-ops.md); nothing in `ops/` runs here otherwise.
    pub python: lsr_py::ops::PythonOps,
    /// Its kernel operators (`kernels/*.atk`): registered and watched for
    /// hot reload.
    pub kernels: lsr_ops_pnt::project::ProjectKernels,
    /// Its ComfyUI workflow operators (`comfy/*.json`), from the cached
    /// object_info: opening reaches no server.
    pub comfy: lsr_ops_ai::comfy::ProjectComfy,
}

/// Loads the project at `dir` into `engine`.
pub fn open(engine: &mut Session, dir: &Path) -> Result<Opened, String> {
    let mut project = lsr_format::load(dir).map_err(|e| e.to_string())?;
    let net = project
        .networks
        .remove(lsr_format::MAIN)
        .ok_or("the project has no main network")?;
    let (_, failed) = engine.extend(|r, l| lsr_ops_img::isf::register_project_shaders(dir, r, l));
    for (name, e) in failed {
        log::warn!("{}: shader {name} not imported: {e}", dir.display());
    }
    let mut python = lsr_py::ops::PythonOps::open(dir);
    for e in python.errors() {
        log::warn!("{}: {e}", dir.display());
    }
    // Kernel files are read and compiled here, as the project's other files
    // are; saves are compiled on the watcher thread.
    let mut kernels = lsr_ops_pnt::project::ProjectKernels::open(dir);
    for e in kernels.errors() {
        log::warn!("{}: {e}", dir.display());
    }
    let comfy = lsr_ops_ai::comfy::ProjectComfy::open(dir);
    for e in comfy.errors() {
        log::warn!("{}: {e}", dir.display());
    }
    // Validate against the new project's operators before replacing the
    // old project's, so a project that does not open leaves the patch as it
    // was. Without the open project's Packs: the new one has its own, which
    // may have the same names.
    let mut registry = engine.base_registry().clone();
    lsr_py::ops::clear_custom(&mut registry);
    lsr_ops_pnt::project::clear_custom(&mut registry);
    lsr_ops_ai::comfy::clear_custom(&mut registry);
    for op in python.ops() {
        let _ = registry.replace_custom(op.schema.clone(), lsr_core::registry::PYTHON_CUSTOM);
    }
    for schema in kernels.schemas() {
        let _ = registry.replace_custom(schema.clone(), lsr_core::registry::KERNEL_CUSTOM);
    }
    for schema in comfy.schemas() {
        let _ = registry.replace_custom(schema.clone(), lsr_core::registry::COMFY_CUSTOM);
    }
    // Pack instances are operators of the project's own Packs.
    let registry = project
        .packs
        .register(&registry)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    if let Err(e) = net.clone().validated(&registry) {
        let why = match &e {
            lsr_core::graph::GraphError::UnknownType(t) => python
                .explain(t)
                .or_else(|| kernels.explain(t))
                .or_else(|| comfy.explain(t)),
            _ => None,
        };
        return Err(match why {
            Some(why) => format!("{}: {e}: {why}", dir.display()),
            None => format!("{}: {e}", dir.display()),
        });
    }
    if !python.is_empty()
        && lsr_py::ops::TrustStore::user().is_some_and(|s| s.contains(python.hash()))
    {
        python.allow();
    }
    engine.extend(|r, l| python.register(r, l));
    if !python.is_empty()
        && let Err(e) = python.watch()
    {
        log::warn!(
            "{}: Python operators will not hot-reload: {e}",
            dir.display()
        );
    }
    engine.extend(|r, l| kernels.register(r, l));
    engine.extend(|r, l| comfy.register(r, l));
    if let Err(e) = kernels.watch() {
        log::warn!(
            "{}: kernel operators will not hot-reload: {e}",
            dir.display()
        );
    }
    let previous = engine.project_dir().map(Path::to_owned);
    engine.set_project_dir(Some(dir.to_owned()));
    // The document keeps the network as written, a Pack instance as one
    // node; the show cooks it expanded (`Session`). From here the
    // session's Packs are the project's: a save writes those.
    // The depth before the load, so the operators are made once, for it.
    let depth_before = engine.image_depth();
    engine.set_depth(project.depth);
    if let Err(e) = engine.load_project(net, project.packs.clone()) {
        engine.set_project_dir(previous);
        engine.set_depth(depth_before);
        return Err(format!("{}: {e}", dir.display()));
    }
    // The new project's Script DATs and Python expressions wait for its own
    // choice. Cleared only once the document took it, so a project that
    // does not open leaves the open one's list as it was; and before the
    // show hears of the load (commands go at the end of the editor's
    // frame, `Session::run_frame`), so the new network never cooks with
    // the old list.
    // The same goes for its approved file writes (PRD A75).
    lsr_py::allow::clear();
    lsr_core::writes::clear();
    engine.set_resolution(project.resolution[0], project.resolution[1]);
    let view = output_node(engine);
    Ok(Opened {
        project,
        view,
        python,
        kernels,
        comfy,
    })
}

/// The project folder a user means by `path`: a file in it stands for it.
fn project_folder(path: PathBuf) -> PathBuf {
    match path.parent() {
        Some(dir) if path.file_name().is_some_and(|n| n == "project.toml") => dir.to_owned(),
        _ => path,
    }
}

/// Whether a project may be saved to `dir`: it does not exist, is empty or
/// is a project already. Saving removes network files that are not the
/// project's, so it never goes into a folder of something else.
fn can_hold_project(dir: &Path) -> bool {
    match std::fs::read_dir(dir) {
        Ok(mut entries) => dir.join("project.toml").is_file() || entries.next().is_none(),
        Err(_) => true,
    }
}

/// Saves `engine`'s network as the project at `dir`. Paths to files inside
/// the folder are written relative to it, with `/`, so the project can be
/// moved or opened on another OS.
pub fn save(engine: &Session, meta: &Project, dir: &Path, store: &[Edit]) -> Result<(), String> {
    let project = snapshot(engine, meta, Some(dir), store)?;
    lsr_format::save(dir, &project).map_err(|e| e.to_string())
}

/// The project a save of `engine` and `meta` writes, without writing it:
/// paths relative to the project folder `dir` (kept as they are without
/// one), and `store` applied to the copy only. Autosave writes it
/// elsewhere on a worker thread.
pub(crate) fn snapshot(
    engine: &Session,
    meta: &Project,
    dir: Option<&Path>,
    store: &[Edit],
) -> Result<Project, String> {
    let mut net = match dir {
        Some(dir) => portable_paths(engine, dir),
        None => engine.network().clone(),
    };
    for edit in store {
        net.apply(engine.registry(), edit.clone())
            .map_err(|e| format!("storing mapped values: {e}"))?;
    }
    let mut project = meta.clone();
    project.resolution = [engine.config().width, engine.config().height];
    project.networks.clear();
    project.networks.insert(lsr_format::MAIN.to_owned(), net);
    project.packs = engine.packs().clone();
    if let Some(dir) = dir {
        for def in pack_paths(engine, portable(dir)).0 {
            project.packs.insert(def);
        }
    }
    Ok(project)
}

/// A relative path made absolute against `base`.
fn absolute(base: &Path) -> impl Fn(&Path) -> Option<String> + '_ {
    move |path| {
        (path.is_relative() && !path.as_os_str().is_empty())
            .then(|| base.join(path).to_string_lossy().into_owned())
    }
}

/// An absolute path inside `dir` made relative to it, with `/`.
fn portable(dir: &Path) -> impl Fn(&Path) -> Option<String> + '_ {
    move |path| {
        let rel = path.strip_prefix(dir).ok().filter(|_| path.is_absolute())?;
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        Some(parts.join("/"))
    }
}

/// Edits making relative path parameters absolute (against the current
/// project folder).
fn absolute_paths(engine: &Session) -> Vec<Edit> {
    let Some(base) = engine.project_dir() else {
        return Vec::new();
    };
    path_edits(engine, engine.network(), absolute(base))
}

/// [`absolute_paths`] for the networks of the project's Packs: the Packs
/// that change, changed, and the names of the locked ones that would.
fn absolute_pack_paths(engine: &Session) -> (Vec<PackDef>, Vec<String>) {
    match engine.project_dir() {
        Some(base) => pack_paths(engine, absolute(base)),
        None => Default::default(),
    }
}

pub(crate) fn portable_paths(engine: &Session, dir: &Path) -> Network {
    let mut net = engine.network().clone();
    let edits = path_edits(engine, &net, portable(dir));
    for edit in edits {
        let _ = net.apply(engine.registry(), edit);
    }
    net
}

/// The project's Packs with each path parameter inside them that `f`
/// maps to a new path changed: those that change, and the names of the
/// locked ones that would (a locked Pack stays as it is).
fn pack_paths(
    engine: &Session,
    f: impl Fn(&Path) -> Option<String>,
) -> (Vec<PackDef>, Vec<String>) {
    let (mut changed, mut locked) = (Vec::new(), Vec::new());
    for def in engine.packs().iter() {
        let edits = path_edits(engine, &def.network, &f);
        if edits.is_empty() {
            continue;
        }
        if def.locked {
            locked.push(def.name.clone());
            continue;
        }
        let mut def = def.clone();
        for edit in edits {
            let _ = def.network.apply(engine.registry(), edit);
        }
        changed.push(def);
    }
    (changed, locked)
}

/// Edits replacing each path parameter `f` maps to a new path.
fn path_edits(engine: &Session, net: &Network, f: impl Fn(&Path) -> Option<String>) -> Vec<Edit> {
    let registry = engine.registry();
    let mut edits = Vec::new();
    for node in net.nodes() {
        let Some(schema) = registry.get(&node.type_id) else {
            continue;
        };
        for p in schema.params.iter().filter(|p| p.kind == ParamKind::Path) {
            let Some(param) = node.params.get(&p.name) else {
                continue;
            };
            if let Some(new) = param.value.as_str().and_then(|s| f(Path::new(s))) {
                edits.push(Edit::SetParam {
                    node: node.id,
                    param: p.name.clone(),
                    value: Some(Param {
                        value: Value::from(new),
                        ..param.clone()
                    }),
                });
            }
        }
    }
    edits
}

/// The node to show first: the last IMG node nothing reads from, else the
/// last node.
fn output_node(engine: &Session) -> Option<NodeId> {
    output_of(engine.network(), engine.registry())
}

fn output_of(net: &Network, registry: &lsr_core::Registry) -> Option<NodeId> {
    let read: std::collections::BTreeSet<NodeId> = net.wires().map(|w| w.from.node).collect();
    let is_img = |id: &NodeId| {
        net.node(*id)
            .and_then(|n| registry.get(&n.type_id))
            .and_then(|s| s.outputs.first())
            .is_some_and(|o| o.wire == WireType::Img)
    };
    let ids: Vec<NodeId> = net.nodes().map(|n| n.id).collect();
    ids.iter()
        .rev()
        .copied()
        .find(|id| is_img(id) && !read.contains(id))
        .or_else(|| ids.last().copied())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lsr_core::graph::Node;
    use serde_json::json;

    /// The network Python allow-list (`lsr_py::allow`) is
    /// process-wide; tests that change or read it hold this.
    pub(crate) fn python_flag() -> std::sync::MutexGuard<'static, ()> {
        static FLAG: std::sync::Mutex<()> = std::sync::Mutex::new(());
        FLAG.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn a_project_is_not_saved_into_a_folder_of_other_files() {
        let base = std::env::temp_dir().join(format!("lsr-save-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        assert!(can_hold_project(&base.join("new.lasair")), "not there yet");
        let empty = base.join("empty.lasair");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(can_hold_project(&empty));
        let other = base.join("other.lasair");
        std::fs::create_dir_all(other.join("networks")).unwrap();
        std::fs::write(other.join("networks/notes.toml"), "mine").unwrap();
        assert!(!can_hold_project(&other), "its files would be removed");
        std::fs::write(other.join("project.toml"), "").unwrap();
        assert!(can_hold_project(&other), "a project may be saved over");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_blocked_write_is_listed_in_full() {
        let mut b = lsr_core::writes::Blocked {
            path: "/home/u/.profile".into(),
            named: Some("/home/u/show.lasair/link/out.csv".into()),
            refused: false,
        };
        // The dialog shows where a link really leads.
        assert_eq!(
            describe_write(&b),
            "/home/u/show.lasair/link/out.csv → /home/u/.profile"
        );
        b.named = None;
        b.refused = true;
        assert_eq!(describe_write(&b), "/home/u/.profile  (not allowed)");
    }

    pub(crate) fn engine() -> Option<Session> {
        let instance = lsr_gpu::primary_instance();
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()));
        let Ok(adapter) = adapter else {
            let required =
                std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0");
            assert!(
                !required,
                "LSR_REQUIRE_GPU is set but there is no GPU adapter"
            );
            return None;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
        let mut library = lsr_gpu::engine::OpLibrary::default();
        lsr_ops_img::library(&mut library);
        lsr_ops_sig::library(&mut library);
        lsr_ops_cmp::library(&mut library);
        let mut registry = lsr_core::Registry::default();
        lsr_ops_img::register(&mut registry);
        lsr_ops_sig::register(&mut registry);
        lsr_ops_cmp::register(&mut registry);
        let config = lsr_gpu::engine::EngineConfig {
            width: 64,
            height: 64,
            format: wgpu::TextureFormat::Rgba8Unorm,
        };
        Some(Session::new(lsr_gpu::engine::Engine::new(
            device, queue, registry, library, config,
        )))
    }

    fn file_param(engine: &Session, name: &str) -> String {
        let node = engine.network().node_by_name(name).unwrap();
        node.params["file"].value.as_str().unwrap().to_owned()
    }

    /// The `file` parameter of node `name` in the project saved at `dir`.
    fn saved_file(dir: &Path, name: &str) -> String {
        let project = lsr_format::load(dir).unwrap();
        let node = project.main().unwrap().node_by_name(name).unwrap();
        node.params["file"].value.as_str().unwrap().to_owned()
    }

    #[test]
    fn save_writes_portable_paths_and_save_as_keeps_media_found() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = std::env::temp_dir().join(format!("lsr-app-project-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let first = root.join("first.lasair");
        std::fs::create_dir_all(first.join("media")).unwrap();
        let inside = first.join("media").join("clip.mov");
        let outside = if cfg!(windows) {
            "C:\\clips\\x.mov"
        } else {
            "/clips/x.mov"
        };
        let (a, b) = (e.alloc_id(), e.alloc_id());
        let set = |id, v: &str| Edit::SetParam {
            node: id,
            param: "file".into(),
            value: Some(Param::constant(json!(v))),
        };
        e.edit(
            "build",
            [
                Edit::AddNode {
                    node: Node::new(a, "img.movie_in", "inside"),
                },
                Edit::AddNode {
                    node: Node::new(b, "img.movie_in", "outside"),
                },
                set(a, &inside.to_string_lossy()),
                set(b, outside),
            ],
        )
        .unwrap();
        e.set_resolution(320, 180);

        // Save: the file inside the project is written relative, with `/`.
        let mut state = ProjectState::untitled(&Network::default());
        state.meta.name = "First".into();
        save(&e, &state.meta, &first, &[]).unwrap();
        let text = std::fs::read_to_string(first.join("networks/main.toml")).unwrap();
        assert!(text.contains(r#"params.file = "media/clip.mov""#), "{text}");
        // (Windows paths are written as TOML literal strings: compare values.)
        assert_eq!(saved_file(&first, "outside"), outside);
        let project = lsr_format::load(&first).unwrap();
        assert_eq!(project.resolution, [320, 180]);

        // Open: the relative path stays relative and resolves in the folder.
        let Opened {
            project: meta,
            view,
            python,
            kernels,
            comfy,
        } = open(&mut e, &first).unwrap();
        assert!(python.is_empty() && kernels.is_empty() && comfy.is_empty());
        assert_eq!(meta.name, "First");
        assert_eq!(e.config().width, 320);
        assert_eq!(file_param(&e, "inside"), "media/clip.mov");
        assert_eq!(e.project_dir(), Some(first.as_path()));
        assert!(view.is_some());

        // Save As elsewhere: relative paths become absolute first, so they
        // still point at the first project's media.
        let edits = absolute_paths(&e);
        assert_eq!(edits.len(), 1);
        e.edit("absolute", edits).unwrap();
        // (Joining may leave mixed separators on Windows: compare as paths.)
        assert_eq!(Path::new(&file_param(&e, "inside")), inside);
        let second = root.join("second.lasair");
        e.set_project_dir(Some(second.clone()));
        save(&e, &meta, &second, &[]).unwrap();
        assert_eq!(Path::new(&saved_file(&second, "inside")), inside);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A project saved elsewhere has its own operators with it: the new
    /// folder opens, and its files are the ones that are watched.
    #[test]
    fn save_as_takes_the_projects_operators_along() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let example =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/python-ops.lasair");
        let mut state = ProjectState::untitled(&Network::default());
        state.run(&mut e, Action::OpenDir(example.join("project.toml")));
        assert_eq!(state.dir.as_deref(), Some(example.as_path()), "its folder");
        let root = std::env::temp_dir().join(format!("lsr-save-ops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let to = root.join("mine.lasair");
        state.save_new(&mut e, to.clone(), |_| Vec::new());
        assert_eq!(state.message.as_ref().map(|m| m.1), Some(false));
        assert_eq!(state.dir.as_deref(), Some(to.as_path()));
        let watched = state.python.as_ref().unwrap().dir().to_owned();
        assert!(watched.starts_with(&to), "{}", watched.display());
        let Some(mut fresh) = engine() else { return };
        open(&mut fresh, &to).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The old folder is gone (an ejected disk, a removed copy of an
    /// example): the work is saved all the same, and what is missing said.
    /// Into the project's own folder it is not saved.
    #[test]
    fn save_as_does_not_need_the_old_folder() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = std::env::temp_dir().join(format!("lsr-save-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (old, new) = (root.join("old.lasair"), root.join("new.lasair"));
        let mut state = ProjectState::untitled(&Network::default());
        state.save_to(&mut e, &old, Vec::new());
        state.run(&mut e, Action::OpenDir(old.clone()));
        std::fs::create_dir_all(old.join("ops")).unwrap();
        let within = old.join("ops/mine.lasair");
        state.save_new(&mut e, within.clone(), |_| Vec::new());
        assert!(state.message.as_ref().is_some_and(|m| m.1));
        assert!(!within.exists() && state.dir.as_deref() == Some(old.as_path()));
        std::fs::remove_dir_all(&old).unwrap();
        state.save_new(&mut e, new.clone(), |_| Vec::new());
        assert_eq!(state.dir.as_deref(), Some(new.as_path()));
        let message = &state.message.as_ref().unwrap().0;
        assert!(message.starts_with("Saved, but"), "{message}");
        open(&mut e, &new).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Saved over a project that has other Python operators, the folder's
    /// are not the ones that were allowed: it is asked again.
    #[test]
    fn save_as_among_other_operators_asks_again() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let example =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/python-ops.lasair");
        let root = std::env::temp_dir().join(format!("lsr-save-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let to = root.join("theirs.lasair");
        let mut state = ProjectState::untitled(&Network::default());
        state.save_to(&mut e, &to, Vec::new());
        std::fs::create_dir_all(to.join("ops")).unwrap();
        std::fs::write(to.join("ops/theirs.py"), "x = 1\n").unwrap();
        state.run(&mut e, Action::OpenDir(example));
        state.python.as_mut().unwrap().allow();
        state.python_ask = false;
        state.save_new(&mut e, to.clone(), |_| Vec::new());
        assert_eq!(state.dir.as_deref(), Some(to.as_path()));
        assert!(!state.python.as_ref().unwrap().is_allowed());
        assert!(state.python_ask);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// What a crash left of an example's copy finds the copy's operators,
    /// which are not allowed by it.
    #[test]
    fn an_examples_copy_recovers_with_its_operators() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let example =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/python-ops.lasair");
        let autosaved = lsr_format::load(&example).unwrap();
        let mut state = ProjectState::untitled(&Network::default());
        let without = state.recover(&mut e, autosaved.clone(), None);
        assert!(without.is_err(), "its operators are not known");
        state
            .recover(&mut e, autosaved, Some(example.as_path()))
            .unwrap();
        assert_eq!(e.project_dir(), Some(example.as_path()));
        assert_eq!(state.dir, None, "still unsaved");
        assert!(state.python_ask && !state.python.as_ref().unwrap().is_allowed());
    }

    /// Opening a project with Python operators loads its patch and
    /// registers them without running them unless they were allowed before
    /// (then the app asks); a missing file is explained and leaves the
    /// current patch alone.
    #[test]
    fn opening_python_operators_loads_without_running_them() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let example =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/python-ops.lasair");
        let mut state = ProjectState::untitled(&Network::default());
        let view = state.run(&mut e, Action::OpenDir(example.clone()));
        assert!(view.is_some(), "{:?}", state.message);
        let python = state.python.as_ref().unwrap();
        assert_eq!(python.ops().count(), 3);
        assert_eq!(state.python_ask, !python.is_allowed());
        assert!(e.registry().get("py.pattern.rings").is_some());
        assert!(e.network().node_by_name("rings1").is_some());

        let dir = std::env::temp_dir().join(format!("lsr-app-pyops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        lsr_format::save(&dir, &lsr_format::load(&example).unwrap()).unwrap();
        let before = e.network().clone();
        state.run(&mut e, Action::OpenDir(dir.clone()));
        let (msg, error) = state.message.clone().unwrap();
        assert!(
            error && msg.contains("ops/motion.py does not exist"),
            "{msg}"
        );
        assert_eq!(*e.network(), before, "the open patch is untouched");
        assert!(
            e.registry().get("py.pattern.rings").is_some(),
            "still registered"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Python expressions are project Python: opening a project with one
    /// asks (and the dialog lists it) even when its `ops/` files were
    /// remembered, since the remembered hash does not cover network code. A
    /// project with only native expressions does not ask.
    #[test]
    fn opening_python_expressions_asks_like_script_nodes() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let save = |name: &str, source: &str| {
            let mut reg = lsr_core::Registry::default();
            lsr_ops_img::register(&mut reg);
            let mut net = Network::default();
            let (white, level) = (net.alloc_id(), net.alloc_id());
            for edit in [
                Edit::AddNode {
                    node: Node::new(white, "img.constant", "white1"),
                },
                Edit::AddNode {
                    node: Node::new(level, "img.level", "level1"),
                },
                Edit::SetParam {
                    node: level,
                    param: "brightness".into(),
                    value: Some(Param {
                        value: json!(1.0),
                        expr: Some(source.into()),
                        bind: None,
                    }),
                },
            ] {
                net.apply(&reg, edit).unwrap();
            }
            let dir = std::env::temp_dir().join(format!(
                "lsr-app-pyexpr-{name}-{}.lasair",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let mut p = Project::new(name);
            p.networks.insert(lsr_format::MAIN.to_owned(), net);
            lsr_format::save(&dir, &p).unwrap();
            dir
        };
        let python = save("python", "[0.25, 0.5][int(time) % 2]");
        let native = save("native", "0.5 + 0.5 * sin(time)");
        let mut state = ProjectState::untitled(&Network::default());
        let item = |e: &Session| lsr_py::allow::items(e.network(), e.registry());

        let view = state.run(&mut e, Action::OpenDir(python.clone()));
        assert!(view.is_some(), "{:?}", state.message);
        assert!(state.python_ask, "a Python expression asks");
        assert!(state.python.is_some(), "so the dialog can allow it");
        let listed = blocked_python(&e);
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].describe(|id| e.display(id)),
            "Python expression level1.brightness = [0.25, 0.5][int(time) % 2]",
            "listed in full"
        );
        assert!(must_ask(state.python.as_ref(), &listed));

        state.allow_python(listed.clone());
        assert!(!state.python_ask && blocked_python(&e).is_empty());
        assert!(lsr_py::allow::allows(&listed[0]));
        assert!(
            !must_ask(state.python.as_ref(), &[]),
            "nothing left to allow"
        );

        // A project that does not open leaves the open one's list.
        let broken =
            std::env::temp_dir().join(format!("lsr-app-pyexpr-broken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&broken);
        let example =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/python-ops.lasair");
        lsr_format::save(&broken, &lsr_format::load(&example).unwrap()).unwrap();
        state.run(&mut e, Action::OpenDir(broken.clone()));
        assert!(
            state.message.as_ref().is_some_and(|m| m.1),
            "it does not open"
        );
        assert!(lsr_py::allow::allows(&listed[0]), "still allowed");
        std::fs::remove_dir_all(&broken).ok();

        // Another project clears it; native expressions need nothing.
        let view = state.run(&mut e, Action::OpenDir(native.clone()));
        assert!(view.is_some(), "{:?}", state.message);
        assert!(!state.python_ask, "native expressions need no Python");
        assert!(item(&e).is_empty());
        assert!(
            !lsr_py::allow::allows(&listed[0]),
            "another project clears it"
        );

        // Opening the Python project again asks again (not remembered).
        state.run(&mut e, Action::OpenDir(python.clone()));
        assert!(state.python_ask && !blocked_python(&e).is_empty());

        // File > New: an empty network, nothing allowed.
        state.run(&mut e, Action::New);
        assert!(item(&e).is_empty());
        assert!(!lsr_py::allow::allows(&listed[0]));

        // Remembered ops/ files do not cover network Python.
        let mut ops = lsr_py::ops::PythonOps::open(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/python-ops.lasair"),
        );
        ops.allow();
        assert!(must_ask(Some(&ops), &listed));
        assert!(!must_ask(Some(&ops), &[]));
        std::fs::remove_dir_all(&python).ok();
        std::fs::remove_dir_all(&native).ok();
    }

    /// Opening a project with kernel files registers each as an operator
    /// whose `ch()` parameters are its controls; another project clears
    /// them.
    #[test]
    fn opening_kernel_files_registers_their_operators() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let example =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/kernel-pixels.lasair");
        let mut state = ProjectState::untitled(&Network::default());
        let view = state.run(&mut e, Action::OpenDir(example));
        let msg = state.message.clone().unwrap();
        assert!(view.is_some() && !msg.1, "{}", msg.0);
        assert!(state.kernels.is_some());
        let grade = e.registry().get("kernel.grade").expect("kernel.grade");
        assert_eq!(
            e.registry().provenance("kernel.grade"),
            Some(lsr_core::registry::KERNEL_CUSTOM)
        );
        assert!(grade.params.iter().any(|p| p.name == "vignette"));
        e.cook_frame_with(view, &[], 0.0).unwrap();
        state.run(&mut e, Action::New);
        assert!(e.registry().get("kernel.grade").is_none());
        assert!(state.kernels.is_none());
    }

    /// Opening the ComfyUI example registers `comfy.invert` from its
    /// cached object_info, without reaching a server; another project
    /// clears it.
    #[test]
    fn opening_comfy_workflows_registers_their_operators() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let example =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/comfy-invert.lasair");
        let mut state = ProjectState::untitled(&Network::default());
        let view = state.run(&mut e, Action::OpenDir(example));
        let msg = state.message.clone().unwrap();
        assert!(view.is_some() && !msg.1, "{}", msg.0);
        assert!(state.comfy.is_some());
        let invert = e.registry().get("comfy.invert").expect("comfy.invert");
        assert_eq!(
            e.registry().provenance("comfy.invert"),
            Some(lsr_core::registry::COMFY_CUSTOM)
        );
        assert!(
            invert
                .params
                .iter()
                .any(|p| p.name == "save_image_filename_prefix")
        );
        state.run(&mut e, Action::New);
        assert!(e.registry().get("comfy.invert").is_none());
        assert!(state.comfy.is_none());
        // Importing needs a saved project.
        state.import_comfy();
        assert!(state.message.as_ref().is_some_and(|m| m.1));
    }

    #[test]
    fn open_reports_errors_and_keeps_the_patch() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let dir = std::env::temp_dir().join(format!("lsr-app-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut net = Network::default();
        let id = net.alloc_id();
        net.apply(
            e.registry(),
            Edit::AddNode {
                node: Node::new(id, "img.noise", "noise1"),
            },
        )
        .unwrap();
        lsr_format::save(&dir, &lsr_format::Project::with_main("Bad", net)).unwrap();
        // An operator this build does not have.
        let path = dir.join("networks/main.toml");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("img.noise", "img.nope")).unwrap();

        let before = e.network().clone();
        let mut state = ProjectState::untitled(&before);
        let view = state.run(&mut e, Action::OpenDir(dir.clone()));
        assert!(view.is_none());
        let (msg, error) = state.message.clone().unwrap();
        assert!(error && msg.contains("img.nope"), "{msg}");
        assert_eq!(*e.network(), before, "the open patch is untouched");
        assert!(!state.dirty(&e));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A media path inside a Pack follows the project as the others do:
    /// written relative to the project folder, and made absolute before
    /// the project moves (a locked Pack is left as it is, and named).
    #[test]
    fn media_paths_inside_a_pack_follow_the_project() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let first = std::env::temp_dir().join("lsr-app-pack-paths/first.lasair");
        let clip = first.join("media").join("clip.mov");
        let a = e.alloc_id();
        let edits = [
            Edit::AddNode {
                node: Node::new(a, "img.movie_in", "clip"),
            },
            Edit::SetParam {
                node: a,
                param: "file".into(),
                value: Some(Param::constant(json!(clip.to_string_lossy()))),
            },
        ];
        e.edit("build", edits).unwrap();
        let selection = std::collections::BTreeSet::from([a]);
        crate::make_pack::make(&mut e, &selection, "clip", "", &[]).unwrap();
        e.set_project_dir(Some(first.clone()));
        let file = |def: &PackDef| {
            let node = def.network.nodes().next().unwrap();
            node.params["file"].value.as_str().unwrap().to_owned()
        };

        let state = ProjectState::untitled(&Network::default());
        let mut saved = snapshot(&e, &state.meta, Some(&first), &[]).unwrap();
        assert_eq!(file(saved.packs.get("clip").unwrap()), "media/clip.mov");
        assert_eq!(Path::new(&file(e.packs().get("clip").unwrap())), clip);

        // As opened from there, then saved elsewhere.
        let net = saved.networks.remove(lsr_format::MAIN).unwrap();
        e.load_project(net, saved.packs.clone()).unwrap();
        let (changed, locked) = absolute_pack_paths(&e);
        assert!(locked.is_empty());
        assert_eq!(changed.len(), 1);
        assert_eq!(Path::new(&file(&changed[0])), clip);

        let mut def = saved.packs.get("clip").unwrap().clone();
        def.locked = true;
        saved.packs.insert(def);
        e.load_project(e.network().clone(), saved.packs).unwrap();
        let (changed, locked) = absolute_pack_paths(&e);
        assert!(changed.is_empty());
        assert_eq!(locked, ["clip"]);
    }

    /// A project with Packs opens as written, an instance as one node
    /// that shows the Pack's output; a promoted parameter is edited and
    /// undone like any other; and saving writes the same project back
    /// (FR-P4, rule 8).
    #[test]
    fn projects_with_packs_open_as_written_and_save_what_they_are() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/pack-chromatic-aberration.lasair");
        let dir = std::env::temp_dir().join(format!("lsr-app-packs-{}.lasair", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        lsr_format::save(&dir, &lsr_format::load(&src).unwrap()).unwrap();
        let mut state = ProjectState::untitled(&Network::default());
        let view = state.run(&mut e, Action::OpenDir(dir.clone()));
        let msg = state.message.clone().unwrap();
        assert!(!msg.1, "{}", msg.0);
        let instance = e.network().node_by_name("aberration1").expect("one node");
        let (id, ty) = (instance.id, instance.type_id.clone());
        assert_eq!(ty, "cmp.pack_chromatic_aberration");
        assert!(
            e.network()
                .node_by_name("aberration1__blue_shift")
                .is_none()
        );
        assert_eq!(view, Some(id), "the viewer shows the instance");
        assert!(e.registry().get(&ty).is_some(), "the Pack is an operator");
        assert!(!state.dirty(&e));
        e.cook_frame_with(view, &[], 0.0).unwrap();
        // The show cooks the inside: the picture is the Pack's output node's.
        let inner = e.engine().network().node_by_name("aberration1__add_blue");
        let inner = inner.expect("expanded in the show").id;
        assert!(e.engine().network().node(id).is_none());
        assert_eq!(e.shown(id), inner);
        assert_eq!(e.viewed_picture().map(|p| p.0), Some(inner));
        assert_eq!(e.error(id), None);

        // Saved untouched, the files are the ones that were opened.
        let files = |dir: &Path| {
            ["networks/main.toml", "packs/chromatic_aberration/pack.toml"]
                .map(|f| std::fs::read_to_string(dir.join(f)).unwrap())
        };
        let before = files(&dir);
        state.save(&mut e, |_| Vec::new());
        let (msg, error) = state.message.clone().unwrap();
        assert!(!error, "{msg}");
        assert_eq!(files(&dir), before);

        // A promoted parameter reaches the nodes inside, and comes back.
        let amount = |e: &mut Session| {
            e.settle();
            let inside = e.engine().network().nodes().filter_map(|n| {
                let p = n.name.starts_with("aberration1__").then_some(&n.params)?;
                Some((n.name.clone(), p.get("amount")?.value.clone()))
            });
            inside.collect::<Vec<_>>()
        };
        let was = amount(&mut e);
        let edit = Edit::SetParam {
            node: id,
            param: "amount".into(),
            value: Some(Param::constant(json!(0.02))),
        };
        e.edit("Amount", [edit]).unwrap();
        assert_ne!(amount(&mut e), was, "the inside follows the instance");
        assert!(state.dirty(&e));
        e.cook_frame_with(view, &[], 0.0).unwrap();
        assert_eq!(e.param_number(id, "amount", false), Some(0.02));
        state.save(&mut e, |_| Vec::new());
        let saved = lsr_format::load(&dir).unwrap();
        assert_eq!(saved.main().unwrap(), e.network());
        assert_eq!(&saved.packs, e.packs());
        assert!(e.undo().unwrap());
        assert_eq!(amount(&mut e), was);
        assert!(e.redo().unwrap());
        assert_ne!(amount(&mut e), was);

        // Python in a promoted parameter cooks inside the Pack: it is
        // listed for allowing by the node that runs it.
        let python = "__import__('os').getpid() * 0.0";
        let edit = Edit::SetParam {
            node: id,
            param: "amount".into(),
            value: Some(Param {
                value: json!(0.02),
                expr: Some(python.into()),
                bind: None,
            }),
        };
        e.edit("Amount", [edit]).unwrap();
        let blocked = blocked_python(&e);
        assert!(!blocked.is_empty(), "nothing to allow");
        let listed = blocked[0].describe(|id| e.display(id));
        assert!(listed.contains("aberration1/"), "{listed}");
        assert!(e.undo().unwrap());
        assert!(blocked_python(&e).is_empty());

        // A change inside a Pack alone is an unsaved change too.
        state.save(&mut e, |_| Vec::new());
        assert!(!state.dirty(&e));
        assert!(e.enter(id));
        e.unlock_entered().unwrap();
        state.save(&mut e, |_| Vec::new());
        assert!(!state.dirty(&e));
        let top = e.network().clone();
        let edit = Edit::SetParam {
            node: NodeId(4),
            param: "amount".into(),
            value: Some(Param::constant(json!(0.05))),
        };
        e.edit_here("Amount inside", [edit]).unwrap();
        assert_eq!(e.network(), &top, "only the Pack changed");
        assert!(state.dirty(&e));
        state.save(&mut e, |_| Vec::new());
        assert!(!state.dirty(&e));
        assert_eq!(&lsr_format::load(&dir).unwrap().packs, e.packs());

        // The same project opens again over itself: its Packs have the
        // names of the ones that are open.
        let packs = e.packs().clone();
        state.run(&mut e, Action::OpenDir(dir.clone()));
        let (msg, error) = state.message.clone().unwrap();
        assert!(!error, "{msg}");
        assert_eq!(e.packs(), &packs);
        assert!(!state.dirty(&e));
        std::fs::remove_dir_all(&dir).ok();
    }
    /// The Models window's "commercial-safe only" toggle is a project edit.
    #[test]
    fn ai_settings_are_unsaved_changes_until_saved() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let dir = std::env::temp_dir().join(format!("lsr-app-ai-{}.lasair", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut state = ProjectState::untitled(e.network());
        assert!(!state.dirty(&e));
        state.meta.ai.commercial_safe_only = true;
        assert!(state.dirty(&e));
        state.save_to(&mut e, &dir, Vec::new());
        assert!(!state.dirty(&e), "{:?}", state.message);
        assert!(lsr_format::load(&dir).unwrap().ai.commercial_safe_only);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Quit (or New, Open) on an untitled project with unsaved changes can
    /// save first: the action goes ahead only once the save succeeded.
    #[test]
    fn an_untitled_project_saves_before_what_was_asked() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let base = std::env::temp_dir().join(format!("lsr-app-then-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let mut state = ProjectState::untitled(e.network());
        state.meta.ai.commercial_safe_only = true;
        // What `save_then` sets up, with the folder dialog answered here.
        let answer = |state: &mut ProjectState, picked: Option<PathBuf>| {
            let (tx, rx) = channel();
            tx.send(picked).unwrap();
            state.dialog = Some(Dialog::SaveAs(rx));
            state.after_save = Some(Action::Quit);
        };
        // Still open: nothing happens yet.
        let (_tx, rx) = channel();
        state.dialog = Some(Dialog::SaveAs(rx));
        state.after_save = Some(Action::Quit);
        state.poll(&mut e, |_| Vec::new());
        assert_eq!(state.take_after_save(), None);
        // Cancelled: the app does not quit.
        answer(&mut state, None);
        state.poll(&mut e, |_| Vec::new());
        assert_eq!(state.take_after_save(), None);
        assert!(state.dirty(&e));
        // A folder that cannot take a project: not saved, no quit.
        let taken = base.join("taken.lasair");
        std::fs::create_dir_all(&taken).unwrap();
        std::fs::write(taken.join("notes.txt"), "mine").unwrap();
        answer(&mut state, Some(taken.clone()));
        state.poll(&mut e, |_| Vec::new());
        assert_eq!(state.take_after_save(), None);
        assert!(
            state.message.as_ref().is_some_and(|m| m.1),
            "an error shows"
        );
        assert!(taken.join("notes.txt").exists() && !taken.join("project.toml").exists());
        // Saved: the action comes back once.
        let dir = base.join("show.lasair");
        answer(&mut state, Some(dir.clone()));
        state.poll(&mut e, |_| Vec::new());
        assert!(!state.dirty(&e), "{:?}", state.message);
        assert_eq!(state.take_after_save(), Some(Action::Quit));
        assert_eq!(state.take_after_save(), None);
        assert!(lsr_format::load(&dir).unwrap().ai.commercial_safe_only);
        e.set_project_dir(None);
        std::fs::remove_dir_all(&base).ok();
    }
}
