//! A save as one step: a staging folder and a swap (PRD A110).
//!
//! A save writes every file it changes into `.cache/saving/files/`, then a
//! list of what to swap, `.cache/saving/ready`, last. It then renames each
//! staged file over its target, removes the files the project no longer
//! has, and clears the staging folder. The list is the commit point:
//!
//! - a save that stopped before the list changed nothing in the project;
//!   the next save clears what it staged;
//! - a save that stopped after it is finished by the next load or save
//!   ([`recover`]): renaming what is still staged and removing what is
//!   still there are both safe to repeat.
//!
//! Renaming several files is not one step on any file system, so the list
//! is what makes the save all or nothing for every reader that loads
//! through this crate. What could stop a swap part way (a locked file, a
//! folder that cannot be written) is looked for before the list is
//! written. `.cache/` is ignored by Git, so the staging folder never shows
//! in a commit.

use std::path::{Path, PathBuf};

use crate::{FormatError, io, mappings, pack, timeline};

/// The staging folder, relative to the project folder.
pub(crate) const STAGING: &str = ".cache/saving";
/// The list, in the staging folder: written last, removed first.
const READY: &str = "ready";
/// The staged files, in the staging folder, at their paths in the project.
const FILES: &str = "files";
/// The list's first line.
const HEADER: &str = "lasair-save 1";

/// One file to write: its path, its length (so a finish can tell a staged
/// copy already renamed from one that was lost) and its text.
#[derive(Debug, PartialEq)]
struct Write {
    rel: String,
    len: u64,
    text: String,
}

/// What one save changes, with paths relative to the project folder and
/// `/` between their parts.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Swap {
    writes: Vec<Write>,
    /// Files to remove.
    removes: Vec<String>,
    /// Folders to remove if nothing is left in them.
    folders: Vec<String>,
}

impl Swap {
    /// Writes `text` to `rel`, unless the file holds it already: a save
    /// usually changes one or two of a project's files.
    pub(crate) fn write(&mut self, dir: &Path, rel: String, text: String) {
        debug_assert!(owned_file(&rel), "{rel}");
        if std::fs::read(dir.join(&rel)).is_ok_and(|old| old == text.as_bytes()) {
            return;
        }
        let len = text.len() as u64;
        self.writes.push(Write { rel, len, text });
    }

    /// Removes the file `rel`, if there is one.
    pub(crate) fn remove(&mut self, dir: &Path, rel: String) {
        debug_assert!(owned_file(&rel), "{rel}");
        if std::fs::symlink_metadata(dir.join(&rel)).is_ok() {
            self.removes.push(rel);
        }
    }

    /// Removes the folder `rel` once the files above are gone, if nothing
    /// else is in it.
    pub(crate) fn remove_folder(&mut self, rel: String) {
        debug_assert!(owned_folder(&rel), "{rel}");
        self.folders.push(rel);
    }

    fn is_empty(&self) -> bool {
        self.writes.is_empty() && self.removes.is_empty() && self.folders.is_empty()
    }

    /// Stages the save, then swaps it in. An error before the list is
    /// written leaves the project folder as it was; one after it leaves
    /// the list for the next load or save to finish, and says so. The
    /// caller has finished any earlier save first ([`recover`]).
    pub(crate) fn commit(&self, dir: &Path) -> Result<(), FormatError> {
        if self.is_empty() {
            return Ok(());
        }
        let staging = dir.join(STAGING);
        if staging.join(READY).exists() {
            // Another program's save, between its list and its finish.
            return Err(FormatError::InFile {
                file: format!("{STAGING}/{READY}"),
                message: "another save of this project is finishing: save again".into(),
            });
        }
        let cache = dir.join(".cache");
        let made_cache = !cache.exists();
        if let Err(e) = self.stage(dir, &staging) {
            let _ = std::fs::remove_dir_all(&staging);
            if made_cache {
                let _ = std::fs::remove_dir(&cache);
            }
            return Err(e);
        }
        apply(dir, &staging, self)
            .and_then(|()| finish(&staging))
            .map_err(stopped)?;
        if made_cache {
            // Only if nothing else (an autosave, a lock) has gone in.
            let _ = std::fs::remove_dir(&cache);
        }
        Ok(())
    }

