//! Deterministic fuzzing of the project loader with damaged copies of every
//! project and Pack in `examples/` and `packs/`. Project folders come from
//! other people, so damage must give an error, never a panic, a hang or a
//! huge allocation (a counting allocator watches every allocation in this
//! test binary); and whatever loads must save and load back to the same
//! value and the same text (CLAUDE.md rule 8).
//!
//! `LSR_FUZZ_ROUNDS` sets the number of cases; `LSR_FUZZ_SEED` the seed.
//! A failing case prints its seed, case number and input.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use lsr_format::batch::{MAX_ITEMS, wedge_from_str, wedge_to_string};
use lsr_format::media_bin::{bin_from_str, bin_to_string};
use lsr_format::{
    FormatError, Project, mappings_from_str, mappings_to_string, network_from_str,
    network_to_string, pack_from_str, pack_to_string, project_from_str, project_to_string,
    timeline_from_str, timeline_to_string,
};

struct Watch;

static LARGEST: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Watch {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LARGEST.fetch_max(layout.size(), Ordering::Relaxed);
        // SAFETY: forwarded unchanged to the system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        LARGEST.fetch_max(new, Ordering::Relaxed);
        // SAFETY: forwarded unchanged to the system allocator.
        unsafe { System.realloc(ptr, layout, new) }
    }
}

#[global_allocator]
static ALLOC: Watch = Watch;

/// The largest single allocation one case may make. Inputs are at most a
/// few hundred kilobytes.
const CAP: usize = 64 << 20;

/// A case that has not finished in this long hangs.
const DEADLINE: Duration = Duration::from_secs(20);

/// The tests share `LARGEST`: one at a time.
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

fn env_or(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Which file a text is, so which parser reads it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Project,
    Network,
    Pack,
    Mappings,
    Timeline,
    Wedge,
    Bin,
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            walk(&p, out);
        } else {
            out.push(p);
        }
    }
}

fn kind_of(path: &Path) -> Option<Kind> {
    let name = path.file_name()?.to_str()?;
    let parent = path.parent()?.file_name()?.to_str()?;
    Some(match (parent, name) {
        (_, "project.toml") => Kind::Project,
        ("networks", n) if n.ends_with(".toml") => Kind::Network,
        (_, "network.toml") => Kind::Network,
        (_, "pack.toml") => Kind::Pack,
        (_, "timeline.toml") => Kind::Timeline,
        (_, "mappings.toml") => Kind::Mappings,
        ("batch", n) if n.ends_with(".toml") => Kind::Wedge,
        ("bin", "index.toml") => Kind::Bin,
        _ => return None,
    })
}

const MAPPINGS: &str = r#"format = 1
next_id = 3

[osc]
port = 9000
oscquery = true
oscquery_port = 9001

[[mapping]]
id = 0
source = { midi = "cc", number = 7, channel = 1, device = "nanoKONTROL" }
target = { node = 3, param = "colour", component = 0 }
input = [0.0, 127.0]
output = [0.0, 1.0]
curve = "linear"
mode = "absolute"
pickup = false

[[mapping]]
id = 2
source = { osc = "/fader/1", arg = 0 }
target = { node = 1, param = "gamma" }
curve = { exp = 2.0 }
mode = "relative"
"#;

const BIN: &str = r#"format = 1

[[item]]
hash = "3f0c3f0c3f0c3f0c3f0c3f0c3f0c3f0c3f0c3f0c3f0c3f0c3f0c3f0c3f0c3f0c"
wedge = "seeds"
index = 12
host = "lan:studio"
size = [512, 512]
created = 2026-10-30T12:00:00Z
cook_ms = 812.5
attributes = { prompt = "a red fox", "diffusion1.seed" = 3 }
"#;

/// Every file the loader reads under `examples/` and `packs/`, plus a
/// mappings file and a media bin index (no example has one).
fn corpus() -> Vec<(Kind, String)> {
    let mut files = Vec::new();
    for top in ["examples", "packs"] {
        walk(&repo().join(top), &mut files);
    }
    let mut out: Vec<(Kind, String)> = files
        .iter()
        .filter_map(|p| Some((kind_of(p)?, std::fs::read_to_string(p).ok()?)))
        .collect();
    out.push((Kind::Mappings, MAPPINGS.into()));
    out.push((Kind::Bin, BIN.into()));
    out
}

