//! The project loader on arbitrary text: every reader of a project folder
//! (`project.toml`, networks, Packs, mappings, timeline, wedges, the media
//! bin index) must return a value or an error, and what loads must save
//! and load back to the same value and text (CLAUDE.md rule 8). The first
//! byte picks the reader; the rest is the file. The in-tree twin with a
//! fixed seed is `crates/lsr-format/tests/loader_fuzz.rs`.

#![no_main]

use std::fmt::Debug;

use libfuzzer_sys::fuzz_target;
use lsr_format::FormatError;
use lsr_format::batch::{wedge_from_str, wedge_to_string};
use lsr_format::media_bin::{bin_from_str, bin_to_string};

fn round_trip<T: PartialEq + Debug>(
    text: &str,
    from: impl Fn(&str) -> Result<T, FormatError>,
    to: impl Fn(&T) -> Result<String, FormatError>,
) {
    let Ok(a) = from(text) else { return };
    let saved = to(&a).expect("what loads can be saved");
    let b = from(&saved).expect("what was saved loads");
    assert_eq!(a, b, "loads back as the same value");
    assert_eq!(
        saved,
        to(&b).expect("saves again"),
        "saves as the same text"
    );
}

/// One input: the first byte picks the reader, the rest is its text.
pub fn run(data: &[u8]) {
    let Some((&which, rest)) = data.split_first() else {
        return;
    };
    let text = String::from_utf8_lossy(rest);
    match which % 7 {
        0 => round_trip(&text, lsr_format::project_from_str, |p| {
            Ok(lsr_format::project_to_string(p))
        }),
        1 => round_trip(
            &text,
            lsr_format::network_from_str,
            lsr_format::network_to_string,
        ),
        2 => round_trip(&text, lsr_format::pack_from_str, lsr_format::pack_to_string),
        3 => round_trip(
            &text,
            lsr_format::mappings_from_str,
            lsr_format::mappings_to_string,
        ),
        4 => round_trip(
            &text,
            lsr_format::timeline_from_str,
            lsr_format::timeline_to_string,
        ),
        5 => {
            round_trip(&text, wedge_from_str, wedge_to_string);
            // A wedge that passes its check expands into work items.
            if let Ok(w) = wedge_from_str(&text)
                && w.check().is_ok()
            {
                assert!(w.items().len() <= lsr_format::batch::MAX_ITEMS);
            }
        }
        _ => round_trip(&text, bin_from_str, bin_to_string),
    }
}

fuzz_target!(|data: &[u8]| run(data));
