use lsr_core::graph::{Edit, Network, Node, NodeId};
use lsr_core::pack::{Flat, PackSet};
use lsr_core::registry::Registry;
use serde_json::json;

use crate::mappings::{Curve, Mapping, Mode, Source, Target};
use crate::timeline::{Cue, CueAction, Key, TimecodeClock, TimelineDoc, Track};
use crate::{Mappings, cooked, network_from_str, pack_from_str};

const GLOW: &str = r#"format = 1
name = "glow"
version = "1.0.0"

[[param]]
name = "amount"
default = 0.8
to = [{ node = 1, param = "opacity" }]

[[param]]
name = "size"
default = 12.0
to = [{ node = 0, param = "size" }, { node = 2, param = "size" }]

[[input]]
name = "in"
to = [{ node = 0, input = "in" }, { node = 1, input = "a" }]

[[output]]
name = "out"
from = { node = 2, output = "out" }
"#;

const GLOW_NET: &str = r#"format = 1
next_id = 3

[[node]]
id = 0
name = "blur1"
type = "img.blur"
pos = [0.0, 0.0]

[[node]]
id = 1
name = "add1"
type = "img.composite"
pos = [220.0, 0.0]
inputs.b = { node = 0, output = "out" }

[[node]]
id = 2
name = "blur2"
type = "img.blur"
pos = [440.0, 0.0]
inputs.in = { node = 1, output = "out" }
"#;

/// A layer and a clock in a Pack: the layer's `target` is promoted as
/// `clip`, the clock's channels are the Pack's SIG output.
const DECK: &str = r#"format = 1
name = "deck"
version = "1.0.0"

[[param]]
name = "clip"
default = -1
to = [{ node = 0, param = "target" }]

[[output]]
name = "out"
from = { node = 0, output = "out" }

[[output]]
name = "clock"
from = { node = 1, output = "out" }
"#;

const DECK_NET: &str = r#"format = 1
next_id = 2

[[node]]
id = 0
name = "layer1"
type = "img.layer"
pos = [0.0, 0.0]

[[node]]
id = 1
name = "clock1"
type = "sig.constant"
pos = [0.0, 120.0]
"#;

/// The project: `glow1` (ID 0), `deck1` (ID 1) and a plain `blur9` (ID 2).
fn project() -> (Network, Flat) {
    let mut base = Registry::default();
    lsr_ops_img::register(&mut base);
    lsr_ops_sig::register(&mut base);
    let mut packs = PackSet::default();
    for (pack, net) in [(GLOW, GLOW_NET), (DECK, DECK_NET)] {
        let mut def = pack_from_str(pack).unwrap();
        def.network = network_from_str(net).unwrap();
        packs.insert(def);
    }
    let reg = packs.register(&base).unwrap();
    let mut net = Network::default();
    for (id, ty, name) in [
        (0, "cmp.pack_glow", "glow1"),
        (1, "cmp.pack_deck", "deck1"),
        (2, "img.blur", "blur9"),
    ] {
        net.apply(
            &reg,
            Edit::AddNode {
                node: Node::new(NodeId(id), ty, name),
            },
        )
        .unwrap();
    }
    let flat = packs.flatten(&net, &reg).unwrap();
    (net, flat)
}

fn inside(flat: &Flat, name: &str) -> NodeId {
    flat.network.node_by_name(name).expect(name).id
}

fn mapping(id: u64, node: u64, param: &str) -> Mapping {
    Mapping {
        id,
        source: Source::Osc {
            address: format!("/fader/{id}"),
            arg: 0,
        },
        target: Target {
            node: NodeId(node),
            param: param.into(),
            component: None,
        },
        input: [0.0, 1.0],
        output: [0.0, 64.0],
        curve: Curve::Linear,
        mode: Mode::Absolute,
        pickup: false,
    }
}

#[test]
fn a_mapping_on_a_promoted_parameter_drives_what_it_feeds() {
    let (_, flat) = project();
    let maps = Mappings {
        mappings: vec![
            mapping(1, 0, "size"),
            mapping(2, 2, "size"),
            mapping(3, 0, "nope"),
            // A second control on the same promoted parameter.
            mapping(4, 0, "size"),
        ],
        next_id: 5,
        ..Mappings::default()
    };
    let cooked = cooked::mappings(&maps, &flat);
    let got: Vec<(u64, NodeId, &str)> = cooked
        .mappings
        .iter()
        .map(|m| (m.id, m.target.node, m.target.param.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            (1, inside(&flat, "glow1__blur1"), "size"),
            (1, inside(&flat, "glow1__blur2"), "size"),
            (2, NodeId(2), "size"),
            // Not promoted: left as written, and drives nothing.
            (3, NodeId(0), "nope"),
            (4, inside(&flat, "glow1__blur1"), "size"),
            (4, inside(&flat, "glow1__blur2"), "size"),
        ]
    );
    assert_eq!(cooked.mappings[0].source, maps.mappings[0].source);
    assert_eq!(cooked.mappings[1].output, [0.0, 64.0]);
    assert_eq!((cooked.next_id, &cooked.osc), (5, &maps.osc));
    // And back: the inner parameter belongs to the promoted one.
    assert_eq!(
        flat.origin(inside(&flat, "glow1__blur2"), "size"),
        Some((NodeId(0), "size"))
    );
    assert_eq!(flat.origin(NodeId(2), "size"), None);
}