/// How a case ended: not loaded, or loaded and round-tripped.
type Outcome = Result<bool, String>;

/// `from` then `to`, then both again: the value and the text must be the
/// same the second time. `Ok(false)`: the text does not load (fine).
fn round_trip<T: PartialEq + std::fmt::Debug>(
    text: &str,
    from: impl Fn(&str) -> Result<T, FormatError>,
    to: impl Fn(&T) -> Result<String, FormatError>,
) -> Outcome {
    let Ok(a) = from(text) else {
        return Ok(false);
    };
    let s1 = to(&a).map_err(|e| format!("loads but cannot be saved: {e}"))?;
    let b =
        from(&s1).map_err(|e| format!("the saved text does not load: {e}\n--- saved ---\n{s1}"))?;
    if a != b {
        return Err(format!(
            "loads back as a different value\n--- saved ---\n{s1}\n--- first ---\n{a:?}\n--- second ---\n{b:?}"
        ));
    }
    let s2 = to(&b).map_err(|e| format!("the reloaded value cannot be saved: {e}"))?;
    if s1 != s2 {
        return Err(format!(
            "saving twice gives different text\n--- first ---\n{s1}\n--- second ---\n{s2}"
        ));
    }
    Ok(true)
}

fn check(kind: Kind, text: &str) -> Outcome {
    match kind {
        Kind::Project => round_trip(text, project_from_str, |p| Ok(project_to_string(p))),
        Kind::Network => round_trip(text, network_from_str, network_to_string),
        Kind::Pack => round_trip(text, pack_from_str, pack_to_string),
        Kind::Mappings => round_trip(text, mappings_from_str, mappings_to_string),
        Kind::Timeline => round_trip(text, timeline_from_str, timeline_to_string),
        Kind::Bin => round_trip(text, bin_from_str, bin_to_string),
        Kind::Wedge => {
            let loaded = round_trip(text, wedge_from_str, wedge_to_string)?;
            // A wedge that loads and passes its check can be expanded: the
            // item count is within the limit and every value computes.
            if loaded
                && let Ok(w) = wedge_from_str(text)
                && w.check().is_ok()
            {
                let items = w.items();
                if items.len() > MAX_ITEMS {
                    return Err(format!("{} items pass the check", items.len()));
                }
            }
            Ok(loaded)
        }
    }
}

const NUMBERS: [&str; 18] = [
    "9223372036854775807",
    "-9223372036854775808",
    "18446744073709551616",
    "4294967295",
    "4294967296",
    "-1",
    "0",
    "-0.0",
    "1e308",
    "-1e308",
    "3.5e38",
    "1e-320",
    "inf",
    "-inf",
    "nan",
    "65536",
    "100001",
    "0x7fffffff",
];

const SNIPPETS: [&str; 16] = [
    "[[node]]\n",
    "[[track]]\n",
    "[[param]]\n",
    "]]\n",
    "'''",
    "\"\"\"",
    "=",
    "\n[a]\n",
    "inputs.in = { node = 0, output = \"out\" }\n",
    "params.x = { value = 1.0, bind = { node = 99999, channel = \"c\" } }\n",
    "params.x = { value = 1.0, expr = \"op('a').par.b\" }\n",
    "<<<<<<< ours\n",
    "# lasair-conflict\n",
    "\u{0}",
    "\u{feff}",
    "\r\n",
];

/// The positions of ASCII digits in `s`.
fn digit_runs(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            let start = if i > 0 && b[i - 1] == b'-' { i - 1 } else { i };
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.' || b[i] == b'e') {
                i += 1;
            }
            runs.push((start, i));
        } else {
            i += 1;
        }
    }
    runs
}

/// `nested` levels of an array or inline table around `1`.
fn deep(rng: &mut Rng) -> String {
    let n = [10, 100, 1_000, 50_000][rng.next(4)];
    if rng.next(2) == 0 {
        format!("{}1{}", "[".repeat(n), "]".repeat(n))
    } else {
        format!("{}1{}", "{ a = ".repeat(n), " }".repeat(n))
    }
}

