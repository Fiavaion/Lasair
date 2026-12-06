//! `lasair show-test` (M3 AC1, PRD A93): plays a project's scripted set
//! in the app and counts the frames the show drops. The test runs on the
//! app's own show with its output windows, so this command starts
//! `lasair-app --show-test` (beside this executable, or `$LSR_APP`) and
//! hands back its exit status: 0 pass, 1 fail, 2 the test could not
//! start. See docs/show-test.md.

use std::path::PathBuf;
use std::process::{Command, ExitCode};

#[derive(Debug, clap::Args)]
pub struct ShowTestArgs {
    /// Project folder (`*.lasair`).
    pub project: PathBuf,
    /// The script (default: `show-test.toml` in the project folder).
    #[arg(long)]
    pub script: Option<PathBuf>,
    /// Minutes to run (added to --seconds; 60 minutes when neither is
    /// given).
    #[arg(long)]
    pub minutes: Option<f64>,
    #[arg(long)]
    pub seconds: Option<f64>,
    /// Seconds at the start that are not judged (shader compiles, pools
    /// filling).
    #[arg(long, default_value_t = 10.0)]
    pub warmup: f64,
    /// Folder for show-test.md and frames.csv (created if missing).
    #[arg(long, default_value = "show-test")]
    pub out: PathBuf,
    /// Run the project's Python (ops/*.py operators, Script nodes, Python
    /// expressions) without the app's Allow dialog; see docs/python-ops.md.
    #[arg(long)]
    pub allow_python_ops: bool,
}

impl ShowTestArgs {
    /// The app's arguments for this test.
    fn app_args(&self, allow_file_writes: bool) -> Vec<std::ffi::OsString> {
        let mut args: Vec<std::ffi::OsString> = vec![self.project.clone().into()];
        if self.allow_python_ops {
            args.push("--allow-python-ops".into());
        }
        if allow_file_writes {
            args.push("--allow-file-writes".into());
        }
        args.push("--show-test".into());
        if let Some(script) = &self.script {
            // The app takes a script that follows the flag; one that
            // starts with a dash would read as another flag.
            let script = if script.to_string_lossy().starts_with('-') {
                PathBuf::from(".").join(script)
            } else {
                script.clone()
            };
            args.push(script.into());
        }
        for (flag, value) in [("--minutes", self.minutes), ("--seconds", self.seconds)] {
            if let Some(v) = value {
                args.push(flag.into());
                args.push(v.to_string().into());
            }
        }
        args.push("--warmup".into());
        args.push(self.warmup.to_string().into());
        args.push("--out".into());
        args.push(self.out.clone().into());
        args
    }
}

pub fn run(args: &ShowTestArgs, allow_file_writes: bool) -> ExitCode {
    let app = match crate::supervise::find_app() {
        Ok(app) => app,
        Err(e) => {
            eprintln!("error: {e:#}");
            return ExitCode::from(2);
        }
    };
    match Command::new(&app)
        .args(args.app_args(allow_file_writes))
        .status()
    {
        Ok(status) => match status.code() {
            Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
            None => {
                eprintln!("error: the app was stopped by a signal ({status})");
                ExitCode::FAILURE
            }
        },
        Err(e) => {
            eprintln!("error: starting {}: {e}", app.display());
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(args: &ShowTestArgs, writes: bool) -> Vec<String> {
        args.app_args(writes)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_app_gets_the_project_first_and_every_option() {
        let mut args = ShowTestArgs {
            project: "set.lasair".into(),
            script: None,
            minutes: None,
            seconds: None,
            warmup: 10.0,
            out: "show-test".into(),
            allow_python_ops: false,
        };
        assert_eq!(
            text(&args, false),
            [
                "set.lasair",
                "--show-test",
                "--warmup",
                "10",
                "--out",
                "show-test"
            ]
        );
        args.script = Some("-odd.toml".into());
        args.minutes = Some(2.5);
        args.seconds = Some(30.0);
        args.allow_python_ops = true;
        // `./-odd.toml`, with this system's separator (`.\-odd.toml` on Windows).
        let odd = PathBuf::from(".").join("-odd.toml");
        assert_eq!(
            text(&args, true),
            [
                "set.lasair",
                "--allow-python-ops",
                "--allow-file-writes",
                "--show-test",
                odd.to_str().unwrap(),
                "--minutes",
                "2.5",
                "--seconds",
                "30",
                "--warmup",
                "10",
                "--out",
                "show-test"
            ]
        );
    }
}
