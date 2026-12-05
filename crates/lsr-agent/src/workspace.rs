//! What the agent works on: a network, its registry and an engine to cook
//! it. The app (over its live engine) and `lasair serve` (headless)
//! implement it; tests use a network-only fake.

use std::path::Path;

use lsr_core::Registry;
use lsr_core::graph::{Edit, Network, NodeId};
use lsr_core::pack::{PackDef, PackSet};
use serde_json::Value;

/// Live values, copied from a show: node, parameter, value.
pub type LiveCopy = Vec<(NodeId, String, Value)>;

pub trait Workspace {
    fn network(&self) -> &Network;
    fn registry(&self) -> &Registry;
    /// Applies `edits` as one undo step.
    fn apply(&mut self, label: &str, edits: Vec<Edit>) -> Result<(), String>;
    /// Adds the new Packs `packs` to the project (registering their
    /// operator types) and applies `edits`, together as one undo step; if
    /// anything fails, nothing changes.
    fn apply_with_packs(
        &mut self,
        _label: &str,
        _packs: Vec<PackDef>,
        _edits: Vec<Edit>,
    ) -> Result<(), String> {
        Err("this workspace cannot add Packs".into())
    }
    /// The beat position of the show's clock (`lsr_stage::beat_position`
    /// beats), when the workspace has one. In-show cues are timed by it.
    fn beat(&self) -> Option<f64> {
        None
    }
    /// Cooks the network once and returns every node error.
    fn cook_errors(&mut self) -> Vec<(NodeId, String)>;
    /// The value held on `node.param` over the stored one right now: by a
    /// mapped controller, the timeline, a Stage launch or a hand in a
    /// Panel. `None` where nothing holds one, and in a workspace whose
    /// show has no such values.
    fn live(&self, _node: NodeId, _param: &str) -> Option<Value> {
        None
    }
    /// The value the timeline has on `node.param` now (a track, a live
    /// cue action), if it has one: the one holder a cue does not take a
    /// parameter from ([`Self::take`]). It may differ from [`Self::live`]
    /// where a controller has set a value over the timeline's.
    fn track(&self, _node: NodeId, _param: &str) -> Option<Value> {
        None
    }
    /// Takes `node.param` from what holds a value over its stored one (a
    /// mapped controller, a Stage launch, a hand in a Panel), so the
    /// stored value plays; the controller has it again with its next
    /// move. A parameter the timeline has a value on stays the
    /// timeline's, and that value plays ([`Self::track`]). Does nothing in a workspace whose show has no such
    /// values. A cue calls it after setting the stored value (PRD A107);
    /// so do `set_param` under Show Lock and an accepted change, for each
    /// parameter whose stored value it changed (PRD A109).
    fn take(&mut self, _node: NodeId, _param: &str) {}
    /// The node's status line, if it has one.
    fn status(&self, _node: NodeId) -> Option<String> {
        None
    }
    /// A PNG of `node`'s image, at most `max` pixels on its long side.
    fn screenshot(&mut self, _node: NodeId, _max: u32) -> Result<Vec<u8>, String> {
        Err("this workspace cannot render images".into())
    }
    /// Cooks `frames` frames and returns each node's mean cook time (ms).
    fn bench(&mut self, _frames: u32) -> Result<Vec<(NodeId, f64)>, String> {
        Err("this workspace cannot benchmark".into())
    }
    /// The project folder, when there is one (kernel files are written there).
    fn project_dir(&self) -> Option<&Path> {
        None
    }
    /// Whether accepted changes may write files into the project folder
    /// (kernels). `false` where changes stay in memory (`serve --no-save`).
    fn can_write_files(&self) -> bool {
        true
    }
    /// Called after accepted kernel files were written into the project:
    /// register the project's operators again.
    fn files_changed(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// The project's Pack named `name`, so a Pack instance's parameters can
    /// be resolved to the inner ones they set.
    fn pack(&self, _name: &str) -> Option<&PackDef> {
        None
    }
}

/// A workspace with no engine: a network and a registry. Edits apply;
/// cooking reports nothing. For tests and dry runs.
#[derive(Debug, Clone)]
pub struct NetworkWorkspace {
    pub network: Network,
    /// Operators, including one per Pack in `packs`.
    pub registry: Registry,
    pub packs: PackSet,
    /// Applied batches, by label (one entry per undo step).
    pub history: Vec<String>,
    /// The live values of the show the network was copied from, as of
    /// the copy.
    pub live: LiveCopy,
    /// The values the timeline has on parameters ([`Workspace::track`]).
    pub tracks: LiveCopy,
}

impl NetworkWorkspace {
    pub fn new(registry: Registry) -> Self {
        Self {
            network: Network::default(),
            registry,
            packs: PackSet::default(),
            history: Vec::new(),
            live: Vec::new(),
            tracks: Vec::new(),
        }
    }
}

impl Workspace for NetworkWorkspace {
    fn pack(&self, name: &str) -> Option<&PackDef> {
        self.packs.get(name)
    }
    fn network(&self) -> &Network {
        &self.network
    }

    fn registry(&self) -> &Registry {
        &self.registry
    }

    fn live(&self, node: NodeId, param: &str) -> Option<Value> {
        self.live
            .iter()
            .find(|(n, p, _)| *n == node && p == param)
            .map(|(_, _, v)| v.clone())
    }

    fn track(&self, node: NodeId, param: &str) -> Option<Value> {
        self.tracks
            .iter()
            .find(|(n, p, _)| *n == node && p == param)
            .map(|(_, _, v)| v.clone())
    }

    fn take(&mut self, node: NodeId, param: &str) {
        self.live.retain(|(n, p, _)| !(*n == node && p == param));
        if let Some(v) = self.track(node, param) {
            self.live.push((node, param.to_owned(), v));
        }
    }

    fn apply(&mut self, label: &str, edits: Vec<Edit>) -> Result<(), String> {
        let mut next = self.network.clone();
        for e in edits {
            next.apply(&self.registry, e).map_err(|e| e.to_string())?;
        }
        self.network = next;
        self.history.push(label.to_owned());
        Ok(())
    }

    fn apply_with_packs(
        &mut self,
        label: &str,
        packs: Vec<PackDef>,
        edits: Vec<Edit>,
    ) -> Result<(), String> {
        let mut registry = self.registry.clone();
        let mut set = self.packs.clone();
        for def in packs {
            if set.get(&def.name).is_some() {
                return Err(format!("a Pack named `{}` exists", def.name));
            }
            let schema = def.schema(&registry).map_err(|e| e.to_string())?;
            registry.register(schema).map_err(|e| e.to_string())?;
            set.insert(def);
        }
        let mut next = self.network.clone();
        for e in edits {
            next.apply(&registry, e).map_err(|e| e.to_string())?;
        }
        self.network = next;
        self.registry = registry;
        self.packs = set;
        self.history.push(label.to_owned());
        Ok(())
    }

    fn cook_errors(&mut self) -> Vec<(NodeId, String)> {
        Vec::new()
    }
}
