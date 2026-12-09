//! Project folders (`*.lasair/`) as text files (PRD §5.5, A11, FR-F1).
//!
//! ```text
//! myshow.lasair/
//!   project.toml          name, description, output resolution and bit depth,
//!                         AI settings and the models the project needs (see [`models`])
//!   networks/main.toml    the patch: nodes, inputs, parameters
//!   packs/<name>/         the project's copy of each Pack it uses (see [`pack`])
//!   mappings.toml         MIDI/OSC mappings and OSC settings (see [`mappings`])
//!   timeline.toml         keyframe tracks, markers and cues (optional, see [`timeline`])
//!   batch/<name>.toml     batch wedges (optional, see [`batch`])
//!   media/bin/            batch results and their index (see [`media_bin`])
//!   media/ shaders/ ...   files the patch refers to by relative path
//!   .cache/               binaries, ignored by Git
//! ```
//!
//! Saving the same project always writes the same bytes, and loading what
//! was saved gives the same project back (CLAUDE.md rule 8). A save is one
//! step: its files are staged in `.cache/saving/` and swapped in, so a
//! crash mid-save leaves the previous version or the new one, never a mix
//! ([`save`]). Loading checks structure only; check networks
//! against a registry with [`lsr_core::graph::Network::validated`] (or
//! `Engine::load`) before use.
//!
//! Path parameters (movies, audio, fonts) may be relative: they are
//! relative to the project folder (`Params::resolve` in `lsr-gpu`).

pub mod batch;
pub mod cooked;
pub mod diff;
pub mod git;
pub mod mappings;
pub mod media_bin;
pub mod merge;
pub mod models;
mod network;
pub mod pack;
pub mod show_test;
mod swap;
pub mod timeline;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lsr_core::graph::Network;
use lsr_core::pack::PackSet;
use toml_edit::{Array, DocumentMut, Item, Value};

pub use mappings::{Mappings, mappings_from_str, mappings_to_string};
pub use models::{AiSettings, LicenceClass, ModelPin};
pub use network::{network_from_str, network_to_string};
pub use pack::{Library, load_pack, pack_from_str, pack_to_string, save_pack};
pub use timeline::{TimelineDoc, timeline_from_str, timeline_to_string};

/// The file format version this build reads and writes.
pub const FORMAT: i64 = 1;

/// The network a project opens with.
pub const MAIN: &str = "main";

/// Folder name suffix of a project.
pub const EXTENSION: &str = "lasair";

#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{0}")]
    Invalid(String),
    #[error("{file}: {message}")]
    InFile { file: String, message: String },
}

impl FormatError {
    fn in_file(self, file: &str) -> Self {
        match self {
            Self::Invalid(message) => Self::InFile {
                file: file.to_owned(),
                message,
            },
            other => other,
        }
    }
}

/// The bits a channel the engine's images have (FR-S6, PRD A112).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Depth {
    /// 8 bits a channel, 0 to 1 (`Rgba8Unorm`): the default.
    #[default]
    Eight,
    /// 16-bit float a channel (`Rgba16Float`): no banding in gradients and
    /// fades, and values above 1 for an HDR output.
    Sixteen,
}

impl Depth {
    /// The number written in `project.toml`.
    pub fn bits(self) -> u32 {
        match self {
            Self::Eight => 8,
            Self::Sixteen => 16,
        }
    }

    /// The depth `bits` names, if any.
    pub fn from_bits(bits: i64) -> Option<Self> {
        match bits {
            8 => Some(Self::Eight),
            16 => Some(Self::Sixteen),
            _ => None,
        }
    }
}

/// A project: settings and its networks by ID.
#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    /// Display name.
    pub name: String,
    /// What the project is and how to use it (shown when opened).
    pub description: String,
    /// Output resolution in pixels.
    pub resolution: [u32; 2],
    /// Bits a channel of the engine's images (`depth`; 8 when absent).
    pub depth: Depth,
    /// Networks by ID (file stem in `networks/`). [`MAIN`] is the patch.
    pub networks: BTreeMap<String, Network>,
    /// The project's Pack definitions (`packs/<name>/`). Check them with
    /// [`PackSet::register`] before use.
    pub packs: PackSet,
    /// MIDI/OSC mappings (`mappings.toml`; none when the file is absent).
    pub mappings: Mappings,
    /// The timeline (`timeline.toml`); `None` when the project has none.
    pub timeline: Option<TimelineDoc>,
    /// `[ai]` in `project.toml`.
    pub ai: AiSettings,
    /// `[[models]]` in `project.toml`: the models the project needs, by
    /// catalogue ID (the files live in the per-user model cache, PRD A61).
    pub models: BTreeMap<String, ModelPin>,
}

