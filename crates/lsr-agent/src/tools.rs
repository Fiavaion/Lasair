//! The agent's typed tools (FR-G1) and the session that runs them.
//!
//! Every tool has a JSON Schema for its arguments and returns JSON. Graph
//! changes are not applied as they are made: they are staged on a preview
//! copy of the network (FR-G2), reviewed with `review_changes`, and applied
//! by `accept_changes` as one undo step — by a person in the app, or by the
//! agent itself only when the session has the `accept` scope (headless
//! `serve --auto-accept`). Under Show Lock (FR-G3) graph edits are refused
//! and only whitelisted parameters move, within their ranges, at once.
//! There is no code-execution tool. The `python.exec` scope only lets a
//! session write Python into the network (Python-tier expressions, Script
//! code), which runs once it is allowed (CLAUDE.md rule 9, PRD A67).
//! Kernel files are staged like graph changes and written on accept.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use lsr_core::Registry;
use lsr_core::graph::{Edit, Endpoint, Network, Node, NodeId, Param, Wire};
use lsr_core::pack::{self, PackDef, ParamTarget, Version};
use lsr_core::registry::{OpFamily, OperatorSchema, ParamKind};
use serde_json::{Map, Value, json};

use crate::cues::{self, CueContext, CueQueue, Move, Quantum};
use crate::lock::{Refusal, Scope, ShowLock};
use crate::workspace::Workspace;

/// The Script DAT (`lsr_py::script::TYPE_ID`): its `code` is Python.
const SCRIPT_TYPE: &str = "dat.script";

/// The project folder `write_kernel` writes into.
const KERNELS_DIR: &str = "kernels";

/// The longest kernel source `write_kernel` takes, in bytes.
pub const MAX_KERNEL_BYTES: usize = 64 * 1024;

/// A kernel file `write_kernel` staged: written into the project's
/// `kernels/` folder when the staged changes are accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedKernel {
    /// The operator's name (`kernel.<name>`).
    pub name: String,
    /// `<name>.atk` or `<name>.pixels.atk`.
    pub file: String,
    pub source: String,
    /// The file's text on disk when it was staged (`None`: a new file).
    pub replaces: Option<String>,
}

impl StagedKernel {
    fn note(&self) -> String {
        let lines = |t: &str| t.lines().count();
        match &self.replaces {
            None => format!(
                "write {KERNELS_DIR}/{} (new, {} lines) → kernel.{}",
                self.file,
                lines(&self.source),
                self.name
            ),
            Some(old) => format!(
                "write {KERNELS_DIR}/{} (replaces {} lines with {}) → kernel.{}",
                self.file,
                lines(old),
                lines(&self.source),
                self.name
            ),
        }
    }
}

/// Why `write_kernel` is refused where accepted changes stay in memory.
const NO_FILES: &str = "this session keeps changes in memory (`--no-save`), and kernels are \
                        files in the project folder: run with saving on to write kernels";

/// Where kernel `file` lands, judged as an operator's write is (PRD A75,
/// [`lsr_core::writes::check`]): the file with every link and `..`
/// followed, which must be inside the project's real folder and, if it
/// exists, a regular file. Makes file system calls.
fn kernel_target(ws: &dyn Workspace, file: &str) -> Result<PathBuf, String> {
    let project = ws
        .project_dir()
        .ok_or("there is no project folder to write kernels into")?;
    let named = project.join(KERNELS_DIR).join(file);
    lsr_core::writes::check(Some(project), &named)?;
    let target = lsr_core::writes::resolve(&named)
        .ok_or_else(|| format!("{KERNELS_DIR}/{file}: its links never end"))?;
    // Even where writes elsewhere are allowed, a kernel stays in the project.
    let inside =
        lsr_core::writes::resolve(project).is_some_and(|d| target != d && target.starts_with(&d));
    if !inside {
        return Err(format!(
            "{KERNELS_DIR}/{file} leads outside the project folder (to {}); kernel files must be \
             inside it",
            target.display()
        ));
    }
    match std::fs::symlink_metadata(&target) {
        Ok(m) if !m.is_file() => Err(format!(
            "{KERNELS_DIR}/{file} is not a regular file ({})",
            target.display()
        )),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{KERNELS_DIR}/{file}: {e}"))
        }
        _ => Ok(target),
    }
}

/// The text of the kernel file at `target` (from [`kernel_target`]), read
/// at most [`MAX_KERNEL_BYTES`] + 1 bytes; a note when it is longer.
fn current_text(target: &Path) -> Result<Option<String>, String> {
    let file = match std::fs::File::open(target) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", target.display())),
    };
    let mut text = Vec::new();
    file.take(MAX_KERNEL_BYTES as u64 + 1)
        .read_to_end(&mut text)
        .map_err(|e| format!("{}: {e}", target.display()))?;
    if text.len() > MAX_KERNEL_BYTES {
        return Ok(Some(format!(
            "(the file on disk is over {} KiB; not shown)",
            MAX_KERNEL_BYTES / 1024
        )));
    }
    Ok(Some(String::from_utf8_lossy(&text).into_owned()))
}

/// Whether `tmp`, a file just made in a folder that [`kernel_target`] found
/// free of links, is no longer where its path says: another program put a
/// link in the way between the check and the write (audit, Phase D). This
/// narrows that gap and does not close it; closing it takes opening each
/// folder of the path by handle, which the standard library does not offer.
/// What a program that wins it gains is one `.atk` file, of the kernel's
/// text, in a folder of its choosing that the user may write to.
fn moved_since_checked(tmp: &Path) -> bool {
    lsr_core::writes::resolve(tmp).as_deref() != Some(tmp)
}

/// Writes every kernel or none of them: each to a new temporary file
/// beside its target, then all renamed into place. A failure before the
/// renames removes the temporaries and leaves the kernel files as they were.
fn write_kernels(ws: &dyn Workspace, kernels: &[StagedKernel]) -> Result<(), String> {
    let mut temps: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut prepare = || -> Result<(), String> {
        for k in kernels {
            let target = kernel_target(ws, &k.file)?;
            let dir = target
                .parent()
                .ok_or_else(|| format!("{}: no folder", target.display()))?;
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let tmp = dir.join(format!(".{}.{}.tmp", k.file, std::process::id()));
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(|e| format!("{}: {e}", tmp.display()))?;
            let moved = moved_since_checked(&tmp);
            temps.push((tmp, target));
            if moved {
                return Err(format!(
                    "{KERNELS_DIR}/{}: its folder changed while the kernel was being written",
                    k.file
                ));
            }
            f.write_all(k.source.as_bytes())
                .and_then(|()| f.sync_all())
                .map_err(|e| format!("{KERNELS_DIR}/{}: {e}", k.file))?;
        }
        Ok(())
    };
    let prepared = prepare();
    if let Err(e) = prepared {
        for (tmp, _) in &temps {
            std::fs::remove_file(tmp).ok();
        }
        return Err(e);
    }
    for (i, (tmp, target)) in temps.iter().enumerate() {
        if let Err(e) = std::fs::rename(tmp, target) {
            for (tmp, _) in &temps[i..] {
                std::fs::remove_file(tmp).ok();
            }
            return Err(format!("{}: {e}", target.display()));
        }
    }
    Ok(())
}

/// A tool as offered to a model: name, description, argument schema.
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
    /// Scope needed to see and call it (`None`: always).
    pub scope: Option<Scope>,
}

/// A tool's answer: JSON, an image, or an error message for the model.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    Json(Value),
    Png(Vec<u8>, String),
    Error(String),
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
}