    /// Checks, then writes the staged files and then the list, each synced
    /// to disk.
    fn stage(&self, dir: &Path, staging: &Path) -> Result<(), FormatError> {
        // A save that stopped before its list left this: it is not the
        // project's, and this save replaces it.
        if std::fs::symlink_metadata(staging).is_ok() {
            std::fs::remove_dir_all(staging).map_err(io(staging))?;
        }
        self.check(dir)?;
        self.stage_files(dir, staging)?;
        self.write_list(dir, staging)
    }

    /// Looks for what would stop the swap part way, while nothing has
    /// changed: a folder where a file goes, a file that cannot be replaced
    /// or removed (locked, say), a folder that cannot be written, a target
    /// on another disk from the staging folder (a rename works only on
    /// one).
    fn check(&self, dir: &Path) -> Result<(), FormatError> {
        let mut folders: Vec<PathBuf> = Vec::new();
        let mut folder = |path: &Path| {
            let parent = existing(path.parent().unwrap_or(dir));
            if !folders.contains(&parent) {
                folders.push(parent);
            }
        };
        for w in &self.writes {
            let target = dir.join(&w.rel);
            if std::fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir()) {
                return Err(FormatError::Io {
                    path: target,
                    source: std::io::Error::other("a folder is where the file goes"),
                });
            }
            changeable(&target)?;
            folder(&target);
        }
        for rel in &self.removes {
            let target = dir.join(rel);
            changeable(&target)?;
            folder(&target);
        }
        for rel in &self.folders {
            folder(&dir.join(rel));
        }
        let staging = existing(&dir.join(STAGING));
        for f in &folders {
            writable(f)?;
            same_disk(&staging, f)?;
        }
        Ok(())
    }

    pub(crate) fn stage_files(&self, dir: &Path, staging: &Path) -> Result<(), FormatError> {
        let files = staging.join(FILES);
        let mut folders: Vec<PathBuf> = Vec::new();
        for w in &self.writes {
            let staged = files.join(&w.rel);
            let folder = staged.parent().unwrap_or(&files);
            std::fs::create_dir_all(folder).map_err(io(folder))?;
            write_synced(&staged, w.text.as_bytes())?;
            if !folders.iter().any(|f| f == folder) {
                folders.push(folder.to_owned());
            }
        }
        // Each staged file's entry, and each new folder's, up to the
        // project folder.
        let mut synced = Vec::new();
        for folder in &folders {
            sync_up(folder, dir, &mut synced);
        }
        Ok(())
    }

    /// The commit point: the list, written whole and synced, and the
    /// folders it is in.
    pub(crate) fn write_list(&self, dir: &Path, staging: &Path) -> Result<(), FormatError> {
        std::fs::create_dir_all(staging).map_err(io(staging))?;
        let tmp = staging.join("ready.tmp~");
        write_synced(&tmp, self.to_list().as_bytes())?;
        let ready = staging.join(READY);
        std::fs::rename(&tmp, &ready).map_err(io(&ready))?;
        sync_up(staging, dir, &mut Vec::new());
        Ok(())
    }

    fn to_list(&self) -> String {
        let mut out = format!("{HEADER}\n");
        for w in &self.writes {
            out.push_str(&format!("write {} {}\n", w.len, w.rel));
        }
        for rel in &self.removes {
            out.push_str(&format!("remove {rel}\n"));
        }
        for rel in &self.folders {
            out.push_str(&format!("folder {rel}\n"));
        }
        out
    }

    /// Reads a list. Every path must be one a save writes, so a list
    /// shipped in a project folder cannot touch anything else.
    fn from_list(text: &str) -> Result<Swap, String> {
        let mut lines = text.lines();
        if lines.next() != Some(HEADER) {
            return Err(format!("the first line is not `{HEADER}`"));
        }
        let mut swap = Swap::default();
        for line in lines {
            let not = || format!("`{line}` is not a file a save writes");
            let (op, rest) = line.split_once(' ').ok_or_else(not)?;
            let rel = rest.to_owned();
            match op {
                "write" => {
                    let (len, rel) = rest.split_once(' ').ok_or_else(not)?;
                    let len = len.parse().map_err(|_| not())?;
                    if !owned_file(rel) {
                        return Err(not());
                    }
                    let (rel, text) = (rel.to_owned(), String::new());
                    swap.writes.push(Write { rel, len, text });
                }
                "remove" if owned_file(&rel) => swap.removes.push(rel),
                "folder" if owned_folder(&rel) => swap.folders.push(rel),
                _ => return Err(not()),
            }
        }
        Ok(swap)
    }
}