impl Project {
    /// An empty project with an empty main network.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            resolution: [1280, 720],
            depth: Depth::Eight,
            networks: BTreeMap::from([(MAIN.to_owned(), Network::default())]),
            packs: PackSet::default(),
            mappings: Mappings::default(),
            timeline: None,
            ai: AiSettings::default(),
            models: BTreeMap::new(),
        }
    }

    /// A project whose main network is `net`.
    pub fn with_main(name: impl Into<String>, net: Network) -> Self {
        let mut p = Self::new(name);
        p.networks.insert(MAIN.to_owned(), net);
        p
    }

    pub fn main(&self) -> Option<&Network> {
        self.networks.get(MAIN)
    }
}

/// A network ID: lower-case letters, digits, `_` and `-`, so it is a
/// portable file name.
fn valid_network_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// `project.toml` as text.
pub fn project_to_string(p: &Project) -> String {
    let mut doc = DocumentMut::new();
    doc.insert("format", Item::Value(Value::from(FORMAT)));
    if let Some((mut key, _)) = doc.as_table_mut().get_key_value_mut("format") {
        key.leaf_decor_mut()
            .set_prefix("# Lasair project. The patch is in networks/main.toml.\n");
    }
    doc.insert("name", Item::Value(network::string(&p.name)));
    if !p.description.is_empty() {
        doc.insert("description", Item::Value(network::string(&p.description)));
    }
    let mut res = Array::new();
    res.push(i64::from(p.resolution[0]));
    res.push(i64::from(p.resolution[1]));
    doc.insert("resolution", Item::Value(Value::Array(res)));
    // Written only when it is not the default, so older files stay as
    // they were.
    if p.depth != Depth::Eight {
        doc.insert("depth", Item::Value(Value::from(i64::from(p.depth.bits()))));
    }
    models::write(&mut doc, &p.ai, &p.models);
    doc.to_string()
}

