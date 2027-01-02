//! Which files operators may write outside the project folder (PRD A75).
//!
//! An operator that writes a file the project names (File Out, Mesh File
//! Out) may write inside the project folder without asking. Any other
//! target (an absolute path elsewhere, a `..` path that leaves the folder,
//! a link inside the folder that points out of it, or any path while the
//! project has no folder yet) is written only once the user has approved
//! that exact path, so opening a project from someone else cannot change
//! files elsewhere on the machine.
//!
//! The list is process-wide, like the project: one is open at a time.
//! Opening a project clears it. The app's dialog approves or refuses what
//! [`blocked`] lists; headless `--allow-file-writes` approves everything.
//! [`check`] touches the file system, so operators call it on their worker
//! thread just before writing, never in a cook.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock};

/// How every refusal starts, so a node can tell this error from others
/// and try again when the approvals change ([`generation`]).
pub const NEEDS_APPROVAL: &str = "writing outside the project folder needs your approval";

/// A write that was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    /// The file that would be written: absolute, with every link and `..`
    /// followed. Approval is for this file ([`allow`]).
    pub path: PathBuf,
    /// How the project names it, when links or `..` make that read
    /// differently from `path`.
    pub named: Option<PathBuf>,
    /// The user said no this session: listed, but no longer asked about.
    pub refused: bool,
}

/// Refused writes kept for the dialog. A path driven by live values could
/// name a new file every frame; past this many, more are refused unlisted.
const MAX_BLOCKED: usize = 256;

/// Links followed while resolving one path before giving up (a loop).
const MAX_LINKS: usize = 40;

#[derive(Default)]
struct State {
    allowed: Vec<PathBuf>,
    blocked: Vec<Blocked>,
}

static STATE: RwLock<State> = RwLock::new(State {
    allowed: Vec::new(),
    blocked: Vec::new(),
});
static ALL: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static ASKING: AtomicU64 = AtomicU64::new(0);

/// Bumped whenever an approval is given or taken away: a node whose write
/// was refused tries again when it moves.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Bumped whenever a new write is refused: the app looks at [`blocked`]
/// again when it moves, not every frame.
pub fn asking() -> u64 {
    ASKING.load(Ordering::Acquire)
}

