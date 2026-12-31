use super::mappings::*;
use super::*;
use lsr_core::graph::NodeId;

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n.max(1)
    }
    fn float(&mut self) -> f64 {
        (self.next(20_001) as f64 - 10_000.0) / 37.0
    }
}

const NAMES: [&str; 5] = [
    "",
    "nanoKONTROL2",
    "a \"quoted\" name",
    "émoji ✨",
    "line\nbreak",
];

fn random_mappings(rng: &mut Rng) -> Mappings {
    let mut m = Mappings::default();
    if rng.next(2) == 0 {
        m.osc = OscSettings {
            port: rng.next(65_536) as u16,
            oscquery: rng.next(2) == 0,
            oscquery_port: rng.next(65_536) as u16,
        };
    }
    if rng.next(2) == 0 {
        let button = |rng: &mut Rng| {
            let n = rng.next(128) as u8;
            if rng.next(2) == 0 {
                PadButton::Note(n)
            } else {
                PadButton::Cc(n)
            }
        };
        let maybe = |rng: &mut Rng| (rng.next(2) == 0).then(|| button(rng));
        let buttons = |rng: &mut Rng| (0..rng.next(5)).map(|_| button(rng)).collect();
        m.pad_grid = Some(PadGrid {
            device: if rng.next(2) == 0 {
                String::new()
            } else {
                format!("pads {}", rng.next(9))
            },
            channel: (rng.next(2) == 0).then(|| 1 + rng.next(16) as u8),
            rows: 1 + rng.next(16) as u8,
            columns: 1 + rng.next(16) as u8,
            first: rng.next(128) as u8,
            row_step: (rng.next(129) as i16 - 64) as i8,
            layer_offset: rng.next(1024) as u16,
            column_offset: rng.next(16) as u16,
            column_notes: buttons(rng),
            stop_notes: buttons(rng),
            stop_all: maybe(rng),
            page_up: maybe(rng),
            page_down: maybe(rng),
            page_left: maybe(rng),
            page_right: maybe(rng),
            lights: PadLights {
                empty: rng.next(128) as u8,
                clip: rng.next(128) as u8,
                queued: rng.next(128) as u8,
                playing: rng.next(128) as u8,
            },
        });
    }
    for _ in 0..rng.next(12) {
        let source = if rng.next(3) == 0 {
            Source::Osc {
                address: format!("/a/{}", rng.next(100)),
                arg: rng.next(4) as usize,
            }
        } else {
            Source::Midi {
                control: match rng.next(3) {
                    0 => MidiControl::Cc(rng.next(128) as u8),
                    1 => MidiControl::Note(rng.next(128) as u8),
                    _ => MidiControl::Bend,
                },
                channel: (rng.next(2) == 0).then(|| 1 + rng.next(16) as u8),
                device: NAMES[rng.next(NAMES.len() as u64) as usize].to_owned(),
            }
        };
        let target = Target {
            node: NodeId(rng.next(1000)),
            param: ["colour", "gamma", "x y", "rotation"][rng.next(4) as usize].to_owned(),
            component: (rng.next(2) == 0).then(|| rng.next(4) as usize),
        };
        let id = m.add(source, target, [rng.float(), rng.float()]);
        let x = m.mappings.iter_mut().find(|x| x.id == id).unwrap();
        x.input = [rng.float(), rng.float()];
        x.curve = match rng.next(3) {
            0 => Curve::Linear,
            1 => Curve::Exp(rng.float()),
            _ => Curve::Step(2 + rng.next(30) as u32),
        };
        x.mode = Mode::ALL[rng.next(4) as usize];
        x.pickup = rng.next(2) == 0;
    }
    // Deleting leaves gaps; IDs are never reused.
    if m.mappings.len() > 2 && rng.next(2) == 0 {
        let id = m.mappings[1].id;
        m.remove(id);
    }
    m
}