/// Parses `project.toml`; the returned project has no networks.
pub fn project_from_str(source: &str) -> Result<Project, FormatError> {
    let doc: DocumentMut = source
        .parse()
        .map_err(|e: toml_edit::TomlError| FormatError::Invalid(e.to_string().trim_end().into()))?;
    let root = doc.as_table();
    network::only_keys(
        root,
        &[
            "format",
            "name",
            "description",
            "resolution",
            "depth",
            "ai",
            "models",
        ],
        "the file",
    )?;
    network::check_format(root)?;
    let name = network::required_str(root, "name", "the file")?.to_owned();
    let description = match root.get("description") {
        Some(_) => network::required_str(root, "description", "the file")?.to_owned(),
        None => String::new(),
    };
    let resolution = match root.get("resolution") {
        None => [1280, 720],
        Some(item) => {
            let bad = || {
                FormatError::Invalid("`resolution` must be [width, height], each 1 to 16384".into())
            };
            let a = item.as_array().ok_or_else(bad)?;
            let v: Vec<u32> = a
                .iter()
                .map(|v| v.as_integer().and_then(|i| u32::try_from(i).ok()))
                .collect::<Option<_>>()
                .filter(|v: &Vec<u32>| v.len() == 2 && v.iter().all(|x| (1..=16_384).contains(x)))
                .ok_or_else(bad)?;
            [v[0], v[1]]
        }
    };
    let depth = match root.get("depth") {
        None => Depth::Eight,
        Some(item) => item
            .as_integer()
            .and_then(Depth::from_bits)
            .ok_or_else(|| FormatError::Invalid("`depth` must be 8 or 16".into()))?,
    };
    let (ai, models) = models::read(root)?;
    Ok(Project {
        name,
        description,
        resolution,
        depth,
        networks: BTreeMap::new(),
        packs: PackSet::default(),
        mappings: Mappings::default(),
        timeline: None,
        ai,
        models,
    })
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> FormatError + '_ {
    move |source| FormatError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Reads a project folder. A network file still holding a merge conflict
/// block (left by the Git merge driver, see [`merge`]) is an error: open
/// it with [`merge::open_conflicted`] and resolve it first.
pub fn load(dir: &Path) -> Result<Project, FormatError> {
    load_with(dir, false)
}

pub(crate) fn load_with(dir: &Path, allow_conflicts: bool) -> Result<Project, FormatError> {
    // A save that stopped after its list of changes is finished first.
    swap::recover(dir)?;
    let path = dir.join("project.toml");
    let text = std::fs::read_to_string(&path).map_err(io(&path))?;
    let mut project = project_from_str(&text).map_err(|e| e.in_file("project.toml"))?;
    let networks = dir.join("networks");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&networks)
        .map_err(io(&networks))?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<_, _>>()
        .map_err(io(&networks))?;
    files.retain(|p| p.extension().is_some_and(|e| e == "toml"));
    files.sort();
    for path in files {
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned();
        let file = format!("networks/{id}.toml");
        if !valid_network_id(&id) {
            return Err(FormatError::InFile {
                file,
                message: "network file names use a-z, 0-9, `_` and `-`".into(),
            });
        }
        let text = std::fs::read_to_string(&path).map_err(io(&path))?;
        if !allow_conflicts && merge::has_conflict_block(&text) {
            return Err(FormatError::InFile {
                file,
                message: "unresolved merge conflicts: resolve them in the app (View > Merge) \
                          or with `lasair merge` (docs/merge.md)"
                    .into(),
            });
        }
        let net = network_from_str(&text).map_err(|e| e.in_file(&file))?;
        project.networks.insert(id, net);
    }
    if !project.networks.contains_key(MAIN) {
        return Err(FormatError::Invalid(format!(
            "{}: no networks/{MAIN}.toml",
            dir.display()
        )));
    }
    let path = dir.join(mappings::FILE);
    if path.exists() {
        let text = std::fs::read_to_string(&path).map_err(io(&path))?;
        project.mappings = mappings_from_str(&text).map_err(|e| e.in_file(mappings::FILE))?;
    }
    // Folders without a pack.toml (left-overs, the user's own) are skipped.
    for path in pack::subdirs(&dir.join("packs"))? {
        if !path.join("pack.toml").exists() {
            continue;
        }
        let folder = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned();
        let rel = format!("packs/{folder}");
        let def = load_pack(&path, &rel)?;
        if def.name != folder {
            return Err(FormatError::InFile {
                file: format!("{rel}/pack.toml"),
                message: format!(
                    "Pack `{}` must be in a folder named `{}`",
                    def.name, def.name
                ),
            });
        }
        project.packs.insert(def);
    }
    let path = dir.join(timeline::FILE);
    if path.exists() {
        let text = std::fs::read_to_string(&path).map_err(io(&path))?;
        project.timeline = Some(timeline_from_str(&text).map_err(|e| e.in_file(timeline::FILE))?);
    }
    Ok(project)
}