/// Finishes a save that stopped after its list (see the module docs).
/// Without a list there is nothing to do: a staging folder without one is
/// left for the next save, since another program may be saving into it
/// now. Every path must be one a save writes and lie inside the project
/// folder, links followed, or nothing is touched and the error names the
/// list.
pub(crate) fn recover(dir: &Path) -> Result<(), FormatError> {
    let staging = dir.join(STAGING);
    let ready = staging.join(READY);
    if !ready.is_file() {
        return Ok(());
    }
    let bad = |message: String| FormatError::InFile {
        file: format!("{STAGING}/{READY}"),
        message: format!(
            "an unfinished save cannot be finished: {message}; delete the folder {STAGING} \
             to open the project as its files are"
        ),
    };
    let text = std::fs::read_to_string(&ready).map_err(io(&ready))?;
    let swap = Swap::from_list(&text).map_err(bad)?;
    let root = dir.canonicalize().map_err(io(dir))?;
    let files = staging.join(FILES);
    let outside = std::iter::once(files.clone())
        .chain(swap.writes.iter().map(|w| files.join(&w.rel)))
        .chain(swap.writes.iter().map(|w| dir.join(&w.rel)))
        .chain(swap.removes.iter().map(|rel| dir.join(rel)))
        .chain(swap.folders.iter().map(|rel| dir.join(rel)))
        .find(|path| !inside(&root, path));
    if let Some(path) = outside {
        return Err(bad(format!("{} is outside the project", path.display())));
    }
    apply(dir, &staging, &swap)
        .and_then(|()| finish(&staging))
        .map_err(stopped)
}

/// A swap that stopped part way, with what to do about it: the project's
/// files are some from before the save and some from it until then.
fn stopped(e: FormatError) -> FormatError {
    FormatError::InFile {
        file: format!("{STAGING}/{READY}"),
        message: format!(
            "the save stopped part way ({e}). Fix that and open the project again, which \
             finishes the save; or delete the folder {STAGING} to keep the files as they are, \
             some from before the save and some from it"
        ),
    }
}

/// Renames the staged files over their targets, then removes. Safe to run
/// again after it stopped part way: a staged file already renamed and a
/// file already removed are skipped.
fn apply(dir: &Path, staging: &Path, swap: &Swap) -> Result<(), FormatError> {
    let files = staging.join(FILES);
    let mut touched: Vec<PathBuf> = Vec::new();
    let mut touch = |path: &Path| {
        let parent = path.parent().unwrap_or(dir).to_owned();
        if !touched.contains(&parent) {
            touched.push(parent);
        }
    };
    for w in &swap.writes {
        let (from, to) = (files.join(&w.rel), dir.join(&w.rel));
        if std::fs::symlink_metadata(&from).is_err() {
            // Renamed before the save stopped, unless the staged copy was
            // lost: then the target is not the length the list says.
            if std::fs::metadata(&to).is_ok_and(|m| m.len() == w.len) {
                continue;
            }
            return Err(FormatError::Io {
                path: from,
                source: std::io::Error::other("the staged copy is missing"),
            });
        }
        let parent = to.parent().unwrap_or(dir);
        std::fs::create_dir_all(parent).map_err(io(parent))?;
        std::fs::rename(&from, &to).map_err(io(&to))?;
        touch(&to);
    }
    for rel in &swap.removes {
        let path = dir.join(rel);
        match std::fs::remove_file(&path) {
            Ok(()) => touch(&path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(&path)(e)),
        }
    }
    for rel in &swap.folders {
        let path = dir.join(rel);
        // A link to a folder is not the save's to remove.
        let folder = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
        let empty = folder && std::fs::read_dir(&path).is_ok_and(|mut d| d.next().is_none());
        if empty {
            // One that stays (Windows keeps the current folder of a
            // program) is empty, which no load minds: no reason to stop a
            // save that is otherwise done.
            if std::fs::remove_dir(&path).is_ok() {
                touch(&path);
            }
        }
    }
    // New folders (`packs/glow`) are durable once their parents are.
    let mut synced = Vec::new();
    for folder in &touched {
        sync_up(folder, dir, &mut synced);
    }
    Ok(())
}

