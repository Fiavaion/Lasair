//! Mappings and timelines for the network that cooks.
//!
//! A project's files name nodes of the network as written, where a Pack
//! instance is one node and its promoted parameters are its parameters.
//! What cooks is the flat network ([`lsr_core::pack::Flat`]), in which an
//! instance has no node: a promoted parameter's value is on every inner
//! parameter it drives. These give the copy of a document that names those
//! inner parameters, for whatever runs it on the flat network (the app's
//! show, `lasair render`). The files and the editor keep the document as
//! written.
//!
//! A mapping, track or cue action on anything else is left as it is.

use lsr_core::graph::{Network, NodeId};
use lsr_core::pack::{Flat, rewrite_refs};

use crate::Mappings;
use crate::timeline::{CueAction, TimelineDoc, Track};

/// The flat parameters behind `param` of `node`, when `node` is a Pack
/// instance that promotes it.
fn inner<'a>(flat: &'a Flat, node: NodeId, param: &str) -> Option<&'a [(NodeId, String)]> {
    let targets = flat.targets(node, param);
    (!targets.is_empty()).then_some(targets)
}

/// `maps` with each mapping on a promoted parameter replaced by one for
/// every inner parameter it drives (same ID, control and range).
pub fn mappings(maps: &Mappings, flat: &Flat) -> Mappings {
    let mut out = Mappings {
        mappings: Vec::with_capacity(maps.mappings.len()),
        next_id: maps.next_id,
        osc: maps.osc.clone(),
        pad_grid: maps.pad_grid.clone(),
    };
    for m in &maps.mappings {
        match inner(flat, m.target.node, &m.target.param) {
            None => out.mappings.push(m.clone()),
            Some(targets) => out.mappings.extend(targets.iter().map(|(node, param)| {
                let mut copy = m.clone();
                copy.target.node = *node;
                copy.target.param.clone_from(param);
                copy
            })),
        }
    }
    out
}

/// Why `param` of `node` cannot be driven, when `node` is a Pack instance
/// of `net` that does not promote it (in the wording of the timeline
/// player's own problems).
fn not_promoted(net: &Network, flat: &Flat, node: NodeId, param: &str) -> Option<String> {
    if flat.network.node(node).is_some() {
        return None;
    }
    let n = net.node(node)?;
    Some(format!(
        "{} (a Pack) has no promoted parameter `{param}`",
        n.name
    ))
}

/// `doc` for the flat network of `net` (the network as written):
///
/// - a track on a promoted parameter becomes one track for every inner
///   parameter it drives;
/// - a cue's set and live actions likewise; a launch on an instance that
///   promotes a layer's `target` (under any name) launches on that layer;
/// - `op('name')` in a cue's condition, where `name` is an instance, reads
///   the node inside it behind its first SIG output, as a binding does;
/// - a timecode node that is an instance likewise.
///
/// A track or action on a parameter an instance does not promote is left
/// out and said in `problems`.
pub fn timeline(
    doc: &TimelineDoc,
    net: &Network,
    flat: &Flat,
    problems: &mut Vec<String>,
) -> TimelineDoc {
    let mut out = doc.clone();
    out.tracks.clear();
    for t in &doc.tracks {
        if let Some(targets) = inner(flat, t.node, &t.param) {
            out.tracks.extend(targets.iter().map(|(node, param)| Track {
                node: *node,
                param: param.clone(),
                component: t.component,
                keys: t.keys.clone(),
            }));
        } else if let Some(why) = not_promoted(net, flat, t.node, &t.param) {
            problems.push(format!("track node {} `{}`: {why}", t.node.0, t.param));
        } else {
            out.tracks.push(t.clone());
        }
    }
    for cue in &mut out.cues {
        let at = |what: &str| format!("cue {} \"{}\": {what}", cue.id, cue.name);
        let mut actions = Vec::with_capacity(cue.actions.len());
        for action in cue.actions.drain(..) {
            match action {
                CueAction::Set { node, param, value } => {
                    if let Some(targets) = inner(flat, node, &param) {
                        actions.extend(targets.iter().map(|(node, param)| CueAction::Set {
                            node: *node,
                            param: param.clone(),
                            value: value.clone(),
                        }));
                    } else if let Some(why) = not_promoted(net, flat, node, &param) {
                        problems.push(at(&format!("node {}: {why}", node.0)));
                    } else {
                        actions.push(CueAction::Set { node, param, value });
                    }
                }
                CueAction::Live { node, param, value } => {
                    if let Some(targets) = inner(flat, node, &param) {
                        actions.extend(targets.iter().map(|(node, param)| CueAction::Live {
                            node: *node,
                            param: param.clone(),
                            value: value.clone(),
                        }));
                    } else if let Some(why) = not_promoted(net, flat, node, &param) {
                        problems.push(at(&format!("node {}: {why}", node.0)));
                    } else {
                        actions.push(CueAction::Live { node, param, value });
                    }
                }
                CueAction::Launch { layers, slot } => {
                    let mut inside = Vec::with_capacity(layers.len());
                    for layer in layers {
                        // A launch sets a layer's `target`: on an instance,
                        // the inner `target` a promoted parameter drives,
                        // whatever the Pack calls it.
                        let before = inside.len();
                        inside.extend(
                            flat.promoted(layer)
                                .flat_map(|(_, targets)| targets)
                                .filter(|(_, param)| param == "target")
                                .map(|(node, _)| *node),
                        );
                        if inside.len() > before {
                            continue;
                        }
                        if flat.network.node(layer).is_none()
                            && let Some(n) = net.node(layer)
                        {
                            problems.push(at(&format!(
                                "node {}: {} (a Pack) promotes no layer's `target`",
                                layer.0, n.name
                            )));
                        } else {
                            inside.push(layer);
                        }
                    }
                    if !inside.is_empty() {
                        actions.push(CueAction::Launch {
                            layers: inside,
                            slot,
                        });
                    }
                }
            }
        }
        cue.actions = actions;
        if let Some(when) = &cue.when
            && let Some(renamed) = rewrite_refs(when, |name| {
                let id = net.node_by_name(name)?.id;
                if flat.network.node(id).is_some() {
                    return None;
                }
                let inside = flat.network.node(flat.followed(id)?)?;
                Some(inside.name.clone())
            })
        {
            cue.when = Some(renamed);
        }
    }
    if let Some(clock) = &mut out.clock
        && let Some(inside) = flat.followed(clock.node)
    {
        clock.node = inside;
    }
    out
}

#[cfg(test)]
#[path = "cooked_tests.rs"]
mod tests;
