//! The script of a show test as a TOML file (`show-test.toml`, M3 AC1,
//! docs/show-test.md): what `lasair show-test` does to the project while
//! it times the show.
//!
//! ```toml
//! format = 1
//! length = 64.0
//! timeline = true
//! dmx_port = 16454
//!
//! [[step]]
//! at = 0.0
//! column = 0
//!
//! [[step]]
//! at = 2.0
//! press = { layer = "accents", clip = 1 }
//!
//! [[step]]
//! at = 2.5
//! release = { layer = "accents", clip = 1 }
//!
//! [[step]]
//! at = 8.0
//! set = { node = "deck", param = "crossfader", value = 1.0, over = 4.0 }
//!
//! [[step]]
//! at = 16.0
//! osc = { address = "/set/master", from = 1.0, value = 0.3, over = 2.0 }
//!
//! [[step]]
//! at = 20.0
//! midi = { cc = 7, from = 0, value = 127, over = 2.0 }
//!
//! [[step]]
//! at = 24.0
//! midi = { note = 60, velocity = 100, channel = 10 }
//! ```
//!
//! - `length` is one pass of the steps in seconds; the pass repeats until
//!   the run ends. `at` is a step's time in the pass.
//! - A step does one thing: `column` (launch a column), `press` and
//!   `release` (a clip, as its launch mode has it), `stop` (a layer),
//!   `stop_all = true`, `set` (move a number parameter to `value`, at once
//!   or over `over` seconds, as dragging its slider does), `osc` (send
//!   one number to the show's own OSC input, at once or as a ramp from
//!   `from`) or `midi` (send a control change, at once or as a ramp, or a
//!   note, on a MIDI port the test makes; `velocity = 0` lets the note
//!   go; `channel` is 1 to 16, 1 when left out).
//! - Layers and nodes go by name, clips and columns by index from 0, as in
//!   a layer's `clip0` … `clip15` inputs.
//! - `timeline = true` plays the project's timeline during the test.
//!   `dmx_port` has the test listen for Art-Net on that UDP port of this
//!   computer, as the fixture the show's DMX goes to.
//!   `dmx_universes = [1, 2]` names the universes that must arrive there.
//!   `midi_port = "nanoKONTROL2 test"` names the MIDI port the test makes
//!   for its `midi` steps (without it, "Lasair show test"), so that a
//!   project's mappings for a named device hear the test.
//! - The file is written by hand and only read: the app never saves it.
//!   Unknown keys are rejected.

use toml_edit::{DocumentMut, Item, TableLike};

use crate::FormatError;
use crate::mappings::MidiControl;
use crate::network::{check_format, invalid, only_keys, required_str, table_like, tables};

/// File name inside the project folder.
pub const FILE: &str = "show-test.toml";

/// The name of the MIDI port a test makes when its script names none.
pub const MIDI_PORT: &str = "Lasair show test";

/// Clips per layer and layers per deck (`img.layer`, `img.mixer`).
const SLOTS: u64 = 16;

/// A show test's script.
#[derive(Debug, Clone, PartialEq)]
pub struct ShowTestDoc {
    /// One pass of the steps, in seconds.
    pub length: f64,
    /// Play the project's timeline.
    pub timeline: bool,
    /// Listen for Art-Net on this UDP port of this computer.
    pub dmx_port: Option<u16>,
    /// The universes that must arrive on `dmx_port`.
    pub dmx_universes: Vec<u16>,
    /// The name of the MIDI port the test makes for its `midi` steps.
    pub midi_port: String,
    /// By time; steps at one time keep the file's order.
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// Seconds into the pass.
    pub at: f64,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Column(usize),
    Press {
        layer: String,
        clip: usize,
    },
    Release {
        layer: String,
        clip: usize,
    },
    Stop {
        layer: String,
    },
    StopAll,
    /// Moves a number parameter to `value` over `over` seconds (0: at
    /// once) from what it is.
    Set {
        node: String,
        param: String,
        value: f64,
        over: f64,
    },
    /// Sends one number to `address`: `value` at once, or a ramp to it
    /// over `over` seconds from `from` (absent: from what the test sent
    /// there last).
    Osc {
        address: String,
        value: f64,
        from: Option<f64>,
        over: f64,
    },
    /// Sends MIDI on the test's own port: a control change or a note
    /// (never a pitch bend). `value` is the controller's value or the
    /// note's velocity, 0 to 127; velocity 0 lets the note go. A control
    /// change can be a ramp, as `Osc` is; a note has no `from` or `over`.
    Midi {
        control: MidiControl,
        /// 1 to 16.
        channel: u8,
        value: u8,
        from: Option<u8>,
        over: f64,
    },
}

