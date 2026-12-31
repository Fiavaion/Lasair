//! The Panel's running half (PRD A78, A99): a widget moved in a Panel
//! sets the live value of its `value` here, in the show, on the engine's
//! own network. It is a live value as a Stage launch and a mapped fader
//! are (A54, A80): not an edit, no undo step, and Save stores it. The
//! Panel's drawing (`panel.rs`) sends [`PanelCommand`]s and reads back a
//! [`PanelReport`]; it keeps what belongs to the document (which edit of a
//! widget's stored value takes the widget back).
//!
//! Widgets are nodes of the project's own network, which keep their IDs in
//! the expanded one, so both sides name them alike. A widget inside a Pack
//! is not a Panel's.

use lsr_core::graph::NodeId;
use lsr_gpu::engine::Engine;
use lsr_ops_cmp::widgets::{VALUE, is_widget};
use serde_json::Value;

/// What a Panel asks for. A command for a node that is not a widget does
/// nothing.
#[derive(Debug, Clone, PartialEq)]
pub enum PanelCommand {
    /// The widget was moved, pressed, chosen from or typed into: what it
    /// is set to from now.
    Set { widget: NodeId, value: Value },
    /// The document's `value` of this widget was really edited: what the
    /// Panel set on it ends (if it is still what holds), so the edit shows.
    LetGo { widget: NodeId },
}

/// The running Panel as of the last frame.
#[derive(Debug, Default)]
pub struct PanelReport {
    /// The widgets whose live `value` is the one a Panel set: what Save
    /// stores. A widget another writer (the timeline, a mapping) has set
    /// since is that writer's.
    pub held: Vec<NodeId>,
}

/// See the module docs.
#[derive(Debug, Default)]
pub struct PanelRun {
    /// The live `value` set on each widget.
    set: Vec<(NodeId, Value)>,
    /// The engine revision `set` was last checked at.
    revision: u64,
}

impl PanelRun {
    /// Carries out `command`.
    pub fn run(&mut self, engine: &mut Engine, command: PanelCommand) {
        match command {
            PanelCommand::Set { widget, value } => {
                let known = engine
                    .network()
                    .node(widget)
                    .is_some_and(|n| is_widget(&n.type_id));
                if !known {
                    return;
                }
                engine.set_live(widget, VALUE, Some(&value));
                match self.set.iter_mut().find(|s| s.0 == widget) {
                    Some(s) => s.1 = value,
                    None => self.set.push((widget, value)),
                }
            }
            PanelCommand::LetGo { widget } => {
                if let Some(i) = self.set.iter().position(|s| s.0 == widget) {
                    let (_, value) = self.set.swap_remove(i);
                    engine.clear_live_if(widget, VALUE, &value);
                }
            }
        }
    }

    /// Another network was loaded: node IDs start again there, so nothing
    /// set on the old one's widgets applies.
    pub fn forget_network(&mut self) {
        self.set.clear();
    }

    /// The Panel's part of a frame: widgets that are gone are forgotten.
    /// Allocates nothing.
    pub fn frame(&mut self, engine: &Engine) {
        let revision = engine.revision();
        if revision != self.revision {
            self.revision = revision;
            self.set.retain(|s| engine.network().node(s.0).is_some());
        }
    }

    /// Refills `out` in place: nothing is allocated once the list has its
    /// capacity.
    pub fn report(&self, engine: &Engine, out: &mut PanelReport) {
        let live = engine.live_values();
        out.held.clear();
        out.held.extend(
            self.set
                .iter()
                .filter(|(widget, value)| live.get(*widget, VALUE) == Some(value))
                .map(|s| s.0),
        );
    }
}
