//! The app's log and crash reports, on this computer only (no telemetry,
//! CLAUDE.md rule 10): the log goes to `lasair.log` in the log folder
//! (`lsr_core::user_data::logs_dir`, `~/Library/Logs/Lasair` on macOS) as
//! well as to the terminal, the log before it is kept as
//! `lasair.previous.log`, and a panic writes `crash-<time>-<pid>.txt` with
//! the message, where it happened, a backtrace and the log's last lines.
//! The next launch offers to show that report ([`pending_report`]); sending
//! it is the user's choice.
//!
//! Many panics are caught (a shader that does not build, a mesh cook that
//! fails) and the app goes on: the hook cannot tell those from a crash, so
//! every one is written down, and quitting normally ([`clean_exit`])
//! withdraws the offer. Only a session that never got there is offered.
//!
//! Lines reach the file through a thread of its own (rule 1: the render
//! thread logs too, and must not wait for the disk).

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::Duration;

/// The file that names the crash report not shown yet.
const PENDING: &str = "crash-pending.txt";
/// Locked by the first Lasair that runs: the log file is its own.
const LOCK: &str = "lasair.lock";
const LOG: &str = "lasair.log";
const PREVIOUS_LOG: &str = "lasair.previous.log";
/// A log file of this size makes way for a new one, so an error that comes
/// back every frame of a long show cannot fill the disk.
const LOG_LIMIT: u64 = 5_000_000;
/// Records waiting for the file; more are dropped (the terminal has them).
const QUEUE: usize = 1024;
/// The log records a crash report ends with.
const TAIL: usize = 200;
/// The panics one report holds, each from a different place.
const MAX_PANICS: usize = 20;

/// The last records logged, for a crash report.
static RECENT: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

enum Entry {
    Record(String),
    /// Answered once everything before it is written.
    Flush(Sender<()>),
}

/// Takes every log record to the terminal, to [`RECENT`] and to the file's
/// thread. `env_logger` hands a whole record to each `write`.
struct Tee {
    file: Option<SyncSender<Entry>>,
}

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(buf);
        let record = without_colours(&String::from_utf8_lossy(buf));
        if let Some(file) = &self.file {
            let _ = file.try_send(Entry::Record(record.clone()));
        }
        let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
        if recent.len() == TAIL {
            recent.pop_front();
        }
        recent.push_back(record);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stderr().flush()
    }
}

/// `text` without the terminal's colour codes (`ESC [ ... m`).
fn without_colours(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("\x1b[") {
        out.push_str(&rest[..at]);
        let code = &rest[at + 2..];
        rest = code.find('m').map_or("", |end| &code[end + 1..]);
    }
    out.push_str(rest);
    out
}

/// The log file, replaced by a new one when it reaches its limit.
struct LogFile {
    dir: PathBuf,
    file: std::fs::File,
    written: u64,
    limit: u64,
}

impl LogFile {
    /// A new log in `dir`; the one that is there becomes the previous one.
    fn create(dir: &Path, limit: u64) -> std::io::Result<Self> {
        let _ = std::fs::rename(dir.join(LOG), dir.join(PREVIOUS_LOG));
        Ok(Self {
            dir: dir.to_owned(),
            file: std::fs::File::create(dir.join(LOG))?,
            written: 0,
            limit,
        })
    }

    fn write(&mut self, record: &str) -> std::io::Result<()> {
        if self.written > 0 && self.written + record.len() as u64 > self.limit {
            *self = Self::create(&self.dir, self.limit)?;
        }
        self.written += record.len() as u64;
        self.file.write_all(record.as_bytes())
    }

    /// Writes what comes until the log ends or the file fails.
    fn run(mut self, entries: Receiver<Entry>) {
        for entry in entries {
            match entry {
                Entry::Record(record) => {
                    if self.write(&record).is_err() {
                        return;
                    }
                }
                Entry::Flush(done) => {
                    let _ = done.send(());
                }
            }
        }
    }
}