/// Clears the staging folder: the list first, so a stop part way leaves a
/// folder without one, which nothing reads.
fn finish(staging: &Path) -> Result<(), FormatError> {
    let ready = staging.join(READY);
    std::fs::remove_file(&ready).map_err(io(&ready))?;
    sync_dir(staging);
    std::fs::remove_dir_all(staging).map_err(io(staging))
}

/// A file a save writes or removes: `project.toml`, `.gitignore`,
/// `mappings.toml`, `timeline.toml`, `networks/*.toml` and the files of
/// `packs/<name>/`.
pub(crate) fn owned_file(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    match parts.as_slice() {
        [f] => ["project.toml", ".gitignore", mappings::FILE, timeline::FILE].contains(f),
        // Any `.toml` there: a save removes one that is not a network's.
        ["networks", f] => f.ends_with(".toml") && folder_name(f),
        ["packs", name, f] => folder_name(name) && pack::FILES.contains(f),
        _ => false,
    }
}

/// A folder a save removes: `packs/<name>`.
pub(crate) fn owned_folder(rel: &str) -> bool {
    matches!(rel.split('/').collect::<Vec<_>>().as_slice(), ["packs", name] if folder_name(name))
}

/// One part of a path, not hidden, with nothing that would break a line
/// of the list or mean a path on another system.
fn folder_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['\\', ':'])
        && !name.chars().any(char::is_control)
}

/// `path`, or the nearest folder above it that exists.
fn existing(path: &Path) -> PathBuf {
    let mut at = path;
    while std::fs::symlink_metadata(at).is_err() {
        match at.parent() {
            Some(p) => at = p,
            None => break,
        }
    }
    at.to_owned()
}

/// Whether `path`, or the nearest part of it that exists, is inside
/// `root` (canonical) with every link followed.
fn inside(root: &Path, path: &Path) -> bool {
    let mut at = Some(path);
    while let Some(p) = at {
        if let Ok(real) = p.canonicalize() {
            return real.starts_with(root);
        }
        at = p.parent();
    }
    false
}

/// An existing file the swap will replace or remove can be: it opens for
/// writing (a locked file does not). A file read-only by its permissions
/// alone is replaced by a rename in a folder that can be written, as
/// before; Windows refuses that, and the check says so first.
fn changeable(path: &Path) -> Result<(), FormatError> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    if meta.is_symlink() || (cfg!(unix) && meta.permissions().readonly()) {
        return Ok(());
    }
    let mut open = std::fs::OpenOptions::new();
    open.write(true);
    // A program that holds the file open there may let others write it and
    // not replace it, which is a right of its own (DELETE).
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const DELETE: u32 = 0x0001_0000;
        open.access_mode(GENERIC_WRITE | DELETE);
    }
    open.open(path).map(drop).map_err(|e| FormatError::Io {
        path: path.to_owned(),
        source: std::io::Error::new(e.kind(), format!("cannot be replaced: {e}")),
    })
}

/// A folder the swap renames into or removes from can be written: a file
/// is made in it and removed.
fn writable(folder: &Path) -> Result<(), FormatError> {
    let probe = probe(folder)?;
    std::fs::remove_file(&probe).map_err(io(&probe))
}

/// Makes an empty file in `folder`, for the caller to remove.
fn probe(folder: &Path) -> Result<PathBuf, FormatError> {
    // A name of its own, since two saves may probe one folder at once.
    static PROBES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = PROBES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let probe = folder.join(format!(".lasair-probe-{}-{n}~", std::process::id()));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|e| FormatError::Io {
            path: folder.to_owned(),
            source: std::io::Error::new(e.kind(), format!("cannot be written: {e}")),
        })?;
    Ok(probe)
}