/// Forgets every approval and refusal (another project opened).
pub fn clear() {
    let mut s = STATE.write().unwrap_or_else(PoisonError::into_inner);
    if !s.allowed.is_empty() || !s.blocked.is_empty() {
        s.allowed.clear();
        s.blocked.clear();
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
}

/// Approves every write (headless `--allow-file-writes`).
pub fn allow_all(on: bool) {
    if ALL.swap(on, Ordering::AcqRel) != on {
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
}

/// Approves writing each of `paths`, given as [`Blocked::path`] lists
/// them (resolved). No file system calls.
pub fn allow(paths: impl IntoIterator<Item = PathBuf>) {
    let mut s = STATE.write().unwrap_or_else(PoisonError::into_inner);
    for p in paths {
        s.blocked.retain(|b| b.path != p);
        if !s.allowed.contains(&p) {
            s.allowed.push(p);
        }
    }
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// Records that the user refused `paths`: they stay blocked and listed,
/// and are not asked about again until the project is reopened.
pub fn refuse(paths: impl IntoIterator<Item = PathBuf>) {
    let mut s = STATE.write().unwrap_or_else(PoisonError::into_inner);
    for p in paths {
        for b in s.blocked.iter_mut().filter(|b| b.path == p) {
            b.refused = true;
        }
    }
}

/// The writes refused so far, oldest first.
pub fn blocked() -> Vec<Blocked> {
    STATE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .blocked
        .clone()
}

/// Whether an operator may write `path` for the project in `project`
/// (`None`: not saved yet), and if so the file to write: `path` with every
/// link and `..` followed. Write that file, not `path`, so what was
/// judged is what is written. Makes file system calls: worker threads only.
pub fn check(project: Option<&Path>, path: &Path) -> Result<PathBuf, String> {
    if ALL.load(Ordering::Acquire) {
        return Ok(path.to_path_buf());
    }
    let named = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let Some(target) = resolve(&named) else {
        return Err(format!(
            "cannot write {}: its links never end",
            named.display()
        ));
    };
    {
        let s = STATE.read().unwrap_or_else(PoisonError::into_inner);
        if s.allowed.contains(&target) {
            return Ok(target);
        }
    }
    // Inside means below the folder's real place: a link in the project
    // that leads elsewhere is elsewhere.
    if let Some(dir) = project.and_then(resolve)
        && target != dir
        && target.starts_with(&dir)
        && !names_a_stream(&target, &dir)
    {
        return Ok(target);
    }
    let named = (named != target).then_some(named);
    let message = match &named {
        Some(n) => format!(
            "{NEEDS_APPROVAL}: {} (named {}); File > Allow File Writes…, or --allow-file-writes when headless",
            target.display(),
            n.display()
        ),
        None => format!(
            "{NEEDS_APPROVAL}: {}; File > Allow File Writes…, or --allow-file-writes when headless",
            target.display()
        ),
    };
    let mut s = STATE.write().unwrap_or_else(PoisonError::into_inner);
    if s.blocked.len() < MAX_BLOCKED && !s.blocked.iter().any(|b| b.path == target) {
        s.blocked.push(Blocked {
            path: target,
            named,
            refused: false,
        });
        ASKING.fetch_add(1, Ordering::AcqRel);
    }
    Err(message)
}

/// Whether `target` in `dir` names a stream beside a file's content
/// (`notes.txt:x`, Windows): [`resolve`] cannot tell whether the file
/// before the colon is a link, which the write would follow.
fn names_a_stream(target: &Path, dir: &Path) -> bool {
    cfg!(windows)
        && target
            .strip_prefix(dir)
            .is_ok_and(|rel| rel.to_string_lossy().contains(':'))
}

/// `path` made absolute with `.` and `..` folded, without touching the
/// file system (so it works for files that do not exist yet). Links are
/// not followed: use [`resolve`] to learn where a write would land.
pub fn normalise(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for c in absolute.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => up(&mut out),
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// One level up, never above the root: `/..` is `/`.
fn up(path: &mut PathBuf) {
    if matches!(path.components().next_back(), Some(Component::Normal(_))) {
        path.pop();
    }
}

/// `\\?\C:\show` as `C:\show` and `\\?\UNC\pc\share` as `\\pc\share`:
/// Windows has two spellings of one folder, and only one may be compared.
/// Other paths, and every path elsewhere, stay as they are.
pub fn without_verbatim(path: PathBuf) -> PathBuf {
    use std::path::Prefix;
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return path;
    };
    let plain = match prefix.kind() {
        Prefix::VerbatimDisk(letter) => format!("{}:", char::from(letter)).into(),
        Prefix::VerbatimUNC(server, share) => {
            let mut p = std::ffi::OsString::from(r"\\");
            p.push(server);
            p.push(r"\");
            p.push(share);
            p
        }
        _ => return path,
    };
    let mut out = PathBuf::from(plain);
    out.push(parts.as_path());
    out
}

/// Where a write to `path` would land: the absolute path with every link
/// followed, each `..` taken after the links before it (as the system
/// does), and a link whose target does not exist yet followed to that
/// target. Parts that do not exist stay as written. `None` when the links
/// loop. Makes file system calls.
pub fn resolve(path: &Path) -> Option<PathBuf> {
    let path = without_verbatim(path.to_path_buf());
    let absolute = std::path::absolute(&path).unwrap_or(path);
    // The parts still to walk, the next one last.
    let mut todo: Vec<std::ffi::OsString> = absolute
        .components()
        .rev()
        .map(|c| c.as_os_str().to_owned())
        .collect();
    let mut out = PathBuf::new();
    let mut links = 0;
    while let Some(part) = todo.pop() {
        match Path::new(&part).components().next() {
            None | Some(Component::CurDir) => {}
            Some(Component::ParentDir) => up(&mut out),
            // A root or drive: pushing it starts again from there, which
            // is what an absolute link target means.
            Some(Component::Prefix(_) | Component::RootDir) => out.push(&part),
            Some(Component::Normal(_)) => {
                let next = out.join(&part);
                match std::fs::read_link(&next) {
                    Ok(to) => {
                        links += 1;
                        if links > MAX_LINKS {
                            return None;
                        }
                        todo.extend(to.components().rev().map(|c| c.as_os_str().to_owned()));
                    }
                    // Not a link, or not there yet.
                    Err(_) => out = next,
                }
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder under the system temp folder.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lsr-writes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn normalise_folds_dots_without_the_file_system() {
        let base = std::env::temp_dir().join("lsr-none");
        assert_eq!(
            normalise(&base.join("a/./b/../c.txt")),
            normalise(&base.join("a/c.txt"))
        );
        assert_eq!(
            normalise(&base.join("p.lasair/../../x")),
            normalise(&std::env::temp_dir().join("x"))
        );
        assert!(normalise(Path::new("relative.txt")).is_absolute());
    }

    /// Only the text: no such computer is asked for.
    #[cfg(windows)]
    #[test]
    fn verbatim_paths_are_spelled_plainly() {
        for (verbatim, plain) in [
            (r"\\?\C:\show\a.txt", r"C:\show\a.txt"),
            (r"\\?\UNC\pc\share\show\a.txt", r"\\pc\share\show\a.txt"),
            (r"\\pc\share\a.txt", r"\\pc\share\a.txt"),
            (r"\\.\COM1", r"\\.\COM1"),
            (r"C:foo", r"C:foo"),
        ] {
            assert_eq!(without_verbatim(verbatim.into()), PathBuf::from(plain));
        }
    }

    // One test: the list is process-wide, so these steps must not run
    // beside each other. Other tests in this crate do not touch it.
    #[test]
    fn inside_is_free_outside_asks_and_approval_is_by_exact_file() {
        let project = folder("project");
        let outside = folder("outside");
        // The temp folder is itself behind a link on macOS.
        let real_project = resolve(&project).unwrap();
        let real_outside = resolve(&outside).unwrap();

        // Inside the project folder, existing or not, nested or not; the
        // answer is the file to write.
        assert_eq!(
            check(Some(&project), &project.join("out.csv")),
            Ok(real_project.join("out.csv"))
        );
        assert!(check(Some(&project), &project.join("new/deep/out.csv")).is_ok());
        assert_eq!(
            check(Some(&project), &project.join("a/../out.csv")),
            Ok(real_project.join("out.csv"))
        );
        assert!(
            check(Some(&project), &project).is_err(),
            "the folder itself"
        );

        // Outside: an absolute path, a `..` path, and anything at all
        // while the project has no folder.
        let target = outside.join("victim.txt");
        let real_target = real_outside.join("victim.txt");
        let asked = asking();
        let e = check(Some(&project), &target).unwrap_err();
        assert!(e.starts_with(NEEDS_APPROVAL), "{e}");
        assert_eq!(asking(), asked + 1, "a new refusal asks");
        let dotted = project
            .join("..")
            .join(outside.file_name().unwrap())
            .join("victim.txt");
        assert!(check(Some(&project), &dotted).is_err());
        assert_eq!(asking(), asked + 1, "the same file is listed once");
        assert!(check(None, &project.join("out.csv")).is_err());
        assert!(blocked().iter().any(|b| b.path == real_target));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let listed = |path: &Path| {
                let e = check(Some(&project), path).unwrap_err();
                assert!(e.starts_with(NEEDS_APPROVAL), "{e}");
                blocked()
                    .into_iter()
                    .find(|b| b.named.as_deref() == Some(path))
                    .expect("listed with the name the project uses")
                    .path
            };
            // A link inside the project that points out of it is outside,
            // and the dialog can show where it goes.
            let link = project.join("exports");
            symlink(&outside, &link).unwrap();
            assert_eq!(
                listed(&link.join("via-link.txt")),
                real_outside.join("via-link.txt")
            );
            // `..` after a link is taken from where the link leads, as the
            // system does: this is beside `outside`, not in the project.
            let deep = outside.join("deep");
            std::fs::create_dir_all(&deep).unwrap();
            let far = project.join("far");
            symlink(&deep, &far).unwrap();
            assert_eq!(listed(&far.join("../up.txt")), real_outside.join("up.txt"));
            // A link to a file that does not exist yet: opening it for
            // writing would create that file.
            let dangling = project.join("notes.txt");
            symlink(outside.join("made.txt"), &dangling).unwrap();
            assert_eq!(listed(&dangling), real_outside.join("made.txt"));
            // The same through a relative link, and a link to a link.
            let relative = project.join("rel.txt");
            symlink(Path::new("exports").join("rel-made.txt"), &relative).unwrap();
            assert_eq!(listed(&relative), real_outside.join("rel-made.txt"));
            // Links inside the project that stay inside are free.
            std::fs::create_dir_all(project.join("out")).unwrap();
            symlink("out", project.join("alias")).unwrap();
            assert_eq!(
                check(Some(&project), &project.join("alias/a.csv")),
                Ok(real_project.join("out/a.csv"))
            );
            // Links that loop are an error nobody can approve.
            symlink("loop-b", project.join("loop-a")).unwrap();
            symlink("loop-a", project.join("loop-b")).unwrap();
            let e = check(Some(&project), &project.join("loop-a/x.txt")).unwrap_err();
            assert!(!e.starts_with(NEEDS_APPROVAL), "{e}");
        }

        #[cfg(windows)]
        {
            let junction = |link: &Path, target: &Path| {
                let ok = std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .args([link, target])
                    .stdout(std::process::Stdio::null())
                    .status()
                    .unwrap()
                    .success();
                assert!(ok, "mklink /J {}", link.display());
            };
            let lands = |path: &Path| {
                let e = check(Some(&project), path).unwrap_err();
                assert!(e.starts_with(NEEDS_APPROVAL), "{e}");
                resolve(path).unwrap()
            };
            // A junction out of the project, and `..` after it. Windows
            // folds `..` before it follows links, so this one is inside.
            let link = project.join("exports");
            junction(&link, &outside);
            assert_eq!(
                lands(&link.join("via-link.txt")),
                real_outside.join("via-link.txt")
            );
            assert_eq!(
                check(Some(&project), &link.join(r"..\up.txt")),
                Ok(real_project.join("up.txt"))
            );
            // One that stays inside is free.
            std::fs::create_dir_all(project.join("out")).unwrap();
            junction(&project.join("alias"), &project.join("out"));
            assert_eq!(
                check(Some(&project), &project.join(r"alias\a.csv")),
                Ok(real_project.join(r"out\a.csv"))
            );
            // The verbatim spelling is the same folder, either way round.
            let verbatim = |p: &Path| PathBuf::from(format!(r"\\?\{}", p.display()));
            assert_eq!(
                check(Some(&verbatim(&project)), &project.join("out.csv")),
                Ok(real_project.join("out.csv"))
            );
            assert_eq!(
                check(Some(&project), &verbatim(&project.join("out.csv"))),
                Ok(real_project.join("out.csv"))
            );
            assert_eq!(
                lands(&verbatim(&outside.join("x.txt"))),
                real_outside.join("x.txt")
            );
            // A stream of a file in the project: it may be a link's.
            lands(&project.join("out.csv:x"));
            // Relative to a drive's current folder (`C:foo`), not to the
            // project; and the root of the drive.
            let drive = &project.to_str().unwrap()[..2];
            let here = std::env::current_dir().unwrap();
            if here.starts_with(format!(r"{drive}\")) {
                let drive_relative = project.join(format!("{drive}foo.txt"));
                assert_eq!(
                    lands(&drive_relative),
                    resolve(&here).unwrap().join("foo.txt")
                );
            }
            let rooted = Path::new(r"\foo.txt");
            assert_eq!(
                lands(&project.join(rooted)),
                PathBuf::from(format!(r"{drive}\foo.txt"))
            );
        }

        // Approval is for that file only, and moves the generation.
        let before = generation();
        allow([real_target.clone()]);
        assert_ne!(generation(), before);
        assert_eq!(check(Some(&project), &target), Ok(real_target.clone()));
        assert!(
            check(Some(&project), &dotted).is_ok(),
            "same file, other spelling"
        );
        assert!(check(Some(&project), &outside.join("other.txt")).is_err());
        assert!(!blocked().iter().any(|b| b.path == real_target));

        // A refusal stays listed and is not asked about again.
        let other = real_outside.join("other.txt");
        let asked = asking();
        refuse([other.clone()]);
        assert!(check(Some(&project), &other).is_err());
        assert_eq!(asking(), asked);
        assert!(blocked().iter().any(|b| b.path == other && b.refused));

        // Another project: nothing carries over.
        clear();
        assert!(blocked().is_empty());
        assert!(check(Some(&project), &target).is_err());

        // A path that changes every frame does not grow the list for ever.
        for i in 0..MAX_BLOCKED + 10 {
            assert!(check(Some(&project), &outside.join(format!("f{i}.txt"))).is_err());
        }
        assert_eq!(blocked().len(), MAX_BLOCKED);

        // Headless: everything, until switched off again.
        allow_all(true);
        assert!(check(None, &outside.join("anything.txt")).is_ok());
        allow_all(false);
        assert!(check(None, &outside.join("anything.txt")).is_err());

        clear();
        let _ = std::fs::remove_dir_all(project);
        let _ = std::fs::remove_dir_all(outside);
    }
}