#[test]
fn a_timeline_on_promoted_parameters_plays_on_what_they_feed() {
    let (net, flat) = project();
    let keys = vec![Key::new(0.0, 2.0), Key::new(4.0, 20.0)];
    let track = |node: u64, param: &str| Track {
        node: NodeId(node),
        param: param.into(),
        component: None,
        keys: keys.clone(),
    };
    let doc = TimelineDoc {
        clock: Some(TimecodeClock {
            node: NodeId(1),
            offset: 0.0,
        }),
        tracks: vec![track(0, "nope"), track(0, "size"), track(2, "size")],
        cues: vec![Cue {
            id: 7,
            name: "Drop".into(),
            t: Some(1.0),
            when: Some("op('deck1')['v'] > 0 and op('blur9')['v'] > op(\"nobody\")['v']".into()),
            actions: vec![
                CueAction::Set {
                    node: NodeId(0),
                    param: "amount".into(),
                    value: json!(0.3),
                },
                CueAction::Live {
                    node: NodeId(0),
                    param: "size".into(),
                    value: json!(5.0),
                },
                CueAction::Live {
                    node: NodeId(2),
                    param: "size".into(),
                    value: json!(6.0),
                },
                CueAction::Live {
                    node: NodeId(1),
                    param: "opacity".into(),
                    value: json!(0.5),
                },
                CueAction::Launch {
                    layers: vec![NodeId(1), NodeId(0)],
                    slot: 3,
                },
            ],
        }],
        ..TimelineDoc::default()
    };
    let mut problems = Vec::new();
    let cooked = cooked::timeline(&doc, &net, &flat, &mut problems);
    let (blur1, blur2, add1, layer1, clock1) = (
        inside(&flat, "glow1__blur1"),
        inside(&flat, "glow1__blur2"),
        inside(&flat, "glow1__add1"),
        inside(&flat, "deck1__layer1"),
        inside(&flat, "deck1__clock1"),
    );
    let tracks: Vec<(NodeId, &str)> = cooked
        .tracks
        .iter()
        .map(|t| (t.node, t.param.as_str()))
        .collect();
    assert_eq!(
        tracks,
        [(blur1, "size"), (blur2, "size"), (NodeId(2), "size")]
    );
    assert!(cooked.tracks.iter().all(|t| t.keys == keys));
    assert_eq!(cooked.clock.unwrap().node, clock1);
    let cue = &cooked.cues[0];
    assert_eq!(
        cue.when.as_deref(),
        Some("op('deck1__clock1')['v'] > 0 and op('blur9')['v'] > op(\"nobody\")['v']")
    );
    assert_eq!(
        cue.actions,
        [
            CueAction::Set {
                node: add1,
                param: "opacity".into(),
                value: json!(0.3),
            },
            CueAction::Live {
                node: blur1,
                param: "size".into(),
                value: json!(5.0),
            },
            CueAction::Live {
                node: blur2,
                param: "size".into(),
                value: json!(5.0),
            },
            CueAction::Live {
                node: NodeId(2),
                param: "size".into(),
                value: json!(6.0),
            },
            CueAction::Launch {
                layers: vec![layer1],
                slot: 3,
            },
        ]
    );
    assert_eq!(
        problems,
        [
            "track node 0 `nope`: glow1 (a Pack) has no promoted parameter `nope`",
            "cue 7 \"Drop\": node 1: deck1 (a Pack) has no promoted parameter `opacity`",
            "cue 7 \"Drop\": node 0: glow1 (a Pack) promotes no layer's `target`",
        ]
    );
    // The document as written is not touched, and one without Packs in
    // its way comes back as it was.
    let plain = TimelineDoc {
        tracks: vec![track(2, "size")],
        ..TimelineDoc::default()
    };
    let mut none = Vec::new();
    assert_eq!(cooked::timeline(&plain, &net, &flat, &mut none), plain);
    assert!(none.is_empty());
}
