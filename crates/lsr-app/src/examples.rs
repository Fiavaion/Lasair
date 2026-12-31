//! The examples that ship with Lasair open as an unsaved copy, and a
//! project saved somewhere else takes its own files along.
//!
//! An installed Lasair keeps its examples inside the program: in the signed
//! app on macOS, where a changed file would break the signature, or in a
//! folder the user may not write. The app writes into the folder of an open
//! project (autosave, caches), so such an example is copied into the
//! settings folder first, and the project opens from there without a folder
//! of its own: Save asks for one. In a source checkout the examples are
//! ordinary projects.

use std::path::{Path, PathBuf};

/// The folder of the copies, in the settings folder. Storage lists it.
const FOLDER: &str = "examples";
/// What a project folder holds beside what a save writes, and the project
/// does not open without: its own operators.
const OWN: [&str; 4] = ["ops", "kernels", "comfy", "shaders"];
/// What a save writes itself.
const SAVED: [&str; 3] = ["project.toml", "networks", "packs"];

/// Whether `dir` is an example inside an installed Lasair.
fn installed(dir: &Path) -> bool {
    crate::palette::shipped().is_some_and(|root| inside(dir, &root))
}

/// Whether `dir` is an example of the installation at `root`; a source
/// checkout is none.
fn inside(dir: &Path, root: &Path) -> bool {
    let (dir, examples) = (whole(dir), whole(&root.join("examples")));
    !root.join("Cargo.toml").exists() && dir != examples && dir.starts_with(examples)
}

/// `path` without links and `..`: as far as it exists, for one that is
/// still to be made.
fn whole(path: &Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|_| match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
                whole(parent).join(name)
            }
            _ => path.to_owned(),
        })
}

/// Whether `to` lies in the folder `from`, below it.
pub fn is_within(to: &Path, from: &Path) -> bool {
    let (to, from) = (whole(to), whole(from));
    to != from && to.starts_with(from)
}

fn copies() -> PathBuf {
    crate::settings::config_dir()
        .filter(|d| !lsr_core::user_data::was_removed(d))
        .unwrap_or_else(|| std::env::temp_dir().join("lasair"))
        .join(FOLDER)
}

/// If `dir` is an installed example, the fresh copy to open instead.
pub fn copy_of(dir: &Path) -> std::io::Result<Option<PathBuf>> {
    if !installed(dir) {
        return Ok(None);
    }
    // The name of the folder itself, whatever `..` the path has: the copy
    // is always one folder in `copies`, which may be removed.
    let dir = whole(dir);
    let Some(name) = dir.file_name() else {
        return Ok(None);
    };
    let to = copies().join(name);
    // What an earlier look at it left (caches) goes.
    if to.exists() {
        std::fs::remove_dir_all(&to)?;
    }
    copy(&dir, &to)?;
    Ok(Some(to))
}

/// Copies to `to` what the project at `from` needs beside what a save
/// writes: its own operators, and with `all` (an example's copy, whose
/// folder is not the user's) its media too. Files of the same name are
/// replaced, others left. Returns whether there were operators.
pub fn take_along(from: &Path, to: &Path, all: bool) -> std::io::Result<bool> {
    let mut operators = false;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let own = OWN.contains(&&*name);
        if own || (all && !SAVED.contains(&&*name) && !name.starts_with('.')) {
            copy(&entry.path(), &to.join(&*name))?;
            operators |= own;
        }
    }
    Ok(operators)
}

/// Whether `dir` is one of the copies.
pub fn is_copy(dir: &Path) -> bool {
    dir.parent() == Some(copies().as_path())
}

/// A file, or a folder with all in it.
fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    if !from.is_dir() {
        // Written, not cloned with its mode: an installed file may be
        // read-only.
        return std::fs::write(to, std::fs::read(from)?);
    }
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        copy(&entry.path(), &to.join(entry.file_name()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lsr-examples-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_an_installations_examples_are_copied() {
        let app = root("installed");
        let example = app.join("examples/a.lasair");
        std::fs::create_dir_all(&example).unwrap();
        assert!(inside(&example, &app));
        assert!(!inside(&app.join("packs"), &app));
        assert!(!inside(&std::env::temp_dir(), &app));
        // The folder of them all, however it is written, is no example: its
        // copy would have no name of its own.
        assert!(!inside(&example.join(".."), &app));
        assert!(!inside(&app.join("examples"), &app));
        assert!(inside(&example.join("../a.lasair"), &app));
        std::fs::write(app.join("Cargo.toml"), "").unwrap();
        assert!(!inside(&example, &app), "a checkout's are projects");
        std::fs::remove_dir_all(app).unwrap();
    }

    #[test]
    fn a_folder_inside_another_is_noticed_before_it_exists() {
        let from = root("within");
        std::fs::create_dir_all(from.join("ops")).unwrap();
        assert!(is_within(&from.join("ops/new.lasair"), &from));
        assert!(is_within(&from.join("not/there/new.lasair"), &from));
        assert!(!is_within(&from, &from));
        assert!(!is_within(&from.join("ops/.."), &from));
        assert!(!is_within(&from.with_extension("lasair"), &from));
        std::fs::remove_dir_all(from).unwrap();
    }

    #[test]
    fn a_new_folder_gets_the_operators_and_an_examples_media() {
        let dir = root("along");
        let (from, to) = (dir.join("from"), dir.join("to"));
        for (file, text) in [
            ("project.toml", "old"),
            ("networks/main.toml", "old"),
            (".cache/autosave/x", "old"),
            ("ops/mine.py", "new"),
            ("media/clip.mov", "new"),
        ] {
            let path = from.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        std::fs::create_dir_all(to.join("ops")).unwrap();
        std::fs::write(to.join("ops/theirs.py"), "kept").unwrap();
        assert!(take_along(&from, &to, false).unwrap());
        assert!(to.join("ops/mine.py").is_file() && to.join("ops/theirs.py").is_file());
        assert!(!to.join("media").exists(), "media stays where it is");
        take_along(&from, &to, true).unwrap();
        assert!(to.join("media/clip.mov").is_file());
        for not in ["project.toml", "networks", ".cache"] {
            assert!(!to.join(not).exists(), "{not}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