fn mutate(text: &str, kind: Kind, rng: &mut Rng) -> String {
    let mut s = text.to_owned();
    for _ in 0..1 + rng.next(4) {
        let lines: Vec<&str> = s.split_inclusive('\n').collect();
        let line = rng.next(lines.len());
        s = match rng.next(13) {
            // A byte: any value, then read as text as a reader would.
            0 => {
                let mut b = s.into_bytes();
                if !b.is_empty() {
                    let i = rng.next(b.len());
                    b[i] = rng.next(256) as u8;
                }
                String::from_utf8_lossy(&b).into_owned()
            }
            1 => {
                let mut l = lines.clone();
                if !l.is_empty() {
                    l.remove(line);
                }
                l.concat()
            }
            // Duplicate keys, duplicate IDs, a node twice.
            2 => {
                let mut l = lines.clone();
                if !l.is_empty() {
                    let n = 1 + rng.next(8);
                    let piece: Vec<&str> = l[line..(line + n).min(l.len())].to_vec();
                    let at = rng.next(l.len() + 1);
                    l.splice(at..at, piece);
                }
                l.concat()
            }
            3 => {
                let mut l = lines.clone();
                if l.len() > 1 {
                    let other = rng.next(l.len());
                    l.swap(line, other);
                }
                l.concat()
            }
            // A number becomes huge, negative, not finite or another type.
            4..=6 => {
                let runs = digit_runs(&s);
                match runs.get(rng.next(runs.len())) {
                    Some(&(a, b)) => {
                        let mut t = s.clone();
                        t.replace_range(a..b, NUMBERS[rng.next(NUMBERS.len())]);
                        t
                    }
                    None => s,
                }
            }
            // A string becomes very long, or holds quotes, escapes, line
            // breaks or a path out of the project.
            7 => {
                let quotes: Vec<usize> = s.match_indices('"').map(|(i, _)| i).collect();
                match quotes.get(rng.next(quotes.len())) {
                    Some(&q) if s[q + 1..].contains('"') => {
                        let end = q + 1 + s[q + 1..].find('"').unwrap_or(0);
                        let with = match rng.next(6) {
                            0 => "a".repeat(200_000),
                            1 => "\\\"".repeat(1_000),
                            2 => "\\n".repeat(5_000),
                            3 => "../../../../etc/passwd".into(),
                            4 => "\\u0000\\uD800".into(),
                            _ => String::new(),
                        };
                        let mut t = s.clone();
                        t.replace_range(q + 1..end, &with);
                        t
                    }
                    _ => s,
                }
            }
            // A value becomes deeply nested.
            8 => match s.find(" = ") {
                Some(_) => {
                    let eqs: Vec<usize> = s.match_indices(" = ").map(|(i, _)| i).collect();
                    let at = eqs[rng.next(eqs.len())] + 3;
                    let end = s[at..].find('\n').map_or(s.len(), |e| at + e);
                    let mut t = s.clone();
                    t.replace_range(at..end, &deep(rng));
                    t
                }
                None => s,
            },
            9 => {
                let at = s
                    .char_indices()
                    .map(|(i, _)| i)
                    .nth(rng.next(s.len() + 1))
                    .unwrap_or(s.len());
                let mut t = s.clone();
                t.insert_str(at, SNIPPETS[rng.next(SNIPPETS.len())]);
                t
            }
            10 => {
                let at = s
                    .char_indices()
                    .map(|(i, _)| i)
                    .nth(rng.next(s.len() + 1))
                    .unwrap_or(s.len());
                s[..at].to_owned()
            }
            // Network structure: a wire to a missing node, a node wired to
            // itself, a cycle through two nodes, a duplicate ID.
            11 if kind == Kind::Network => {
                let ids: Vec<&str> = s.lines().filter_map(|l| l.strip_prefix("id = ")).collect();
                let id = ids
                    .get(rng.next(ids.len()))
                    .copied()
                    .unwrap_or("0")
                    .to_owned();
                let other = ids
                    .get(rng.next(ids.len()))
                    .copied()
                    .unwrap_or("1")
                    .to_owned();
                let block = match rng.next(4) {
                    0 => format!(
                        "\n[[node]]\nid = {}\nname = \"x\"\ntype = \"img.level\"\ninputs.in = {{ node = 4000000000, output = \"out\" }}\n",
                        u32::MAX
                    ),
                    1 => "\n[[node]]\nid = 77777\nname = \"loop\"\ntype = \"img.level\"\ninputs.in = { node = 77777, output = \"out\" }\n".to_owned(),
                    2 => format!(
                        "\n[[node]]\nid = 77778\nname = \"a\"\ntype = \"img.level\"\ninputs.in = {{ node = {other}, output = \"out\" }}\n\n[[node]]\nid = {other}\nname = \"b\"\ntype = \"img.level\"\ninputs.in = {{ node = 77778, output = \"out\" }}\n"
                    ),
                    _ => format!("\n[[node]]\nid = {id}\nname = \"dup\"\ntype = \"img.level\"\n"),
                };
                s + &block
            }
            // Unknown or misspelt keys.
            _ => {
                let mut l: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();
                if let Some(l) = l.get_mut(line)
                    && let Some(eq) = l.find(" = ")
                {
                    l.insert_str(eq, "_x");
                }
                l.concat()
            }
        };
    }
    s
}

