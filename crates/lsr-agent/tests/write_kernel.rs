//! `write_kernel` is staged like every other agent change (FR-G2): the file
//! is written only when the changes are accepted, discarding drops it, its
//! source has a size limit, and Show Lock refuses it. Also: no tool is
//! offered that no workspace can run (audit T22). Kernel files are judged
//! like any other project write (PRD A75): links that lead out of the
//! project are refused before anything is read or written, and several
//! kernels are written all or none.

use std::path::{Path, PathBuf};

use lsr_agent::lock::Scope;
use lsr_agent::tools::MAX_KERNEL_BYTES;
use lsr_agent::{Agent, NetworkWorkspace, Output, ShowLock, Workspace};
use lsr_core::Registry;
use lsr_core::graph::{Edit, Network, NodeId};
use serde_json::json;

const KERNEL: &str = "@P.y += 1;\n";
const OLD: &str = "@P.x += 1;\n";

/// A network workspace with a project folder; counts operator reloads.
struct Project {
    inner: NetworkWorkspace,
    dir: PathBuf,
    reloads: u32,
    /// `false`: changes stay in memory (`serve --no-save`).
    save: bool,
}

impl Project {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("lsr-agent-kernel-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("kernels")).unwrap();
        Self {
            inner: NetworkWorkspace::new(Registry::default()),
            dir,
            reloads: 0,
            save: true,
        }
    }

