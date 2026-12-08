//! Exit codes and messages of the commands scripts and CI gate on. Success
//! exits 0. A missing, unreadable or broken project, a failed check and bad
//! arguments exit non-zero with a message on stderr that names the problem,
//! and nothing on stdout that reads as success. Paths that need a GPU are
//! skipped without one unless `LSR_REQUIRE_GPU` is set.
//!
//! Codes as they are: 0 success; 1 any failure of `check`, `render`,
//! `docs`, `bench`, `fmt`, `batch`, `models`, `kernel`; 2 bad arguments
//! (clap); `merge`, `merge-file`, `diff`: 0 clean, 1 conflicts, 2 errors.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_lasair");

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A fresh folder for one test, removed when the test ends, failed or
/// not.
struct Temp(PathBuf);

impl std::ops::Deref for Temp {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp(name: &str) -> Temp {
    let dir = std::env::temp_dir().join(format!("lsr-cli-exit-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Temp(dir)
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

/// A copy of a small canonical example.
fn good(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    copy_dir(&repo().join("examples/image-processing.lasair"), &dir);
    dir
}

/// Runs the binary with the model cache in `root`, so nothing touches the
/// user's own.
fn lasair(root: &Path, args: &[&dyn AsRef<std::ffi::OsStr>]) -> Output {
    Command::new(BIN)
        .args(args.iter().map(|a| a.as_ref()))
        .current_dir(root)
        .env("LSR_MODELS_DIR", root.join("models"))
        .env("RUST_LOG", "error")
        .output()
        .expect("the binary runs")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[track_caller]
fn succeeds(out: &Output) -> String {
    assert!(
        out.status.success(),
        "expected success, got {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    );
    text(&out.stdout)
}

/// Words on stdout a script could read as success.
const SUCCESS_WORDS: [&str; 4] = ["ok ", "merged cleanly", "wrote ", "formatted "];

/// Fails with `code`, says `needle` on stderr, and claims no success on
/// stdout. Returns stdout.
#[track_caller]
fn fails(out: &Output, code: i32, needle: &str) -> String {
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(
        out.status.code(),
        Some(code),
        "exit code\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains(needle),
        "stderr should name `{needle}`\nstdout: {stdout}\nstderr: {stderr}"
    );
    for word in SUCCESS_WORDS {
        assert!(
            !stdout.lines().any(|l| l.starts_with(word)),
            "stdout reads as success (`{word}`)\nstdout: {stdout}\nstderr: {stderr}"
        );
    }
    stdout
}

/// Whether `lasair` can render here: asks the binary, as opening a GPU
/// in this (unoptimised) test process takes many seconds.
fn gpu(root: &Path, project: &Path) -> bool {
    let out = lasair(
        root,
        &[
            &"render",
            &project,
            &"--out",
            &root.join("probe"),
            &"--range",
            &"0-1",
        ],
    );
    if !text(&out.stderr).contains("no GPU adapter") {
        return true;
    }
    assert!(
        !std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0"),
        "LSR_REQUIRE_GPU is set but there is no GPU adapter"
    );
    eprintln!("skipping: no GPU adapter");
    false
}

/// Broken projects of every kind, with what their failure names.
fn broken(root: &Path) -> Vec<(PathBuf, &'static str)> {
    let missing = root.join("missing.lasair");
    let unparsable = good(root, "unparsable.lasair");
    std::fs::write(unparsable.join("project.toml"), "format = 1\nname = \n").unwrap();
    let no_main = good(root, "no-main.lasair");
    std::fs::remove_file(no_main.join("networks/main.toml")).unwrap();
    let unknown = good(root, "unknown-type.lasair");
    let main = unknown.join("networks/main.toml");
    let net = std::fs::read_to_string(&main).unwrap();
    std::fs::write(
        &main,
        net.replacen("type = \"img.noise\"", "type = \"img.nope\"", 1),
    )
    .unwrap();
    let file = root.join("a-file.lasair");
    std::fs::write(&file, "not a folder").unwrap();
    vec![
        (missing, "missing.lasair"),
        (unparsable, "project.toml"),
        (no_main, "networks/main.toml"),
        (unknown, "img.nope"),
        (file, "a-file.lasair"),
    ]
}

#[test]
fn check_passes_good_projects_and_names_every_failure() {
    let root = temp("check");
    let ok = good(&root, "good.lasair");
    let stdout = succeeds(&lasair(&root, &[&"check", &ok]));
    assert!(stdout.starts_with("ok "), "{stdout}");

    for (dir, why) in broken(&root) {
        let out = lasair(&root, &[&"check", &dir]);
        let stdout = fails(&out, 1, "1 of 1 folders failed");
        // The reason is on the folder's FAIL line (stdout), with the folder.
        let line = stdout.lines().find(|l| l.starts_with("FAIL")).unwrap_or("");
        assert!(
            line.contains(&dir.display().to_string()) && line.contains(why),
            "{why}: {stdout}"
        );
    }

    // Not in canonical form: a check failure, not a load failure.
    let messy = good(&root, "messy.lasair");
    let project = messy.join("project.toml");
    let t = std::fs::read_to_string(&project).unwrap();
    std::fs::write(&project, format!("\n{t}")).unwrap();
    let stdout = fails(&lasair(&root, &[&"check", &messy]), 1, "folders failed");
    assert!(stdout.contains("canonical form"), "{stdout}");

    // A good and a bad folder: every folder is reported, then it fails.
    let out = lasair(&root, &[&"check", &ok, &root.join("missing.lasair")]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("1 of 2 folders failed"));
    let stdout = text(&out.stdout);
    assert!(stdout.lines().any(|l| l.starts_with("ok ")), "{stdout}");
    assert!(stdout.lines().any(|l| l.starts_with("FAIL")), "{stdout}");

    // A project file nobody may read.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = good(&root, "locked.lasair");
        let file = locked.join("project.toml");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads anything: nothing to test then.
        if std::fs::read(&file).is_err() {
            let stdout = fails(&lasair(&root, &[&"check", &locked]), 1, "folders failed");
            assert!(stdout.contains("project.toml"), "{stdout}");
        }
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    // Bad arguments.
    fails(&lasair(&root, &[&"check"]), 2, "required");
    fails(
        &lasair(&root, &[&"check", &ok, &"--frames", &"many"]),
        2,
        "--frames",
    );
}

#[test]
fn render_refuses_bad_arguments_and_broken_projects() {
    let root = temp("render");
    let ok = good(&root, "good.lasair");
    let out_dir = root.join("frames");
    // Arguments are checked before anything runs, GPU or not.
    for (args, why) in [
        (vec!["--range", "5-2"], "greater than the start"),
        (vec!["--range", "a-b"], "not a frame number"),
        (vec!["--fps", "0"], "positive number"),
        (vec!["--fps", "nan"], "positive number"),
    ] {
        let mut all: Vec<&dyn AsRef<std::ffi::OsStr>> = vec![&"render", &ok, &"--out", &out_dir];
        all.extend(args.iter().map(|a| a as &dyn AsRef<std::ffi::OsStr>));
        fails(&lasair(&root, &all), 2, why);
    }
    fails(&lasair(&root, &[&"render", &ok]), 2, "--out");
    assert!(!out_dir.exists(), "nothing written for bad arguments");
    if !gpu(&root, &ok) {
        return;
    }
    // Each run opens the GPU: two kinds of broken project are enough here
    // (`check` covers them all through the same loader).
    for (dir, why) in broken(&root)
        .into_iter()
        .filter(|(_, why)| ["missing.lasair", "img.nope"].contains(why))
    {
        let out = lasair(
            &root,
            &[&"render", &dir, &"--out", &out_dir, &"--range", &"0-1"],
        );
        fails(&out, 1, why);
    }
    // Output where a folder cannot be made.
    let blocked = root.join("blocked");
    std::fs::write(&blocked, "a file").unwrap();
    let out = lasair(
        &root,
        &[&"render", &ok, &"--out", &blocked, &"--range", &"0-1"],
    );
    fails(&out, 1, "blocked");
    // And a render that works.
    let out = lasair(
        &root,
        &[&"render", &ok, &"--out", &out_dir, &"--range", &"0-1"],
    );
    succeeds(&out);
    assert!(out_dir.join("frame_000000.png").is_file());
}

#[test]
fn docs_check_fails_on_stale_pages_and_names_them() {
    let root = temp("docs");
    let pages = root.join("operators");
    let examples = repo().join("examples");
    let out = lasair(
        &root,
        &[&"docs", &"--out", &pages, &"--examples", &examples],
    );
    assert!(succeeds(&out).starts_with("wrote "));
    let out = lasair(
        &root,
        &[
            &"docs",
            &"--check",
            &"--out",
            &pages,
            &"--examples",
            &examples,
        ],
    );
    assert_eq!(
        succeeds(&out),
        "",
        "--check prints nothing when the pages are current"
    );
    // One page changed by hand.
    let mut all = Vec::new();
    walk(&pages, &mut all);
    let page = all
        .iter()
        .find(|p| p.extension().is_some_and(|e| e == "md"))
        .unwrap();
    std::fs::write(page, "edited\n").unwrap();
    let name = page.file_name().unwrap().to_string_lossy().into_owned();
    let out = lasair(
        &root,
        &[
            &"docs",
            &"--check",
            &"--out",
            &pages,
            &"--examples",
            &examples,
        ],
    );
    fails(&out, 1, &name);
    fails(&out, 1, "out of date");
    // No pages at all.
    let out = lasair(
        &root,
        &[
            &"docs",
            &"--check",
            &"--out",
            &root.join("none"),
            &"--examples",
            &examples,
        ],
    );
    fails(&out, 1, "out of date");
    // Examples that are not there.
    let out = lasair(
        &root,
        &[
            &"docs",
            &"--check",
            &"--out",
            &pages,
            &"--examples",
            &root.join("no-examples"),
        ],
    );
    fails(&out, 1, "no-examples");
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        if p.is_dir() {
            walk(&p, out);
        } else {
            out.push(p);
        }
    }
}

#[test]
fn bench_writes_json_and_fails_when_it_cannot() {
    let root = temp("bench");
    let report = root.join("bench.json");
    let out = lasair(&root, &[&"bench", &"--no-gpu", &"--out", &report]);
    assert_eq!(succeeds(&out), "", "with --out, nothing on stdout");
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
    assert!(
        json["cases"].as_array().is_some_and(|c| !c.is_empty()),
        "{json}"
    );
    // Without --out the JSON is stdout, and only the JSON.
    let stdout = succeeds(&lasair(&root, &[&"bench", &"--no-gpu"]));
    serde_json::from_str::<serde_json::Value>(&stdout).unwrap();
    // A report that cannot be written.
    let nowhere = root.join("no-folder/bench.json");
    fails(
        &lasair(&root, &[&"bench", &"--no-gpu", &"--out", &nowhere]),
        1,
        "no-folder",
    );
    fails(&lasair(&root, &[&"bench", &"--gpu"]), 2, "--gpu");
}

#[test]
fn merge_diff_and_fmt_codes() {
    let root = temp("merge");
    let base = good(&root, "base.lasair");
    let ours = good(&root, "ours.lasair");
    let theirs = good(&root, "theirs.lasair");
    let original = std::fs::read_to_string(base.join("networks/main.toml")).unwrap();
    assert!(original.contains("params.octaves = 4"));
    let set = |dir: &Path, octaves: &str| {
        let t = original.replace("params.octaves = 4", &format!("params.octaves = {octaves}"));
        std::fs::write(dir.join("networks/main.toml"), t).unwrap();
    };
    // Clean: 0.
    let stdout = succeeds(&lasair(&root, &[&"merge", &base, &ours, &theirs]));
    assert!(stdout.contains("merged cleanly"), "{stdout}");
    succeeds(&lasair(&root, &[&"diff", &base, &ours]));
    // Conflicts: 1, listed on stdout; not an error.
    set(&ours, "5");
    set(&theirs, "6");
    let out = lasair(&root, &[&"merge", &base, &ours, &theirs]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("CONFLICT"),
        "{}",
        text(&out.stdout)
    );
    // Errors: 2, on stderr.
    let missing = root.join("missing.lasair");
    fails(
        &lasair(&root, &[&"merge", &base, &ours, &missing]),
        2,
        "missing.lasair",
    );
    fails(
        &lasair(&root, &[&"diff", &base, &missing]),
        2,
        "missing.lasair",
    );
    let file = |d: &Path| d.join("networks/main.toml");
    fails(
        &lasair(
            &root,
            &[
                &"merge-file",
                &file(&base),
                &file(&ours),
                &root.join("nope.toml"),
            ],
        ),
        2,
        "nope.toml",
    );
    // A clean merge whose result cannot be written: an error (2).
    set(&theirs, "4");
    let blocked = root.join("blocked");
    std::fs::write(&blocked, "a file").unwrap();
    let out = lasair(
        &root,
        &[&"merge", &base, &ours, &theirs, &"--out", &blocked],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("error:"),
        "{}",
        text(&out.stderr)
    );
    // So is a conflicted one whose result cannot be written.
    set(&theirs, "6");
    let out = lasair(
        &root,
        &[&"merge", &base, &ours, &theirs, &"--out", &blocked],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("nothing written"),
        "{}",
        text(&out.stderr)
    );
    fails(&lasair(&root, &[&"merge", &base, &ours]), 2, "required");

    // fmt: 0 on a project, 1 on a missing one.
    let stdout = succeeds(&lasair(&root, &[&"fmt", &ours]));
    assert!(stdout.starts_with("formatted "), "{stdout}");
    fails(&lasair(&root, &[&"fmt", &missing]), 1, "missing.lasair");
}

#[test]
fn batch_models_and_other_commands_fail_with_a_named_reason() {
    let root = temp("misc");
    let wedges = root.join("wedges.lasair");
    copy_dir(&repo().join("examples/batch-wedge.lasair"), &wedges);
    succeeds(&lasair(&root, &[&"batch", &"status", &wedges]));
    let missing = root.join("missing.lasair");
    fails(
        &lasair(&root, &[&"batch", &"run", &wedges, &"nope"]),
        1,
        "nope",
    );
    fails(
        &lasair(&root, &[&"batch", &"run", &wedges, &"Bad Name"]),
        1,
        "Bad Name",
    );
    fails(
        &lasair(&root, &[&"batch", &"run", &missing, &"prompts"]),
        1,
        "missing.lasair",
    );
    // A wedge file that does not parse is named.
    std::fs::write(wedges.join("batch/broken.toml"), "format = 1\ntarget = \n").unwrap();
    fails(
        &lasair(&root, &[&"batch", &"run", &wedges, &"broken"]),
        1,
        "broken",
    );
    fails(&lasair(&root, &[&"batch", &"run", &wedges]), 2, "required");

    // Models, with the cache in the test's folder.
    let list = succeeds(&lasair(&root, &[&"models", &"list"]));
    let known = list
        .lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().next())
        .unwrap();
    fails(
        &lasair(&root, &[&"models", &"verify", &"nope"]),
        1,
        "no model `nope`",
    );
    fails(
        &lasair(&root, &[&"models", &"path", &"nope"]),
        1,
        "no model `nope`",
    );
    // Not downloaded: verify fails and says so.
    fails(&lasair(&root, &[&"models", &"verify", &known]), 1, known);
    fails(&lasair(&root, &[&"models"]), 2, "Usage");

    // Others a script might call.
    fails(
        &lasair(&root, &[&"kernel", &root.join("none.atk")]),
        1,
        "none.atk",
    );
    fails(
        &lasair(&root, &[&"verify-show", &missing]),
        1,
        "missing.lasair",
    );
    fails(&lasair(&root, &[&"no-such-command"]), 2, "no-such-command");
    let version = succeeds(&lasair(&root, &[&"--version"]));
    assert!(version.starts_with("lasair "), "{version}");
}

/// `batch status` on a folder that is not there (a typo) reported "no
/// wedges" and an empty bin and exited 0: a script could not tell it from
/// a project with no wedges. Now it fails like `batch run`, for a missing
/// folder and for a folder that is not a project.
#[test]
fn batch_status_fails_for_a_missing_project() {
    let root = temp("batch-status");
    let missing = root.join("missing.lasair");
    let empty = root.join("empty.lasair");
    std::fs::create_dir_all(&empty).unwrap();
    for dir in [&missing, &empty] {
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        fails(&lasair(&root, &[&"batch", &"status", dir]), 1, &name);
        fails(
            &lasair(&root, &[&"batch", &"run", dir, &"prompts"]),
            1,
            &name,
        );
    }
}