/// This session's log folder, its report and what is in it.
struct Session {
    dir: PathBuf,
    /// The lock, held while the process lives, if this is the first Lasair
    /// that runs. A second one logs to the terminal only, and leaves the
    /// first one's report alone.
    first: Option<std::fs::File>,
    log: Option<SyncSender<Entry>>,
    /// The one report of the session, once something panicked.
    report: Option<PathBuf>,
    /// Where the panics written so far happened: each place is written
    /// once, so one that comes back every frame costs one backtrace.
    places: Vec<String>,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

/// Starts the log (the terminal and `lasair.log`) and the panic hook. A
/// log folder that cannot be made leaves the terminal only, and so does an
/// `unattended` run (a smoke run, a show test): it reports to who started
/// it, and leaves the user's log alone.
pub fn init(unattended: bool) {
    let session = (!unattended)
        .then(lsr_core::user_data::logs_dir)
        .flatten()
        .filter(|d| std::fs::create_dir_all(d).is_ok())
        .map(Session::start);
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"));
    // `env_logger` sees a pipe and would drop the terminal's colours.
    if std::io::IsTerminal::is_terminal(&std::io::stderr())
        && std::env::var_os("RUST_LOG_STYLE").is_none()
        && std::env::var_os("NO_COLOR").is_none()
    {
        builder.write_style(env_logger::WriteStyle::Always);
    }
    builder
        .target(env_logger::Target::Pipe(Box::new(Tee {
            file: session.as_ref().and_then(|s| s.log.clone()),
        })))
        .init();
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = session;
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        with_session(|session| {
            let (message, place) = panic_parts(info);
            let _ = session.record(&message, place);
        });
    }));
}

fn with_session<T>(f: impl FnOnce(&mut Session) -> T) -> Option<T> {
    let mut session = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    session.as_mut().map(f)
}

/// What a panic says and where it happened.
fn panic_parts(info: &std::panic::PanicHookInfo<'_>) -> (String, String) {
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".to_owned());
    let place = info.location().map_or_else(
        || "unknown".to_owned(),
        |l| format!("{}:{}", l.file(), l.line()),
    );
    (message, place)
}

/// The report's text: the panic, the thread, the system and a backtrace.
fn report_text(message: &str, place: &str) -> String {
    let thread = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_owned();
    format!(
        "Lasair {}: an internal error.\n\nWhat: {message}\nWhere: {place}\nThread: {thread}\n\
         System: {} {}\n\nBacktrace:\n{}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::backtrace::Backtrace::force_capture()
    )
}

impl Session {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            first: None,
            log: None,
            report: None,
            places: Vec::new(),
        }
    }

    /// The session in `dir`, with the log file if no other Lasair has it.
    fn start(dir: PathBuf) -> Self {
        let mut session = Self::new(dir);
        session.first = std::fs::File::create(session.dir.join(LOCK))
            .ok()
            .filter(|lock| lock.try_lock().is_ok());
        if session.first.is_some()
            && let Ok(file) = LogFile::create(&session.dir, LOG_LIMIT)
        {
            let (tx, rx) = sync_channel(QUEUE);
            session.log = std::thread::Builder::new()
                .name("lsr-log".into())
                .spawn(move || file.run(rx))
                .is_ok()
                .then_some(tx);
        }
        session
    }

    /// Adds a panic to the session's report, with the log's last lines, and
    /// names the report as the one to offer at the next launch.
    fn record(&mut self, message: &str, place: String) -> std::io::Result<()> {
        if self.places.contains(&place) || self.places.len() == MAX_PANICS {
            return Ok(());
        }
        if lsr_core::user_data::was_removed(&self.dir) {
            return Err(lsr_core::user_data::removed_error(&self.dir));
        }
        let mut text = report_text(message, &place);
        self.places.push(place);
        text.push_str("\nThe log's last lines:\n");
        for record in RECENT.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            text.push_str(record);
        }
        text.push('\n');
        // The folder may have been cleared in the Storage panel.
        std::fs::create_dir_all(&self.dir)?;
        let path = self.report.get_or_insert_with(|| {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            self.dir
                .join(format!("crash-{secs}-{}.txt", std::process::id()))
        });
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&*path)?
            .write_all(text.as_bytes())?;
        std::fs::write(self.dir.join(PENDING), path.to_string_lossy().as_bytes())
    }
}

/// The app quits normally: what panicked this session was caught, so the
/// next launch does not call it a crash. The report stays in the folder.
/// Also gives the log's thread a moment to write what waits.
pub fn clean_exit() {
    let flushed = with_session(|s| {
        if let Some(report) = &s.report {
            withdraw(&s.dir, report);
        }
        let (done, flushed) = channel();
        let log = s.log.as_ref()?;
        log.try_send(Entry::Flush(done)).ok().map(|()| flushed)
    });
    if let Some(flushed) = flushed.flatten() {
        let _ = flushed.recv_timeout(Duration::from_millis(500));
    }
}

/// Stops offering `report`, unless another one has taken its place.
fn withdraw(dir: &Path, report: &Path) {
    if pending_in(dir).as_deref() == Some(report) {
        let _ = std::fs::remove_file(dir.join(PENDING));
    }
}

/// The crash report of an earlier session not shown yet, if any. None in a
/// second Lasair beside a running one: the report may be the running one's.
pub fn pending_report() -> Option<PathBuf> {
    with_session(|s| s.first.as_ref().and_then(|_| pending_in(&s.dir))).flatten()
}

