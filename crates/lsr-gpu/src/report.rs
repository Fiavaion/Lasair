//! What an editor shows of the engine's last cook (PRD A78).
//!
//! The app runs the engine away from its editor, so panels do not read the
//! engine: after each cook the engine copies what they show into a
//! [`Report`] ([`Engine::report`](crate::engine::Engine::report)) and the
//! editor reads that. A report is refilled in place, so a steady show
//! allocates nothing for it (rule 2).
//!
//! It carries values, not textures: per node the error, status line and
//! cook timing; every SIG node's channels and DAT node's value; the value
//! of every expression; and the live values. With those and its own copy
//! of the network an editor works out any parameter as the node read it
//! ([`Report::params`]), so nothing has to be asked for in advance.

use std::collections::HashMap;

use lsr_core::cook::CookStat;
use lsr_core::dat::Dat;
use lsr_core::expr::ExprValue;
use lsr_core::graph::{Network, NodeId};
use lsr_core::registry::Registry;

use crate::engine::{Channels, EngineConfig, LiveValues, Params};
use crate::expr::{ExprSnapshot, ExprValues as _};

/// See the module docs.
#[derive(Debug, Default)]
pub struct Report {
    /// The frame cooked last ([`Engine::frame`](crate::engine::Engine::frame)).
    pub frame: u64,
    pub config: EngineConfig,
    /// The engine revision the node lists were last pruned at.
    pub(crate) revision: Option<u64>,
    /// Per node: whether it has an error now, and the text (kept to reuse).
    pub(crate) errors: HashMap<NodeId, (bool, String)>,
    pub(crate) status: HashMap<NodeId, (bool, String)>,
    pub(crate) stats: HashMap<NodeId, CookStat>,
    pub(crate) sig: HashMap<NodeId, Channels>,
    pub(crate) dat: HashMap<NodeId, Dat>,
    pub(crate) exprs: ExprSnapshot,
    pub(crate) live: LiveValues,
}

fn text(map: &HashMap<NodeId, (bool, String)>, node: NodeId) -> Option<&str> {
    map.get(&node)
        .filter(|(set, _)| *set)
        .map(|(_, text)| text.as_str())
}

impl Report {
    /// The node's cook error, if it has one.
    pub fn error(&self, node: NodeId) -> Option<&str> {
        text(&self.errors, node)
    }

    /// The status line of the node's operator, if it reports one.
    pub fn status(&self, node: NodeId) -> Option<&str> {
        text(&self.status, node)
    }

    pub fn stat(&self, node: NodeId) -> Option<&CookStat> {
        self.stats.get(&node)
    }

    /// A SIG node's channels.
    pub fn channels(&self, node: NodeId) -> Option<&Channels> {
        self.sig.get(&node)
    }

    /// A DAT node's value.
    pub fn dat(&self, node: NodeId) -> Option<&Dat> {
        self.dat.get(&node)
    }

    /// What the expression of `node`'s `param` gave.
    pub fn expression_value(&self, node: NodeId, param: &str) -> Option<ExprValue> {
        self.exprs.value(node, param)
    }

    /// The live values at the cook.
    pub fn live_values(&self) -> &LiveValues {
        &self.live
    }

    /// The parameters of `node` in `net` as the engine read them at the
    /// cook: bindings, expressions and (when `with_live`) live values from
    /// this report over the values stored in `net`.
    pub fn params<'a>(
        &'a self,
        net: &'a Network,
        registry: &'a Registry,
        node: NodeId,
        with_live: bool,
    ) -> Params<'a> {
        let params = Params::new(net, registry, &self.sig, node).with_exprs(&self.exprs);
        if with_live {
            params.with_live(&self.live)
        } else {
            params
        }
    }
}