/// Every tool there is.
pub fn specs() -> Vec<ToolSpec> {
    let node = json!({"type": "string", "description": "A node's name (or its id, e.g. `n12`)."});
    vec![
        ToolSpec {
            name: "list_ops",
            description: "Lists the operator types (type id, label, one-line summary), optionally of one family: img (images), sig (channels: audio, control, MIDI), pnt (points), msh (meshes), mat (materials), cmp (scene, Packs), dat, ai.",
            schema: obj(
                json!({"family": {"type": "string", "enum": ["img", "sig", "pnt", "msh", "mat", "cmp", "dat", "ai"]}}),
                &[],
            ),
            scope: None,
        },
        ToolSpec {
            name: "get_schema",
            description: "The full schema of an operator type: parameters (kind, default, range, menu options, help), inputs and outputs with their wire types (IMG, SIG, GEO, MAT, CMP, DAT), capability flags. Read it before creating or wiring a node of that type.",
            schema: obj(json!({"type": {"type": "string"}}), &["type"]),
            scope: None,
        },
        ToolSpec {
            name: "get_network",
            description: "The current network as the agent sees it (including staged, not yet accepted changes): each node's name, id, type, parameters that differ from their defaults (with expressions and channel bindings), and what is wired into each input; plus node errors from the last cook. A node's `live` gives the parameters on which a controller, the timeline, a Stage launch or a hand holds another value over the stored one right now: the show uses that value until it is let go.",
            schema: obj(json!({}), &[]),
            scope: None,
        },
        ToolSpec {
            name: "create_node",
            description: "Stages a new node. Returns its name and id. Parameters not given keep their defaults. Wire it with `connect`.",
            schema: obj(
                json!({
                    "type": {"type": "string", "description": "Operator type id, e.g. `img.noise`."},
                    "name": {"type": "string", "description": "Optional name; a unique one is made from the type if omitted."},
                    "params": {"type": "object", "description": "Parameter values by name."},
                    "position": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2}
                }),
                &["type"],
            ),
            scope: Some(Scope::Edit),
        },
        ToolSpec {
            name: "build_network",
            description: "Stages a whole network in one call: nodes (type, name, parameter values) and the wires between them. A node whose name already exists with the same type is updated, not duplicated, so call it again with the same names to fix errors. A text value for a number, vector or colour parameter is taken as an expression (e.g. `0.5 + 0.5 * sin(time)`); on a vector or colour its one number drives every component (a colour's red, green and blue). A wire from a SIG node to a parameter name binds the parameter to that channel (from `out`: the node's first channel, or for a vector one channel per component when it has enough). Returns the nodes made and every error; then call accept_changes.",
            schema: obj(
                json!({
                    "nodes": {"type": "array", "items": {"type": "object", "properties": {
                        "name": {"type": "string"},
                        "type": {"type": "string", "description": "Operator type id, e.g. `img.noise`."},
                        "params": {"type": "object", "description": "Parameter values (or expressions) by name."}
                    }, "required": ["name", "type"]}},
                    "wires": {"type": "array", "items": {"type": "object", "properties": {
                        "from": {"type": "string"}, "output": {"type": "string", "default": "out"},
                        "to": {"type": "string"}, "input": {"type": "string"}
                    }, "required": ["from", "to", "input"]}}
                }),
                &["nodes"],
            ),
            scope: Some(Scope::Edit),
        },
        ToolSpec {
            name: "delete_node",
            description: "Stages removing a node and its wires.",
            schema: obj(json!({"node": node.clone()}), &["node"]),
            scope: Some(Scope::Edit),
        },
        ToolSpec {
            name: "connect",
            description: "Stages a wire from an output of one node to an input of another (replacing what was wired there). Wire types must match (IMG to IMG, SIG to SIG, GEO to GEO …).",
            schema: obj(
                json!({
                    "from": node.clone(), "output": {"type": "string", "default": "out"},
                    "to": node.clone(), "input": {"type": "string"}
                }),
                &["from", "to", "input"],
            ),
            scope: Some(Scope::Edit),
        },
        ToolSpec {
            name: "disconnect",
            description: "Stages removing the wire into an input.",
            schema: obj(
                json!({"to": node.clone(), "input": {"type": "string"}}),
                &["to", "input"],
            ),
            scope: Some(Scope::Edit),
        },
        ToolSpec {
            name: "set_param",
            description: "Sets a parameter: a value, an expression (e.g. `0.5 + 0.5 * sin(time)`, or `op('lfo1')['lfo']`), or a binding to a SIG node's channel. Vectors and colours take them too: one number drives every component (a colour's red, green and blue); binding to the whole node (channel \"\") with as many channels as components drives one each. Without Show Lock this is staged; under Show Lock only whitelisted parameters within their ranges move, at once.",
            schema: obj(
                json!({
                    "node": node.clone(), "param": {"type": "string"},
                    "value": {"description": "The value (number, bool, string, or an array for vectors and colours)."},
                    "expression": {"type": "string"},
                    "bind": {"type": "object", "properties": {"node": {"type": "string"}, "channel": {"type": "string"}}, "required": ["node", "channel"]}
                }),
                &["node", "param"],
            ),
            scope: None,
        },
        ToolSpec {
            name: "create_pack",
            description: "Stages turning existing nodes (or nodes you just created) into a new Pack: a reusable unit with a semantic version, help, promoted parameters and sockets. The nodes are replaced by one instance (`cmp.pack_<name>`). Wires from outside the selection become the Pack's inputs, wires to outside its outputs (with none, the last node nothing inside reads becomes `out`). Accepted with the other staged changes as one undo step.",
            schema: obj(
                json!({
                    "name": {"type": "string", "pattern": "^[a-z][a-z0-9_]*$", "maxLength": 48, "description": "The Pack's name; its operator type is `cmp.pack_<name>`."},
                    "nodes": {"type": "array", "items": node.clone(), "minItems": 1, "description": "The nodes that go inside the Pack."},
                    "promote": {"type": "array", "description": "Inner parameters the instance shows as its own; their current values become the defaults.", "items": {
                        "type": "object",
                        "properties": {
                            "node": node.clone(),
                            "param": {"type": "string"},
                            "name": {"type": "string", "pattern": "^[a-z_][a-z0-9_]*$", "description": "The promoted parameter's name (default: the inner one's)."},
                            "label": {"type": "string"},
                            "help": {"type": "string"},
                            "min": {"type": "number", "description": "May only narrow the inner parameter's range."},
                            "max": {"type": "number"}
                        },
                        "required": ["node", "param"],
                        "additionalProperties": false
                    }},
                    "version": {"type": "string", "pattern": "^[0-9]+\\.[0-9]+\\.[0-9]+$", "default": "0.1.0"},
                    "label": {"type": "string"},
                    "summary": {"type": "string", "description": "One sentence for the Palette."},
                    "help": {"type": "string", "description": "The help page (Markdown)."},
                    "instance": {"type": "string", "description": "The instance's name (default: the Pack's name and a number)."}
                }),
                &["name", "nodes"],
            ),
            scope: Some(Scope::Edit),
        },
        ToolSpec {
            name: "review_changes",
            description: "The staged changes as a list (nodes added/removed, wires, parameter changes old → new). Nothing is applied until accepted.",
            schema: obj(json!({}), &[]),
            scope: None,
        },
        ToolSpec {
            name: "accept_changes",
            description: "Applies every staged change as one undo step and cooks the network; returns node errors so you can fix them. Only available when this session may accept on its own; otherwise a person accepts in the app.",
            schema: obj(
                json!({"label": {"type": "string", "description": "What the changes do, for the undo history."}}),
                &[],
            ),
            scope: Some(Scope::Accept),
        },
        ToolSpec {
            name: "discard_changes",
            description: "Drops every staged change.",
            schema: obj(json!({}), &[]),
            scope: None,
        },
        ToolSpec {
            name: "get_errors",
            description: "Cooks the network once and lists node errors (empty when everything cooks).",
            schema: obj(json!({}), &[]),
            scope: None,
        },
        ToolSpec {
            name: "screenshot_viewer",
            description: "A PNG of a node's image output, to see what the patch looks like.",
            schema: obj(
                json!({"node": node.clone(), "max_size": {"type": "integer", "minimum": 64, "maximum": 2048, "default": 512}}),
                &["node"],
            ),
            scope: None,
        },
        ToolSpec {
            name: "run_bench",
            description: "Cooks the network for a number of frames and reports each node's mean cook time in milliseconds against its budget.",
            schema: obj(
                json!({"frames": {"type": "integer", "minimum": 1, "maximum": 600, "default": 60}}),
                &[],
            ),
            scope: None,
        },
        ToolSpec {
            name: "write_kernel",
            description: "Stages a Kernel DSL file for the project's `kernels/` folder (`<name>.atk` for points, `<name>.pixels.atk` for pixels; source at most 64 KiB). It is written when the staged changes are accepted and then becomes operator `kernel.<name>`, so create nodes of a new kernel after accepting. Returns compile errors, if any. See the Kernel DSL reference.",
            schema: obj(
                json!({
                    "name": {"type": "string", "pattern": "^[a-z][a-z0-9_]*$"},
                    "target": {"type": "string", "enum": ["points", "pixels"]},
                    "source": {"type": "string"}
                }),
                &["name", "target", "source"],
            ),
            scope: Some(Scope::Files),
        },
        ToolSpec {
            name: "stage_list",
            description: "The Stage decks: layers, their clips by slot, what each layer plays, the crossfader, the master and the levels as stored in the project. Where a controller, the timeline or a hand holds another value over a stored one right now, `live` gives it by name: that is what the show uses.",
            schema: obj(json!({}), &[]),
            scope: None,
        },
        ToolSpec {
            name: "stage_launch",
            description: "Launches the clip in a slot of a Stage layer (or stops the layer with slot -1); the layer's transition and quantise settings apply.",
            schema: obj(
                json!({"layer": node.clone(), "slot": {"type": "integer", "minimum": -1, "maximum": 15}}),
                &["layer", "slot"],
            ),
            scope: Some(Scope::Stage),
        },
        ToolSpec {
            name: "stage_crossfader",
            description: "Moves a deck's crossfader (0 = side A, 1 = side B).",
            schema: obj(
                json!({"mixer": node.clone(), "value": {"type": "number", "minimum": 0, "maximum": 1}}),
                &["mixer", "value"],
            ),
            scope: Some(Scope::Stage),
        },
        ToolSpec {
            name: "stage_column",
            description: "Launches a column of a Stage deck: every layer with a clip in that slot plays it and the other layers stop, in one undo step.",
            schema: obj(
                json!({"mixer": node.clone(), "column": {"type": "integer", "minimum": 0, "maximum": 15}}),
                &["mixer", "column"],
            ),
            scope: Some(Scope::Stage),
        },
        ToolSpec {
            name: "stage_stop",
            description: "Stops every layer of a Stage deck, in one undo step (one layer: `stage_launch` with slot -1).",
            schema: obj(json!({"mixer": node.clone()}), &["mixer"]),
            scope: Some(Scope::Stage),
        },
        ToolSpec {
            name: "stage_level",
            description: "Sets a level of the Stage between 0 and 1: of a layer (pass the layer: its opacity in the Mixer it is wired into), of a group (pass the group's Mixer) or of a whole deck (pass the deck's Mixer: its Master). A level that follows a channel or an expression cannot be set.",
            schema: obj(
                json!({"node": node.clone(), "value": {"type": "number", "minimum": 0, "maximum": 1}}),
                &["node", "value"],
            ),
            scope: Some(Scope::Stage),
        },
        ToolSpec {
            name: "panel_list",
            description: "The project's Panels (`cmp.panel`) and what is wired into each, in the order drawn: widgets with their kind, label, value and range or items, Panels inside as groups, other channel sources as read-only readouts. `value` is the stored one; `live` gives the value a hand, a controller or the timeline holds over it right now.",
            schema: obj(json!({}), &[]),
            scope: None,
        },
        ToolSpec {
            name: "panel_set",
            description: "Sets a Panel widget at once: true or false for a Button (it stays as set, also a momentary one: set it false again to let go), a number for a Slider (kept within its range), [x, y] from 0 to 1 for an XY Pad, text for a Field, an item's index (from 0) or its text for a List. One undo step. A widget that follows a channel or an expression cannot be set.",
            schema: obj(
                json!({"widget": node, "value": {"description": "The value, of the type the widget takes."}}),
                &["widget", "value"],
            ),
            scope: Some(Scope::Stage),
        },
        ToolSpec {
            name: "cue",
            description: "An in-show cue: words such as `darker, slower on the next drop` or `set brightness to 0.4 now` become moves of whitelisted parameters (Show Lock `allow` entries), within their ranges, fired on the clock: `now` on the next beat, by default on the next bar, `next drop` on the next 16-beat boundary, `next phrase` on the next 32. A relative word starts from what plays (a live value where one is held). A move sets the stored value and takes the parameter from a controller, a launch or a hand in a Panel that holds it, so it shows; the timeline keeps a parameter it plays. Returns the planned moves and queues them, with `notes` on what did nothing, on a parameter the cue takes and on a move that will not show yet because the timeline holds the parameter; never edits the graph.",
            schema: obj(
                json!({
                    "text": {"type": "string", "description": "The cue, as the performer said it."},
                    "beat": {"type": "number", "description": "The current beat position (default: the show's clock)."},
                    "quantum": {"type": "string", "enum": ["beat", "bar", "drop", "phrase"], "description": "Overrides the timing the words ask for."},
                    "queue": {"type": "boolean", "default": true, "description": "False: only plan, queue nothing."}
                }),
                &["text"],
            ),
            scope: Some(Scope::Stage),
        },
    ]
}