    fn kernel(&self, file: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join("kernels").join(file)).ok()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

impl Workspace for Project {
    fn network(&self) -> &Network {
        self.inner.network()
    }
    fn registry(&self) -> &Registry {
        self.inner.registry()
    }
    fn apply(&mut self, label: &str, edits: Vec<Edit>) -> Result<(), String> {
        self.inner.apply(label, edits)
    }
    fn cook_errors(&mut self) -> Vec<(NodeId, String)> {
        Vec::new()
    }
    fn project_dir(&self) -> Option<&Path> {
        Some(&self.dir)
    }
    fn can_write_files(&self) -> bool {
        self.save
    }
    fn files_changed(&mut self) -> Result<(), String> {
        self.reloads += 1;
        Ok(())
    }
}

fn agent(lock: ShowLock) -> Agent {
    Agent::new(
        Scope::defaults()
            .into_iter()
            .chain([Scope::Accept])
            .collect(),
        lock,
    )
}

fn json(o: &Output) -> serde_json::Value {
    match o {
        Output::Json(v) => v.clone(),
        other => panic!("expected JSON, got {other:?}"),
    }
}

fn refused(o: &Output) -> String {
    match o {
        Output::Error(e) => e.clone(),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn write(name: &str, source: &str) -> serde_json::Value {
    json!({"name": name, "target": "points", "source": source})
}

#[test]
fn a_kernel_is_written_only_on_accept() {
    let mut ws = Project::new("accept");
    std::fs::write(ws.dir.join("kernels/lift.atk"), OLD).unwrap();
    let mut a = agent(ShowLock::default());
    let out = json(&a.call(&mut ws, "write_kernel", &write("lift", KERNEL)));
    assert_eq!(out["staged"], true, "{out}");
    assert_eq!(
        ws.kernel("lift.atk").as_deref(),
        Some(OLD),
        "not on disk yet"
    );
    assert_eq!(ws.reloads, 0);

    // Review shows the kernel's name, what it replaces and the new text.
    let review = json(&a.call(&mut ws, "review_changes", &json!({})));
    assert_eq!(review["count"], 1, "{review}");
    let k = &review["kernels"][0];
    assert_eq!(k["file"], "kernels/lift.atk");
    assert_eq!(k["operator"], "kernel.lift");
    assert_eq!(k["replaces"], OLD);
    assert_eq!(k["source"], KERNEL);
    assert!(
        review["staged"][0]
            .as_str()
            .unwrap()
            .contains("kernels/lift.atk"),
        "{review}"
    );

    json(&a.call(&mut ws, "accept_changes", &json!({})));
    assert_eq!(ws.kernel("lift.atk").as_deref(), Some(KERNEL));
    assert_eq!(ws.reloads, 1);
    assert!(!a.has_staged());
}

#[test]
fn discarding_a_staged_kernel_leaves_the_old_file() {
    let mut ws = Project::new("discard");
    std::fs::write(ws.dir.join("kernels/lift.atk"), OLD).unwrap();
    let mut a = agent(ShowLock::default());
    json(&a.call(&mut ws, "write_kernel", &write("lift", KERNEL)));
    json(&a.call(&mut ws, "write_kernel", &write("fresh", KERNEL)));
    let out = json(&a.call(&mut ws, "discard_changes", &json!({})));
    assert_eq!(out["discarded"], 2);
    // Accepting afterwards writes nothing.
    json(&a.call(&mut ws, "accept_changes", &json!({})));
    assert_eq!(ws.kernel("lift.atk").as_deref(), Some(OLD));
    assert_eq!(ws.kernel("fresh.atk"), None);
    assert_eq!(ws.reloads, 0);
}

#[test]
fn an_oversized_kernel_is_refused() {
    let mut ws = Project::new("size");
    let mut a = agent(ShowLock::default());
    let big = format!("{KERNEL}{}", " ".repeat(MAX_KERNEL_BYTES));
    let why = refused(&a.call(&mut ws, "write_kernel", &write("big", &big)));
    assert!(why.contains("limit"), "{why}");
    assert!(!a.has_staged());
}

#[test]
fn show_lock_refuses_write_kernel() {
    let mut ws = Project::new("lock");
    let lock = ShowLock {
        engaged: true,
        ..ShowLock::default()
    };
    let mut a = agent(lock);
    refused(&a.call(&mut ws, "write_kernel", &write("lift", KERNEL)));
    assert!(!a.has_staged());
    assert_eq!(ws.kernel("lift.atk"), None);
}

/// Audit T22: no workspace runs Python on request, so no session is
/// offered a tool to do it, not even one with `python.exec` (which lets it
/// write Python into the network instead).
#[test]
fn no_tool_is_offered_that_no_workspace_can_run() {
    let every: std::collections::BTreeSet<Scope> = [
        Scope::Edit,
        Scope::Accept,
        Scope::Stage,
        Scope::Files,
        Scope::PythonExec,
    ]
    .into_iter()
    .collect();
    let a = Agent::new(every, ShowLock::default());
    assert!(a.tools().iter().all(|t| t.name != "python_exec"));
    let mut ws = Project::new("exec");
    let mut a = a;
    let why = refused(&a.call(&mut ws, "python_exec", &json!({"code": "1"})));
    assert!(why.contains("unknown tool"), "{why}");
}

/// A folder outside the project with a file in it, removed when dropped.
#[cfg(unix)]
struct Outside(PathBuf);

#[cfg(unix)]
impl Outside {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("lsr-agent-outside-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("secret"), "SECRET\n").unwrap();
        Self(dir)
    }

    fn secret(&self) -> String {
        std::fs::read_to_string(self.0.join("secret")).unwrap()
    }
}

#[cfg(unix)]
impl Drop for Outside {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// A kernel file that is a link out of the project is refused at staging
/// without its target being read, and one swapped in after staging is
/// refused at accept without being written.
#[cfg(unix)]
#[test]
fn a_kernel_link_out_of_the_project_is_refused() {
    use std::os::unix::fs::symlink;
    let out = Outside::new("file");
    let mut ws = Project::new("link-out");
    let link = ws.dir.join("kernels/lift.atk");
    symlink(out.0.join("secret"), &link).unwrap();
    let mut a = agent(ShowLock::default());
    let why = refused(&a.call(&mut ws, "write_kernel", &write("lift", KERNEL)));
    assert!(!why.contains("SECRET"), "{why}");
    assert!(!a.has_staged());

    // Staged while it was a plain file, then made a link before accept.
    std::fs::remove_file(&link).unwrap();
    json(&a.call(&mut ws, "write_kernel", &write("lift", KERNEL)));
    symlink(out.0.join("secret"), &link).unwrap();
    refused(&a.call(&mut ws, "accept_changes", &json!({})));
    assert_eq!(out.secret(), "SECRET\n");
    assert!(a.has_staged(), "the change stays staged");
    assert_eq!(ws.reloads, 0);
}

/// `kernels` itself a link out of the project: refused, nothing written.
#[cfg(unix)]
#[test]
fn a_kernels_folder_link_out_of_the_project_is_refused() {
    let out = Outside::new("folder");
    let mut ws = Project::new("folder-link");
    std::fs::remove_dir(ws.dir.join("kernels")).unwrap();
    std::os::unix::fs::symlink(&out.0, ws.dir.join("kernels")).unwrap();
    let mut a = agent(ShowLock::default());
    refused(&a.call(&mut ws, "write_kernel", &write("secret", KERNEL)));
    refused(&a.call(&mut ws, "write_kernel", &write("lift", KERNEL)));
    json(&a.call(&mut ws, "accept_changes", &json!({})));
    assert_eq!(out.secret(), "SECRET\n");
    assert!(!out.0.join("lift.atk").exists());
}

/// A link that stays inside the project is allowed: review shows the text
/// of the file it leads to, and accept writes that file (the link stays).
#[cfg(unix)]
#[test]
fn a_kernel_link_inside_the_project_writes_its_target() {
    let mut ws = Project::new("link-in");
    std::fs::create_dir_all(ws.dir.join("shared")).unwrap();
    std::fs::write(ws.dir.join("shared/lift.atk"), OLD).unwrap();
    let link = ws.dir.join("kernels/lift.atk");
    std::os::unix::fs::symlink("../shared/lift.atk", &link).unwrap();
    let mut a = agent(ShowLock::default());
    json(&a.call(&mut ws, "write_kernel", &write("lift", KERNEL)));
    let review = json(&a.call(&mut ws, "review_changes", &json!({})));
    assert_eq!(review["kernels"][0]["replaces"], OLD);
    json(&a.call(&mut ws, "accept_changes", &json!({})));
    assert_eq!(
        std::fs::read_to_string(ws.dir.join("shared/lift.atk")).unwrap(),
        KERNEL
    );
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

/// Several kernels are written all or none: when the second cannot be
/// written, the first file is untouched, no temporary file is left and
/// both stay staged.
#[test]
fn kernels_are_written_all_or_none() {
    let mut ws = Project::new("atomic");
    std::fs::write(ws.dir.join("kernels/a.atk"), OLD).unwrap();
    let mut a = agent(ShowLock::default());
    json(&a.call(&mut ws, "write_kernel", &write("a", KERNEL)));
    json(&a.call(&mut ws, "write_kernel", &write("b", KERNEL)));
    // The second's target becomes a folder after staging.
    std::fs::create_dir(ws.dir.join("kernels/b.atk")).unwrap();
    refused(&a.call(&mut ws, "accept_changes", &json!({})));
    assert_eq!(ws.kernel("a.atk").as_deref(), Some(OLD));
    let names: Vec<String> = std::fs::read_dir(ws.dir.join("kernels"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!names.iter().any(|n| n.ends_with(".tmp")), "{names:?}");
    assert_eq!(a.staged_kernels().len(), 2);
    assert_eq!(ws.reloads, 0);
}

/// Where changes stay in memory (`serve --no-save`) kernels, which are
/// files, are refused at staging.
#[test]
fn kernels_are_refused_where_changes_are_not_saved() {
    let mut ws = Project::new("no-save");
    ws.save = false;
    let mut a = agent(ShowLock::default());
    let why = refused(&a.call(&mut ws, "write_kernel", &write("lift", KERNEL)));
    assert!(why.contains("--no-save"), "{why}");
    assert!(!a.has_staged());
    assert_eq!(ws.kernel("lift.atk"), None);
}