/// Runs `f` on its own thread: `Err` names a panic (message above) or a
/// hang past the deadline.
fn guarded<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || {
            let _ = tx.send(f());
        })
        .unwrap();
    match rx.recv_timeout(DEADLINE) {
        Ok(v) => {
            let _ = worker.join();
            Ok(v)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!("still running after {DEADLINE:?}")),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("panicked (message above)".into()),
    }
}

fn shown(text: &str) -> String {
    if text.len() <= 4000 {
        return text.to_owned();
    }
    let mut end = 4000;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} bytes)", &text[..end], text.len())
}

#[test]
fn damaged_project_files_load_or_fail_cleanly_and_round_trip() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let rounds = env_or("LSR_FUZZ_ROUNDS", 3000);
    let seed = env_or("LSR_FUZZ_SEED", 0x5EED_10AD_E2F0_2611);
    let corpus = corpus();
    assert!(
        corpus.len() > 100,
        "the corpus is the examples: {}",
        corpus.len()
    );
    // Every original loads and round-trips: the damage below starts from
    // valid files.
    for (kind, text) in &corpus {
        assert_eq!(check(*kind, text), Ok(true), "{kind:?}:\n{text}");
    }
    let mut rng = Rng(seed);
    let (mut loaded, mut refused) = (0, 0);
    let started = std::time::Instant::now();
    for case in 0..rounds {
        let (kind, original) = &corpus[rng.next(corpus.len())];
        let kind = *kind;
        let text = mutate(original, kind, &mut rng);
        let what = format!("seed {seed:#x} case {case} ({kind:?})");
        LARGEST.store(0, Ordering::Relaxed);
        let input = text.clone();
        let outcome = guarded(move || check(kind, &input))
            .unwrap_or_else(|e| panic!("{what}: {e}\n--- input ---\n{}", shown(&text)));
        let largest = LARGEST.load(Ordering::Relaxed);
        assert!(
            largest <= CAP,
            "{what}: one allocation of {largest} bytes\n--- input ---\n{}",
            shown(&text)
        );
        match outcome {
            Ok(true) => loaded += 1,
            Ok(false) => refused += 1,
            Err(e) => panic!("{what}: {e}\n--- input ---\n{}", shown(&text)),
        }
    }
    eprintln!(
        "{rounds} damaged files in {:?}: {loaded} loaded, {refused} refused",
        started.elapsed()
    );
    assert!(refused > rounds / 10, "the damage is real");
    assert!(loaded > rounds / 20, "some damage still loads");
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let dest = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_dir(&path, &dest);
        } else {
            std::fs::copy(&path, &dest).unwrap();
        }
    }
}

/// The text files of a project folder the loader reads, relative.
fn loader_files(dir: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    walk(dir, &mut all);
    all.into_iter()
        .filter(|p| kind_of(p).is_some_and(|k| k != Kind::Wedge && k != Kind::Bin))
        .map(|p| p.strip_prefix(dir).unwrap().to_owned())
        .collect()
}