/// A rename works only on one disk: a target folder on another one from
/// the staging folder (a linked `.cache/`, `networks/` or Pack folder) is
/// found before anything changes.
fn same_disk(staging: &Path, target: &Path) -> Result<(), FormatError> {
    if one_disk(staging, target)? {
        return Ok(());
    }
    Err(FormatError::Io {
        path: target.to_owned(),
        source: std::io::Error::other(format!(
            "on another disk from {}; a save renames its files into place, \
             which works only on one disk",
            staging.display()
        )),
    })
}

#[cfg(unix)]
fn one_disk(a: &Path, b: &Path) -> Result<bool, FormatError> {
    use std::os::unix::fs::MetadataExt as _;
    let disk = |path: &Path| std::fs::metadata(path).map(|m| m.dev()).map_err(io(path));
    Ok(disk(a)? == disk(b)?)
}

/// Renames an empty file from `a` to `b`, as the swap will: std has no
/// stable way to ask for a folder's disk, and its path does not tell (a
/// disk can be mounted in a folder, a drive letter stand for one).
#[cfg(not(unix))]
fn one_disk(a: &Path, b: &Path) -> Result<bool, FormatError> {
    if a == b {
        return Ok(true);
    }
    let from = probe(a)?;
    let to = b.join(from.file_name().unwrap_or_default());
    let renamed = std::fs::rename(&from, &to);
    std::fs::remove_file(if renamed.is_ok() { &to } else { &from }).map_err(io(&from))?;
    match renamed {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => Ok(false),
        Err(e) => Err(io(b)(e)),
    }
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), FormatError> {
    use std::io::Write as _;
    std::fs::File::create(path)
        .and_then(|mut f| {
            f.write_all(bytes)?;
            f.sync_all()
        })
        .map_err(io(path))
}

/// Syncs `folder` and each folder above it up to `root`, skipping those
/// in `done`: a new folder's entry is in its parent.
fn sync_up(folder: &Path, root: &Path, done: &mut Vec<PathBuf>) {
    let mut at = Some(folder);
    while let Some(p) = at {
        if !p.starts_with(root) {
            break;
        }
        if !done.iter().any(|d| d == p) {
            sync_dir(p);
            done.push(p.to_owned());
        }
        if p == root {
            break;
        }
        at = p.parent();
    }
}

