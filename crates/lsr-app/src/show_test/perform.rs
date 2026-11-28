//! Plays a show test's script (`lsr_format::show_test`) against the
//! running show, from the editor's side and by the editor's means: a
//! launch is the command the Stage tab sends, a `set` is the edit a
//! dragged slider commits, and an `osc` step is a real datagram to the
//! show's own OSC input, which the project's mappings turn into live
//! values. Nothing here reaches into the show.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};

use lsr_core::graph::{Edit, NodeId, Param};
use lsr_core::registry::ParamKind;
use lsr_format::Mappings;
use lsr_format::mappings::{Source, Target};
use lsr_format::show_test::{Action, ShowTestDoc};
use lsr_format::timeline::TimelineDoc;
use lsr_stage::Stage;
use serde_json::json;

use crate::session::Session;
use crate::stage_run::StageCommand;

/// Problems kept for the report; a script that fails every frame of an
/// hour must not fill memory with the same line.
const MAX_PROBLEMS: usize = 20;

/// How a `set` step's number is written to its parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Number {
    Float,
    Int,
    Toggle,
}

/// A step with its names looked up.
#[derive(Debug, Clone, PartialEq)]
enum Act {
    Stage(StageCommand),
    Set {
        node: NodeId,
        param: String,
        number: Number,
        value: f64,
        over: f64,
    },
    Osc {
        /// Index into [`Performer::addresses`].
        address: usize,
        value: f64,
        from: Option<f64>,
        over: f64,
    },
}

#[derive(Debug, Clone, PartialEq)]
struct Step {
    at: f64,
    act: Act,
    /// The step in words, for the report ("column 3").
    text: String,
    /// Index into [`Performer::done`].
    kind: usize,
}

/// An OSC address the script sends to.
#[derive(Debug, Clone, PartialEq)]
struct Address {
    address: String,
    /// What was sent there last.
    last: Option<f64>,
    /// The parameters the project's mappings move from it.
    targets: Vec<Target>,
}

/// A value on its way.
#[derive(Debug, Clone, PartialEq)]
struct Ramp {
    step: usize,
    start: f64,
    from: f64,
}

