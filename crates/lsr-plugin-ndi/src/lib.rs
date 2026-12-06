//! Optional NDI plugin. The NDI SDK is proprietary and loaded dynamically at runtime only; it is never linked into core (PRD A14, §10).
//!
//! **Status:** M0 stub. Implementation lands in M3 (see `PRD.md` §9).

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// The `crates/` folder.
    fn crates() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates/")
    }

    /// `line` without its comment: from a `#` outside a string.
    fn strip_comment(line: &str) -> &str {
        let (mut quote, mut escaped) = (None, false);
        for (i, c) in line.char_indices() {
            match quote {
                None if c == '#' => return &line[..i],
                None if c == '"' || c == '\'' => quote = Some(c),
                Some('"') if escaped => escaped = false,
                Some('"') if c == '\\' => escaped = true,
                Some(q) if c == q => quote = None,
                _ => {}
            }
        }
        line
    }

    /// Whether `line` names `name` as a whole crate name (not a prefix of
    /// a longer one).
    fn mentions(line: &str, name: &str) -> bool {
        let part = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        line.match_indices(name)
            .any(|(i, _)| !line[..i].ends_with(part) && !line[i + name.len()..].starts_with(part))
    }

    /// Whether `manifest` depends on `name`, in any form: a key, a
    /// `package =` rename, a `path =`, or a `[...dependencies.name]` table,
    /// in any dependency table (normal, dev, build, workspace,
    /// target-specific). Comments do not count.
    fn depends_on(manifest: &str, name: &str) -> bool {
        let mut in_deps = false;
        for line in manifest.lines() {
            let line = strip_comment(line).trim();
            if line.starts_with('[') {
                in_deps = line
                    .trim_matches(|c| c == '[' || c == ']')
                    .split('.')
                    .any(|seg| seg.trim().ends_with("dependencies"));
            }
            if in_deps && mentions(line, name) {
                return true;
            }
        }
        false
    }

    /// The workspace manifest and every other crate's manifest.
    fn other_manifests(me: &str) -> Vec<PathBuf> {
        let mut manifests = vec![crates().join("../Cargo.toml")];
        for entry in std::fs::read_dir(crates()).expect("read crates/") {
            let dir = entry.expect("crates/ entry").path();
            if dir.file_name().is_some_and(|n| n != me) && dir.join("Cargo.toml").is_file() {
                manifests.push(dir.join("Cargo.toml"));
            }
        }
        manifests
    }

    /// No other workspace manifest depends on this crate, so no core crate
    /// can.
    #[test]
    fn no_core_crate_depends_on_this_plugin() {
        let me = env!("CARGO_PKG_NAME");
        for m in other_manifests(me) {
            let text = std::fs::read_to_string(&m).expect("read manifest");
            assert!(
                !depends_on(&text, me),
                "{} depends on {me}: a core crate must not depend on a plugin",
                m.display()
            );
        }
    }

    #[test]
    fn dependencies_are_found_in_every_form_and_comments_are_not() {
        let me = env!("CARGO_PKG_NAME");
        for toml in [
            format!("[dependencies]\n{me} = {{ path = \"x\" }}"),
            format!("[dependencies]\n{me}.workspace = true"),
            format!("[dev-dependencies]\nplug = {{ package = \"{me}\", version = \"1\" }}"),
            format!("[build-dependencies]\nplug = {{ path = \"../{me}\" }}"),
            format!(
                "[target.'cfg(windows)'.dependencies]\n{me} = {{ path = \"x\", optional = true }}"
            ),
            format!("[workspace.dependencies]\n{me} = {{ path = \"crates/{me}\" }}"),
            format!("[dependencies.plug]\npackage = \"{me}\""),
            format!("[target.\"cfg(unix)\".dependencies.{me}]\npath = \"x\""),
        ] {
            assert!(depends_on(&toml, me), "missed:\n{toml}");
        }
        for toml in [
            format!("# {me} is a plugin\n[dependencies]\nlog = \"0.4\" # not {me}"),
            format!("[package]\ndescription = \"see {me}\"\n[dependencies]\nx = \"1\""),
            format!("[dependencies]\n{me}-extra = \"1\""),
            format!("[features]\nf = [\"{me}\"]"),
        ] {
            assert!(!depends_on(&toml, me), "false alarm:\n{toml}");
        }
    }
}
