//! The agent's tools for a performance (FR-G1 `stage_*`, FR-P6): a column,
//! Stop, the levels, and the widgets of a Panel. Each is one undo step,
//! each is refused by Show Lock unless the show allows it, and a widget
//! takes only a value of its own type.

use lsr_agent::lock::{Allow, Scope};
use lsr_agent::{Agent, NetworkWorkspace, Output, ShowLock, Workspace};
use lsr_core::Registry;
use serde_json::{Value, json};

fn registry() -> Registry {
    let mut r = Registry::default();
    lsr_ops_img::register(&mut r);
    lsr_ops_sig::register(&mut r);
    lsr_ops_cmp::register(&mut r);
    r
}

fn ok(o: Output) -> Value {
    match o {
        Output::Json(v) => v,
        other => panic!("expected JSON, got {other:?}"),
    }
}

fn refused(o: Output) -> String {
    match o {
        Output::Error(e) => e,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn agent(lock: ShowLock) -> Agent {
    let scopes = Scope::defaults()
        .into_iter()
        .chain([Scope::Accept])
        .collect();
    Agent::new(scopes, lock)
}

/// A deck of two layers (`a` with clips in slots 0 and 1, `b` with one in
/// slot 0) and a group of one layer (`c`), and a Panel with every widget,
/// an inner Panel and a readout.
fn show(ws: &mut NetworkWorkspace) {
    let mut setup = agent(ShowLock::default());
    let nodes = [
        ("img.mixer", "deck"),
        ("img.mixer", "group"),
        ("img.layer", "a"),
        ("img.layer", "b"),
        ("img.layer", "c"),
        ("img.constant", "red"),
        ("img.constant", "green"),
        ("cmp.panel", "panel1"),
        ("cmp.panel", "inner"),
        ("cmp.button", "button1"),
        ("cmp.slider", "slider1"),
        ("cmp.xy", "xy1"),
        ("cmp.field", "field1"),
        ("cmp.list", "list1"),
        ("sig.lfo", "lfo1"),
    ];
    for (t, n) in nodes {
        ok(setup.call(ws, "create_node", &json!({"type": t, "name": n})));
    }
    let wires = [
        ("red", "a", "clip0"),
        ("green", "a", "clip1"),
        ("red", "b", "clip0"),
        ("green", "c", "clip1"),
        ("a", "deck", "layer0"),
        ("b", "deck", "layer1"),
        ("c", "group", "layer3"),
        ("group", "deck", "layer2"),
        ("slider1", "panel1", "in1"),
        ("button1", "panel1", "in2"),
        ("inner", "panel1", "in4"),
        ("lfo1", "panel1", "in9"),
        ("xy1", "inner", "in1"),
        ("field1", "inner", "in2"),
        ("list1", "inner", "in3"),
    ];
    for (from, to, input) in wires {
        ok(setup.call(
            ws,
            "connect",
            &json!({"from": from, "to": to, "input": input}),
        ));
    }
    let params = [
        ("slider1", "max", json!(10.0)),
        ("slider1", "label", json!("Speed")),
        ("list1", "items", json!("plain\nnoise\n\nramp")),
        ("b", "target", json!(0)),
        // Not the defaults, so the listing shows that it reads them.
        ("button1", "mode", json!("toggle")),
        ("panel1", "title", json!("Main")),
        ("panel1", "layout", json!("row")),
        ("panel1", "perform", json!(true)),
    ];
    for (node, param, value) in params {
        ok(setup.call(
            ws,
            "set_param",
            &json!({"node": node, "param": param, "value": value}),
        ));
    }
    ok(setup.call(ws, "accept_changes", &json!({"label": "build the show"})));
}

fn param(ws: &NetworkWorkspace, node: &str, param: &str) -> Value {
    let id = ws.network().node_by_name(node).expect(node).id;
    ws.network()
        .param_value(ws.registry(), id, param)
        .unwrap_or_else(|| panic!("{node}.{param}"))
        .clone()
}

/// The names in `tools.rs` are the operators' own: the types the tools
/// match on (`WIDGETS` is made of them) and the parameter they set. The
/// parameters they read are held by the listing test, which sets each to
/// something other than its default.
#[test]
fn the_panel_names_are_the_operators() {
    use lsr_agent::tools::{PANEL, PANEL_INPUTS, WIDGET_VALUE, WIDGETS};
    assert_eq!(PANEL, lsr_ops_cmp::panel::TYPE_ID);
    assert_eq!(PANEL_INPUTS, lsr_ops_cmp::panel::INPUTS);
    assert_eq!(WIDGETS, lsr_ops_cmp::widgets::TYPES);
    assert_eq!(WIDGET_VALUE, lsr_ops_cmp::widgets::VALUE);
    assert_eq!(lsr_ops_cmp::panel::input_name(0), "in1");
}

#[test]
fn a_column_stop_and_the_levels() {
    let mut ws = NetworkWorkspace::new(registry());
    show(&mut ws);
    let mut agent = agent(ShowLock::default());
    let steps = ws.history.len();

    let list = ok(agent.call(&mut ws, "stage_list", &json!({})));
    let deck = list["decks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["mixer"] == "deck")
        .expect("the deck");
    assert_eq!(deck["master"], 1.0);
    assert_eq!(deck["groups"], json!([{"mixer": "group", "level": 1.0}]));
    let layers = deck["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 3);
    assert_eq!(layers[0]["level"], 1.0);
    assert_eq!(layers[0]["clips"][0]["mode"], "trigger");
    assert_eq!(layers[2]["group"], "group");

    // A column: layers with a clip there play it, the others stop.
    let out = ok(agent.call(
        &mut ws,
        "stage_column",
        &json!({"mixer": "deck", "column": 1}),
    ));
    assert_eq!(out, json!({"playing": ["a", "c"], "stopped": ["b"]}));
    assert_eq!(param(&ws, "a", "target"), 1);
    assert_eq!(param(&ws, "b", "target"), -1);
    assert_eq!(param(&ws, "c", "target"), 1);
    assert_eq!(ws.history.len(), steps + 1, "one undo step");
    assert_eq!(ws.history.last().unwrap(), "Agent: column");

    ok(agent.call(&mut ws, "stage_stop", &json!({"mixer": "deck"})));
    for layer in ["a", "b", "c"] {
        assert_eq!(param(&ws, layer, "target"), -1, "{layer}");
    }
    assert_eq!(ws.history.len(), steps + 2);

    // A layer's level is its opacity in the Mixer it is wired into.
    let level = |agent: &mut Agent, ws: &mut NetworkWorkspace, node: &str, v: f64| {
        agent.call(ws, "stage_level", &json!({"node": node, "value": v}))
    };
    assert_eq!(
        ok(level(&mut agent, &mut ws, "b", 0.25)),
        json!({"level": 0.25, "of": "layer"})
    );
    assert_eq!(param(&ws, "deck", "opacity1"), 0.25);
    ok(level(&mut agent, &mut ws, "c", 0.5));
    assert_eq!(param(&ws, "group", "opacity3"), 0.5, "in its group");
    assert_eq!(ok(level(&mut agent, &mut ws, "group", 0.75))["of"], "group");
    assert_eq!(param(&ws, "group", "master"), 0.75);
    assert_eq!(ok(level(&mut agent, &mut ws, "deck", 7.0))["level"], 1.0);
    assert_eq!(param(&ws, "deck", "master"), 1.0, "kept within 0 and 1");

    let e = refused(level(&mut agent, &mut ws, "red", 0.5));
    assert!(e.contains("not a Stage layer"), "{e}");
    let e = refused(agent.call(&mut ws, "stage_column", &json!({"mixer": "a", "column": 0})));
    assert!(e.contains("not a Stage deck"), "{e}");
    let e = refused(agent.call(
        &mut ws,
        "stage_column",
        &json!({"mixer": "deck", "column": 16}),
    ));
    assert!(e.contains("0 to 15"), "{e}");
}

#[test]
fn a_panel_is_listed_and_its_widgets_take_their_own_values() {
    let mut ws = NetworkWorkspace::new(registry());
    show(&mut ws);
    let mut agent = agent(ShowLock::default());
    let list = ok(agent.call(&mut ws, "panel_list", &json!({})));
    let panels = list["panels"].as_array().unwrap();
    assert_eq!(panels.len(), 2, "the inner Panel is a Panel too");
    let panel = panels.iter().find(|p| p["panel"] == "panel1").unwrap();
    assert_eq!(panel["title"], "Main");
    assert_eq!(panel["layout"], "row");
    assert_eq!(panel["perform"], true);
    let items = panel["items"].as_array().unwrap();
    assert_eq!(items[1]["mode"], "toggle");
    assert_eq!(items[2]["title"], "", "the inner Panel has none");
    let kinds: Vec<&str> = items.iter().map(|i| i["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["slider", "button", "group", "readout"], "by input");
    assert_eq!(
        items[0],
        json!({
            "widget": "slider1", "kind": "slider", "label": "Speed",
            "min": 0.0, "max": 10.0, "value": 0.0,
        })
    );
    assert_eq!(items[1]["label"], "button1", "its name, with no label");
    assert_eq!(items[3], json!({"node": "lfo1", "kind": "readout"}));
    let inner: Vec<&str> = items[2]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["widget"].as_str().unwrap())
        .collect();
    assert_eq!(inner, ["xy1", "field1", "list1"]);
    assert_eq!(
        items[2]["items"][2]["items"],
        json!(["plain", "noise", "ramp"])
    );

    let steps = ws.history.len();
    let mut set = |ws: &mut NetworkWorkspace, widget: &str, value: Value| {
        agent.call(ws, "panel_set", &json!({"widget": widget, "value": value}))
    };
    assert_eq!(ok(set(&mut ws, "slider1", json!(25)))["value"], 10.0);
    assert_eq!(param(&ws, "slider1", "value"), 10.0, "within its range");
    ok(set(&mut ws, "button1", json!(true)));
    assert_eq!(param(&ws, "button1", "value"), true);
    ok(set(&mut ws, "xy1", json!([0.2, 2.0])));
    assert_eq!(param(&ws, "xy1", "value"), json!([0.2, 1.0]));
    ok(set(&mut ws, "field1", json!("a red moon")));
    assert_eq!(param(&ws, "field1", "value"), "a red moon");
    assert_eq!(ok(set(&mut ws, "list1", json!("ramp")))["value"], 2);
    ok(set(&mut ws, "list1", json!(1)));
    assert_eq!(param(&ws, "list1", "value"), 1);
    assert_eq!(ws.history.len(), steps + 6, "each one undo step");
    assert_eq!(ws.history.last().unwrap(), "Agent: set list1");

    // A value of another type, or out of a List, changes nothing.
    let before = ws.network().clone();
    for (widget, value, says) in [
        ("slider1", json!("fast"), "takes a number"),
        ("button1", json!(1), "true or false"),
        ("xy1", json!([0.5]), "[x, y]"),
        ("xy1", json!([0.5, 0.5, 0.5]), "[x, y]"),
        ("field1", json!([1]), "takes text"),
        ("list1", json!(3), "plain"),
        ("list1", json!("fog"), "plain"),
        ("list1", json!(-1), "plain"),
        ("lfo1", json!(1.0), "not a Panel widget"),
        ("panel1", json!(1.0), "not a Panel widget"),
    ] {
        let e = refused(set(&mut ws, widget, value.clone()));
        assert!(e.contains(says), "{widget} = {value}: {e}");
    }
    assert_eq!(ws.network(), &before);

    // A widget that follows a channel cannot be set, and says so.
    let mut setup = self::agent(ShowLock::default());
    ok(setup.call(
        &mut ws,
        "set_param",
        &json!({"node": "slider1", "param": "value", "bind": {"node": "lfo1", "channel": "lfo"}}),
    ));
    ok(setup.call(&mut ws, "accept_changes", &json!({"label": "bind"})));
    let e = refused(setup.call(
        &mut ws,
        "panel_set",
        &json!({"widget": "slider1", "value": 1.0}),
    ));
    assert!(e.contains("follows a channel"), "{e}");
    let list = ok(setup.call(&mut ws, "panel_list", &json!({})));
    let panel = &list["panels"].as_array().unwrap()[0];
    assert_eq!(panel["items"][0]["driven"], true);
}

/// Sets `node.param` to follow the LFO, or an expression.
fn drive(ws: &mut NetworkWorkspace, node: &str, param: &str, expression: Option<&str>) {
    let mut setup = agent(ShowLock::default());
    let how = match expression {
        Some(e) => json!({"node": node, "param": param, "expression": e}),
        None => json!({"node": node, "param": param, "bind": {"node": "lfo1", "channel": "lfo"}}),
    };
    ok(setup.call(ws, "set_param", &how));
    ok(setup.call(ws, "accept_changes", &json!({"label": "drive"})));
}

/// A tool that plays the show sets a constant. On a parameter that
/// follows a channel or an expression that would take the binding away,
/// which is an edit of the graph: every such tool refuses, with Show Lock
/// and without, and a column leaves a driven layer alone and says so.
#[test]
fn what_follows_a_channel_is_not_set() {
    let mut ws = NetworkWorkspace::new(registry());
    show(&mut ws);
    drive(&mut ws, "deck", "opacity0", None);
    drive(&mut ws, "deck", "crossfader", Some("0.25 + 0.25"));
    drive(&mut ws, "group", "master", None);
    drive(&mut ws, "slider1", "value", Some("2 * 3"));
    drive(&mut ws, "a", "target", None);
    drive(&mut ws, "c", "target", Some("1"));
    let before = ws.network().clone();
    let open = agent(ShowLock::default());
    let locked = agent(ShowLock {
        engaged: true,
        stage: true,
        allow: vec![Allow {
            node: Some("slider1".into()),
            param: Some("value".into()),
            pack: None,
            min: None,
            max: None,
        }],
    });
    for mut agent in [open, locked] {
        for (tool, args) in [
            ("stage_level", json!({"node": "a", "value": 0.5})),
            ("stage_level", json!({"node": "group", "value": 0.5})),
            ("stage_crossfader", json!({"mixer": "deck", "value": 1.0})),
            ("stage_launch", json!({"layer": "a", "slot": 1})),
            ("stage_launch", json!({"layer": "c", "slot": -1})),
            ("panel_set", json!({"widget": "slider1", "value": 1.0})),
            // The group's only layer is driven: nothing to stop.
            ("stage_stop", json!({"mixer": "group"})),
        ] {
            let e = refused(agent.call(&mut ws, tool, &args));
            assert!(e.contains("follows a channel"), "{tool} {args}: {e}");
        }
        assert_eq!(ws.network(), &before, "every binding is still there");
    }

    // A column plays the layers it can and names the ones it left.
    let mut agent = agent(ShowLock::default());
    let out = ok(agent.call(
        &mut ws,
        "stage_column",
        &json!({"mixer": "deck", "column": 0}),
    ));
    assert_eq!(
        out,
        json!({"playing": ["b"], "stopped": [], "left_alone": ["a", "c"]})
    );
    let a = ws.network().node_by_name("a").unwrap();
    assert!(
        a.params["target"].bind.is_some(),
        "a's Target still follows"
    );

    // A level is a number.
    for value in [json!("high"), json!(null), json!([0.5])] {
        let e = refused(agent.call(
            &mut ws,
            "stage_level",
            &json!({"node": "b", "value": value}),
        ));
        assert!(e.contains("a number from 0 to 1"), "{value}: {e}");
    }
}

/// Show Lock with `stage = true` lets the Stage be played, but a range
/// the show's whitelist gives a fader still holds; and a widget's range
/// holds for both parts of an XY Pad, a Button and a List's index.
#[test]
fn a_whitelisted_range_holds_for_faders_and_every_widget() {
    let mut ws = NetworkWorkspace::new(registry());
    show(&mut ws);
    let allow = |node: &str, param: &str, min: f64, max: f64| Allow {
        node: Some(node.into()),
        param: Some(param.into()),
        pack: None,
        min: Some(min),
        max: Some(max),
    };
    let mut locked = agent(ShowLock {
        engaged: true,
        stage: true,
        allow: vec![
            allow("deck", "master", 0.5, 1.0),
            allow("deck", "opacity1", 0.2, 0.8),
            allow("deck", "crossfader", 0.0, 0.5),
            allow("xy1", "value", 0.4, 0.6),
            allow("button1", "value", 0.0, 0.0),
            allow("list1", "value", 0.0, 1.0),
        ],
    });
    let before = ws.network().clone();
    for (tool, args) in [
        ("stage_level", json!({"node": "deck", "value": 0.0})),
        ("stage_level", json!({"node": "b", "value": 0.9})),
        ("stage_crossfader", json!({"mixer": "deck", "value": 1.0})),
        ("panel_set", json!({"widget": "xy1", "value": [0.5, 0.0]})),
        ("panel_set", json!({"widget": "xy1", "value": [0.7, 0.5]})),
        ("panel_set", json!({"widget": "button1", "value": true})),
        ("panel_set", json!({"widget": "list1", "value": "ramp"})),
    ] {
        let e = refused(locked.call(&mut ws, tool, &args));
        assert!(e.contains("may move between"), "{tool} {args}: {e}");
    }
    assert_eq!(ws.network(), &before, "nothing moved");
    for (tool, args) in [
        ("stage_level", json!({"node": "deck", "value": 0.75})),
        ("stage_level", json!({"node": "b", "value": 0.5})),
        // No range is written for this fader: `stage = true` is enough.
        ("stage_level", json!({"node": "a", "value": 0.1})),
        ("stage_crossfader", json!({"mixer": "deck", "value": 0.25})),
        ("panel_set", json!({"widget": "xy1", "value": [0.5, 0.45]})),
        ("panel_set", json!({"widget": "button1", "value": false})),
        ("panel_set", json!({"widget": "list1", "value": "noise"})),
    ] {
        ok(locked.call(&mut ws, tool, &args));
    }
    assert_eq!(param(&ws, "deck", "master"), 0.75);
    assert_eq!(param(&ws, "deck", "opacity1"), 0.5);
    assert_eq!(param(&ws, "deck", "opacity0"), 0.1);
    assert_eq!(param(&ws, "deck", "crossfader"), 0.25);
    assert_eq!(param(&ws, "xy1", "value"), json!([0.5, 0.45]));
    assert_eq!(param(&ws, "list1", "value"), 1);
}

/// Show Lock: the Stage tools need `stage = true`; a widget is a parameter
/// and needs its `value` on the whitelist, within the range given there.
#[test]
fn show_lock_holds_for_the_stage_and_the_panel() {
    let mut ws = NetworkWorkspace::new(registry());
    show(&mut ws);
    let before = ws.network().clone();
    let allow = vec![Allow {
        node: Some("slider1".into()),
        param: Some("value".into()),
        pack: None,
        min: Some(2.0),
        max: Some(4.0),
    }];
    let mut locked = agent(ShowLock {
        engaged: true,
        stage: false,
        allow: allow.clone(),
    });
    for (tool, args) in [
        ("stage_column", json!({"mixer": "deck", "column": 0})),
        ("stage_stop", json!({"mixer": "deck"})),
        ("stage_level", json!({"node": "deck", "value": 0.0})),
        ("panel_set", json!({"widget": "button1", "value": true})),
        ("panel_set", json!({"widget": "slider1", "value": 9.0})),
        ("panel_set", json!({"widget": "field1", "value": "x"})),
    ] {
        let e = refused(locked.call(&mut ws, tool, &args));
        assert!(e.contains("Show Lock"), "{tool}: {e}");
    }
    assert_eq!(ws.network(), &before, "nothing moved");
    // Reading is always allowed.
    ok(locked.call(&mut ws, "panel_list", &json!({})));
    ok(locked.call(&mut ws, "stage_list", &json!({})));

    ok(locked.call(
        &mut ws,
        "panel_set",
        &json!({"widget": "slider1", "value": 3.0}),
    ));
    assert_eq!(param(&ws, "slider1", "value"), 3.0);

    let mut staged = agent(ShowLock {
        engaged: true,
        stage: true,
        allow,
    });
    ok(staged.call(
        &mut ws,
        "stage_column",
        &json!({"mixer": "deck", "column": 0}),
    ));
    assert_eq!(param(&ws, "a", "target"), 0);
    ok(staged.call(&mut ws, "stage_level", &json!({"node": "a", "value": 0.5})));
    assert_eq!(param(&ws, "deck", "opacity0"), 0.5);

    // Without the `stage` scope the tools are not the session's at all.
    let mut reader = Agent::new([Scope::Edit].into_iter().collect(), ShowLock::default());
    for (tool, args) in [
        ("stage_stop", json!({"mixer": "deck"})),
        ("panel_set", json!({"widget": "button1", "value": true})),
    ] {
        let e = refused(reader.call(&mut ws, tool, &args));
        assert!(e.contains("`stage` scope"), "{tool}: {e}");
    }
}

/// Where the show holds a value over a stored one (a controller, the
/// timeline, a launch, a hand in a Panel), the lists give it as `live`
/// beside the stored value, which stays what it is.
#[test]
fn the_lists_give_live_values_beside_the_stored_ones() {
    let mut ws = NetworkWorkspace::new(registry());
    show(&mut ws);
    let mut agent = agent(ShowLock::default());
    let steps = ws.history.len();
    // Nothing held: no list says `live`.
    for tool in ["get_network", "stage_list", "panel_list"] {
        let text = ok(agent.call(&mut ws, tool, &json!({}))).to_string();
        assert!(!text.contains("\"live\""), "{tool}: {text}");
    }
    let id = |name: &str| ws.network().node_by_name(name).expect(name).id;
    let (deck, group, a, b) = (id("deck"), id("group"), id("a"), id("b"));
    ws.live = vec![
        (deck, "crossfader".into(), json!(0.25)),
        // Layer `b` is the deck's input 1, layer `c` the group's input 3.
        (deck, "opacity1".into(), json!(0.5)),
        (group, "opacity3".into(), json!(0.1)),
        (group, "master".into(), json!(0.75)),
        // A launch on `a`, a stop on `b` (stored: nothing, and clip 0).
        (a, "target".into(), json!(1)),
        (b, "target".into(), json!(-1)),
        (id("slider1"), "value".into(), json!(7.5)),
        (id("xy1"), "value".into(), json!([0.2, 0.8])),
    ];

    let list = ok(agent.call(&mut ws, "stage_list", &json!({})));
    let find = |mixer: &str| {
        list["decks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["mixer"] == mixer)
            .unwrap_or_else(|| panic!("{mixer}"))
            .clone()
    };
    let d = find("deck");
    assert_eq!(d["live"], json!({"crossfader": 0.25}));
    assert_eq!((&d["crossfader"], &d["master"]), (&json!(0.5), &json!(1.0)));
    assert_eq!(
        d["groups"],
        json!([{"mixer": "group", "level": 1.0, "live": {"level": 0.75}}])
    );
    let layers = d["layers"].as_array().unwrap();
    // No cook reports what plays here: the live target does.
    assert_eq!(layers[0]["playing"], 1);
    assert_eq!(layers[1]["playing"], Value::Null);
    assert_eq!(layers[0].get("live"), None);
    assert_eq!(layers[1]["live"], json!({"level": 0.5}));
    assert_eq!(layers[1]["level"], 1.0);
    assert_eq!(layers[2]["live"], json!({"level": 0.1}));
    // The group is a deck of its own too: its level is that deck's master.
    assert_eq!(find("group")["live"], json!({"master": 0.75}));

    let panels = ok(agent.call(&mut ws, "panel_list", &json!({})));
    let items = panels["panels"][0]["items"].as_array().unwrap();
    let slider = items.iter().find(|i| i["widget"] == "slider1").unwrap();
    assert_eq!(slider["live"], json!({"value": 7.5}));
    assert_eq!(slider["value"], param(&ws, "slider1", "value"));
    let button = items.iter().find(|i| i["widget"] == "button1").unwrap();
    assert_eq!(button.get("live"), None);
    let inner = items.iter().find(|i| i["panel"] == "inner").unwrap();
    let xy = &inner["items"][0];
    assert_eq!(
        (&xy["widget"], &xy["live"]),
        (&json!("xy1"), &json!({"value": [0.2, 0.8]}))
    );

    let net = ok(agent.call(&mut ws, "get_network", &json!({})));
    let node = |name: &str| {
        net["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == name)
            .unwrap_or_else(|| panic!("{name}"))
            .clone()
    };
    assert_eq!(
        node("deck")["live"],
        json!({"crossfader": 0.25, "opacity1": 0.5})
    );
    assert_eq!(node("a")["live"], json!({"target": 1}));
    assert_eq!(node("red").get("live"), None);
    // A node staged since has no live value, and the others keep theirs.
    ok(agent.call(
        &mut ws,
        "create_node",
        &json!({"type": "img.blur", "name": "soft"}),
    ));
    let net = ok(agent.call(&mut ws, "get_network", &json!({})));
    let nodes = net["nodes"].as_array().unwrap();
    let of = |name: &str| nodes.iter().find(|n| n["name"] == name).unwrap();
    assert_eq!(of("soft").get("live"), None);
    assert_eq!(of("a")["live"], json!({"target": 1}));
    ok(agent.call(&mut ws, "discard_changes", &json!({})));

    // Reading changed nothing.
    assert_eq!(ws.history.len(), steps);
    assert_eq!(param(&ws, "deck", "crossfader"), json!(0.5));
}