/// One agent session over a workspace.
#[derive(Debug, Clone)]
pub struct Agent {
    pub scopes: BTreeSet<Scope>,
    pub lock: ShowLock,
    /// The network with the staged changes applied, while any are staged.
    preview: Option<Network>,
    /// The registry with the staged Packs' operator types, while any are staged.
    preview_registry: Option<Registry>,
    /// New Packs the staged edits use (added when they are accepted).
    staged_packs: Vec<PackDef>,
    staged: Vec<Edit>,
    /// What each staged edit is, for review.
    notes: Vec<String>,
    /// Kernel files to write on accept (`write_kernel`), one per operator.
    staged_kernels: Vec<StagedKernel>,
    /// Cue moves waiting for their beat (FR-G5); [`Self::fire_cues`] applies them.
    pub cues: CueQueue,
}

impl Agent {
    pub fn new(scopes: BTreeSet<Scope>, lock: ShowLock) -> Self {
        Self {
            scopes,
            lock,
            preview: None,
            preview_registry: None,
            staged_packs: Vec::new(),
            staged: Vec::new(),
            notes: Vec::new(),
            staged_kernels: Vec::new(),
            cues: CueQueue::default(),
        }
    }

    /// The tools this session may call.
    pub fn tools(&self) -> Vec<ToolSpec> {
        specs()
            .into_iter()
            .filter(|t| t.scope.as_ref().is_none_or(|s| self.scopes.contains(s)))
            .collect()
    }

    pub fn staged(&self) -> &[Edit] {
        &self.staged
    }

    /// New Packs the staged changes use (`create_pack`).
    pub fn staged_packs(&self) -> &[PackDef] {
        &self.staged_packs
    }

    /// Kernel files staged by `write_kernel`, written by [`Self::accept`].
    pub fn staged_kernels(&self) -> &[StagedKernel] {
        &self.staged_kernels
    }

    /// Whether anything is staged: graph edits or kernel files.
    pub fn has_staged(&self) -> bool {
        !self.staged.is_empty() || !self.staged_kernels.is_empty()
    }

    /// The staged changes, taken (for a person accepting them in the app).
    /// Staged Packs and kernel files are dropped; use
    /// [`Self::take_staged_with_packs`] when Packs may be staged, and
    /// [`Self::accept`] when kernels may be.
    pub fn take_staged(&mut self) -> (Vec<Edit>, Vec<String>) {
        let (_, edits, notes) = self.take_staged_with_packs();
        (edits, notes)
    }

    /// The staged changes and the new Packs they use, taken: apply them with
    /// [`Workspace::apply_with_packs`] as one undo step. Staged kernel files
    /// are dropped (only [`Self::accept`] writes them).
    pub fn take_staged_with_packs(&mut self) -> (Vec<PackDef>, Vec<Edit>, Vec<String>) {
        self.preview = None;
        self.preview_registry = None;
        self.staged_kernels.clear();
        (
            std::mem::take(&mut self.staged_packs),
            std::mem::take(&mut self.staged),
            std::mem::take(&mut self.notes),
        )
    }

    pub(crate) fn view<'a>(&'a self, ws: &'a dyn Workspace) -> &'a Network {
        self.preview.as_ref().unwrap_or_else(|| ws.network())
    }

    /// The registry as the agent sees it (staged Packs included).
    fn reg<'a>(&'a self, ws: &'a dyn Workspace) -> &'a Registry {
        self.preview_registry
            .as_ref()
            .unwrap_or_else(|| ws.registry())
    }

    /// Runs a tool. Errors are answers for the model, not failures.
    pub fn call(&mut self, ws: &mut dyn Workspace, name: &str, args: &Value) -> Output {
        let Some(spec) = specs().into_iter().find(|t| t.name == name) else {
            return Output::Error(format!("unknown tool `{name}`"));
        };
        if let Some(scope) = &spec.scope
            && !self.scopes.contains(scope)
        {
            return Output::Error(Refusal::Scope(scope.name()).to_string());
        }
        let empty = Map::new();
        let a = args.as_object().unwrap_or(&empty);
        match self.run(ws, name, a) {
            Ok(o) => o,
            Err(e) => Output::Error(e),
        }
    }