impl Action {
    /// The key that names the action in the file.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Column(_) => "column",
            Self::Press { .. } => "press",
            Self::Release { .. } => "release",
            Self::Stop { .. } => "stop",
            Self::StopAll => "stop_all",
            Self::Set { .. } => "set",
            Self::Osc { .. } => "osc",
            Self::Midi { .. } => "midi",
        }
    }

    /// How long the action takes, in seconds.
    pub fn over(&self) -> f64 {
        match self {
            Self::Set { over, .. } | Self::Osc { over, .. } | Self::Midi { over, .. } => *over,
            _ => 0.0,
        }
    }
}

const ACTIONS: [&str; 8] = [
    "column", "press", "release", "stop", "stop_all", "set", "osc", "midi",
];

/// A finite number (TOML integer or float).
fn number(t: &dyn TableLike, key: &str, at: &str) -> Result<f64, FormatError> {
    t.get(key)
        .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
        .filter(|v| v.is_finite())
        .ok_or_else(|| invalid(format!("{at}: `{key}` must be a number")))
}

/// Seconds: a number from 0.
fn seconds(t: &dyn TableLike, key: &str, at: &str) -> Result<f64, FormatError> {
    let v = number(t, key, at)?;
    if v < 0.0 {
        return Err(invalid(format!("{at}: `{key}` must be 0 or more")));
    }
    Ok(v)
}

/// A clip or column index, 0 to 15.
fn index(item: Option<&Item>, key: &str, at: &str) -> Result<usize, FormatError> {
    item.and_then(Item::as_integer)
        .and_then(|v| u64::try_from(v).ok())
        .filter(|v| *v < SLOTS)
        .map(|v| v as usize)
        .ok_or_else(|| {
            invalid(format!(
                "{at}: `{key}` must be a whole number from 0 to {}",
                SLOTS - 1
            ))
        })
}

/// A whole number from `low` to `high`.
fn whole(t: &dyn TableLike, key: &str, low: u8, high: u8, at: &str) -> Result<u8, FormatError> {
    t.get(key)
        .and_then(Item::as_integer)
        .and_then(|v| u8::try_from(v).ok())
        .filter(|v| (low..=high).contains(v))
        .ok_or_else(|| {
            invalid(format!(
                "{at}: `{key}` must be a whole number from {low} to {high}"
            ))
        })
}

fn midi(item: &Item, at: &str) -> Result<Action, FormatError> {
    let t = table_like(item, at)?;
    let channel = if t.contains_key("channel") {
        whole(t, "channel", 1, 16, at)?
    } else {
        1
    };
    match (t.contains_key("cc"), t.contains_key("note")) {
        (true, false) => {
            only_keys(t, &["cc", "value", "from", "over", "channel"], at)?;
            Ok(Action::Midi {
                control: MidiControl::Cc(whole(t, "cc", 0, 127, at)?),
                channel,
                value: whole(t, "value", 0, 127, at)?,
                from: if t.contains_key("from") {
                    Some(whole(t, "from", 0, 127, at)?)
                } else {
                    None
                },
                over: if t.contains_key("over") {
                    seconds(t, "over", at)?
                } else {
                    0.0
                },
            })
        }
        (false, true) => {
            only_keys(t, &["note", "velocity", "channel"], at)?;
            Ok(Action::Midi {
                control: MidiControl::Note(whole(t, "note", 0, 127, at)?),
                channel,
                value: whole(t, "velocity", 0, 127, at)?,
                from: None,
                over: 0.0,
            })
        }
        _ => Err(invalid(format!(
            "{at}: give `cc` (a controller's number, with `value`) or `note` (with `velocity`)"
        ))),
    }
}

fn clip(item: &Item, at: &str) -> Result<(String, usize), FormatError> {
    let t = table_like(item, at)?;
    only_keys(t, &["layer", "clip"], at)?;
    Ok((
        required_str(t, "layer", at)?.to_owned(),
        index(t.get("clip"), "clip", at)?,
    ))
}