/// See the module docs.
#[derive(Debug)]
pub struct Performer {
    length: f64,
    steps: Vec<Step>,
    /// The next step of the pass, and the pass.
    next: usize,
    pass: u64,
    ramps: Vec<Ramp>,
    /// OSC addresses the script sends to.
    addresses: Vec<Address>,
    socket: Option<UdpSocket>,
    packet: Vec<u8>,
    /// Steps carried out, by kind.
    done: Vec<(&'static str, u64)>,
    /// When each step was carried out (seconds) and which.
    fired: Vec<(f64, u32)>,
    /// The longest a step waited for the editor's frame, in milliseconds.
    late_ms: f64,
    problems: Vec<String>,
}

/// One OSC message with a single float argument.
fn osc_message(packet: &mut Vec<u8>, address: &str, value: f32) {
    packet.clear();
    packet.extend_from_slice(address.as_bytes());
    // Strings end with a zero and are padded to four bytes.
    packet.resize(packet.len() / 4 * 4 + 4, 0);
    packet.extend_from_slice(b",f\0\0");
    packet.extend_from_slice(&value.to_be_bytes());
}

impl Performer {
    /// Looks up the script's layers, clips, nodes, parameters and OSC
    /// addresses in the project `e` has open; `maps` are its mappings and
    /// `timeline` its timeline. The first thing that is not there is the
    /// error, and so is a `set` on a parameter that something else
    /// writes: the step would count as done and move nothing.
    pub fn new(
        doc: &ShowTestDoc,
        e: &Session,
        maps: &Mappings,
        timeline: Option<&TimelineDoc>,
    ) -> Result<Self, String> {
        let stage = Stage::read(e.network(), e.registry());
        let deck = stage.deck();
        let layer = |name: &str, at: &str| {
            let deck = deck.ok_or_else(|| {
                format!("{at}: the project has no Stage deck (a Mixer with Layers wired in)")
            })?;
            deck.layers.iter().find(|l| l.name == name).ok_or_else(|| {
                let names: Vec<&str> = deck.layers.iter().map(|l| l.name.as_str()).collect();
                format!(
                    "{at}: the deck has no layer `{name}` (it has {})",
                    names.join(", ")
                )
            })
        };
        let clip = |name: &str, slot: usize, at: &str| {
            let l = layer(name, at)?;
            if l.clip(slot).is_none() {
                return Err(format!("{at}: layer `{name}` has no clip {slot}"));
            }
            Ok(l.node)
        };
        let mut addresses: Vec<Address> = Vec::new();
        let mut done: Vec<(&'static str, u64)> = Vec::new();
        let mut steps = Vec::with_capacity(doc.steps.len());
        for (i, s) in doc.steps.iter().enumerate() {
            let at = &format!("step at {} s ({})", s.at, s.action.kind());
            let (act, text) = match &s.action {
                Action::Column(c) => {
                    let columns = deck
                        .ok_or_else(|| format!("{at}: the project has no Stage deck"))?
                        .columns();
                    if *c >= columns {
                        return Err(format!(
                            "{at}: the deck has {columns} columns (0 to {})",
                            columns.saturating_sub(1)
                        ));
                    }
                    (Act::Stage(StageCommand::Column(*c)), format!("column {c}"))
                }
                Action::Press { layer: l, clip: c } => (
                    Act::Stage(StageCommand::Press {
                        layer: clip(l, *c, at)?,
                        slot: *c,
                    }),
                    format!("press {l} {c}"),
                ),
                Action::Release { layer: l, clip: c } => (
                    Act::Stage(StageCommand::Release {
                        layer: clip(l, *c, at)?,
                        slot: *c,
                    }),
                    format!("release {l} {c}"),
                ),
                Action::Stop { layer: l } => (
                    Act::Stage(StageCommand::Stop {
                        layer: layer(l, at)?.node,
                    }),
                    format!("stop {l}"),
                ),
                Action::StopAll => {
                    if deck.is_none() {
                        return Err(format!("{at}: the project has no Stage deck"));
                    }
                    (Act::Stage(StageCommand::StopAll), "stop all".to_owned())
                }
                Action::Set {
                    node,
                    param,
                    value,
                    over,
                } => {
                    let n = e
                        .network()
                        .nodes()
                        .find(|n| n.name == *node)
                        .ok_or_else(|| format!("{at}: the project has no node `{node}`"))?;
                    let kind = e
                        .registry()
                        .get(&n.type_id)
                        .and_then(|s| s.params.iter().find(|p| p.name == *param))
                        .map(|p| &p.kind)
                        .ok_or_else(|| format!("{at}: `{node}` has no parameter `{param}`"))?;
                    let driven = if n.type_id == lsr_stage::LAYER && param == "target" {
                        Some("is what a launch sets: use column, press or stop")
                    } else if n
                        .params
                        .get(param)
                        .is_some_and(|p| p.expr.is_some() || p.bind.is_some())
                    {
                        Some("follows an expression or a channel")
                    } else if maps
                        .mappings
                        .iter()
                        .any(|m| m.target.node == n.id && m.target.param == *param)
                    {
                        Some("is moved by a mapping: send to the mapping with an osc step")
                    } else if timeline.is_some_and(|t| {
                        t.tracks.iter().any(|t| t.node == n.id && t.param == *param)
                    }) {
                        Some("is keyed on the timeline")
                    } else {
                        None
                    };
                    if let Some(why) = driven {
                        return Err(format!(
                            "{at}: `{node}.{param}` {why}; a `set` would move nothing"
                        ));
                    }
                    let number = match kind {
                        ParamKind::Float { .. } => Number::Float,
                        ParamKind::Int { .. } => Number::Int,
                        ParamKind::Toggle => Number::Toggle,
                        _ => {
                            return Err(format!(
                                "{at}: `{node}.{param}` is not a number, a whole number or a toggle"
                            ));
                        }
                    };
                    (
                        Act::Set {
                            node: n.id,
                            param: param.clone(),
                            number,
                            value: *value,
                            over: *over,
                        },
                        format!("set {node}.{param}"),
                    )
                }
                Action::Osc {
                    address,
                    value,
                    from,
                    over,
                } => {
                    let targets: Vec<Target> = maps
                        .mappings
                        .iter()
                        .filter(
                            |m| matches!(&m.source, Source::Osc { address: a, .. } if a == address),
                        )
                        .map(|m| m.target.clone())
                        .collect();
                    if targets.is_empty() {
                        return Err(format!(
                            "{at}: no mapping of the project listens to `{address}`"
                        ));
                    }
                    let index = addresses
                        .iter()
                        .position(|a| a.address == *address)
                        .unwrap_or_else(|| {
                            addresses.push(Address {
                                address: address.clone(),
                                last: None,
                                targets,
                            });
                            addresses.len() - 1
                        });
                    (
                        Act::Osc {
                            address: index,
                            value: *value,
                            from: *from,
                            over: *over,
                        },
                        format!("osc {address}"),
                    )
                }
            };
            let name = s.action.kind();
            let kind = done
                .iter()
                .position(|(k, _)| *k == name)
                .unwrap_or_else(|| {
                    done.push((name, 0));
                    done.len() - 1
                });
            debug_assert!(i == steps.len());
            steps.push(Step {
                at: s.at,
                act,
                text,
                kind,
            });
        }
        let socket = if addresses.is_empty() {
            None
        } else {
            Some(
                UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                    .map_err(|e| format!("no socket to send OSC from: {e}"))?,
            )
        };
        Ok(Self {
            length: doc.length,
            steps,
            next: 0,
            pass: 0,
            ramps: Vec::new(),
            addresses,
            socket,
            packet: Vec::with_capacity(64),
            done,
            fired: Vec::new(),
            late_ms: 0.0,
            problems: Vec::new(),
        })
    }

    /// Whether the show is ready for the script: with `osc` steps, its
    /// OSC input is open. `Err` when it cannot open.
    pub fn ready(&self, e: &Session) -> Result<bool, String> {
        if self.socket.is_none() {
            return Ok(true);
        }
        match &e.control_report().osc {
            Some(Some(Ok(_))) => Ok(true),
            Some(Some(Err(why))) => Err(format!("the show's OSC input did not open: {why}")),
            _ => Ok(false),
        }
    }

    /// Room for the steps of a run of `seconds`, so that a long run does
    /// not grow its record step by step.
    pub fn reserve(&mut self, seconds: f64) {
        let passes = (seconds / self.length).ceil() as usize + 1;
        self.fired.reserve(passes.saturating_mul(self.steps.len()));
    }

    fn problem(&mut self, text: String) {
        if self.problems.len() < MAX_PROBLEMS && !self.problems.contains(&text) {
            self.problems.push(text);
        }
    }

    fn write(&mut self, e: &mut Session, step: usize, v: f64, last: bool) {
        let Act::Set {
            node,
            param,
            number,
            ..
        } = self.steps[step].act.clone()
        else {
            return;
        };
        let value = match number {
            Number::Float => json!(v),
            Number::Int => json!(v.round() as i64),
            Number::Toggle => json!(v >= 0.5),
        };
        let edit = Edit::SetParam {
            node,
            param: param.clone(),
            value: Some(Param::constant(value)),
        };
        // One undo step per move, as a drag of the slider is.
        let key = format!("show-test:{node}:{param}");
        let label = format!("Show test: {}", &self.steps[step].text[4..]);
        if let Err(err) = e.edit_coalesced(&label, &key, [edit]) {
            self.problem(format!("{}: {err}", self.steps[step].text));
        }
        if last {
            e.seal_history();
        }
    }

    fn send(&mut self, e: &Session, address: usize, v: f64) {
        let Some(Some(Ok(input))) = e.control_report().osc else {
            self.problem("an osc step found the show's OSC input closed".into());
            return;
        };
        // The input listens on every interface or on this computer; this
        // computer reaches it either way.
        let to = SocketAddr::from((Ipv4Addr::LOCALHOST, input.port()));
        osc_message(&mut self.packet, &self.addresses[address].address, v as f32);
        self.addresses[address].last = Some(v);
        if let Some(Err(err)) = self.socket.as_ref().map(|s| s.send_to(&self.packet, to)) {
            self.problem(format!("sending OSC to {to}: {err}"));
        }
    }

    /// Carries out the step that was due at `due`; it is `t` now.
    fn fire(&mut self, step: usize, due: f64, t: f64, e: &mut Session) {
        self.late_ms = self.late_ms.max((t - due) * 1e3);
        self.done[self.steps[step].kind].1 += 1;
        self.fired.push((t, step as u32));
        match self.steps[step].act.clone() {
            Act::Stage(command) => e.stage(command),
            Act::Set {
                node,
                param,
                value,
                over,
                ..
            } => {
                // A move of the same parameter still on its way ends.
                let steps = &self.steps;
                self.ramps.retain(|r| {
                    !matches!(&steps[r.step].act,
                        Act::Set { node: n, param: p, .. } if *n == node && *p == param)
                });
                if over > 0.0 {
                    let from = e.param_number(node, &param, false).unwrap_or(value);
                    self.ramps.push(Ramp {
                        step,
                        start: due,
                        from,
                    });
                } else {
                    self.write(e, step, value, true);
                }
            }
            Act::Osc {
                address,
                value,
                from,
                over,
            } => {
                // A ramp to the same address still on its way ends, or the
                // two would send against each other.
                let steps = &self.steps;
                self.ramps.retain(
                    |r| !matches!(steps[r.step].act, Act::Osc { address: a, .. } if a == address),
                );
                if over > 0.0 {
                    let from = from.or(self.addresses[address].last).unwrap_or(value);
                    self.ramps.push(Ramp {
                        step,
                        start: due,
                        from,
                    });
                } else {
                    self.send(e, address, value);
                }
            }
        }
    }

    /// The editor's frame at `t` seconds into the run: carries out every
    /// step that is due, pass after pass, and moves what is on its way.
    pub fn tick(&mut self, t: f64, e: &mut Session) {
        while !self.steps.is_empty() {
            let due = self.pass as f64 * self.length + self.steps[self.next].at;
            if due > t {
                break;
            }
            self.fire(self.next, due, t, e);
            self.next += 1;
            if self.next == self.steps.len() {
                self.next = 0;
                self.pass += 1;
            }
        }
        let mut i = 0;
        while i < self.ramps.len() {
            let Ramp { step, start, from } = self.ramps[i];
            let address = match self.steps[step].act {
                Act::Osc { address, .. } => Some(address),
                _ => None,
            };
            let (to, over) = match self.steps[step].act {
                Act::Set { value, over, .. } | Act::Osc { value, over, .. } => (value, over),
                Act::Stage(_) => (from, 0.0),
            };
            let u = if over > 0.0 {
                ((t - start) / over).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let last = u >= 1.0;
            // The end is the step's value itself, not a sum that is near it.
            let v = if last { to } else { from + (to - from) * u };
            match address {
                Some(address) => self.send(e, address, v),
                None => self.write(e, step, v, last),
            }
            if last {
                self.ramps.remove(i);
            } else {
                i += 1;
            }
        }
    }

    /// Steps carried out so far, by kind, in the order the script first
    /// uses them.
    pub fn done(&self) -> &[(&'static str, u64)] {
        &self.done
    }

    /// Passes of the script begun.
    pub fn passes(&self) -> u64 {
        self.pass + u64::from(self.next > 0)
    }

    /// The longest a step waited for the editor's frame (milliseconds).
    pub fn late_ms(&self) -> f64 {
        self.late_ms
    }

    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    /// Whether the script launched, pressed or stopped anything.
    pub fn used_the_stage(&self) -> bool {
        self.fired
            .iter()
            .any(|(_, step)| matches!(self.steps[*step as usize].act, Act::Stage(_)))
    }

    /// The OSC addresses the script sent to whose mappings wrote nothing:
    /// `written` is what the show's mappings have written
    /// ([`Session::control_written`]).
    pub fn unheard(&self, written: &[(Target, f64)]) -> Vec<&str> {
        self.addresses
            .iter()
            .filter(|a| a.last.is_some())
            .filter(|a| {
                !a.targets
                    .iter()
                    .any(|t| written.iter().any(|(w, _)| w == t))
            })
            .map(|a| a.address.as_str())
            .collect()
    }

    /// The step carried out last before `t`, and how long before.
    pub fn before(&self, t: f64) -> Option<(&str, f64)> {
        let i = self.fired.partition_point(|(at, _)| *at <= t);
        let (at, step) = *self.fired.get(i.checked_sub(1)?)?;
        Some((&self.steps[step as usize].text, t - at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_osc_message_is_padded_to_four_bytes() {
        let mut p = Vec::new();
        osc_message(&mut p, "/set/fx1", 0.5);
        // Eight characters: a whole word of zeros follows.
        assert_eq!(&p[..12], b"/set/fx1\0\0\0\0");
        assert_eq!(&p[12..16], b",f\0\0");
        assert_eq!(&p[16..], &0.5f32.to_be_bytes());
        osc_message(&mut p, "/a", 1.0);
        assert_eq!(&p[..4], b"/a\0\0");
        assert_eq!(p.len(), 12);
    }
}