/// Whole folders through `load` and `save`: damaged files, and folders
/// whose layout is wrong (a network file name that is not an ID, a Pack in
/// the wrong folder, a folder where a file should be).
#[test]
fn damaged_project_folders_load_or_fail_cleanly_and_save_back() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    // Saving syncs every file: keep the count small.
    let rounds = env_or("LSR_FUZZ_FOLDER_ROUNDS", 150);
    let seed = env_or("LSR_FUZZ_SEED", 0x5EED_F01D_E2F0_2611);
    let root = std::env::temp_dir().join(format!("lsr-loader-fuzz-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let sources: Vec<PathBuf> = [
        "examples/pack-duotone.lasair",
        "examples/timeline-show.lasair",
        "examples/live-control.lasair",
    ]
    .iter()
    .map(|p| repo().join(p))
    .collect();
    let mut rng = Rng(seed);
    let (mut loaded, mut refused) = (0, 0);
    for case in 0..rounds {
        let source = &sources[rng.next(sources.len())];
        let dir = root.join(format!("case{case}.lasair"));
        copy_dir(source, &dir);
        // A mappings file too, so it is damaged as often as the others.
        std::fs::write(dir.join("mappings.toml"), MAPPINGS).unwrap();
        let files = loader_files(&dir);
        match rng.next(8) {
            0 => {
                let bad = ["Main.toml", "a b.toml", "..toml", "x.TOML.toml"][rng.next(4)];
                std::fs::write(dir.join("networks").join(bad), "format = 1\n").unwrap();
            }
            1 => {
                std::fs::create_dir_all(dir.join("networks/extra.toml")).unwrap();
            }
            2 => {
                let pack = dir.join("packs/elsewhere");
                std::fs::create_dir_all(&pack).unwrap();
                std::fs::write(
                    pack.join("pack.toml"),
                    "format = 1\nname = \"duotone\"\nversion = \"1.0.0\"\n",
                )
                .unwrap();
                std::fs::write(pack.join("network.toml"), "format = 1\n").unwrap();
            }
            _ => {
                let rel = &files[rng.next(files.len())];
                let path = dir.join(rel);
                let kind = kind_of(&path).unwrap();
                let text = std::fs::read_to_string(&path).unwrap();
                std::fs::write(&path, mutate(&text, kind, &mut rng)).unwrap();
            }
        }
        let what = format!("seed {seed:#x} folder case {case} ({})", source.display());
        let (d, out) = (dir.clone(), root.join(format!("case{case}-saved.lasair")));
        LARGEST.store(0, Ordering::Relaxed);
        let outcome = guarded(move || -> Outcome {
            let Ok(p) = lsr_format::load(&d) else {
                return Ok(false);
            };
            lsr_format::save(&out, &p).map_err(|e| format!("loads but cannot be saved: {e}"))?;
            let back: Project = lsr_format::load(&out)
                .map_err(|e| format!("the saved folder does not load: {e}"))?;
            if back != p {
                return Err("the saved folder loads as a different project".into());
            }
            Ok(true)
        })
        .and_then(|o| o);
        let largest = LARGEST.load(Ordering::Relaxed);
        assert!(largest <= CAP, "{what}: one allocation of {largest} bytes");
        match outcome {
            Ok(true) => loaded += 1,
            Ok(false) => refused += 1,
            Err(e) => panic!("{what}: {e} (folder kept at {})", dir.display()),
        }
    }
    let _ = std::fs::remove_dir_all(&root);
    eprintln!("{rounds} damaged folders: {loaded} loaded, {refused} refused");
    assert!(
        refused > 0 && loaded > 0,
        "{loaded} loaded, {refused} refused"
    );
}

/// Big files load in time proportional to their size: a media bin holds up
/// to a wedge's 100,000 items, and a hostile mappings file can be as long.
#[test]
fn big_files_load_without_a_quadratic_stall() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    // A full wedge: quadratic loading took minutes at this size.
    let n = MAX_ITEMS;
    let mut mappings = String::from("format = 1\n");
    let mut bin = String::from("format = 1\n");
    for i in 0..n {
        mappings += &format!(
            "\n[[mapping]]\nid = {i}\nsource = {{ osc = \"/a\", arg = 0 }}\ntarget = {{ node = 1, param = \"x\" }}\n"
        );
        bin += &format!(
            "\n[[item]]\nhash = \"{i:064x}\"\nwedge = \"w\"\nindex = {i}\nhost = \"local\"\nsize = [8, 8]\ncreated = 2026-10-30T12:00:00Z\ncook_ms = 1.0\n"
        );
    }
    for (name, text, kind) in [
        ("mappings", mappings, Kind::Mappings),
        ("media bin", bin, Kind::Bin),
    ] {
        let started = std::time::Instant::now();
        let outcome = guarded(move || check(kind, &text)).unwrap();
        assert_eq!(outcome, Ok(true), "{name}");
        eprintln!("{name}: {n} entries round-trip in {:?}", started.elapsed());
    }
}