    fn run(
        &mut self,
        ws: &mut dyn Workspace,
        name: &str,
        a: &Map<String, Value>,
    ) -> Result<Output, String> {
        let s = |k: &str| a.get(k).and_then(Value::as_str);
        let need = |k: &str| s(k).ok_or_else(|| format!("missing argument `{k}`"));
        match name {
            "list_ops" => {
                let family = s("family");
                let ops: Vec<Value> = self
                    .reg(ws)
                    .iter()
                    .filter(|o| family.is_none_or(|f| family_name(o.family) == f))
                    .map(|o| json!({"type": o.type_id, "label": o.label, "summary": o.summary}))
                    .collect();
                Ok(Output::Json(json!(ops)))
            }
            "get_schema" => {
                let t = need("type")?;
                let op = self
                    .reg(ws)
                    .get(t)
                    .ok_or_else(|| unknown_type(ws.registry(), t))?;
                Ok(Output::Json(schema_json(op)))
            }
            "get_network" => {
                let errors = ws.cook_errors();
                Ok(Output::Json(network_json(self.view(ws), ws, &errors)))
            }
            "create_node" => {
                self.lock.check_graph_edit().map_err(|e| e.to_string())?;
                let t = need("type")?;
                let op = self
                    .reg(ws)
                    .get(t)
                    .ok_or_else(|| unknown_type(ws.registry(), t))?
                    .clone();
                let mut net = self.view(ws).clone();
                let id = net.alloc_id();
                let base = op.type_id.split('.').nth(1).unwrap_or("node").to_owned();
                let name = match s("name") {
                    Some(n) if net.node_by_name(n).is_some() => {
                        return Err(format!("a node named `{n}` exists; pick another name"));
                    }
                    Some(n) => n.to_owned(),
                    None => net.unique_name(&base),
                };
                let mut node = Node::new(id, op.type_id.clone(), name.clone());
                if let Some(p) = a.get("position").and_then(Value::as_array)
                    && let (Some(x), Some(y)) = (
                        p.first().and_then(Value::as_f64),
                        p.get(1).and_then(Value::as_f64),
                    )
                {
                    node.pos = [x as f32, y as f32];
                } else {
                    node.pos = [
                        220.0 * (net.len() % 6) as f32,
                        160.0 * (net.len() / 6) as f32,
                    ];
                }
                let mut edits = vec![Edit::AddNode { node }];
                // Unknown parameters are left out and reported; the node is
                // still made (a model can set the right ones next).
                let mut ignored = Vec::new();
                if let Some(params) = a.get("params").and_then(Value::as_object) {
                    for (p, v) in params {
                        if !op.params.iter().any(|s| &s.name == p) {
                            ignored.push(p.clone());
                            continue;
                        }
                        self.python_gate_script(&*ws, &op.type_id, p)?;
                        edits.push(Edit::SetParam {
                            node: id,
                            param: p.clone(),
                            value: Some(Param::constant(v.clone())),
                        });
                    }
                }
                self.stage(ws, net, edits, format!("add {name} ({t})"))?;
                let mut out = json!({"name": name, "id": id.to_string(), "staged": true});
                if !ignored.is_empty() {
                    out["ignored_params"] = json!(ignored);
                    out["params_it_has"] = json!(
                        op.params
                            .iter()
                            .map(|s| s.name.as_str())
                            .collect::<Vec<_>>()
                    );
                }
                Ok(Output::Json(out))
            }
            "build_network" => self.build_network(ws, a),
            "delete_node" => {
                self.lock.check_graph_edit().map_err(|e| e.to_string())?;
                let net = self.view(ws).clone();
                let id = find(&net, need("node")?)?;
                let name = net.node(id).map(|n| n.name.clone()).unwrap_or_default();
                self.stage(
                    ws,
                    net,
                    vec![Edit::RemoveNode { id }],
                    format!("remove {name}"),
                )?;
                Ok(Output::Json(json!({"removed": name, "staged": true})))
            }
            "connect" => {
                self.lock.check_graph_edit().map_err(|e| e.to_string())?;
                let net = self.view(ws).clone();
                let from = find(&net, need("from")?)?;
                let to = find(&net, need("to")?)?;
                let output = s("output").unwrap_or("out");
                let input = need("input")?;
                let wire = Wire::new(Endpoint::new(from, output), Endpoint::new(to, input));
                let note = format!(
                    "wire {}.{output} → {}.{input}",
                    net.node(from).map_or("?", |n| n.name.as_str()),
                    net.node(to).map_or("?", |n| n.name.as_str())
                );
                self.stage(ws, net, vec![Edit::Connect { wire }], note)?;
                Ok(Output::Json(json!({"connected": true, "staged": true})))
            }
            "disconnect" => {
                self.lock.check_graph_edit().map_err(|e| e.to_string())?;
                let net = self.view(ws).clone();
                let to = find(&net, need("to")?)?;
                let input = need("input")?;
                let (_, src) = net
                    .inputs_of(to)
                    .find(|(n, _)| *n == input)
                    .ok_or_else(|| format!("nothing is wired into `{input}`"))?;
                let wire = Wire::new(src.clone(), Endpoint::new(to, input));
                self.stage(
                    ws,
                    net,
                    vec![Edit::Disconnect { wire }],
                    format!("unwire {input}"),
                )?;
                Ok(Output::Json(json!({"disconnected": true, "staged": true})))
            }
            "set_param" => self.set_param(ws, a),
            "create_pack" => self.create_pack(ws, a),
            "review_changes" => {
                let mut notes = self.notes.clone();
                notes.extend(self.staged_kernels.iter().map(StagedKernel::note));
                let kernels: Vec<Value> = self
                    .staged_kernels
                    .iter()
                    .map(|k| {
                        json!({
                            "file": format!("{KERNELS_DIR}/{}", k.file),
                            "operator": format!("kernel.{}", k.name),
                            "replaces": k.replaces,
                            "source": k.source,
                        })
                    })
                    .collect();
                Ok(Output::Json(json!({
                    "staged": notes,
                    "count": self.staged.len() + self.staged_kernels.len(),
                    "kernels": kernels,
                })))
            }
            "accept_changes" => {
                let label = s("label").unwrap_or("Agent changes").to_owned();
                let errors = self.accept(ws, &label)?;
                Ok(Output::Json(
                    json!({"applied": true, "errors": errors_json(ws, &errors)}),
                ))
            }
            "discard_changes" => {
                let n = self.staged.len() + self.staged_kernels.len();
                self.take_staged();
                Ok(Output::Json(json!({"discarded": n})))
            }
            "get_errors" => {
                let errors = ws.cook_errors();
                Ok(Output::Json(errors_json(ws, &errors)))
            }
            "screenshot_viewer" => {
                let id = find(ws.network(), need("node")?)?;
                let max = a
                    .get("max_size")
                    .and_then(Value::as_u64)
                    .unwrap_or(512)
                    .clamp(64, 2048) as u32;
                let png = ws.screenshot(id, max)?;
                Ok(Output::Png(png, format!("image of {}", need("node")?)))
            }
            "run_bench" => {
                let frames = a
                    .get("frames")
                    .and_then(Value::as_u64)
                    .unwrap_or(60)
                    .clamp(1, 600) as u32;
                let times = ws.bench(frames)?;
                let net = ws.network();
                let rows: Vec<Value> = times
                    .iter()
                    .filter_map(|(id, ms)| {
                        let n = net.node(*id)?;
                        let budget = ws.registry().get(&n.type_id).map(|o| f64::from(o.cook_budget_us) / 1e3);
                        Some(json!({"node": n.name, "type": n.type_id, "mean_ms": ms, "budget_ms": budget}))
                    })
                    .collect();
                Ok(Output::Json(json!({"frames": frames, "nodes": rows})))
            }
            "write_kernel" => {
                self.lock.check_graph_edit().map_err(|e| e.to_string())?;
                let kname = need("name")?;
                if !kname
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                    || !kname.starts_with(|c: char| c.is_ascii_lowercase())
                {
                    return Err("a kernel name is lower-case letters, digits and `_`".into());
                }
                let pixels = need("target")? == "pixels";
                let source = need("source")?;
                if source.len() > MAX_KERNEL_BYTES {
                    return Err(format!(
                        "the kernel source is {} bytes; the limit is {} KiB",
                        source.len(),
                        MAX_KERNEL_BYTES / 1024
                    ));
                }
                let target = if pixels {
                    lsr_kernel::Target::Pixels
                } else {
                    lsr_kernel::Target::Points
                };
                if let Err(errs) =
                    lsr_kernel::compile(source, &lsr_kernel::CompileOptions::new(target))
                {
                    let list: Vec<String> = errs.iter().map(ToString::to_string).collect();
                    return Ok(Output::Json(json!({"staged": false, "errors": list})));
                }
                if !ws.can_write_files() {
                    return Err(NO_FILES.into());
                }
                let file = if pixels {
                    format!("{kname}.pixels.atk")
                } else {
                    format!("{kname}.atk")
                };
                // Links are followed before anything is read: only a regular
                // file inside the project is shown as the text replaced.
                let replaces = current_text(&kernel_target(&*ws, &file)?)?;
                // One staged file per operator: a later call replaces it.
                self.staged_kernels.retain(|k| k.name != kname);
                let kernel = StagedKernel {
                    name: kname.to_owned(),
                    file,
                    source: source.to_owned(),
                    replaces,
                };
                let note = kernel.note();
                self.staged_kernels.push(kernel);
                Ok(Output::Json(json!({
                    "staged": true,
                    "operator": format!("kernel.{kname}"),
                    "change": note,
                })))
            }
            "stage_list" => Ok(Output::Json(stage_json(ws))),
            "stage_launch" => {
                self.lock.check_stage().map_err(|e| e.to_string())?;
                let layer = find(ws.network(), need("layer")?)?;
                let slot = a
                    .get("slot")
                    .and_then(Value::as_i64)
                    .ok_or("missing argument `slot`")?;
                let target = usize::try_from(slot).ok();
                refuse_driven(ws.network(), layer, "target")?;
                ws.apply("Agent: launch", vec![lsr_stage::set_target(layer, target)])?;
                Ok(Output::Json(json!({"launched": slot})))
            }
            "stage_crossfader" => {
                self.lock.check_stage().map_err(|e| e.to_string())?;
                let mixer = find(ws.network(), need("mixer")?)?;
                let v = a
                    .get("value")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
                    .ok_or("`value` is a number from 0 to 1")?
                    .clamp(0.0, 1.0);
                let edit = self.fader_edit(ws.network(), mixer, "crossfader", v)?;
                ws.apply("Agent: crossfader", vec![edit])?;
                Ok(Output::Json(json!({"crossfader": v})))
            }
            "stage_column" | "stage_stop" => {
                self.lock.check_stage().map_err(|e| e.to_string())?;
                let r = need("mixer")?;
                let mixer = find(ws.network(), r)?;
                let column = match name {
                    "stage_stop" => None,
                    _ => Some(
                        a.get("column")
                            .and_then(Value::as_u64)
                            .and_then(|c| usize::try_from(c).ok())
                            .filter(|c| *c < lsr_stage::SLOTS)
                            .ok_or("`column` is a slot from 0 to 15")?,
                    ),
                };
                let stage = lsr_stage::Stage::read(ws.network(), ws.registry());
                let deck = stage
                    .decks
                    .iter()
                    .find(|d| d.mixer == mixer)
                    .ok_or_else(|| format!("`{r}` is not a Stage deck (a Mixer)"))?;
                // As the Stage's own column does: a layer whose Target
                // follows a channel is not launched.
                let layers = || deck.layers.iter().filter(|l| !l.target_driven);
                let slot = |l: &lsr_stage::Layer| column.and_then(|c| l.clip(c)).map(|c| c.slot);
                let names = |playing: bool| -> Vec<&str> {
                    layers()
                        .filter(|l| slot(l).is_some() == playing)
                        .map(|l| l.name.as_str())
                        .collect()
                };
                let mut out = json!({"playing": names(true), "stopped": names(false)});
                let left: Vec<&str> = deck
                    .layers
                    .iter()
                    .filter(|l| l.target_driven)
                    .map(|l| l.name.as_str())
                    .collect();
                if !left.is_empty() {
                    out["left_alone"] = json!(left);
                }
                let edits: Vec<Edit> = layers()
                    .map(|l| lsr_stage::set_target(l.node, slot(l)))
                    .collect();
                if edits.is_empty() {
                    return Err(format!(
                        "`{r}` has no layers to launch (a layer whose Target follows a channel \
                         or an expression is left alone)"
                    ));
                }
                let label = if column.is_some() {
                    "Agent: column"
                } else {
                    "Agent: stop"
                };
                ws.apply(label, edits)?;
                Ok(Output::Json(out))
            }
            "stage_level" => {
                self.lock.check_stage().map_err(|e| e.to_string())?;
                let r = need("node")?;
                let node = find(ws.network(), r)?;
                let v = a
                    .get("value")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
                    .ok_or("`value` is a number from 0 to 1")?
                    .clamp(0.0, 1.0);
                let stage = lsr_stage::Stage::read(ws.network(), ws.registry());
                let layer = stage
                    .decks
                    .iter()
                    .flat_map(|d| &d.layers)
                    .find(|l| l.node == node);
                let (mixer, param, of) = if let Some(l) = layer {
                    (l.mixer, lsr_stage::LEVELS[l.mixer_input], "layer")
                } else if let Some(d) = stage.decks.iter().find(|d| d.mixer == node) {
                    (node, "master", if d.grouped { "group" } else { "deck" })
                } else {
                    return Err(format!(
                        "`{r}` is not a Stage layer, a group's Mixer or a deck's Mixer"
                    ));
                };
                let edit = self.fader_edit(ws.network(), mixer, param, v)?;
                ws.apply("Agent: level", vec![edit])?;
                Ok(Output::Json(json!({"level": v, "of": of})))
            }
            "panel_list" => Ok(Output::Json(panels_json(ws))),
            "panel_set" => {
                let r = need("widget")?;
                let id = find(ws.network(), r)?;
                let value = a.get("value").ok_or("missing argument `value`")?;
                let (net, reg) = (ws.network(), ws.registry());
                let node = net.node(id).expect("found");
                let value = widget_value(net, reg, node, value)?;
                // Under Show Lock a widget is a parameter like any other:
                // its `value` has to be on the show's whitelist, and every
                // number of it (both parts of an XY Pad) within the range
                // given there. A Field's text has no range.
                let numbers: Vec<Option<f64>> = match &value {
                    Value::Bool(b) => vec![Some(f64::from(u8::from(*b)))],
                    Value::Array(parts) => parts.iter().map(Value::as_f64).collect(),
                    v => vec![v.as_f64()],
                };
                for number in numbers {
                    self.lock
                        .check_param(&node.name, None, WIDGET_VALUE, number)
                        .map_err(|e| e.to_string())?;
                }
                let out = json!({"widget": node.name, "value": value});
                ws.apply(
                    &format!("Agent: set {}", node.name),
                    vec![Edit::SetParam {
                        node: id,
                        param: WIDGET_VALUE.into(),
                        value: Some(Param::constant(value)),
                    }],
                )?;
                Ok(Output::Json(out))
            }
            "cue" => {
                let text = need("text")?;
                let now = a
                    .get("beat")
                    .and_then(Value::as_f64)
                    .or_else(|| ws.beat())
                    .ok_or("this workspace has no clock; pass `beat`")?;
                let quantum = match s("quantum") {
                    Some(q) => Some(Quantum::parse(q).ok_or_else(|| format!("no quantum `{q}`"))?),
                    None => None,
                };
                // Cues move the live show, not the staged preview.
                let plan = CueContext::capture(&*ws, &self.lock).plan(text, now, quantum);
                let queue = a.get("queue").and_then(Value::as_bool).unwrap_or(true);
                if queue {
                    self.cues.push(plan.moves.iter().cloned());
                }
                let mut out = serde_json::to_value(&plan).map_err(|e| e.to_string())?;
                out["queued"] = json!(queue && !plan.moves.is_empty());
                Ok(Output::Json(out))
            }
            other => Err(format!("unknown tool `{other}`")),
        }
    }