fn action(key: &str, item: &Item, at: &str) -> Result<Action, FormatError> {
    let at = &format!("{at}, {key}");
    Ok(match key {
        "column" => Action::Column(index(Some(item), key, at)?),
        "press" => {
            let (layer, clip) = clip(item, at)?;
            Action::Press { layer, clip }
        }
        "release" => {
            let (layer, clip) = clip(item, at)?;
            Action::Release { layer, clip }
        }
        "stop" => Action::Stop {
            layer: item
                .as_str()
                .ok_or_else(|| invalid(format!("{at}: expected a layer's name")))?
                .to_owned(),
        },
        "stop_all" => {
            if item.as_bool() != Some(true) {
                return Err(invalid(format!("{at}: write `stop_all = true`")));
            }
            Action::StopAll
        }
        "set" => {
            let t = table_like(item, at)?;
            only_keys(t, &["node", "param", "value", "over"], at)?;
            Action::Set {
                node: required_str(t, "node", at)?.to_owned(),
                param: required_str(t, "param", at)?.to_owned(),
                value: number(t, "value", at)?,
                over: if t.contains_key("over") {
                    seconds(t, "over", at)?
                } else {
                    0.0
                },
            }
        }
        "midi" => midi(item, at)?,
        _ => {
            let t = table_like(item, at)?;
            only_keys(t, &["address", "value", "from", "over"], at)?;
            let address = required_str(t, "address", at)?;
            if !address.starts_with('/') || address.len() < 2 {
                return Err(invalid(format!(
                    "{at}: `address` must start with `/`, like \"/set/master\""
                )));
            }
            Action::Osc {
                address: address.to_owned(),
                value: number(t, "value", at)?,
                from: if t.contains_key("from") {
                    Some(number(t, "from", at)?)
                } else {
                    None
                },
                over: if t.contains_key("over") {
                    seconds(t, "over", at)?
                } else {
                    0.0
                },
            }
        }
    })
}

/// Reads a script.
pub fn show_test_from_str(source: &str) -> Result<ShowTestDoc, FormatError> {
    let doc: DocumentMut = source
        .parse()
        .map_err(|e: toml_edit::TomlError| invalid(e.to_string().trim_end().to_owned()))?;
    let root = doc.as_table();
    only_keys(
        root,
        &[
            "format",
            "length",
            "timeline",
            "dmx_port",
            "dmx_universes",
            "midi_port",
            "step",
        ],
        "the file",
    )?;
    check_format(root)?;
    let length = number(root, "length", "the file")?;
    if length <= 0.0 {
        return Err(invalid("the file: `length` must be above 0".into()));
    }
    let timeline = match root.get("timeline") {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| invalid("the file: `timeline` must be true or false".into()))?,
    };
    let dmx_port = match root.get("dmx_port") {
        None => None,
        Some(v) => Some(
            v.as_integer()
                .and_then(|p| u16::try_from(p).ok())
                .filter(|p| *p > 0)
                .ok_or_else(|| {
                    invalid("the file: `dmx_port` must be a port from 1 to 65535".into())
                })?,
        ),
    };
    let dmx_universes = match root.get("dmx_universes") {
        None => Vec::new(),
        Some(v) => {
            // Art-Net has 15 bits of universe.
            let list: Option<Vec<u16>> = v.as_array().and_then(|a| {
                a.iter()
                    .map(|u| {
                        u.as_integer()
                            .and_then(|u| u16::try_from(u).ok())
                            .filter(|u| *u < 0x8000)
                    })
                    .collect()
            });
            let list = list.ok_or_else(|| {
                invalid(
                    "the file: `dmx_universes` must be a list of universes from 0 to 32767".into(),
                )
            })?;
            if dmx_port.is_none() {
                return Err(invalid(
                    "the file: `dmx_universes` needs `dmx_port`, the port the test listens on"
                        .into(),
                ));
            }
            list
        }
    };
    let midi_port = match root.get("midi_port") {
        None => MIDI_PORT.to_owned(),
        Some(v) => v
            .as_str()
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| invalid("the file: `midi_port` must be a name".into()))?
            .to_owned(),
    };
    let mut steps = Vec::new();
    for (i, t) in tables(root.get("step"), "step")?.into_iter().enumerate() {
        let at_step = format!("step {}", i + 1);
        let mut keys = vec!["at"];
        keys.extend(ACTIONS);
        only_keys(t, &keys, &at_step)?;
        let at = seconds(t, "at", &at_step)?;
        let mut given = ACTIONS.iter().filter(|k| t.contains_key(k));
        let (Some(key), None) = (given.next(), given.next()) else {
            return Err(invalid(format!(
                "{at_step}: a step does one thing: give one of {}",
                ACTIONS.join(", ")
            )));
        };
        let action = action(key, t.get(key).expect("the key is there"), &at_step)?;
        if at + action.over() > length || at >= length {
            return Err(invalid(format!(
                "{at_step}: it must be over within the pass (`length` is {length} s)"
            )));
        }
        steps.push(Step { at, action });
    }
    // Stable: steps at one time keep the file's order.
    steps.sort_by(|a, b| a.at.total_cmp(&b.at));
    Ok(ShowTestDoc {
        length,
        timeline,
        dmx_port,
        dmx_universes,
        midi_port,
        steps,
    })
}