// Regressions: cases the fuzzing found, reduced.

const NODE_AT: &str = "format = 1\n\n[[node]]\nid = 0\nname = \"a\"\ntype = \"img.level\"\npos = ";

/// A position past the `f32` range loaded as an infinity, which saved as
/// text that did not load the same.
#[test]
fn a_position_past_the_f32_range_is_refused() {
    for pos in ["[-1e308, 80.0]", "[0.0, 3.5e38]"] {
        let e = network_from_str(&format!("{NODE_AT}{pos}\n")).unwrap_err();
        assert!(e.to_string().contains("expected two numbers"), "{pos}: {e}");
    }
    let comment = "format = 1\n\n[[comment]]\nid = 0\nsize = [1e39, 1.0]\n";
    assert!(network_from_str(comment).is_err());
    // The largest f32 still loads and round-trips.
    let edge = format!("{NODE_AT}[3.4e38, -3.4e38]\n");
    assert_eq!(check(Kind::Network, &edge), Ok(true));
}

/// A mapping ID of `i64::MAX` loaded, but the next free ID after it could
/// not be written, so the file could not be saved. Network IDs were already
/// refused by the graph; timeline IDs write no `next_id`, so any loads and
/// saves. Pinned here together.
#[test]
fn the_largest_id_leaves_room_for_the_next() {
    let max = i64::MAX;
    let node = |id: i64| {
        format!("format = 1\n\n[[node]]\nid = {id}\nname = \"a\"\ntype = \"img.level\"\n")
    };
    let mapping = |id: i64| {
        format!(
            "format = 1\n\n[[mapping]]\nid = {id}\nsource = {{ osc = \"/a\", arg = 0 }}\ntarget = {{ node = 1, param = \"x\" }}\n"
        )
    };
    for (kind, text) in [(Kind::Network, node(max)), (Kind::Mappings, mapping(max))] {
        assert_eq!(check(kind, &text), Ok(false), "{kind:?} refuses:\n{text}");
    }
    let marker = format!("format = 1\n\n[[marker]]\nid = {max}\nt = 1.0\n");
    for (kind, text) in [
        (Kind::Network, node(max - 1)),
        (Kind::Mappings, mapping(max - 1)),
        (Kind::Timeline, marker),
    ] {
        assert_eq!(check(kind, &text), Ok(true), "{kind:?} loads:\n{text}");
    }
}

/// The most a mappings file can say, `next_id = i64::MAX`, loads and saves.
/// `Mappings::add` cannot fail (callers outside lsr-format take a plain
/// ID), so the one ID past it is refused when saving, with an error and
/// never a panic.
#[test]
fn a_mapping_added_past_the_largest_id_is_refused_on_save() {
    let text = format!("format = 1\nnext_id = {}\n", i64::MAX);
    assert_eq!(check(Kind::Mappings, &text), Ok(true));
    let mut m = mappings_from_str(&text).unwrap();
    let target = lsr_format::mappings::Target {
        node: lsr_core::graph::NodeId(1),
        param: "x".into(),
        component: None,
    };
    let source = lsr_format::mappings::Source::Osc {
        address: "/a".into(),
        arg: 0,
    };
    assert_eq!(m.add(source, target, [0.0, 1.0]), i64::MAX as u64);
    let e = mappings_to_string(&m).unwrap_err();
    assert!(e.to_string().contains("too large"), "{e}");
}

/// Seeds counting past `i64::MAX` loaded and passed the check, then
/// overflowed when the wedge was expanded into work items.
#[test]
fn seeds_past_the_largest_integer_are_refused() {
    let wedge = |from: &str, count: u32| {
        format!(
            "format = 1\ntarget = 3\n\n[[axis]]\nnode = 3\nparam = \"seed\"\nseeds = {{ from = {from}, count = {count} }}\n"
        )
    };
    let e = wedge_from_str(&wedge("9223372036854775807", 2)).unwrap_err();
    assert!(e.to_string().contains("largest whole number"), "{e}");
    // The last seed exactly at the limit is fine, and so are negative ones.
    for (from, count) in [("9223372036854775806", 2), ("-9223372036854775808", 3)] {
        let w = wedge_from_str(&wedge(from, count)).unwrap();
        w.check().unwrap();
        assert_eq!(w.items().len(), count as usize);
    }
}