#[test]
fn random_mappings_round_trip_exactly_and_byte_stable() {
    let mut rng = Rng(0x5eed_1234_abcd);
    for _ in 0..300 {
        let m = random_mappings(&mut rng);
        let text = mappings_to_string(&m).unwrap();
        let back = mappings_from_str(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        assert_eq!(back, m, "{text}");
        assert_eq!(mappings_to_string(&back).unwrap(), text);
    }
}

#[test]
fn the_canonical_form_is_stable() {
    let mut m = Mappings::default();
    m.add(
        Source::Midi {
            control: MidiControl::Cc(7),
            channel: Some(1),
            device: "nanoKONTROL".into(),
        },
        Target {
            node: NodeId(3),
            param: "colour".into(),
            component: Some(0),
        },
        [0.0, 1.0],
    );
    let id = m.add(
        Source::Osc {
            address: "/fader/1".into(),
            arg: 0,
        },
        Target {
            node: NodeId(4),
            param: "gamma".into(),
            component: None,
        },
        [0.5, 2.0],
    );
    let x = m.mappings.iter_mut().find(|x| x.id == id).unwrap();
    x.curve = Curve::Exp(2.0);
    x.mode = Mode::Relative;
    x.pickup = true;
    let text = mappings_to_string(&m).unwrap();
    let expected = "\
# Lasair mappings: MIDI and OSC controls to parameters (docs/mappings.md).
# Targets refer to node IDs in networks/main.toml.
format = 1
next_id = 2

[[mapping]]
id = 0
source = { midi = \"cc\", number = 7, channel = 1, device = \"nanoKONTROL\" }
target = { node = 3, param = \"colour\", component = 0 }
input = [0.0, 127.0]
output = [0.0, 1.0]
curve = \"linear\"
mode = \"absolute\"
pickup = false

[[mapping]]
id = 1
source = { osc = \"/fader/1\", arg = 0 }
target = { node = 4, param = \"gamma\" }
input = [0.0, 1.0]
output = [0.5, 2.0]
curve = { exp = 2.0 }
mode = \"relative\"
pickup = true
";
    assert_eq!(text, expected);
}

#[test]
fn small_edits_are_small_diffs() {
    let mut rng = Rng(77);
    let mut m = random_mappings(&mut rng);
    while m.mappings.len() < 4 {
        m = random_mappings(&mut rng);
    }
    let before = mappings_to_string(&m).unwrap();
    m.mappings[2].pickup = !m.mappings[2].pickup;
    let after = mappings_to_string(&m).unwrap();
    let changed = before
        .lines()
        .zip(after.lines())
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(before.lines().count(), after.lines().count());
    assert_eq!(changed, 1, "{before}\n---\n{after}");
}

#[test]
fn hand_written_files_get_defaults() {
    let m = mappings_from_str(
        r#"
format = 1
[[mapping]]
id = 4
source = { midi = "bend" }
target = { node = 1, param = "x" }

[[mapping]]
id = 2
source.osc = "/x"
target.node = 2
target.param = "y"
curve = { step = 3 }
mode = "toggle"
"#,
    )
    .unwrap();
    assert_eq!(m.next_id, 5);
    assert_eq!(m.mappings[0].id, 2, "sorted by ID");
    assert_eq!(m.mappings[0].input, [0.0, 1.0]);
    assert_eq!(m.mappings[0].curve, Curve::Step(3));
    assert_eq!(m.mappings[0].mode, Mode::Toggle);
    let bend = &m.mappings[1];
    assert_eq!(bend.input, [-8192.0, 8191.0]);
    assert_eq!(bend.output, [0.0, 1.0]);
    assert_eq!(bend.curve, Curve::Linear);
    assert_eq!(bend.mode, Mode::Absolute);
    assert!(!bend.pickup);
    assert_eq!(
        bend.source,
        Source::Midi {
            control: MidiControl::Bend,
            channel: None,
            device: String::new()
        }
    );
}

#[test]
fn errors_say_what_and_where() {
    let cases = [
        ("format = 1\nnope = 1", "unknown key `nope`"),
        ("format = 2", "newer Lasair"),
        (
            "format = 1\n[[mapping]]\nid = 0\nsource = { midi = \"cc\" }\ntarget = { node = 1, param = \"x\" }",
            "mapping 0, source: `number` (0–127) is required",
        ),
        (
            "format = 1\n[[mapping]]\nid = 0\nsource = { midi = \"cc\", number = 1, channel = 0 }\ntarget = { node = 1, param = \"x\" }",
            "`channel` is 1–16",
        ),
        (
            "format = 1\n[[mapping]]\nid = 0\nsource = { osc = \"x\" }\ntarget = { node = 1, param = \"x\" }",
            "starts with `/`",
        ),
        (
            "format = 1\n[[mapping]]\nid = 0\nsource = { osc = \"/x\" }\ntarget = { node = 1, param = \"x\" }\ncurve = { step = 1 }",
            "`curve` is",
        ),
        (
            "format = 1\n[[mapping]]\nid = 0\nsource = { osc = \"/x\" }\ntarget = { node = 1, param = \"x\" }\nmode = \"latch\"",
            "`mode` is absolute",
        ),
        (
            "format = 1\n[[mapping]]\nid = 0\nsource = { osc = \"/x\" }\ntarget = { node = 1, param = \"x\" }\n[[mapping]]\nid = 0\nsource = { osc = \"/y\" }\ntarget = { node = 1, param = \"x\" }",
            "mapping 0: the ID is used twice",
        ),
        ("format = 1\n[osc]\nport = 70000", "port number"),
    ];
    for (text, want) in cases {
        let e = mappings_from_str(text).unwrap_err().to_string();
        assert!(e.contains(want), "{text:?}: {e}");
    }
}

#[test]
fn mutated_files_never_panic() {
    let mut rng = Rng(9);
    let mut m = random_mappings(&mut rng);
    while m.mappings.is_empty() {
        m = random_mappings(&mut rng);
    }
    let text = mappings_to_string(&m).unwrap();
    let bytes = text.as_bytes();
    for i in 0..2000 {
        let mut b = bytes.to_vec();
        let at = rng.next(b.len() as u64) as usize;
        match i % 3 {
            0 => b[at] = b"=[]{}\"0x-.,\n"[rng.next(12) as usize],
            1 => {
                b.remove(at);
            }
            _ => b.truncate(at),
        }
        if let Ok(s) = std::str::from_utf8(&b) {
            let _ = mappings_from_str(s);
        }
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lsr-mappings-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn projects_keep_their_mappings_and_old_projects_load_unchanged() {
    let dir = temp_dir("project");
    let mut p = Project::new("Mapped");
    save(&dir, &p).unwrap();
    assert!(
        !dir.join(mappings::FILE).exists(),
        "no mappings, no file: old projects stay as they were"
    );
    assert_eq!(load(&dir).unwrap().mappings, Mappings::default());

    p.mappings.add(
        Source::Osc {
            address: "/level".into(),
            arg: 1,
        },
        Target {
            node: NodeId(0),
            param: "gamma".into(),
            component: None,
        },
        [0.0, 2.0],
    );
    p.mappings.osc.oscquery = true;
    save(&dir, &p).unwrap();
    let back = load(&dir).unwrap();
    assert_eq!(back.mappings, p.mappings);

    // Removing every mapping (and OSC settings) removes the file.
    p.mappings = Mappings::default();
    save(&dir, &p).unwrap();
    assert!(!dir.join(mappings::FILE).exists());

    std::fs::write(dir.join(mappings::FILE), "format = 1\nbad = 1\n").unwrap();
    let e = load(&dir).unwrap_err().to_string();
    assert!(e.starts_with("mappings.toml: "), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Deleting every mapping keeps the file (with `next_id`), so a mapping
/// added after reopening does not take a deleted one's ID.
#[test]
fn ids_are_not_reused_after_deleting_every_mapping() {
    let dir = temp_dir("ids");
    let mut p = Project::new("Mapped");
    let target = Target {
        node: NodeId(0),
        param: "gamma".into(),
        component: None,
    };
    let osc = Source::Osc {
        address: "/level".into(),
        arg: 0,
    };
    let first = p.mappings.add(osc.clone(), target.clone(), [0.0, 1.0]);
    p.mappings.remove(first);
    assert!(!p.mappings.is_empty(), "an ID was handed out");
    save(&dir, &p).unwrap();
    assert!(dir.join(mappings::FILE).exists());
    let mut back = load(&dir).unwrap();
    assert_eq!(back.mappings, p.mappings);
    let second = back.mappings.add(osc, target, [0.0, 1.0]);
    assert_ne!(second, first, "IDs are never reused");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A pad grid's notes, and the file's limits on them (PRD A114).
#[test]
fn a_pad_grid_names_its_pads_and_is_checked() {
    let g = PadGrid::default();
    // Sixteen pads numbered 36..51 from the bottom left: layer 1 is the
    // top row.
    assert_eq!(
        (g.note(0, 0), g.note(0, 3), g.note(3, 0)),
        (Some(48), Some(51), Some(36))
    );
    assert_eq!(g.pad(37), Some((3, 1)));
    assert_eq!(g.pad(52), None);
    let mut up = g.clone();
    up.first = 120;
    up.row_step = 8;
    assert_eq!(up.note(1, 0), None, "past 127 is no note");
    for bad in [
        "rows = 0",
        "rows = 17",
        "channel = 0",
        "row_step = 65",
        "first = 128",
        "stop_notes = [1, 200]",
        "lights = { dim = 3 }",
        "column_offset = 16",
        "colour = 1",
    ] {
        let text = format!("format = 1\nnext_id = 0\n[pad_grid]\n{bad}\n");
        assert!(mappings_from_str(&text).is_err(), "{bad}");
    }
    let text = "format = 1\nnext_id = 0\n[pad_grid]\ndevice = \"pads\"\n";
    let m = mappings_from_str(text).unwrap();
    assert_eq!(
        m.pad_grid,
        Some(PadGrid {
            device: "pads".into(),
            ..PadGrid::default()
        })
    );
}

/// Files from before CC buttons and paging are written back unchanged,
/// and so are the new keys.
#[test]
fn pad_buttons_are_notes_or_ccs_and_old_files_stay_as_they_are() {
    let old = "\
# Lasair mappings: MIDI and OSC controls to parameters (docs/mappings.md).
# Targets refer to node IDs in networks/main.toml.
format = 1
next_id = 0

[pad_grid]
device = \"pads\"
channel = 10
rows = 4
columns = 4
first = 48
row_step = -4
layer_offset = 0
column_offset = 0
column_notes = [60, 61]
stop_notes = [64]
stop_all = 68
lights = { empty = 0, clip = 32, queued = 64, playing = 127 }
";
    let m = mappings_from_str(old).unwrap();
    assert_eq!(mappings_to_string(&m).unwrap(), old);

    let new = old
        .replace("[60, 61]", "[60, \"cc61\"]")
        .replace("[64]", "[\"cc0\", \"cc127\"]")
        .replace(
            "stop_all = 68\n",
            "stop_all = \"cc68\"\npage_up = \"cc104\"\npage_down = 105\n\
             page_left = \"cc106\"\npage_right = \"cc107\"\n",
        );
    let m = mappings_from_str(&new).unwrap();
    let g = m.pad_grid.as_ref().unwrap();
    assert_eq!(g.column_notes, [PadButton::Note(60), PadButton::Cc(61)]);
    assert_eq!(g.stop_all, Some(PadButton::Cc(68)));
    assert_eq!(g.page_up, Some(PadButton::Cc(104)));
    assert_eq!(g.page_down, Some(PadButton::Note(105)));
    assert_eq!(mappings_to_string(&m).unwrap(), new);

    for bad in [
        "\"cc128\"",
        "\"cc\"",
        "\"cc+1\"",
        "\"cc 1\"",
        "\"CC1\"",
        "\"60\"",
        "\"note1\"",
        "128",
        "-1",
        "1.0",
        "true",
    ] {
        for (key, value) in [
            ("page_up", bad.to_owned()),
            ("stop_all", bad.to_owned()),
            ("column_notes", format!("[1, {bad}]")),
        ] {
            let text = format!("format = 1\n[pad_grid]\n{key} = {value}\n");
            let e = mappings_from_str(&text).unwrap_err().to_string();
            assert!(
                e.contains(&format!("`{key}`")) && e.contains("\"cc0\" to \"cc127\""),
                "{key} = {value}: {e}"
            );
        }
    }
    // The grid's own pads stay notes.
    assert!(mappings_from_str("format = 1\n[pad_grid]\nfirst = \"cc1\"\n").is_err());
}

/// A project whose mappings are only a pad grid keeps its `mappings.toml`.
#[test]
fn a_pad_grid_alone_is_not_empty() {
    let mut m = Mappings::default();
    assert!(m.is_empty());
    m.pad_grid = Some(PadGrid::default());
    assert!(!m.is_empty());
}