/// Reads the script at `path`.
pub fn load_show_test(path: &std::path::Path) -> Result<ShowTestDoc, FormatError> {
    let source = std::fs::read_to_string(path).map_err(|source| FormatError::Io {
        path: path.to_owned(),
        source,
    })?;
    let file = path
        .file_name()
        .map_or_else(|| FILE.into(), |n| n.to_string_lossy().into_owned());
    show_test_from_str(&source).map_err(|e| e.in_file(&file))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &str = r#"
format = 1
length = 64
timeline = true
dmx_port = 16454
dmx_universes = [1, 2]

[[step]]
at = 8.0
set = { node = "deck", param = "crossfader", value = 1.0, over = 4.0 }

[[step]]
at = 0
column = 0

[[step]]
at = 2.0
press = { layer = "accents", clip = 1 }

[[step]]
at = 2.0
release = { layer = "accents", clip = 1 }

[[step]]
at = 3.5
stop = "accents"

[[step]]
at = 4
stop_all = true

[[step]]
at = 16.0
osc = { address = "/set/master", from = 1.0, value = 0.3, over = 2.0 }

[[step]]
at = 20.0
osc = { address = "/set/fx1", value = 1 }

[[step]]
at = 24.0
midi = { cc = 7, from = 0, value = 127, over = 2.0 }

[[step]]
at = 28.0
midi = { note = 60, velocity = 100, channel = 10 }

[[step]]
at = 28.5
midi = { note = 60, velocity = 0, channel = 10 }
"#;

    #[test]
    fn a_script_reads_with_its_steps_in_time_order() {
        let doc = show_test_from_str(SCRIPT).unwrap();
        assert_eq!(doc.length, 64.0);
        assert!(doc.timeline);
        assert_eq!(doc.dmx_port, Some(16454));
        assert_eq!(doc.dmx_universes, [1, 2]);
        let kinds: Vec<(f64, &str)> = doc.steps.iter().map(|s| (s.at, s.action.kind())).collect();
        assert_eq!(
            kinds,
            [
                (0.0, "column"),
                // Two steps at one time keep the file's order.
                (2.0, "press"),
                (2.0, "release"),
                (3.5, "stop"),
                (4.0, "stop_all"),
                (8.0, "set"),
                (16.0, "osc"),
                (20.0, "osc"),
                (24.0, "midi"),
                (28.0, "midi"),
                (28.5, "midi"),
            ]
        );
        assert_eq!(
            doc.steps[1].action,
            Action::Press {
                layer: "accents".into(),
                clip: 1
            }
        );
        assert_eq!(
            doc.steps[5].action,
            Action::Set {
                node: "deck".into(),
                param: "crossfader".into(),
                value: 1.0,
                over: 4.0
            }
        );
        assert_eq!(
            doc.steps[6].action,
            Action::Osc {
                address: "/set/master".into(),
                value: 0.3,
                from: Some(1.0),
                over: 2.0
            }
        );
        assert_eq!(
            doc.steps[7].action,
            Action::Osc {
                address: "/set/fx1".into(),
                value: 1.0,
                from: None,
                over: 0.0
            }
        );
        assert_eq!(
            doc.steps[8].action,
            Action::Midi {
                control: MidiControl::Cc(7),
                channel: 1,
                value: 127,
                from: Some(0),
                over: 2.0
            }
        );
        assert_eq!(
            doc.steps[9].action,
            Action::Midi {
                control: MidiControl::Note(60),
                channel: 10,
                value: 100,
                from: None,
                over: 0.0
            }
        );
    }

    #[test]
    fn a_script_needs_only_its_length() {
        let doc = show_test_from_str("format = 1\nlength = 10.0\n").unwrap();
        assert!(!doc.timeline && doc.dmx_port.is_none() && doc.steps.is_empty());
        assert!(doc.dmx_universes.is_empty());
        assert_eq!(doc.midi_port, MIDI_PORT);
        let named = show_test_from_str("format = 1\nlength = 1\nmidi_port = \"pads test\"\n");
        assert_eq!(named.unwrap().midi_port, "pads test");
    }

    #[test]
    fn mistakes_are_named() {
        let bad = |body: &str| {
            show_test_from_str(&format!("format = 1\n{body}"))
                .unwrap_err()
                .to_string()
        };
        assert!(bad("").contains("`length` must be a number"));
        assert!(bad("length = 0").contains("above 0"));
        assert!(bad("length = 8\nloop = true").contains("unknown key `loop`"));
        assert!(bad("length = 8\ndmx_port = 70000").contains("`dmx_port`"));
        assert!(bad("length = 8\ndmx_universes = [1]").contains("needs `dmx_port`"));
        assert!(
            bad("length = 8\ndmx_port = 16454\ndmx_universes = [1, 40000]")
                .contains("from 0 to 32767")
        );
        assert!(bad("length = 8\ndmx_port = 16454\ndmx_universes = 1").contains("a list"));
        assert!(bad("length = 8\nmidi_port = \" \"").contains("`midi_port` must be a name"));
        let step = |s: &str| bad(&format!("length = 8\n[[step]]\n{s}"));
        assert!(step("column = 0").contains("step 1: `at` must be a number"));
        assert!(step("at = -1\ncolumn = 0").contains("0 or more"));
        assert!(step("at = 1").contains("a step does one thing"));
        assert!(step("at = 1\ncolumn = 0\nstop_all = true").contains("a step does one thing"));
        assert!(step("at = 1\ncolumn = 16").contains("from 0 to 15"));
        assert!(step("at = 1\npress = { layer = \"a\" }").contains("`clip`"));
        assert!(step("at = 1\npress = { layer = \"a\", clip = 0, hold = 1 }").contains("`hold`"));
        assert!(step("at = 1\nstop = 3").contains("a layer's name"));
        assert!(step("at = 1\nstop_all = false").contains("stop_all = true"));
        assert!(step("at = 1\nset = { node = \"a\", param = \"p\" }").contains("`value`"));
        assert!(
            step("at = 1\nosc = { address = \"master\", value = 1 }").contains("start with `/`")
        );
        assert!(step("at = 1\nmidi = { value = 1 }").contains("give `cc`"));
        assert!(step("at = 1\nmidi = { cc = 1, note = 2, value = 1 }").contains("give `cc`"));
        assert!(step("at = 1\nmidi = { cc = 128, value = 1 }").contains("`cc` must be a whole"));
        assert!(step("at = 1\nmidi = { cc = 7, value = 0.5 }").contains("from 0 to 127"));
        assert!(step("at = 1\nmidi = { cc = 7 }").contains("`value`"));
        assert!(step("at = 1\nmidi = { cc = 7, value = 1, channel = 0 }").contains("from 1 to 16"));
        assert!(step("at = 1\nmidi = { note = 60 }").contains("`velocity`"));
        // A note is pressed or let go: it has no ramp.
        assert!(step("at = 1\nmidi = { note = 60, velocity = 9, over = 1 }").contains("`over`"));
        assert!(step("at = 7\nmidi = { cc = 7, value = 1, over = 2 }").contains("within the pass"));
        // A step must be over within the pass.
        assert!(step("at = 8\ncolumn = 0").contains("within the pass"));
        assert!(
            step("at = 6\nset = { node = \"a\", param = \"p\", value = 1, over = 3 }")
                .contains("within the pass")
        );
    }
}