/// A rename or removal is durable once its folder is on disk too. Windows
/// has no way to sync a folder and does not need one here.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Project, load, save};
    use lsr_core::graph::Network;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lsr-swap-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// The old project (main and `extra`) saved, and the new one (another
    /// description, no `extra`, a `third` network).
    fn old_and_new(dir: &Path) -> (Project, Project) {
        let mut old = Project::new("Show");
        old.networks.insert("extra".into(), Network::default());
        save(dir, &old).unwrap();
        let mut new = old.clone();
        new.description = "changed".into();
        new.networks.remove("extra");
        new.networks.insert("third".into(), Network::default());
        (old, new)
    }

    /// What `save(dir, new)` would change, without changing anything.
    fn plan(dir: &Path, new: &Project) -> Swap {
        let copy = temp(&format!(
            "{}-plan",
            dir.file_name().unwrap().to_string_lossy()
        ));
        copy_project(dir, &copy);
        let mut swap = Swap::default();
        // The same rules as `save`, read from a copy so `dir` stays as it is.
        save(&copy, new).unwrap();
        for rel in ["project.toml", "networks/main.toml", "networks/third.toml"] {
            let text = std::fs::read_to_string(copy.join(rel)).unwrap();
            swap.write(dir, rel.into(), text);
        }
        swap.remove(dir, "networks/extra.toml".into());
        std::fs::remove_dir_all(copy).unwrap();
        swap
    }

    fn copy_project(from: &Path, to: &Path) {
        for rel in [
            "project.toml",
            ".gitignore",
            "networks/main.toml",
            "networks/extra.toml",
        ] {
            let dest = to.join(rel);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::copy(from.join(rel), dest).unwrap();
        }
    }

    #[test]
    fn a_save_cut_before_its_list_changes_nothing() {
        let dir = temp("before");
        let (old, new) = old_and_new(&dir);
        let swap = plan(&dir, &new);
        assert_eq!(swap.writes.len(), 2, "main.toml is unchanged");
        let staging = dir.join(STAGING);
        swap.stage_files(&dir, &staging).unwrap();
        // The crash: no list. A load reads the old project and leaves the
        // staging folder alone; the next save clears it.
        assert_eq!(load(&dir).unwrap(), old);
        assert!(staging.is_dir());
        save(&dir, &new).unwrap();
        assert_eq!(load(&dir).unwrap(), new);
        assert!(!staging.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_save_cut_after_its_list_is_finished_by_the_next_load() {
        let dir = temp("after");
        let (_, new) = old_and_new(&dir);
        let swap = plan(&dir, &new);
        let staging = dir.join(STAGING);
        swap.stage_files(&dir, &staging).unwrap();
        swap.write_list(&dir, &staging).unwrap();
        assert_eq!(load(&dir).unwrap(), new);
        assert!(!dir.join("networks/extra.toml").exists());
        assert!(!staging.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_save_cut_in_the_middle_of_the_swap_is_finished_by_the_next_load() {
        let dir = temp("middle");
        let (old, new) = old_and_new(&dir);
        let swap = plan(&dir, &new);
        let staging = dir.join(STAGING);
        swap.stage_files(&dir, &staging).unwrap();
        swap.write_list(&dir, &staging).unwrap();
        // The crash: one file renamed and the stale network removed; the
        // project as it stands is a mix.
        let files = staging.join(FILES);
        std::fs::rename(files.join("project.toml"), dir.join("project.toml")).unwrap();
        std::fs::remove_file(dir.join("networks/extra.toml")).unwrap();
        assert_eq!(load(&dir).unwrap(), new);
        assert!(!staging.exists());
        // And again after every rename but before the list was removed.
        save(&dir, &old).unwrap();
        let swap = plan(&dir, &new);
        swap.stage_files(&dir, &staging).unwrap();
        swap.write_list(&dir, &staging).unwrap();
        apply(&dir, &staging, &swap).unwrap();
        assert_eq!(load(&dir).unwrap(), new);
        assert!(!staging.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_save_leaves_the_project_as_it_was() {
        let dir = temp("failed");
        let (old, new) = old_and_new(&dir);
        // `networks/third.toml` cannot be written: a folder has its name.
        std::fs::create_dir_all(dir.join("networks/third.toml/inside")).unwrap();
        let e = save(&dir, &new).unwrap_err();
        assert!(e.to_string().contains("third.toml"), "{e}");
        std::fs::remove_dir_all(dir.join("networks/third.toml")).unwrap();
        assert_eq!(load(&dir).unwrap(), old, "nothing was swapped");
        assert!(!dir.join(STAGING).exists());
        assert!(
            !dir.join(".cache").exists(),
            "the save made it, and took it away"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A junction, which Windows lets anyone make.
    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let native = |p: &Path| p.to_string_lossy().replace('/', "\\");
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &native(link), &native(target)])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "mklink /J {}", link.display());
    }

    /// Needs a second disk: the temporary folder's and the build's.
    #[cfg(windows)]
    #[test]
    fn a_folder_on_another_disk_fails_the_save_before_anything_changes() {
        let dir = temp("disks");
        let (old, new) = old_and_new(&dir);
        let other = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../target/lsr-swap-other-disk-{}",
            std::process::id()
        ));
        if std::fs::create_dir_all(&other).is_err() || one_disk(&dir, &other).unwrap() {
            eprintln!("skipped: the temporary folder and the build are on one disk");
            return;
        }
        let other = other.canonicalize().unwrap();
        let other = PathBuf::from(other.to_string_lossy().trim_start_matches(r"\\?\"));
        let networks = dir.join("networks");
        for f in std::fs::read_dir(&networks).unwrap() {
            let f = f.unwrap();
            std::fs::copy(f.path(), other.join(f.file_name())).unwrap();
        }
        std::fs::remove_dir_all(&networks).unwrap();
        junction(&networks, &other);
        let e = save(&dir, &new).unwrap_err();
        assert!(e.to_string().contains("on another disk"), "{e}");
        assert_eq!(load(&dir).unwrap(), old, "nothing was swapped");
        std::fs::remove_dir(&networks).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn a_list_shipped_in_a_project_touches_nothing_outside_it() {
        let root = temp("shipped");
        let dir = root.join("show.lasair");
        save(&dir, &Project::new("Show")).unwrap();
        let mine = root.join("mine.txt");
        std::fs::write(&mine, "keep").unwrap();
        let staging = dir.join(STAGING);
        std::fs::create_dir_all(staging.join(FILES)).unwrap();
        let ready = staging.join(READY);
        std::fs::write(&ready, format!("{HEADER}\nremove ../mine.txt\n")).unwrap();
        let e = load(&dir).unwrap_err();
        assert!(e.to_string().contains("not a file a save writes"), "{e}");
        assert!(mine.exists());
        // Through a link: `packs/glow` leads out of the project.
        #[cfg(unix)]
        {
            let outside = root.join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("pack.toml"), "mine").unwrap();
            std::fs::create_dir_all(dir.join("packs")).unwrap();
            std::os::unix::fs::symlink(&outside, dir.join("packs/glow")).unwrap();
            std::fs::write(&ready, format!("{HEADER}\nremove packs/glow/pack.toml\n")).unwrap();
            let e = load(&dir).unwrap_err();
            assert!(e.to_string().contains("outside the project"), "{e}");
            assert!(outside.join("pack.toml").exists());
        }
        #[cfg(windows)]
        {
            let outside = root.join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("pack.toml"), "mine").unwrap();
            std::fs::create_dir_all(dir.join("packs")).unwrap();
            junction(&dir.join("packs/glow"), &outside);
            std::fs::write(&ready, format!("{HEADER}\nremove packs/glow/pack.toml\n")).unwrap();
            let e = load(&dir).unwrap_err();
            assert!(e.to_string().contains("outside the project"), "{e}");
            assert!(outside.join("pack.toml").exists());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_save_that_changes_nothing_stages_nothing() {
        let dir = temp("nothing");
        let (old, _) = old_and_new(&dir);
        let before = std::fs::metadata(dir.join("project.toml"))
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        save(&dir, &old).unwrap();
        let after = std::fs::metadata(dir.join("project.toml"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(before, after);
        assert!(!dir.join(".cache").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_list_reads_back_and_refuses_paths_a_save_does_not_write() {
        let write = |rel: &str, len| Write {
            rel: rel.into(),
            len,
            text: String::new(),
        };
        let swap = Swap {
            writes: vec![
                write("project.toml", 120),
                write("networks/main.toml", 0),
                write("packs/glow/help.md", 7),
            ],
            removes: vec!["networks/old.toml".into(), "timeline.toml".into()],
            folders: vec!["packs/old".into()],
        };
        assert_eq!(Swap::from_list(&swap.to_list()).unwrap(), swap);
        for line in [
            "write 1 ../outside.toml",
            "write 1 /etc/hosts",
            "remove networks/../../x.toml",
            "remove networks/.toml",
            "remove networks/main.txt",
            "remove notes.txt",
            "remove packs/../networks/x/pack.toml",
            "remove packs/.git/pack.toml",
            "folder packs",
            "folder networks",
            "folder packs/glow/sub",
            "write",
            "write project.toml",
            "write x project.toml",
            "write 3 ../outside.toml",
            "remove networks/a\rb.toml",
        ] {
            let text = format!("{HEADER}\n{line}\n");
            assert!(Swap::from_list(&text).is_err(), "{line}");
        }
        assert!(Swap::from_list("lasair-save 2\n").is_err());
    }

    #[test]
    fn a_locked_file_fails_the_save_before_anything_changes() {
        let dir = temp("locked");
        let (old, new) = old_and_new(&dir);
        // A folder that cannot be written: `extra.toml` cannot go.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let networks = dir.join("networks");
            std::fs::set_permissions(&networks, std::fs::Permissions::from_mode(0o555)).unwrap();
            let e = save(&dir, &new).unwrap_err();
            std::fs::set_permissions(&networks, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(e.to_string().contains("cannot be written"), "{e}");
            assert_eq!(load(&dir).unwrap(), old, "nothing was swapped");
            assert!(!dir.join(".cache").exists());
        }
        // A locked file (Finder's Locked).
        #[cfg(target_os = "macos")]
        {
            let extra = dir.join("networks/extra.toml");
            let flags = |f: &str| {
                let ok = std::process::Command::new("chflags")
                    .args([f, extra.to_str().unwrap()])
                    .status()
                    .unwrap()
                    .success();
                assert!(ok);
            };
            flags("uchg");
            let e = save(&dir, &new).unwrap_err();
            flags("nouchg");
            assert!(e.to_string().contains("extra.toml"), "{e}");
            assert_eq!(load(&dir).unwrap(), old, "nothing was swapped");
        }
        // A file another program holds open. Most let others read and write
        // it meanwhile, but not replace it.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            const SHARE_READ: u32 = 1;
            const SHARE_WRITE: u32 = 2;
            for share in [SHARE_READ, SHARE_READ | SHARE_WRITE] {
                let held = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(share)
                    .open(dir.join("networks/extra.toml"))
                    .unwrap();
                let e = save(&dir, &new).unwrap_err();
                drop(held);
                assert!(e.to_string().contains("cannot be replaced"), "{e}");
                assert_eq!(load(&dir).unwrap(), old, "nothing was swapped");
            }
        }
        save(&dir, &new).unwrap();
        assert_eq!(load(&dir).unwrap(), new);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A terminal whose current folder is a removed Pack's keeps the
    /// folder, and the save is done all the same.
    #[cfg(windows)]
    #[test]
    fn a_pack_folder_in_use_does_not_stop_the_save() {
        use std::os::windows::fs::OpenOptionsExt as _;
        const SHARE_READ_WRITE: u32 = 3;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let dir = temp("folder-in-use");
        let (old, _) = old_and_new(&dir);
        let pack = dir.join("packs/old");
        std::fs::create_dir_all(&pack).unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&pack)
            .unwrap();
        let swap = Swap {
            folders: vec!["packs/old".into()],
            ..Swap::default()
        };
        apply(&dir, &dir.join(STAGING), &swap).unwrap();
        assert!(pack.exists(), "held, so it stays");
        assert_eq!(load(&dir).unwrap(), old, "an empty Pack folder is no Pack");
        drop(held);
        apply(&dir, &dir.join(STAGING), &swap).unwrap();
        assert!(!pack.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_save_before_the_next_load_finishes_the_one_that_stopped() {
        let dir = temp("save-first");
        let (_, new) = old_and_new(&dir);
        let swap = plan(&dir, &new);
        let staging = dir.join(STAGING);
        swap.stage_files(&dir, &staging).unwrap();
        swap.write_list(&dir, &staging).unwrap();
        std::fs::rename(
            staging.join(FILES).join("project.toml"),
            dir.join("project.toml"),
        )
        .unwrap();
        // A save of the new project with one more network, before any load.
        let mut newer = new.clone();
        newer.networks.insert("fourth".into(), Network::default());
        save(&dir, &newer).unwrap();
        assert_eq!(load(&dir).unwrap(), newer);
        assert!(!dir.join("networks/extra.toml").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_lost_staged_copy_is_not_taken_for_a_finished_rename() {
        let dir = temp("lost");
        let (_, new) = old_and_new(&dir);
        let swap = plan(&dir, &new);
        let staging = dir.join(STAGING);
        swap.stage_files(&dir, &staging).unwrap();
        swap.write_list(&dir, &staging).unwrap();
        std::fs::remove_file(staging.join(FILES).join("networks/third.toml")).unwrap();
        let e = load(&dir).unwrap_err();
        assert!(e.to_string().contains("staged copy is missing"), "{e}");
        assert!(e.to_string().contains(".cache/saving"), "{e}");
        // As the message says: delete the staging folder to open it as is.
        std::fs::remove_dir_all(&staging).unwrap();
        assert!(load(&dir).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn odd_files_in_networks_are_left_out_of_the_list() {
        let dir = temp("odd");
        let (_, new) = old_and_new(&dir);
        // A macOS `._` file from a shared drive: not the save's, left alone.
        std::fs::write(dir.join("networks/._main.toml"), "x").unwrap();
        save(&dir, &new).unwrap();
        assert!(dir.join("networks/._main.toml").exists());
        assert!(!dir.join("networks/extra.toml").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