fn pending_in(dir: &Path) -> Option<PathBuf> {
    let named = std::fs::read_to_string(dir.join(PENDING)).ok()?;
    let path = PathBuf::from(named.trim());
    path.is_file().then_some(path)
}

/// `report` was offered: it is not offered again.
pub fn report_seen(report: &Path) {
    with_session(|s| withdraw(&s.dir, report));
}

/// Shows `path` in the system's file manager, on its own thread.
pub fn reveal(path: &Path) {
    let path = path.to_owned();
    let _ = std::thread::Builder::new()
        .name("lsr-reveal".into())
        .spawn(move || {
            let result = if cfg!(target_os = "macos") {
                std::process::Command::new("open")
                    .arg("-R")
                    .arg(&path)
                    .status()
            } else if cfg!(windows) {
                std::process::Command::new("explorer")
                    .arg(format!("/select,{}", path.display()))
                    .status()
            } else {
                std::process::Command::new("xdg-open")
                    .arg(path.parent().unwrap_or(&path))
                    .status()
            };
            if let Err(e) = result {
                log::warn!("cannot show {}: {e}", path.display());
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lsr-crash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    /// A report has the panic's message, place, a backtrace and the log's
    /// end, and is named for the next launch until it is seen. (The hook
    /// itself is process-wide, so the test calls what it calls.)
    #[test]
    fn a_crash_report_is_offered_at_the_next_launch() {
        let dir = folder("offer");
        let mut tee = Tee { file: None };
        tee.write_all(b"\x1b[33mWARN\x1b[0m last line before\n")
            .unwrap();
        let mut session = Session::new(dir.clone());
        session
            .record("a test panic 7", "crash_log.rs:1".into())
            .unwrap();
        let path = session.report.clone().unwrap();
        let text = read(&path);
        assert!(text.contains("What: a test panic 7"), "{text}");
        assert!(text.contains("Where: crash_log.rs:1"), "{text}");
        assert!(text.contains("Backtrace:"));
        assert!(text.contains("\nWARN last line before\n"), "{text}");
        assert_eq!(pending_in(&dir), Some(path.clone()));
        withdraw(&dir, &path);
        assert_eq!(pending_in(&dir), None);
        assert!(path.is_file(), "the report itself stays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A session has one report: a panic from another place is added to it,
    /// one from the same place is not, whatever it says. Withdrawing it
    /// leaves another session's offer, and a cleared folder comes back.
    #[test]
    fn a_session_keeps_one_report_with_each_place_once() {
        let dir = folder("session");
        let mut session = Session::new(dir.clone());
        for (message, place) in [("one", "a.rs:1"), ("two", "b.rs:2"), ("three", "a.rs:1")] {
            session.record(message, place.into()).unwrap();
        }
        let path = session.report.clone().unwrap();
        let text = read(&path);
        assert_eq!(text.matches("What: ").count(), 2, "{text}");
        assert!(!text.contains("What: three"), "{text}");
        let other = dir.join("crash-other.txt");
        std::fs::write(&other, "x").unwrap();
        std::fs::write(dir.join(PENDING), other.to_string_lossy().as_bytes()).unwrap();
        withdraw(&dir, &path);
        assert_eq!(pending_in(&dir), Some(other));

        std::fs::remove_dir_all(&dir).unwrap();
        session.record("four", "c.rs:3".into()).unwrap();
        assert_eq!(pending_in(&dir), Some(path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A log at its limit makes way for a new one, and two files are all
    /// there ever are.
    #[test]
    fn the_log_does_not_grow_without_end() {
        let dir = folder("limit");
        let mut log = LogFile::create(&dir, 100).unwrap();
        for i in 0..50 {
            log.write(&format!("record number {i:03}\n")).unwrap();
        }
        let (now, before) = (read(&dir.join(LOG)), read(&dir.join(PREVIOUS_LOG)));
        assert!(now.len() <= 100 && before.len() <= 100);
        assert!(now.ends_with("record number 049\n"), "{now}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A second Lasair beside a running one leaves its log file alone.
    #[test]
    fn a_second_session_leaves_the_first_ones_log() {
        let dir = folder("second");
        let first = Session::start(dir.clone());
        let (done, flushed) = channel();
        let log = first.log.as_ref().unwrap();
        log.send(Entry::Record("from the first\n".into())).unwrap();
        log.send(Entry::Flush(done)).unwrap();
        flushed.recv_timeout(Duration::from_secs(5)).unwrap();
        let second = Session::start(dir.clone());
        assert!(second.first.is_none() && second.log.is_none());
        assert_eq!(read(&dir.join(LOG)), "from the first\n");
        drop(first);
        assert!(Session::start(dir.clone()).first.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