    fn set_param(
        &mut self,
        ws: &mut dyn Workspace,
        a: &Map<String, Value>,
    ) -> Result<Output, String> {
        let net = self.view(ws).clone();
        let node_ref = a
            .get("node")
            .and_then(Value::as_str)
            .ok_or("missing argument `node`")?;
        let id = find(&net, node_ref)?;
        let node = net.node(id).expect("found");
        let param = a
            .get("param")
            .and_then(Value::as_str)
            .ok_or("missing argument `param`")?;
        let op = self
            .reg(ws)
            .get(&node.type_id)
            .ok_or("unknown operator type")?;
        let schema = op.params.iter().find(|p| p.name == param).ok_or_else(|| {
            format!(
                "`{}` has no parameter `{param}`; it has: {}",
                node.type_id,
                op.params
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        let current = node.params.get(param).cloned();
        let mut p = current.unwrap_or_else(|| Param::constant(schema.default.clone()));
        if let Some(v) = a.get("value") {
            p.value = v.clone();
            // Models often quote numbers ("0.5"); a quoted number, toggle or
            // list is taken as itself for parameters that are not text.
            if let Some(text) = v.as_str()
                && !matches!(
                    schema.kind,
                    ParamKind::String | ParamKind::Menu { .. } | ParamKind::Path
                )
                && let Ok(parsed) = serde_json::from_str::<Value>(text.trim())
                && !parsed.is_string()
            {
                p.value = parsed;
            }
        }
        if let Some(e) = a.get("expression").and_then(Value::as_str) {
            p.expr = (!e.trim().is_empty()).then(|| e.to_owned());
            if let Some(e) = &p.expr {
                self.python_gate_expr(&node.name, param, e)?;
            }
        }
        if a.get("value").is_some() {
            self.python_gate_script(&*ws, &node.type_id, param)?;
        }
        if let Some(b) = a.get("bind").and_then(Value::as_object) {
            let src = find(
                &net,
                b.get("node")
                    .and_then(Value::as_str)
                    .ok_or("bind needs `node`")?,
            )?;
            let ch = b
                .get("channel")
                .and_then(Value::as_str)
                .ok_or("bind needs `channel`")?;
            p = Param::bound(p.value.clone(), src, ch);
        }
        let edit = Edit::SetParam {
            node: id,
            param: param.to_owned(),
            value: Some(p.clone()),
        };
        let note = format!("{}.{param} = {}", node.name, describe(&p));
        if self.lock.engaged {
            // Show time: only whitelisted moves, in range, applied at once.
            if p.expr.is_some() || p.bind.is_some() {
                return Err(Refusal::GraphEdit.to_string());
            }
            let pack = node.type_id.strip_prefix(lsr_core::pack::TYPE_PREFIX);
            self.lock
                .check_param(&node.name, pack, param, p.value.as_f64())
                .map_err(|e| e.to_string())?;
            ws.apply(&format!("Agent: {note}"), vec![edit])?;
            // An explicit move wins over a controller, as a cue's does
            // (PRD A109).
            ws.take(id, param);
            return Ok(Output::Json(json!({"applied": true})));
        }
        if !self.scopes.contains(&Scope::Edit) {
            return Err(Refusal::Scope("edit").to_string());
        }
        self.stage(ws, net, vec![edit], note)?;
        Ok(Output::Json(json!({"staged": true})))
    }

    /// A fader of the Stage set at once: `node.param` to `v`. Refused when
    /// the parameter follows a channel or an expression, and, under Show
    /// Lock, when the show's whitelist names the parameter and `v` is
    /// outside the range given there (`stage = true` lets the Stage be
    /// played; a range written for a fader still holds).
    fn fader_edit(&self, net: &Network, node: NodeId, param: &str, v: f64) -> Result<Edit, String> {
        refuse_driven(net, node, param)?;
        let name = net.node(node).map_or("", |n| n.name.as_str());
        if self.lock.engaged && self.lock.rule(name, None, param).is_some() {
            self.lock
                .check_param(name, None, param, Some(v))
                .map_err(|e| e.to_string())?;
        }
        Ok(Edit::SetParam {
            node,
            param: param.to_owned(),
            value: Some(Param::constant(json!(v))),
        })
    }

    /// Rule 9: an expression outside the native subset is Python (PRD A22),
    /// arbitrary code once the project's Python runs. Only a session with
    /// `python.exec` may write one.
    fn python_gate_expr(&self, node: &str, param: &str, expr: &str) -> Result<(), String> {
        if self.scopes.contains(&Scope::PythonExec) || lsr_core::expr::Expr::parse(expr).is_ok() {
            return Ok(());
        }
        Err(format!(
            "{node}.{param}: `{expr}` is a Python expression (outside the native subset); \
             writing Python needs the `python.exec` scope, which this session does not have. \
             Use the native subset: numbers, + - * / % **, comparisons, `a if c else b`, math \
             functions (sin, cos, floor, …), clamp, lerp, time, frame, me.digits, \
             op('node').par.name and op('node')['channel']"
        ))
    }

    /// Rule 9: a Script DAT's code is Python; only with `python.exec`. A
    /// Pack instance's parameter is resolved to the inner parameters it
    /// sets (through nested Packs), so a promoted `code` is refused too.
    fn python_gate_script(
        &self,
        ws: &dyn Workspace,
        type_id: &str,
        param: &str,
    ) -> Result<(), String> {
        if self.writes_script_code(ws, type_id, param, 0)
            && !self.scopes.contains(&Scope::PythonExec)
        {
            return Err(format!(
                "a Script node's `code` is Python, so writing it needs `python.exec`: {}",
                Refusal::Scope("python.exec")
            ));
        }
        Ok(())
    }

    /// Whether setting `param` on a node of `type_id` sets a Script's code.
    fn writes_script_code(
        &self,
        ws: &dyn Workspace,
        type_id: &str,
        param: &str,
        depth: u8,
    ) -> bool {
        if type_id == SCRIPT_TYPE {
            return param == "code";
        }
        // Packs nest a few levels; deeper is a loop, refused to be safe.
        if depth > 16 {
            return true;
        }
        let def = pack::pack_name(type_id).and_then(|name| {
            self.staged_packs
                .iter()
                .find(|d| d.name == name)
                .or_else(|| ws.pack(name))
        });
        let Some(def) = def else {
            return false;
        };
        def.params
            .iter()
            .filter(|p| p.name == param)
            .flat_map(|p| &p.targets)
            .any(|t| {
                def.network
                    .node(t.node)
                    .is_some_and(|n| self.writes_script_code(ws, &n.type_id, &t.param, depth + 1))
            })
    }

    /// `create_pack`: Make Pack (`lsr_core::pack::make_pack`) on the preview,
    /// with the interface the agent asked for, staged like any other edit.
    fn create_pack(
        &mut self,
        ws: &mut dyn Workspace,
        a: &Map<String, Value>,
    ) -> Result<Output, String> {
        self.lock.check_graph_edit().map_err(|e| e.to_string())?;
        let str_arg = |k: &str| a.get(k).and_then(Value::as_str);
        let name = str_arg("name").ok_or("missing argument `name`")?;
        if !pack::valid_pack_name(name) {
            return Err(format!(
                "`{name}` is not a Pack name: lower-case letters, digits and `_`, starting with a letter, at most {} long",
                pack::MAX_NAME_LEN
            ));
        }
        let type_id = pack::type_id(name);
        if self.reg(ws).get(&type_id).is_some() {
            return Err(format!(
                "an operator `{type_id}` exists; pick another Pack name"
            ));
        }
        let mut net = self.view(ws).clone();
        let mut selection = BTreeSet::new();
        for r in a
            .get("nodes")
            .and_then(Value::as_array)
            .ok_or("missing argument `nodes`")?
        {
            let r = r.as_str().ok_or("`nodes` lists node names")?;
            selection.insert(find(&net, r)?);
        }
        let promote_args: Vec<&Map<String, Value>> = a
            .get("promote")
            .and_then(Value::as_array)
            .map(|v| v.iter().filter_map(Value::as_object).collect())
            .unwrap_or_default();
        let mut promote: Vec<ParamTarget> = Vec::new();
        for p in &promote_args {
            let node = p
                .get("node")
                .and_then(Value::as_str)
                .ok_or("each `promote` entry needs `node`")?;
            let param = p
                .get("param")
                .and_then(Value::as_str)
                .ok_or("each `promote` entry needs `param`")?;
            let id = find(&net, node)?;
            if !selection.contains(&id) {
                return Err(format!("`{node}` is not one of `nodes`"));
            }
            // Promoting a Script node's code would let the instance's
            // parameter write Python: the same scope as writing it directly.
            if let Some(n) = net.node(id) {
                self.python_gate_script(&*ws, &n.type_id, param)?;
            }
            let t = ParamTarget::new(id, param);
            if promote.contains(&t) {
                return Err(format!("{node}.{param} is promoted twice"));
            }
            promote.push(t);
        }
        let instance = net.alloc_id();
        let made = pack::make_pack(&net, self.reg(ws), &selection, name, &promote, instance)
            .map_err(|e| e.to_string())?;
        let mut def = made.def;
        let mut edits = made.edits;
        if let Some(v) = str_arg("version") {
            def.version = v
                .parse::<Version>()
                .map_err(|e| format!("`version`: {e}"))?;
        }
        for (field, key) in [
            (&mut def.label, "label"),
            (&mut def.summary, "summary"),
            (&mut def.help, "help"),
        ] {
            if let Some(v) = str_arg(key) {
                v.clone_into(field);
            }
        }
        // `make_pack` numbers inner nodes in selection order and puts the
        // chosen promotions first, in the order asked for.
        let inner =
            |id: NodeId| NodeId(selection.iter().position(|s| *s == id).unwrap_or(0) as u64);
        for (p, t) in promote_args.iter().zip(&promote) {
            let target = ParamTarget::new(inner(t.node), t.param.clone());
            let promoted = def
                .params
                .iter_mut()
                .find(|q| q.targets.contains(&target))
                .ok_or("a promoted parameter went missing")?;
            let text = |k: &str| p.get(k).and_then(Value::as_str);
            if let Some(n) = text("name") {
                n.clone_into(&mut promoted.name);
            }
            if let Some(l) = text("label") {
                l.clone_into(&mut promoted.label);
            }
            if let Some(h) = text("help") {
                h.clone_into(&mut promoted.help);
            }
            promoted.min = p.get("min").and_then(Value::as_f64).or(promoted.min);
            promoted.max = p.get("max").and_then(Value::as_f64).or(promoted.max);
        }
        let mut instance_name = String::new();
        for e in &mut edits {
            if let Edit::AddNode { node } = e
                && node.id == instance
            {
                if let Some(n) = str_arg("instance") {
                    if net
                        .node_by_name(n)
                        .is_some_and(|o| !selection.contains(&o.id))
                    {
                        return Err(format!("a node named `{n}` exists; pick another name"));
                    }
                    n.clone_into(&mut node.name);
                }
                instance_name.clone_from(&node.name);
            }
        }
        let schema = def.schema(self.reg(ws)).map_err(|e| e.to_string())?;
        let mut reg = self.reg(ws).clone();
        reg.register(schema).map_err(|e| e.to_string())?;
        let previous = self.preview_registry.replace(reg);
        let note = format!(
            "make Pack {name} {} from {} node(s) → {instance_name}",
            def.version,
            selection.len()
        );
        if let Err(e) = self.stage(ws, net, edits, note) {
            self.preview_registry = previous;
            return Err(e);
        }
        let out = json!({
            "pack": name,
            "type": type_id,
            "version": def.version.to_string(),
            "instance": instance_name,
            "params": def.params.iter().map(|p| &p.name).collect::<Vec<_>>(),
            "inputs": def.inputs.iter().map(|i| &i.name).collect::<Vec<_>>(),
            "outputs": def.outputs.iter().map(|o| &o.name).collect::<Vec<_>>(),
            "warnings": made.warnings,
            "staged": true,
        });
        self.staged_packs.push(def);
        Ok(Output::Json(out))
    }

    /// Applies `edits` to the preview (checking them against the registry)
    /// and records them.
    fn stage(
        &mut self,
        ws: &dyn Workspace,
        mut net: Network,
        edits: Vec<Edit>,
        note: String,
    ) -> Result<(), String> {
        let reg = self.reg(ws);
        for e in &edits {
            net.apply(reg, e.clone()).map_err(|e| e.to_string())?;
        }
        self.preview = Some(net);
        self.staged.extend(edits);
        self.notes.push(note);
        Ok(())
    }

    /// Applies the cue moves due at `beat`, each one undo step, checked
    /// against the show and the lock as they are now. A host calls this as
    /// its clock advances.
    pub fn fire_cues(
        &mut self,
        ws: &mut dyn Workspace,
        beat: f64,
    ) -> Vec<(Move, Result<f64, String>)> {
        self.cues
            .due(beat)
            .into_iter()
            .map(|m| {
                let r = cues::apply_move(ws, &self.lock, &m);
                (m, r)
            })
            .collect()
    }

    /// Writes the staged kernel files (all or none), then applies the
    /// staged changes as one undo step, and cooks. If writing a kernel
    /// fails, everything stays staged.
    pub fn accept(
        &mut self,
        ws: &mut dyn Workspace,
        label: &str,
    ) -> Result<Vec<(NodeId, String)>, String> {
        self.lock.check_graph_edit().map_err(|e| e.to_string())?;
        if !self.staged_kernels.is_empty() {
            if !ws.can_write_files() {
                return Err(NO_FILES.into());
            }
            // Judged again: a link may have changed since staging.
            write_kernels(&*ws, &self.staged_kernels)?;
            ws.files_changed()?;
            self.staged_kernels.clear();
        }
        if self.staged.is_empty() {
            return Ok(ws.cook_errors());
        }
        let (packs, edits, _) = self.take_staged_with_packs();
        let before = ws.network().clone();
        let set = edits.clone();
        if packs.is_empty() {
            ws.apply(label, edits)?;
        } else {
            ws.apply_with_packs(label, packs, edits)?;
        }
        for (node, param) in changed_params(ws.registry(), &before, ws.network(), &set) {
            ws.take(node, &param);
        }
        Ok(ws.cook_errors())
    }
}

/// The parameters `edits` set whose value differs between `before` and
/// `after` (the network before and after they were applied), in order,
/// each once: what an accepted change takes from a controller holding it
/// (PRD A109). The value is the stored one or, with none stored, the
/// default, and numbers compare as numbers, so a parameter set again to
/// the value it had (`1` for a default of `1.0` included) or set and set
/// back is not taken: a whole network stated again leaves the controllers
/// be.
pub fn changed_params(
    reg: &Registry,
    before: &Network,
    after: &Network,
    edits: &[Edit],
) -> Vec<(NodeId, String)> {
    let same = |node: NodeId, param: &str| {
        let how = |net: &Network| {
            net.node(node)
                .and_then(|n| n.params.get(param))
                .map(|p| (p.expr.clone(), p.bind.clone()))
                .unwrap_or_default()
        };
        let (x, y) = (
            before.param_value(reg, node, param),
            after.param_value(reg, node, param),
        );
        let values = match (x.and_then(Value::as_f64), y.and_then(Value::as_f64)) {
            (Some(x), Some(y)) => x == y,
            _ => x == y,
        };
        values && how(before) == how(after)
    };
    let mut out: Vec<(NodeId, String)> = Vec::new();
    for e in edits {
        let Edit::SetParam { node, param, .. } = e else {
            continue;
        };
        if !out.iter().any(|(n, p)| n == node && p == param) && !same(*node, param) {
            out.push((*node, param.clone()));
        }
    }
    out
}

impl Agent {
    /// `build_network`: the nodes, then their parameters, then the wires,
    /// each through the single-step tools so the same checks apply; one
    /// failure does not stop the rest.
    ///
    /// With `"replace": true` (not offered to models in the tool schema;
    /// planned mode sets it) the call states the WHOLE network: nodes it
    /// omits are deleted, a node kept by name keeps its id and has exactly
    /// the wires and channel bindings the call lists (a node of another
    /// type under a kept name is replaced).
    fn build_network(
        &mut self,
        ws: &mut dyn Workspace,
        a: &Map<String, Value>,
    ) -> Result<Output, String> {
        self.lock.check_graph_edit().map_err(|e| e.to_string())?;
        let mut made = Vec::new();
        let mut errors = Vec::new();
        let args = |v: Value| v.as_object().cloned().unwrap_or_default();
        let replace = a.get("replace").and_then(Value::as_bool) == Some(true);
        let plan_nodes: Vec<&Value> = a
            .get("nodes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .collect();
        if replace {
            let keep: Vec<(&str, &str)> = plan_nodes
                .iter()
                .filter_map(|n| Some((n["name"].as_str()?, n["type"].as_str()?)))
                .collect();
            let doomed: Vec<String> = self
                .view(ws)
                .nodes()
                .filter(|n| !keep.contains(&(n.name.as_str(), n.type_id.as_str())))
                .map(|n| n.name.clone())
                .collect();
            for name in doomed {
                if let Err(e) = self.run(ws, "delete_node", &args(json!({"node": name}))) {
                    errors.push(format!("node `{name}`: {e}"));
                }
            }
        }
        for n in a
            .get("nodes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(t), Some(name)) = (n["type"].as_str(), n["name"].as_str()) else {
                errors.push(format!("node {n}: needs `type` and `name`"));
                continue;
            };
            let existing = self.view(ws).node_by_name(name).map(|x| x.type_id.clone());
            match existing {
                Some(e) if e == t => {}
                Some(e) => {
                    errors.push(format!("node `{name}` exists as `{e}`; use another name"));
                    continue;
                }
                None => {
                    if let Err(e) =
                        self.run(ws, "create_node", &args(json!({"type": t, "name": name})))
                    {
                        errors.push(format!("node `{name}`: {e}"));
                        continue;
                    }
                }
            }
            made.push(name.to_owned());
            // (name, takes text). A text value for anything else is an
            // expression; on a vector or colour one number drives every
            // component (A66).
            let kinds: Vec<(String, bool)> = self.reg(ws).get(t).map_or(Vec::new(), |op| {
                op.params
                    .iter()
                    .map(|p| {
                        let text = matches!(
                            p.kind,
                            ParamKind::String | ParamKind::Menu { .. } | ParamKind::Path
                        );
                        (p.name.clone(), text)
                    })
                    .collect()
            });
            for (p, v) in n["params"].as_object().into_iter().flatten() {
                let text = kinds.iter().find(|k| &k.0 == p).is_some_and(|k| k.1);
                let expression = v
                    .as_str()
                    .filter(|e| !text && serde_json::from_str::<Value>(e.trim()).is_err());
                // A bare word ("noise1", "on") for a number is a mistake, not
                // an expression worth evaluating.
                if let Some(word) = expression.filter(|e| {
                    let e = e.trim();
                    !matches!(e, "time" | "frame")
                        && e.chars()
                            .next()
                            .is_some_and(|c| c.is_alphabetic() || c == '_')
                        && e.chars().all(|c| c.is_alphanumeric() || c == '_')
                }) {
                    errors.push(format!(
                        "{name}.{p}: `{word}` is not a value for this parameter; give a number, true/false, or an expression such as `0.5 + 0.5 * sin(time)`"
                    ));
                    continue;
                }
                let call = match expression {
                    Some(e) => json!({"node": name, "param": p, "expression": e}),
                    None => json!({"node": name, "param": p, "value": v}),
                };
                if let Err(e) = self.run(ws, "set_param", &args(call)) {
                    errors.push(format!("{name}.{p}: {e}"));
                }
            }
        }
        if replace {
            self.drop_unplanned_inputs(ws, a, &mut errors);
        }
        let mut wired = 0;
        for w in a
            .get("wires")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            // A SIG node wired to a parameter (not an input) of the
            // destination binds that parameter to its channel.
            let view = self.view(ws);
            let node_of = |k: &str| w[k].as_str().and_then(|n| view.node_by_name(n));
            let input = w["input"].as_str().unwrap_or_default();
            let binds = match (node_of("from"), node_of("to")) {
                (Some(src), Some(dst)) => {
                    let reg = self.reg(ws);
                    let src_sig = reg.get(&src.type_id).is_some_and(|op| {
                        op.outputs
                            .iter()
                            .any(|o| o.wire == lsr_core::registry::WireType::Sig)
                    });
                    let dst_op = reg.get(&dst.type_id);
                    src_sig
                        && dst_op.is_some_and(|op| {
                            !op.inputs.iter().any(|i| i.name == input)
                                && op.params.iter().any(|p| p.name == input)
                        })
                }
                _ => false,
            };
            let result = if binds {
                let output = w["output"].as_str().unwrap_or("out");
                let channel = if output == "out" { "" } else { output };
                self.run(
                    ws,
                    "set_param",
                    &args(json!({"node": w["to"], "param": input, "bind": {"node": w["from"], "channel": channel}})),
                )
            } else {
                let call = json!({
                    "from": w["from"], "to": w["to"], "input": w["input"],
                    "output": w.get("output").cloned().unwrap_or(json!("out")),
                });
                self.run(ws, "connect", &args(call))
            };
            match result {
                Ok(_) => wired += 1,
                Err(e) => errors.push(format!(
                    "wire {}.{} → {}.{}: {e}",
                    w["from"].as_str().unwrap_or("?"),
                    w["output"].as_str().unwrap_or("out"),
                    w["to"].as_str().unwrap_or("?"),
                    w["input"].as_str().unwrap_or("?")
                )),
            }
        }
        let next = if errors.is_empty() {
            "call accept_changes"
        } else {
            "fix these errors (call build_network again with the same names), then call accept_changes"
        };
        Ok(Output::Json(json!({
            "nodes": made, "wires": wired, "errors": errors, "staged": true, "next": next,
        })))
    }
}

impl Agent {
    /// `build_network` with `replace`: removes the wires into a planned
    /// node, and the channel bindings on its parameters, that the plan does
    /// not list (`to` + `input`, a binding being a wire to a parameter name).
    fn drop_unplanned_inputs(
        &mut self,
        ws: &mut dyn Workspace,
        a: &Map<String, Value>,
        errors: &mut Vec<String>,
    ) {
        let planned: Vec<(&str, &str)> = a
            .get("wires")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|w| Some((w["to"].as_str()?, w["input"].as_str()?)))
            .collect();
        let names: Vec<&str> = a
            .get("nodes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|n| n["name"].as_str())
            .collect();
        for name in names {
            let view = self.view(ws);
            let Some(node) = view.node_by_name(name) else {
                continue;
            };
            let id = node.id;
            let stale_wires: Vec<String> = view
                .inputs_of(id)
                .map(|(input, _)| input.to_owned())
                .filter(|input| !planned.contains(&(name, input.as_str())))
                .collect();
            let stale_binds: Vec<(String, Param)> = node
                .params
                .iter()
                .filter(|(k, p)| p.bind.is_some() && !planned.contains(&(name, k.as_str())))
                .map(|(k, p)| {
                    let mut unbound = p.clone();
                    unbound.bind = None;
                    (k.clone(), unbound)
                })
                .collect();
            for input in stale_wires {
                if let Err(e) = self.run(
                    ws,
                    "disconnect",
                    &json!({"to": name, "input": input})
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                ) {
                    errors.push(format!("unwire {name}.{input}: {e}"));
                }
            }
            for (param, value) in stale_binds {
                let net = self.view(ws).clone();
                let edit = Edit::SetParam {
                    node: id,
                    param: param.clone(),
                    value: Some(value),
                };
                if let Err(e) = self.stage(ws, net, vec![edit], format!("unbind {name}.{param}")) {
                    errors.push(format!("unbind {name}.{param}: {e}"));
                }
            }
        }
    }
}

/// Finds a node by name, or by id written `n12` / `12`.
fn find(net: &Network, r: &str) -> Result<NodeId, String> {
    if let Some(n) = net.node_by_name(r) {
        return Ok(n.id);
    }
    let digits = r.strip_prefix('n').unwrap_or(r);
    if let Ok(i) = digits.parse::<u64>()
        && net.node(NodeId(i)).is_some()
    {
        return Ok(NodeId(i));
    }
    let names: Vec<&str> = net.nodes().map(|n| n.name.as_str()).collect();
    let hint = if r.contains('.') {
        " (that is an operator type, not a node: create a node of that type with build_network or create_node, then wire it by the node's name)"
    } else {
        ""
    };
    Err(if names.is_empty() {
        format!("no node named `{r}`: the network is empty; create it first{hint}")
    } else if !hint.is_empty() {
        format!("no node named `{r}`{hint}; nodes are: {}", names.join(", "))
    } else {
        format!("no node named `{r}`; nodes are: {}", names.join(", "))
    })
}

/// The error for an operator type that does not exist, with the types that
/// share its last part (`ai.noise` → `img.noise`) so a model can correct
/// itself.
fn unknown_type(registry: &Registry, t: &str) -> String {
    let tail = t
        .rsplit(['.', '_'])
        .next()
        .unwrap_or(t)
        .to_ascii_lowercase();
    let near: Vec<&str> = registry
        .iter()
        .map(|o| o.type_id.as_str())
        .filter(|id| !tail.is_empty() && id.to_ascii_lowercase().contains(&tail))
        .take(8)
        .collect();
    if near.is_empty() {
        format!("no operator type `{t}`; see list_ops")
    } else {
        format!(
            "no operator type `{t}`; did you mean {}?",
            near.iter()
                .map(|n| format!("`{n}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

fn family_name(f: OpFamily) -> &'static str {
    f.prefix()
}

fn describe(p: &Param) -> String {
    match (&p.expr, &p.bind) {
        (Some(e), _) => format!("`{e}`"),
        (_, Some(b)) => format!("bound to {}['{}']", b.node, b.channel),
        _ => p.value.to_string(),
    }
}

/// An operator's schema for a model.
pub fn schema_json(op: &OperatorSchema) -> Value {
    let params: Vec<Value> = op
        .params
        .iter()
        .map(|p| {
            let mut v = serde_json::to_value(p).unwrap_or(Value::Null);
            if let Some(o) = v.as_object_mut() {
                o.retain(|k, _| {
                    matches!(
                        k.as_str(),
                        "name" | "kind" | "default" | "help" | "multiline"
                    )
                });
            }
            v
        })
        .collect();
    let sockets = |s: &[lsr_core::registry::SocketSchema]| -> Vec<Value> {
        s.iter()
            .map(|s| json!({"name": s.name, "wire": format!("{:?}", s.wire).to_uppercase(), "optional": s.optional}))
            .collect()
    };
    json!({
        "type": op.type_id,
        "label": op.label,
        "summary": op.summary,
        "params": params,
        "inputs": sockets(&op.inputs),
        "outputs": sockets(&op.outputs),
        "capabilities": op.capabilities.iter().map(|c| c.flag.to_string()).collect::<Vec<_>>(),
        "cook_budget_us": op.cook_budget_us,
    })
}

fn network_json(net: &Network, ws: &dyn Workspace, errors: &[(NodeId, String)]) -> Value {
    let nodes: Vec<Value> = net
        .nodes()
        .map(|n| {
            let params: Map<String, Value> = n
                .params
                .iter()
                .map(|(k, p)| (k.clone(), json!(describe(p))))
                .collect();
            let inputs: Map<String, Value> = net
                .inputs_of(n.id)
                .map(|(i, src)| {
                    let from = net.node(src.node).map_or("?".to_owned(), |s| s.name.clone());
                    (i.to_owned(), json!(format!("{from}.{}", src.socket)))
                })
                .collect();
            let mut v = json!({"name": n.name, "id": n.id.to_string(), "type": n.type_id, "params": params, "inputs": inputs});
            if let Some((_, e)) = errors.iter().find(|(id, _)| *id == n.id) {
                v["error"] = json!(e);
            }
            if let Some(s) = ws.status(n.id) {
                v["status"] = json!(s);
            }
            if let Some(op) = ws.registry().get(&n.type_id) {
                let held: Vec<(&str, NodeId, &str)> = op
                    .params
                    .iter()
                    .map(|p| (p.name.as_str(), n.id, p.name.as_str()))
                    .collect();
                put_live(&mut v, ws, &held);
            }
            v
        })
        .collect();
    json!({"nodes": nodes})
}

/// Gives `item` a `live` object with the values held over stored ones
/// right now ([`Workspace::live`]): `fields` are the name in the list,
/// the node and the parameter. Nothing is added where nothing is held.
fn put_live(item: &mut Value, ws: &dyn Workspace, fields: &[(&str, NodeId, &str)]) {
    let live: Map<String, Value> = fields
        .iter()
        .filter_map(|(name, node, param)| Some(((*name).to_owned(), ws.live(*node, param)?)))
        .collect();
    if !live.is_empty() {
        item["live"] = Value::Object(live);
    }
}

fn errors_json(ws: &dyn Workspace, errors: &[(NodeId, String)]) -> Value {
    let net = ws.network();
    json!(
        errors
            .iter()
            .map(|(id, e)| json!({"node": net.node(*id).map_or(id.to_string(), |n| n.name.clone()), "error": e}))
            .collect::<Vec<_>>()
    )
}

fn stage_json(ws: &dyn Workspace) -> Value {
    let mut stage = lsr_stage::Stage::read(ws.network(), ws.registry());
    // A launch is a live value of the layer's target (A80).
    stage.follow_live(|layer| {
        ws.live(layer, "target")
            .as_ref()
            .and_then(lsr_stage::target_of)
    });
    let decks: Vec<Value> = stage
        .decks
        .iter()
        .map(|d| {
            let layers: Vec<Value> = d
                .layers
                .iter()
                .map(|l| {
                    let clips: Vec<Value> = l
                        .clips
                        .iter()
                        .map(|c| json!({"slot": c.slot, "clip": c.label, "mode": c.mode.name()}))
                        .collect();
                    // What plays, as the layer's cook reports it; where no
                    // cook does, the live target, else the stored one.
                    let playing = ws
                        .status(l.node)
                        .as_deref()
                        .and_then(lsr_stage::LayerStatus::parse)
                        .map_or(l.target, |s| s.playing);
                    let mut layer = json!({
                        "layer": l.name, "playing": playing, "level": l.level, "clips": clips,
                    });
                    if let Some(g) = l.group.and_then(|g| d.groups.get(g)) {
                        layer["group"] = json!(g.name);
                    }
                    let level = lsr_stage::LEVELS[l.mixer_input];
                    put_live(&mut layer, ws, &[("level", l.mixer, level)]);
                    layer
                })
                .collect();
            let groups: Vec<Value> = d
                .groups
                .iter()
                .map(|g| {
                    let mut group = json!({"mixer": g.name, "level": g.level});
                    put_live(&mut group, ws, &[("level", g.mixer, "master")]);
                    group
                })
                .collect();
            let mut deck = json!({
                "mixer": d.name, "crossfader": d.crossfader, "master": d.master, "layers": layers,
            });
            if !groups.is_empty() {
                deck["groups"] = json!(groups);
            }
            let faders = [
                ("crossfader", d.mixer, "crossfader"),
                ("master", d.mixer, "master"),
            ];
            put_live(&mut deck, ws, &faders);
            deck
        })
        .collect();
    json!({"decks": decks})
}

/// The Panel and its widgets (`lsr-ops-cmp`, which this crate does not
/// build on: `tests/stage_tools.rs` holds these names against it).
pub const PANEL: &str = "cmp.panel";
pub const PANEL_INPUTS: usize = 64;
pub const WIDGET_BUTTON: &str = "cmp.button";
pub const WIDGET_SLIDER: &str = "cmp.slider";
pub const WIDGET_XY: &str = "cmp.xy";
pub const WIDGET_FIELD: &str = "cmp.field";
pub const WIDGET_LIST: &str = "cmp.list";
pub const WIDGETS: [&str; 5] = [
    WIDGET_BUTTON,
    WIDGET_SLIDER,
    WIDGET_XY,
    WIDGET_FIELD,
    WIDGET_LIST,
];
pub const WIDGET_VALUE: &str = "value";

/// Whether `node.param` follows a channel or an expression.
fn driven(net: &Network, node: NodeId, param: &str) -> bool {
    net.node(node)
        .and_then(|n| n.params.get(param))
        .is_some_and(|p| p.bind.is_some() || p.expr.is_some())
}

/// A tool that plays the show sets a constant, which would take a binding
/// or an expression off the parameter: an edit of the graph, not a move.
/// So a parameter that follows something is refused.
fn refuse_driven(net: &Network, node: NodeId, param: &str) -> Result<(), String> {
    if !driven(net, node, param) {
        return Ok(());
    }
    let name = net.node(node).map_or("", |n| n.name.as_str());
    Err(format!(
        "{name}.{param} follows a channel or an expression: nothing can set it"
    ))
}

/// A List's items: the lines of its `items` with something in them.
fn list_items(net: &Network, reg: &Registry, node: NodeId) -> Vec<String> {
    net.param_value(reg, node, "items")
        .and_then(Value::as_str)
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A Slider's ends, lowest first.
fn slider_ends(net: &Network, reg: &Registry, node: NodeId) -> (f64, f64) {
    let end = |name: &str| {
        net.param_value(reg, node, name)
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    let (a, b) = (end("min"), end("max"));
    if a <= b { (a, b) } else { (b, a) }
}

/// What `value` sets the widget `node` to, of the type its `value` takes.
fn widget_value(
    net: &Network,
    reg: &Registry,
    node: &Node,
    value: &Value,
) -> Result<Value, String> {
    let name = &node.name;
    if driven(net, node.id, WIDGET_VALUE) {
        return Err(format!(
            "`{name}` follows a channel or an expression: nothing can set it"
        ));
    }
    match node.type_id.as_str() {
        WIDGET_BUTTON => match value {
            Value::Bool(b) => Ok(json!(b)),
            v => Err(format!("a Button takes true or false, not {v}")),
        },
        WIDGET_SLIDER => {
            let v = value
                .as_f64()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("a Slider takes a number, not {value}"))?;
            let (lo, hi) = slider_ends(net, reg, node.id);
            Ok(json!(v.clamp(lo, hi)))
        }
        WIDGET_XY => {
            let part = |i: usize| {
                value
                    .get(i)
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
            };
            match (part(0), part(1), value.as_array().map(Vec::len)) {
                (Some(x), Some(y), Some(2)) => Ok(json!([x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)])),
                _ => Err(format!("an XY Pad takes [x, y], not {value}")),
            }
        }
        WIDGET_FIELD => match value {
            Value::String(s) => Ok(json!(s)),
            Value::Number(n) => Ok(json!(n.to_string())),
            v => Err(format!("a Field takes text, not {v}")),
        },
        WIDGET_LIST => {
            let items = list_items(net, reg, node.id);
            let at = match value {
                Value::String(s) => items.iter().position(|i| i == s),
                v => v
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .filter(|i| *i < items.len()),
            };
            at.map(|i| json!(i)).ok_or_else(|| {
                format!(
                    "`{name}` has the items {items:?}: pass one of them, or its index from 0, not {value}"
                )
            })
        }
        _ => Err(format!(
            "`{name}` is not a Panel widget (a Button, Slider, XY Pad, Field or List)"
        )),
    }
}

/// One thing wired into a Panel. `depth` ends a loop of Panels.
fn panel_item(ws: &dyn Workspace, node: &Node, depth: usize) -> Value {
    let (net, reg) = (ws.network(), ws.registry());
    let text = |name: &str| {
        net.param_value(reg, node.id, name)
            .and_then(Value::as_str)
            .unwrap_or("")
    };
    let value = || net.param_value(reg, node.id, WIDGET_VALUE).cloned();
    let label = || match text("label") {
        "" => node.name.as_str(),
        l => l,
    };
    let mut item = match node.type_id.as_str() {
        PANEL => {
            let mut group = json!({"panel": node.name, "kind": "group", "title": text("title")});
            if depth > 0 {
                group["items"] = json!(panel_items(ws, node, depth - 1));
            }
            return group;
        }
        WIDGET_BUTTON => json!({"kind": "button", "mode": text("mode"), "value": value()}),
        WIDGET_SLIDER => {
            let (lo, hi) = slider_ends(net, reg, node.id);
            json!({"kind": "slider", "min": lo, "max": hi, "value": value()})
        }
        WIDGET_XY => json!({"kind": "xy", "value": value()}),
        WIDGET_FIELD => json!({"kind": "field", "value": value()}),
        WIDGET_LIST => {
            json!({"kind": "list", "items": list_items(net, reg, node.id), "value": value()})
        }
        _ => return json!({"node": node.name, "kind": "readout"}),
    };
    item["widget"] = json!(node.name);
    item["label"] = json!(label());
    if driven(net, node.id, WIDGET_VALUE) {
        // Its stored value is not what it shows, and it cannot be set.
        item["driven"] = json!(true);
    }
    put_live(&mut item, ws, &[("value", node.id, WIDGET_VALUE)]);
    item
}

/// What is wired into `panel`, in input order.
fn panel_items(ws: &dyn Workspace, panel: &Node, depth: usize) -> Vec<Value> {
    let net = ws.network();
    (1..=PANEL_INPUTS)
        .filter_map(|i| {
            let input = format!("in{i}");
            let (_, from) = net.inputs_of(panel.id).find(|(name, _)| *name == input)?;
            Some(panel_item(ws, net.node(from.node)?, depth))
        })
        .collect()
}

/// Every Panel of the project, by node ID.
fn panels_json(ws: &dyn Workspace) -> Value {
    let (net, reg) = (ws.network(), ws.registry());
    let panels: Vec<Value> = net
        .nodes()
        .filter(|n| n.type_id == PANEL)
        .map(|n| {
            let get = |name: &str| net.param_value(reg, n.id, name).cloned();
            json!({
                "panel": n.name,
                "title": get("title"),
                "layout": get("layout"),
                "perform": get("perform"),
                "items": panel_items(ws, n, 4),
            })
        })
        .collect();
    json!({"panels": panels})
}

/// A short text form of a tool's output (for logs and plain transports).
pub fn output_text(o: &Output) -> String {
    match o {
        Output::Json(v) => serde_json::to_string_pretty(v).unwrap_or_default(),
        Output::Png(p, what) => {
            let mut s = String::new();
            let _ = write!(s, "[{what}: PNG, {} bytes]", p.len());
            s
        }
        Output::Error(e) => format!("error: {e}"),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A temporary kernel file is where its path says only while no folder
    /// of that path is a link.
    #[test]
    fn a_file_reached_through_a_link_has_moved() {
        let base = std::env::temp_dir().join(format!("lsr-kernel-moved-{}", std::process::id()));
        let base = lsr_core::writes::resolve(&base).unwrap();
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("real")).unwrap();
        std::fs::write(base.join("real/.a.tmp"), "").unwrap();
        assert!(!moved_since_checked(&base.join("real/.a.tmp")));

        std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
        assert!(moved_since_checked(&base.join("link/.a.tmp")));
        std::fs::remove_dir_all(&base).unwrap();
    }
}
