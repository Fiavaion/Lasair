//! The show test on a show with its own thread, as the app has it, but
//! with no windows: what is proven is the machinery, not a frame rate (a
//! CI runner's software GPU makes a frame or two a second).

use std::net::{Ipv4Addr, UdpSocket};
use std::path::Path;
use std::time::{Duration, Instant};

use lsr_core::graph::{Edit, Param};
use lsr_format::show_test::show_test_from_str;
use serde_json::json;

use super::*;
use crate::control_run::{ControlCommand, ControlSettings};
use crate::session::Session;

/// Plays `run` to its end, with an editor frame every few milliseconds.
fn play(run: &mut Run, e: &mut Session) {
    let asked = Instant::now();
    while !run.ready(e).unwrap() {
        assert!(asked.elapsed() < Duration::from_secs(20), "never ready");
        std::thread::sleep(Duration::from_millis(2));
        e.run_frame(None, &[], 0.0);
    }
    run.start(e);
    loop {
        e.run_frame(None, &[], 0.0);
        if run.tick(e) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    // What the last steps asked for is done before the outcome is read.
    let asked = Instant::now();
    while e.waiting() {
        assert!(asked.elapsed() < Duration::from_secs(20), "never done");
        std::thread::sleep(Duration::from_millis(2));
        e.run_frame(None, &[], 0.0);
    }
    e.run_frame(None, &[], 0.0);
}

/// Two UDP ports of this computer that are free now. They are below the
/// ones a system hands out itself (from 32768 on Linux, 49152 elsewhere),
/// or a test beside this one could be given them before they are used.
fn free_ports() -> (u16, u16) {
    let first = 20_000 + (std::process::id() % 10_000) as u16;
    let mut free = (first..32_000).filter(|p| UdpSocket::bind((Ipv4Addr::LOCALHOST, *p)).is_ok());
    (free.next().unwrap(), free.next().unwrap())
}

/// Whether this computer can make a MIDI port (its MIDI service runs).
fn midi_service() -> bool {
    let probe =
        lsr_io::midi::MidiOut::virtual_port(&format!("Lasair test {} probe", std::process::id()));
    let asked = Instant::now();
    while probe.port().is_none() && probe.error().is_none() {
        if asked.elapsed() > Duration::from_secs(10) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    probe.port().is_some()
}

/// Failures that are about speed, which a test machine does not promise.
fn but_speed(outcome: &Outcome) -> Vec<String> {
    outcome
        .failures()
        .into_iter()
        .filter(|f| !f.contains("frames dropped"))
        .collect()
}

/// A script's launches, a flash, a stop and a parameter move reach the
/// show on its thread, pass after pass, and its frames are logged.
#[test]
fn a_script_plays_on_the_show_pass_after_pass() {
    let Some(mut e) = crate::project::tests::engine() else {
        return;
    };
    crate::session::tests::with_example(&mut e, "stage-deck.lasair");
    let mut e = e.on_thread(Instant::now(), || {});
    let doc = show_test_from_str(
        r#"
format = 1
length = 2.0

[[step]]
at = 0.0
column = 2

[[step]]
at = 0.0
set = { node = "deck", param = "crossfader", value = 0.0 }

[[step]]
at = 0.4
press = { layer = "accents", clip = 1 }

[[step]]
at = 0.7
release = { layer = "accents", clip = 1 }

[[step]]
at = 1.0
set = { node = "deck", param = "crossfader", value = 1.0, over = 0.3 }

[[step]]
at = 1.9
stop = "accents"
"#,
    )
    .unwrap();
    let opts = Options {
        seconds: 3.7,
        warmup: 1.0,
        windows: false,
    };
    let mut run = Run::new(&doc, opts, &e, &lsr_format::Mappings::default(), None).unwrap();
    play(&mut run, &mut e);
    let (frames, dropped) = run.progress();
    let (outcome, rows) = run.finish(&mut e, "stage-deck", "test", "test");

    assert_eq!(but_speed(&outcome), Vec::<String>::new());
    assert_eq!(outcome.problems, Vec::<String>::new());
    assert_eq!(outcome.errors, Vec::<String>::new());
    assert_eq!(outcome.deck, Some((4, 14)));
    assert_eq!(outcome.passes, 2);
    // Two passes began; the second ended well after its crossfade (3.0 to
    // 3.3 s) and well before its stop (3.9 s).
    assert_eq!(
        outcome.steps,
        [
            ("column", 2),
            ("set", 4),
            ("press", 2),
            ("release", 2),
            ("stop", 1)
        ]
    );
    assert_eq!((outcome.windows_wanted, &outcome.dmx), (None, &None));
    assert_eq!(outcome.timeline, None);

    // The log: every show frame, the first ones in the warm-up.
    let f = &outcome.frames;
    assert!(f.frames >= 2, "{} frames in 3.7 s", f.frames);
    assert_eq!(f.frames, rows.len() as u64);
    // The show went on logging between the two looks.
    assert!(frames <= rows.len() && dropped <= f.dropped);
    assert!(f.measured > 0, "{f:?}");
    // A software GPU may make its first frame after the warm-up.
    assert!(f.frames < 30 || f.measured < f.frames, "{f:?}");
    assert!(rows.windows(2).all(|w| w[0].at <= w[1].at));
    assert!(
        rows.iter()
            .skip(1)
            .all(|r| r.gap_ms > 0.0 && r.parts.cook_ms >= 0.0)
    );
    assert_eq!(f.missed, 0);

    // What the steps did: the column plays on the layers that take
    // launches, the crossfade arrived, and it is one undo step.
    let net = e.network();
    let id = |name: &str| net.node_by_name(name).unwrap().id;
    assert_eq!(e.live_values().get(id("backs"), "target"), Some(&json!(2)));
    assert_eq!(
        net.param_value(e.registry(), id("deck"), "crossfader"),
        Some(&json!(1.0))
    );
    assert_eq!(e.history().undo_label(), Some("Show test: deck.crossfader"));
    assert!(!e.show_stopped());
}

/// A script that names what the project does not have is refused before
/// anything plays, with the step and the names there are.
#[test]
fn a_script_must_fit_the_project() {
    let Some(mut e) = crate::project::tests::engine() else {
        return;
    };
    crate::session::tests::with_example(&mut e, "stage-deck.lasair");
    let opts = Options {
        seconds: 1.0,
        warmup: 0.1,
        windows: false,
    };
    let refused = |step: &str| {
        let doc = show_test_from_str(&format!(
            "format = 1\nlength = 4.0\n[[step]]\nat = 1.5\n{step}"
        ))
        .unwrap();
        Run::new(&doc, opts, &e, &lsr_format::Mappings::default(), None).unwrap_err()
    };
    let no_layer = refused("press = { layer = \"lights\", clip = 0 }");
    assert_eq!(
        no_layer,
        "step at 1.5 s (press): the deck has no layer `lights` (it has backs, shapes, accents, sparks)"
    );
    assert!(refused("press = { layer = \"backs\", clip = 9 }").contains("has no clip 9"));
    assert!(refused("column = 7").contains("the deck has 4 columns (0 to 3)"));
    assert!(refused("stop = \"nobody\"").contains("no layer `nobody`"));
    assert!(
        refused("set = { node = \"mixer9\", param = \"master\", value = 1 }")
            .contains("no node `mixer9`")
    );
    assert!(
        refused("set = { node = \"deck\", param = \"gain\", value = 1 }")
            .contains("`deck` has no parameter `gain`")
    );
    assert!(
        refused("set = { node = \"deck\", param = \"blend1\", value = 1 }")
            .contains("is not a number")
    );
    assert!(
        refused("osc = { address = \"/set/master\", value = 1 }")
            .contains("no mapping of the project listens to `/set/master`")
    );
    assert_eq!(
        refused("midi = { cc = 7, value = 1 }"),
        "step at 1.5 s (midi): no mapping of the project listens to CC 7 ch1 of the test's MIDI \
         port `Lasair show test` (a mapping's `device` must be part of that name, or left out)"
    );
    // A launch is the layer's live target: a `set` there would count as
    // done and launch nothing.
    assert!(
        refused("set = { node = \"backs\", param = \"target\", value = 1 }")
            .contains("`backs.target` is what a launch sets")
    );
}

/// `midi` steps are real MIDI: the test makes a port, the show opens it as
/// it opens a controller, and the project's mappings turn a fader's ramp
/// into a crossfade and a note into a launch.
#[test]
fn midi_steps_reach_the_show_as_a_controller_s() {
    use lsr_format::mappings::{MidiControl, Mode, Source, Target};
    let Some(mut e) = crate::project::tests::engine() else {
        return;
    };
    crate::session::tests::with_example(&mut e, "stage-deck.lasair");
    let id = |e: &Session, name: &str| e.network().node_by_name(name).unwrap().id;
    let (deck, sparks, accents) = (id(&e, "deck"), id(&e, "sparks"), id(&e, "accents"));
    // A port of this test's own: two tests in one process must not hear
    // each other.
    let port = format!("Lasair test {} steps", std::process::id());
    let mut maps = lsr_format::Mappings::default();
    let midi = |control, channel, device: &str| Source::Midi {
        control,
        channel,
        device: device.to_owned(),
    };
    let target = |node, param: &str| Target {
        node,
        param: param.to_owned(),
        component: None,
    };
    // A fader on any channel; a pad of a device named in part and in
    // other case, held for clip 1; a pad on channel 10 only. Each names
    // this test's port: a mapping that names no device hears every port
    // of the computer, another test's and a real controller's too.
    maps.add(
        midi(MidiControl::Cc(21), None, &port),
        target(deck, "crossfader"),
        [0.0, 1.0],
    );
    let pad = maps.add(
        midi(
            MidiControl::Note(60),
            Some(1),
            &format!("TEST {} STEPS", std::process::id()),
        ),
        target(sparks, "target"),
        [-1.0, 1.0],
    );
    let other = maps.add(
        midi(MidiControl::Note(61), Some(10), &port.to_lowercase()),
        target(accents, "target"),
        [-1.0, 2.0],
    );
    for m in &mut maps.mappings {
        if m.id == pad || m.id == other {
            m.mode = Mode::Momentary;
        }
    }
    let doc = show_test_from_str(&format!(
        r#"
format = 1
length = 2.0
midi_port = "{port}"

[[step]]
at = 0.0
midi = {{ cc = 21, value = 0 }}

[[step]]
at = 0.2
midi = {{ cc = 21, value = 127, over = 0.4 }}

[[step]]
at = 0.8
midi = {{ note = 60, velocity = 100 }}

[[step]]
at = 0.9
midi = {{ note = 61, velocity = 100, channel = 10 }}

[[step]]
at = 1.2
midi = {{ note = 60, velocity = 0 }}

[[step]]
at = 1.3
midi = {{ note = 61, velocity = 0, channel = 10 }}

[[step]]
at = 1.5
midi = {{ note = 60, velocity = 90 }}
"#
    ))
    .unwrap();
    let opts = Options {
        seconds: 1.9,
        warmup: 0.5,
        windows: false,
    };
    // A mapping for another device, or another channel, does not listen.
    let refused = |source: Source| {
        let mut maps = lsr_format::Mappings::default();
        maps.add(source, target(deck, "crossfader"), [0.0, 1.0]);
        Run::new(&doc, opts, &e, &maps, None).unwrap_err()
    };
    assert!(
        refused(midi(MidiControl::Cc(21), None, "nanoKONTROL"))
            .contains("no mapping of the project listens to CC 21 ch1")
    );
    assert!(
        refused(midi(MidiControl::Cc(21), Some(2), ""))
            .contains("listens to CC 21 ch1 of the test")
    );
    // One that names no device, or no channel, does (looked up for a
    // port of another name, so that no second port of this name is made).
    {
        let mut any = lsr_format::Mappings::default();
        any.add(
            midi(MidiControl::Cc(21), None, ""),
            target(deck, "crossfader"),
            [0.0, 1.0],
        );
        let mut doc = doc.clone();
        doc.steps.truncate(1);
        doc.midi_port = format!("Lasair test {} lookup", std::process::id());
        assert!(Run::new(&doc, opts, &e, &any, None).is_ok());
    }

    let mut e = e.on_thread(Instant::now(), || {});
    e.control(ControlCommand::Hub(lsr_io::mapping::ControlHub::default()));
    e.control(ControlCommand::Settings(ControlSettings::default()));
    e.control(ControlCommand::Mappings {
        doc: Box::new(maps.clone()),
        name: "Stage deck".into(),
        fresh: true,
    });
    let mut run = Run::new(&doc, opts, &e, &maps, None).unwrap();
    assert_eq!(run.performer.midi_port(), Some(port.as_str()));
    // Where the system's MIDI service does not run there is no port to
    // make, and the test says so instead of starting.
    let asked = Instant::now();
    loop {
        match run.ready(&mut e) {
            Ok(true) => break,
            Ok(false) => assert!(asked.elapsed() < Duration::from_secs(20), "never ready"),
            Err(why) => {
                let no_port = if cfg!(windows) {
                    "is not there"
                } else {
                    "could not be made"
                };
                assert!(why.contains(no_port), "{why}");
                eprintln!("no MIDI service here ({why}): not tested");
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(2));
        e.run_frame(None, &[], 0.0);
    }
    // The show has the port among its inputs, as it has a controller.
    assert!(
        e.control_report()
            .midi
            .iter()
            .any(|(name, error)| name.contains(&port) && error.is_none())
    );
    // Had the mappings written nothing, every control would be named.
    play(&mut run, &mut e);
    assert_eq!(
        run.performer.unheard_midi(&[]),
        ["CC 21 ch1", "Note 60 ch1", "Note 61 ch10"]
    );
    let (outcome, _rows) = run.finish(&mut e, "stage-deck", "test", "test");
    assert_eq!(outcome.steps, [("midi", 7)]);
    if outcome.frames.measured < 30 {
        eprintln!(
            "only {} frames: not judged further",
            outcome.frames.measured
        );
        return;
    }
    assert_eq!(outcome.problems, Vec::<String>::new());
    assert_eq!(but_speed(&outcome), Vec::<String>::new());
    // The fader ended at the top, the first pad is held on clip 1, and
    // the second was let go: its layer is stopped.
    assert_eq!(e.param_number(deck, "crossfader", true), Some(1.0));
    assert_eq!(e.param_number(sparks, "target", true), Some(1.0));
    assert_eq!(e.param_number(accents, "target", true), Some(-1.0));
    // The layers follow on their beat (Quantise holds for a pad as for a
    // press): the held pad's clip plays, the other layer plays nothing.
    let asked = Instant::now();
    loop {
        let playing = (e.status(sparks), e.status(accents));
        if playing == (Some("playing 1"), Some("playing none")) {
            break;
        }
        assert!(asked.elapsed() < Duration::from_secs(10), "{playing:?}");
        std::thread::sleep(Duration::from_millis(5));
        e.run_frame(None, &[], 0.0);
    }
    // A launch by a pad is a launch: nothing was edited.
    assert_eq!(e.history().undo_label(), None);
    // The port went with the run.
    let asked = Instant::now();
    while lsr_io::midi::ports().0.iter().any(|p| p.contains(&port)) {
        assert!(asked.elapsed() < Duration::from_secs(10), "the port stayed");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The reference set (`examples/test-set.lasair`) with its own script: the
/// script fits the project, OSC steps arrive through the show's own input
/// and its mappings (one on a Pack's promoted parameter), the timeline
/// plays, the pixel map's Art-Net reaches the fixture, and no node has an
/// error.
#[test]
fn the_test_set_plays_its_script() {
    let Some(mut e) = crate::project::tests::engine() else {
        return;
    };
    e.extend(|registry, library| {
        lsr_ops_pnt::register(registry);
        lsr_ops_pnt::library(library);
    });
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/test-set.lasair");
    let mut project = lsr_format::load(&dir).unwrap();
    let net = project.networks.remove(lsr_format::MAIN).unwrap();
    e.set_project_dir(Some(dir.clone()));
    e.load_project(net, project.packs).unwrap();
    // Ports of this run's own, so that two test runs (or a show test in
    // the app) do not take each other's packets.
    let (osc_port, dmx_port) = free_ports();
    let lights = e.network().node_by_name("lights").unwrap().id;
    e.edit(
        "port",
        [Edit::SetParam {
            node: lights,
            param: "port".into(),
            value: Some(Param::constant(json!(dmx_port))),
        }],
    )
    .unwrap();
    let mut maps = project.mappings;
    maps.osc.port = osc_port;
    let mut doc = lsr_format::show_test::load_show_test(&dir.join("show-test.toml")).unwrap();
    assert!(doc.timeline && doc.dmx_port == Some(16454));
    assert_eq!(doc.dmx_universes, [1, 2]);
    doc.dmx_port = Some(dmx_port);
    // The whole pass in four seconds, so that a short run reaches steps
    // of every kind.
    let squeeze = 4.0 / doc.length;
    doc.length = 4.0;
    for s in &mut doc.steps {
        s.at *= squeeze;
        if let lsr_format::show_test::Action::Set { over, .. }
        | lsr_format::show_test::Action::Osc { over, .. }
        | lsr_format::show_test::Action::Midi { over, .. } = &mut s.action
        {
            *over *= squeeze;
        }
    }
    // A MIDI port of this run's own, and the set's MIDI mappings (which
    // name the device "Lasair show test") for that port only, so that
    // two runs of this test, or a show test in the app, do not hear each
    // other. Where the system's MIDI service does not run, the set plays
    // without its controller.
    doc.midi_port = format!("Lasair show test {}", std::process::id());
    for m in &mut maps.mappings {
        if let lsr_format::mappings::Source::Midi { device, .. } = &mut m.source {
            assert_eq!(device, "Lasair show test");
            device.clone_from(&doc.midi_port);
        }
    }
    let midi = midi_service();
    if !midi {
        eprintln!("no MIDI service here: the set plays without its MIDI steps");
        doc.steps
            .retain(|s| !matches!(s.action, lsr_format::show_test::Action::Midi { .. }));
    }

    // A `set` on a parameter that a mapping or the timeline writes would
    // count as done and move nothing: such a script is refused.
    let timeline = project.timeline.expect("the set has a timeline");
    let refused = |set: &str| {
        let doc = show_test_from_str(&format!(
            "format = 1\nlength = 4.0\n[[step]]\nat = 1.0\nset = {set}"
        ))
        .unwrap();
        let opts = Options {
            seconds: 1.0,
            warmup: 0.1,
            windows: false,
        };
        Run::new(&doc, opts, &e, &maps, Some(&timeline)).unwrap_err()
    };
    assert_eq!(
        refused("{ node = \"deck\", param = \"master\", value = 1 }"),
        "step at 1 s (set): `deck.master` is moved by a mapping: send to the mapping with an \
         osc step; a `set` would move nothing"
    );
    assert!(
        refused("{ node = \"master_grade\", param = \"saturation\", value = 1 }")
            .contains("`master_grade.saturation` is keyed on the timeline")
    );

    let mut e = e.on_thread(Instant::now(), || {});
    // What the Mappings and Timeline tabs give the show in the app.
    e.control(ControlCommand::Hub(lsr_io::mapping::ControlHub::default()));
    e.control(ControlCommand::Settings(ControlSettings {
        local: true,
        ..ControlSettings::default()
    }));
    e.control(ControlCommand::Mappings {
        doc: Box::new(maps.clone()),
        name: "Test set".into(),
        fresh: true,
    });
    e.set_timeline(timeline.clone(), true);

    let opts = Options {
        // One pass and the start of the next, which ends before its
        // first `/set/fx2` and before its first MIDI (at 4.22 s): the
        // controller's last messages of the first pass (3.9 s) have long
        // arrived when the outcome is read.
        seconds: 4.2,
        warmup: 1.0,
        windows: false,
    };
    let mut run = Run::new(&doc, opts, &e, &maps, Some(&timeline)).unwrap();
    play(&mut run, &mut e);
    // Had the show's mappings written nothing, every address the script
    // sent to would be named.
    assert_eq!(
        run.performer.unheard(&[]),
        ["/set/crossfader", "/set/fx1", "/set/master", "/set/fx2"]
    );
    let (outcome, _rows) = run.finish(&mut e, "test-set", "test", "test");

    assert_eq!(outcome.deck, Some((8, 64)), "8 layers, 64 clips");
    assert_eq!(outcome.problems, Vec::<String>::new());
    assert_eq!(outcome.errors, Vec::<String>::new());
    let done = |kind: &str| {
        outcome
            .steps
            .iter()
            .find(|(k, _)| *k == kind)
            .map_or(0, |(_, n)| *n)
    };
    // One whole pass: 8 columns, and what goes between them.
    assert!(done("column") >= 8, "{:?}", outcome.steps);
    assert!(done("press") >= 32 && done("release") >= 8);
    assert!(done("osc") >= 32 && done("set") >= 8);
    assert!(!midi || done("midi") >= 32, "{:?}", outcome.steps);
    assert_eq!((done("stop"), done("stop_all")), (1, 1));
    assert!(outcome.frames.measured > 0);
    // A software GPU makes too few frames in three seconds for the rest
    // to have happened.
    if outcome.frames.measured < 30 {
        eprintln!(
            "only {} frames: not judged further",
            outcome.frames.measured
        );
        return;
    }
    assert_eq!(but_speed(&outcome), Vec::<String>::new());
    assert_eq!(outcome.timeline, Some(true), "the timeline played");
    // OSC arrived through the mappings: the last `/set/fx2` of the pass
    // set the Pack's promoted Amount to 0.8.
    let (_, universes) = outcome.dmx.as_ref().expect("the script has a fixture");
    let seen: Vec<u16> = universes.iter().map(|(u, _)| *u).collect();
    assert_eq!(seen, [1, 2], "both universes of the patch arrived");
    for (u, seen) in universes {
        assert!(seen.packets >= 3, "universe {u}: {seen:?}");
        assert!(seen.changes >= 1, "universe {u} moved: {seen:?}");
        assert!(seen.slots >= 32, "universe {u}: {seen:?}");
    }
    let written = e.control_written();
    let fx2 = written
        .iter()
        .find(|(t, _)| t.param == "amount")
        .expect("the mapping on the Pack's Amount wrote");
    assert!((fx2.1 - 0.8).abs() < 1e-6, "{written:?}");
    if midi {
        // MIDI arrived through the mappings: the fader came back up to
        // 102 of 127, and the pad was let go, which plays clip 0.
        let wrote = |param: &str| written.iter().find(|(t, _)| t.param == param).map(|w| w.1);
        let level = wrote("opacity2").expect("the fader's mapping wrote");
        assert!((level - 102.0 / 127.0).abs() < 1e-6, "{written:?}");
        assert_eq!(wrote("target"), Some(0.0), "{written:?}");
    }
    assert!(!e.show_stopped());
}

#[test]
fn the_command_line_is_read() {
    let take = |line: &[&str]| {
        let mut args: Vec<String> = line.iter().map(|s| (*s).to_owned()).collect();
        ShowTestArgs::take(&mut args).map(|t| (t, args))
    };
    // Without the flag nothing is taken.
    assert_eq!(
        take(&["--smoke", "5"]),
        Ok((None, vec!["--smoke".into(), "5".into()]))
    );
    let (test, rest) = take(&["--show-test"]).unwrap();
    assert_eq!(
        test,
        Some(ShowTestArgs {
            script: None,
            seconds: DEFAULT_SECONDS,
            warmup: DEFAULT_WARMUP,
            out: "show-test".into(),
        })
    );
    assert!(rest.is_empty());
    let (test, rest) = take(&[
        "--kiosk",
        "--show-test",
        "set.toml",
        "--minutes",
        "2",
        "--seconds",
        "30",
        "--warmup",
        "5",
        "--out",
        "runs/a",
    ])
    .unwrap();
    assert_eq!(
        test,
        Some(ShowTestArgs {
            script: Some("set.toml".into()),
            seconds: 150.0,
            warmup: 5.0,
            out: "runs/a".into(),
        })
    );
    assert_eq!(rest, ["--kiosk"], "other flags are left for the app");
    assert!(
        take(&["--show-test", "--minutes"])
            .unwrap_err()
            .contains("needs a value")
    );
    assert!(
        take(&["--show-test", "--minutes", "x"])
            .unwrap_err()
            .contains("a number")
    );
    assert!(
        take(&["--show-test", "--seconds", "5", "--warmup", "5"])
            .unwrap_err()
            .contains("longer than its warm-up")
    );
}