/// Writes a project folder, creating it if needed. Network files no longer
/// in the project are removed, and `mappings.toml` and `timeline.toml`
/// when the project has none, and the files of a Pack it no longer has;
/// other files in the folder are left alone.
///
/// The save is one step (PRD A110, [`swap`]): every changed file is staged
/// in `.cache/saving/` and renamed into place after a list of them is on
/// disk, so a crash leaves the old project or, once the next load has
/// finished the swap, the new one; never some files of each. Files that
/// already hold their text are not rewritten.
pub fn save(dir: &Path, project: &Project) -> Result<(), FormatError> {
    for id in project.networks.keys() {
        if !valid_network_id(id) {
            return Err(FormatError::Invalid(format!(
                "network ID `{id}`: use a-z, 0-9, `_` and `-`"
            )));
        }
    }
    // A save that stopped after its list is finished first, so this one
    // starts from whole files.
    swap::recover(dir)?;
    let mut swap = swap::Swap::default();
    swap.write(dir, "project.toml".into(), project_to_string(project));
    for (id, net) in &project.networks {
        let rel = format!("networks/{id}.toml");
        let text = network_to_string(net).map_err(|e| e.in_file(&rel))?;
        swap.write(dir, rel, text);
    }
    if project.mappings.is_empty() {
        swap.remove(dir, mappings::FILE.into());
    } else {
        let text = mappings_to_string(&project.mappings).map_err(|e| e.in_file(mappings::FILE))?;
        swap.write(dir, mappings::FILE.into(), text);
    }
    match &project.timeline {
        Some(tl) => {
            let text = timeline_to_string(tl).map_err(|e| e.in_file(timeline::FILE))?;
            swap.write(dir, timeline::FILE.into(), text);
        }
        None => swap.remove(dir, timeline::FILE.into()),
    }
    if std::fs::symlink_metadata(dir.join(".gitignore")).is_err() {
        swap.write(dir, ".gitignore".into(), ".cache/\n".into());
    }
    let networks = dir.join("networks");
    if networks.is_dir() {
        for entry in std::fs::read_dir(&networks).map_err(io(&networks))? {
            let path = entry.map_err(io(&networks))?.path();
            let stale = path.extension().is_some_and(|e| e == "toml")
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|id| !project.networks.contains_key(id));
            if let Some(name) = path.file_name().and_then(|s| s.to_str())
                && stale
            {
                let rel = format!("networks/{name}");
                // Not `._main.toml` (a shared drive's) and the like: the list holds
                // only names a save writes.
                if swap::owned_file(&rel) {
                    swap.remove(dir, rel);
                }
            }
        }
    }
    for def in project.packs.iter() {
        let rel = format!("packs/{}", def.name);
        for (name, text) in pack::pack_files(def).map_err(|e| e.in_file(&rel))? {
            swap.write(dir, format!("{rel}/{name}"), text);
        }
        if def.help.is_empty() {
            swap.remove(dir, format!("{rel}/help.md"));
        }
    }
    // A Pack no longer in the project: its files go, then its folder if
    // nothing else is in it.
    for path in pack::subdirs(&dir.join("packs"))? {
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let rel = format!("packs/{name}");
        if project.packs.get(name).is_some() || !swap::owned_folder(&rel) {
            continue;
        }
        for f in pack::FILES {
            swap.remove(dir, format!("{rel}/{f}"));
        }
        swap.remove_folder(rel);
    }
    swap.commit(dir)
}

/// Writes `text` to a temporary file beside `path`, then renames it over
/// `path`, so readers see the old or the new file, never half of one. The
/// new file is on disk before the rename, so a crash or power cut leaves
/// the old file or the complete new one under the name, not an empty one.
/// A failed write leaves `path` as it was and no temporary file behind.
/// A file that already holds `text` is left alone: a save usually changes
/// one or two of a project's files, and each sync costs milliseconds on
/// the thread that saves.
fn write_atomic(path: &Path, text: &str) -> Result<(), FormatError> {
    use std::io::Write as _;
    if std::fs::read(path).is_ok_and(|old| old == text.as_bytes()) {
        return Ok(());
    }
    let tmp = path.with_extension("tmp~");
    let written = std::fs::File::create(&tmp).and_then(|mut f| {
        f.write_all(text.as_bytes())?;
        f.sync_all()
    });
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(&tmp)(e));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(path)(e));
    }
    // The rename is durable once the folder is on disk too. Windows has
    // no way to sync a folder and does not need one here.
    #[cfg(unix)]
    if let Some(dir) = path.parent()
        && let Ok(dir) = std::fs::File::open(dir)
    {
        let _ = dir.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod write_tests {
    use super::write_atomic;

    #[test]
    fn a_write_replaces_whole_files_and_a_failed_one_changes_nothing() {
        let dir = std::env::temp_dir().join(format!("lsr-write-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("main.toml");
        write_atomic(&file, "one\n").unwrap();
        write_atomic(&file, "two\n").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two\n");
        // The same text again: the file is not rewritten.
        let before = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_atomic(&file, "two\n").unwrap();
        assert_eq!(
            std::fs::metadata(&file).unwrap().modified().unwrap(),
            before
        );
        // A name that cannot be replaced (a folder with something in it):
        // the error names it, the folder is untouched, nothing is left over.
        let taken = dir.join("taken.toml");
        std::fs::create_dir_all(taken.join("inside")).unwrap();
        let e = write_atomic(&taken, "three\n").unwrap_err();
        assert!(e.to_string().contains("taken.toml"), "{e}");
        assert!(taken.join("inside").is_dir());
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with('~'))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod pack_tests;

#[cfg(test)]
mod mappings_tests;

#[cfg(test)]
mod timeline_tests;

#[cfg(test)]
mod models_tests;

#[cfg(test)]
mod merge_tests;
