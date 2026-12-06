//! File In and File Out. Files are read (and parsed) and written on worker
//! threads; the cook only hands work over and picks results up (CLAUDE.md
//! rule 1). An offline render (FR-H1) reads a file on the cook instead, so
//! every frame sees it from the first.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

use lsr_core::dat::Dat;
use lsr_core::registry::{OperatorSchema, ParamSchema};
use lsr_gpu::engine::{DatCtx, DatOp};

use crate::{dat_in, delim, op_schema};

/// How often a watched file's modification time is checked.
const WATCH_EVERY: Duration = Duration::from_millis(250);
/// Files larger than this are refused (a DAT is for text, not media).
const MAX_BYTES: u64 = 64 * 1024 * 1024;

const FORMATS: [&str; 4] = ["auto", "text", "csv", "tsv"];

pub fn file_in_schema() -> OperatorSchema {
    let mut s = op_schema(
        "file_in",
        "File In",
        "Reads a text file (up to 64 MB) on a worker thread: as text, or as a table from CSV or TSV. With Watch on it reloads whenever the file is saved; Reload reads it again now. Relative paths are relative to the project folder. Offline renders read it before the first frame.",
        vec![
            ParamSchema::path("file", "File").help("The file to read."),
            ParamSchema::menu("format", "Format", &FORMATS, "auto").help(
                "`auto`: a table for `.csv` and `.tsv`/`.tab` files, text for anything else (feed `.json` to JSON).",
            ),
            ParamSchema::toggle("watch", "Watch", true)
                .help("Reloads the file when it changes on disk."),
            ParamSchema::pulse("reload", "Reload").help("Reads the file again now."),
        ],
        vec![],
        30,
    );
    // Polls its worker every frame (cheap); consumers cook only on change.
    s.time_dependent = true;
    s
}

pub fn file_out_schema() -> OperatorSchema {
    let mut s = op_schema(
        "file_out",
        "File Out",
        "Writes its input to a file on a worker thread, whenever the input changes or on the Write pulse: text as it is, a table as CSV or TSV. Append adds each value to the end of the file (a log). Relative paths are relative to the project folder; missing folders are created. A file outside the project folder is written only after you allow it (File > Allow File Writes…). Outputs its input unchanged.",
        vec![
            ParamSchema::path("file", "File").help("The file to write."),
            ParamSchema::menu("format", "Format", &FORMATS, "auto").help(
                "`auto`: CSV for `.csv`, TSV for `.tsv`/`.tab`, otherwise text (a table as TSV).",
            ),
            ParamSchema::menu("mode", "Write", &["on_change", "on_pulse"], "on_change").help(
                "`on_change` writes each new input value; `on_pulse` only on the Write Now pulse.",
            ),
            ParamSchema::pulse("write", "Write Now").help("Writes the current input now."),
            ParamSchema::toggle("append", "Append", false).help(
                "Adds to the end of the file (each value on its own line) instead of replacing it.",
            ),
        ],
        vec![dat_in("in", false)],
        30,
    );
    s.sink = true;
    s
}

/// The format a file is in: `text`, `csv` or `tsv`.
fn format_of(menu: &str, path: &Path) -> &'static str {
    match menu {
        "text" => "text",
        "csv" => "csv",
        "tsv" => "tsv",
        _ => {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if ext.eq_ignore_ascii_case("csv") {
                "csv"
            } else if ext.eq_ignore_ascii_case("tsv") || ext.eq_ignore_ascii_case("tab") {
                "tsv"
            } else {
                "text"
            }
        }
    }
}

/// The formats as the worker is told them.
const AS: [&str; 3] = ["text", "csv", "tsv"];

fn format_code(format: &str) -> u8 {
    AS.iter().position(|f| *f == format).unwrap_or(0) as u8
}

fn parse(text: &str, format: &str) -> Dat {
    match format {
        "csv" => Dat::table(delim::parse(text, "comma")),
        "tsv" => Dat::table(delim::parse(text, "tab")),
        _ => Dat::text(text),
    }
}

fn too_large(path: &Path, mb: String) -> String {
    format!(
        "{} is {mb} MB; File In reads up to {} MB",
        path.display(),
        MAX_BYTES / (1024 * 1024)
    )
}

/// Reads `path`: a regular file of at most [`MAX_BYTES`]. Anything else (a
/// FIFO, a device) is refused before it is opened, and at most one byte
/// over the cap is read, so a file that grows while it is read is refused
/// too rather than read without end.
fn read(path: &Path) -> Result<String, String> {
    let cannot = |e: std::io::Error| format!("cannot read {}: {e}", path.display());
    // On Windows a device (`COM1`, `NUL`, a pipe) can pass for a file.
    #[cfg(windows)]
    if windows_device(&path.to_string_lossy()) {
        return Err(format!(
            "cannot read {}: not a regular file",
            path.display()
        ));
    }
    let regular = |meta: &std::fs::Metadata| -> Result<(), String> {
        if !meta.is_file() {
            return Err(format!(
                "cannot read {}: not a regular file",
                path.display()
            ));
        }
        if meta.len() > MAX_BYTES {
            return Err(too_large(path, (meta.len() / (1024 * 1024)).to_string()));
        }
        Ok(())
    };
    regular(&std::fs::metadata(path).map_err(cannot)?)?;
    let file = std::fs::File::open(path).map_err(cannot)?;
    // The file opened may not be the one looked at (replaced in between).
    regular(&file.metadata().map_err(cannot)?)?;
    read_capped(file, path)
}

/// Whether a Windows path names a device rather than a file: the device
/// namespace (`\\.\COM1`, `\\.\pipe\x`, `\\?\` forms other than a drive or
/// UNC path) or a reserved device name as the last component (`NUL`,
/// `com1.txt`, any case, with or without an extension). Lexical, so it is
/// tested on every platform.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_device(path: &str) -> bool {
    let p = path.replace('/', "\\");
    let drive = |rest: &str| {
        let b = rest.as_bytes();
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
    };
    if let Some(rest) = p.strip_prefix("\\\\.\\") {
        if !drive(rest) {
            return true;
        }
    } else if let Some(rest) = p.strip_prefix("\\\\?\\")
        && !drive(rest)
        && !rest
            .get(..4)
            .is_some_and(|u| u.eq_ignore_ascii_case("UNC\\"))
    {
        return true;
    }
    let last = p.rsplit('\\').next().unwrap_or("");
    let stem = last
        .split(['.', ':'])
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

/// Reads `r` as UTF-8 text, refusing it once it passes [`MAX_BYTES`].
fn read_capped(r: impl std::io::Read, path: &Path) -> Result<String, String> {
    let mut text = String::new();
    r.take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if text.len() as u64 > MAX_BYTES {
        return Err(too_large(path, "over".into()));
    }
    Ok(text)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// A file as read and parsed: the value, the bytes read and the format it
/// was parsed as.
type Parsed = (Dat, usize, &'static str);

#[derive(Debug, Default)]
struct Loaded {
    seq: u64,
    /// The latest result only: an older one not yet picked up is replaced.
    result: Option<Result<Parsed, String>>,
    /// A file to read instead (the `file` parameter changed).
    path: Option<PathBuf>,
    /// Something changed (path, format, reload, stop): the worker looks
    /// again now. Under the lock, so no wake-up is lost.
    poke: bool,
}

#[derive(Debug, Default)]
struct Shared {
    loaded: Mutex<Loaded>,
    wake: Condvar,
    stop: AtomicBool,
    reload: AtomicBool,
    watch: AtomicBool,
    /// The format to parse as (an index into [`AS`]).
    format: AtomicU8,
}

/// Reads and parses one file whenever asked, when it changes (watching) or,
/// with the text it last read, when the format changes. A new path goes to
/// the same worker, so the newest result always comes through.
#[derive(Debug)]
struct Reader {
    shared: Arc<Shared>,
}

impl Reader {
    /// Changes what the worker sees (`f`) and wakes it.
    fn poke(&self, f: impl FnOnce(&mut Loaded)) {
        let mut l = self.shared.loaded.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut l);
        l.poke = true;
        self.shared.wake.notify_all();
    }

    fn start(path: PathBuf, watch: bool, format: &str) -> Self {
        let shared = Arc::new(Shared::default());
        shared.watch.store(watch, Ordering::Release);
        shared.format.store(format_code(format), Ordering::Release);
        let s = shared.clone();
        std::thread::Builder::new()
            .name("lsr-file-in".into())
            .spawn(move || {
                let mut path = path;
                let mut stamp: Option<Option<SystemTime>> = None;
                // The text last read and the format it was last parsed as.
                let mut text: Option<String> = None;
                let mut parsed_as = None;
                while !s.stop.load(Ordering::Acquire) {
                    let moved = {
                        let mut l = s.loaded.lock().unwrap_or_else(|e| e.into_inner());
                        l.poke = false;
                        l.path.take()
                    };
                    if let Some(p) = moved {
                        path = p;
                        stamp = None;
                        text = None;
                    }
                    let now = modified(&path);
                    let due = stamp.is_none()
                        || s.reload.swap(false, Ordering::AcqRel)
                        || (s.watch.load(Ordering::Acquire) && stamp != Some(now));
                    let format = AS[usize::from(s.format.load(Ordering::Acquire)) % AS.len()];
                    let result = if due {
                        stamp = Some(now);
                        match read(&path) {
                            Ok(t) => {
                                text = Some(t);
                                None
                            }
                            Err(e) => {
                                // Nothing to parse again until it reads.
                                text = None;
                                Some(Err(e))
                            }
                        }
                    } else {
                        None
                    };
                    let result = match (result, &text) {
                        (Some(err), _) => Some(err),
                        (None, Some(t)) if due || parsed_as != Some(format) => {
                            parsed_as = Some(format);
                            Some(Ok((parse(t, format), t.len(), format)))
                        }
                        _ => None,
                    };
                    if let Some(result) = result {
                        let mut l = s.loaded.lock().unwrap_or_else(|e| e.into_inner());
                        l.result = Some(result);
                        l.seq += 1;
                    }
                    let l = s.loaded.lock().unwrap_or_else(|e| e.into_inner());
                    drop(s.wake.wait_timeout_while(l, WATCH_EVERY, |l| {
                        !l.poke && !s.stop.load(Ordering::Acquire)
                    }));
                }
            })
            .expect("spawning a thread");
        Self { shared }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.poke(|_| {});
    }
}

#[derive(Debug, Default)]
struct FileInOp {
    reader: Option<Reader>,
    /// The `file` text the reader was started for.
    file: String,
    format: String,
    seen: u64,
    error: Option<String>,
    last_reload: bool,
    status: String,
    /// Offline only: the text read in the cook, parsed again in the cook
    /// on a format change so every frame is deterministic.
    text: Option<String>,
}

impl FileInOp {
    /// Offline: reads `path` now.
    fn read_now(&mut self, path: &Path) {
        match read(path) {
            Ok(t) => {
                self.text = Some(t);
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Offline: the held text as `format`, now.
    fn parse_now(&mut self, output: &mut Dat, format: &str) {
        if let Some(t) = &self.text {
            output.replace(parse(t, format));
            self.status = format!("{} bytes as {format}", t.len());
        }
    }
}

impl DatOp for FileInOp {
    fn cook(&mut self, ctx: &mut DatCtx<'_>) -> Result<(), String> {
        let p = ctx.params;
        let file = p.str("file");
        let format = format_of(p.str("format"), Path::new(file));
        // Offline every change is applied in this cook (FR-H1); live, the
        // worker reads and parses.
        let offline = p.mode().is_offline();
        let reformat = format != self.format;
        if reformat {
            self.format.clear();
            self.format.push_str(format);
        }
        if file != self.file {
            let path = p.resolve(file);
            self.file.clear();
            self.file.push_str(file);
            self.error = None;
            self.text = None;
            if file.trim().is_empty() {
                self.reader = None;
                self.seen = 0;
                self.status.clear();
                ctx.output.replace(Dat::default());
                return Ok(());
            }
            if offline {
                // Read now, so this frame has the file.
                self.read_now(&path);
                self.parse_now(ctx.output, format);
            }
            match &self.reader {
                Some(reader) => reader.poke(|l| l.path = Some(path)),
                None => self.reader = Some(Reader::start(path, p.bool("watch"), format)),
            }
        } else if offline && reformat {
            self.parse_now(ctx.output, format);
        }
        let Some(reader) = &self.reader else {
            return Ok(());
        };
        reader
            .shared
            .watch
            .store(p.bool("watch"), Ordering::Release);
        if reformat {
            // Live, parsed again on the worker from the text it read.
            reader
                .shared
                .format
                .store(format_code(format), Ordering::Release);
            reader.poke(|_| {});
        }
        let reload = p.bool("reload");
        let pulsed = reload && !self.last_reload;
        self.last_reload = reload;
        if pulsed {
            reader.shared.reload.store(true, Ordering::Release);
            reader.poke(|_| {});
        }
        if offline && pulsed {
            let path = p.resolve(file);
            self.read_now(&path);
            self.parse_now(ctx.output, format);
        }
        let Some(reader) = &self.reader else {
            return Ok(());
        };
        if let Ok(mut l) = reader.shared.loaded.try_lock()
            && l.seq != self.seen
        {
            // The newest finished result, even while a newer one is on its
            // way (so a value that changes every frame still shows).
            self.seen = l.seq;
            match l.result.take() {
                // Offline the cook read and parsed this frame's value
                // itself; the worker's may be from an earlier one.
                Some(_) if offline => {}
                Some(Ok((dat, bytes, as_format))) => {
                    ctx.output.replace(dat);
                    self.error = None;
                    self.status = format!("{bytes} bytes as {as_format}");
                }
                Some(Err(e)) => self.error = Some(e),
                None => {}
            }
        }
        match &self.error {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }

    fn status(&self) -> Option<&str> {
        (!self.status.is_empty()).then_some(self.status.as_str())
    }
}

pub fn create_file_in() -> Box<dyn DatOp> {
    Box::<FileInOp>::default()
}

struct Job {
    path: PathBuf,
    /// The project folder: writes inside it need no approval (PRD A75).
    project: Option<PathBuf>,
    bytes: Vec<u8>,
    append: bool,
}

#[derive(Debug, Default)]
struct Written {
    /// Jobs sent and jobs done.
    sent: u64,
    done: u64,
    error: Option<String>,
    status: String,
    /// The last write was refused for want of approval while
    /// [`lsr_core::writes::generation`] had this value; a different value
    /// now means the approvals changed and the write is tried again.
    refused_at: Option<u64>,
}

/// Writes the job's bytes to `path`: the job's file as
/// [`lsr_core::writes::check`] resolved it.
fn write(job: &Job, path: &Path) -> std::io::Result<()> {
    use std::io::Write as _;
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(job.append)
        .truncate(!job.append)
        .open(path)?;
    f.write_all(&job.bytes)
}

#[derive(Default)]
struct FileOutOp {
    jobs: Option<Sender<Job>>,
    written: Arc<Mutex<Written>>,
    /// The value last written, the parameters it was written with.
    last: Option<Dat>,
    file: String,
    format: String,
    last_pulse: bool,
    status: String,
}

impl std::fmt::Debug for FileOutOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileOutOp")
            .field("file", &self.file)
            .finish_non_exhaustive()
    }
}

impl FileOutOp {
    fn send(&mut self, job: Job) {
        let tx = self.jobs.get_or_insert_with(|| {
            let (tx, rx) = channel::<Job>();
            let written = self.written.clone();
            std::thread::Builder::new()
                .name("lsr-file-out".into())
                .spawn(move || {
                    for job in rx {
                        // Read before the check, so an approval given
                        // while it runs is never missed.
                        let approvals = lsr_core::writes::generation();
                        let allowed = lsr_core::writes::check(job.project.as_deref(), &job.path);
                        let r = match &allowed {
                            Ok(path) => write(&job, path),
                            Err(_) => Ok(()),
                        };
                        let mut w = written.lock().unwrap_or_else(|e| e.into_inner());
                        w.done += 1;
                        w.refused_at = allowed.is_err().then_some(approvals);
                        if let Err(e) = allowed {
                            w.error = Some(e);
                            continue;
                        }
                        match r {
                            Ok(()) => {
                                w.error = None;
                                w.status = format!(
                                    "wrote {} bytes to {}",
                                    job.bytes.len(),
                                    job.path.display()
                                );
                            }
                            Err(e) => {
                                w.error = Some(format!("cannot write {}: {e}", job.path.display()))
                            }
                        }
                    }
                })
                .expect("spawning a thread");
            tx
        });
        self.written.lock().unwrap_or_else(|e| e.into_inner()).sent += 1;
        // The worker lives as long as the sender.
        let _ = tx.send(job);
    }
}

impl DatOp for FileOutOp {
    fn cook(&mut self, ctx: &mut DatCtx<'_>) -> Result<(), String> {
        let p = ctx.params;
        let input = ctx.inputs.get(0).cloned().unwrap_or_default();
        if !Dat::ptr_eq(ctx.output, &input) {
            *ctx.output = input.clone();
        }
        let file = p.str("file");
        let format = format_of(p.str("format"), Path::new(file));
        let pulse = p.bool("write");
        let pulsed = pulse && !self.last_pulse;
        self.last_pulse = pulse;
        if p.mode().is_offline() {
            // A sink offline (docs/render.md): nothing is written.
            return Ok(());
        }
        let changed = self.last.as_ref().is_none_or(|l| !Dat::ptr_eq(l, &input))
            || file != self.file
            || format != self.format;
        // A write refused for want of approval is sent again once the
        // approvals change (the user answered the dialog).
        // Once: not again while that retry is still on its way to the
        // worker, or an appended line could be written twice.
        let retry = {
            let w = self.written.lock().unwrap_or_else(|e| e.into_inner());
            w.done == w.sent
                && w.refused_at
                    .is_some_and(|g| g != lsr_core::writes::generation())
        };
        let due = pulsed || retry || (p.str("mode") == "on_change" && changed);
        if due && !file.trim().is_empty() {
            let mut text = match format {
                "csv" => delim::write(&input.as_table(), "comma"),
                "tsv" => delim::write(&input.as_table(), "tab"),
                _ => input.as_text().into_owned(),
            };
            let append = p.bool("append");
            if append && !text.ends_with('\n') {
                text.push('\n');
            }
            self.send(Job {
                path: p.resolve(file),
                project: p.project_dir().map(Path::to_path_buf),
                bytes: text.into_bytes(),
                append,
            });
            self.last = Some(input);
            self.file.clear();
            self.file.push_str(file);
            self.format.clear();
            self.format.push_str(format);
        }
        let w = self.written.lock().unwrap_or_else(|e| e.into_inner());
        // Cook again until the worker reports, to show its result. (A
        // write waiting for approval is cooked again by the engine when
        // the approvals change.)
        ctx.cook_again = w.done < w.sent;
        if self.status != w.status {
            self.status.clone_from(&w.status);
        }
        match &w.error {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }

    fn status(&self) -> Option<&str> {
        (!self.status.is_empty()).then_some(self.status.as_str())
    }
}

pub fn create_file_out() -> Box<dyn DatOp> {
    Box::<FileOutOp>::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Harness;
    use lsr_core::dat::Table;
    use serde_json::json;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lsr-dat-file-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Cooks until the output is `want` (the worker reads asynchronously).
    fn wait_for(h: &mut Harness, op: &mut dyn DatOp, want: &str) {
        for _ in 0..2000 {
            let _ = h.cook(op);
            if h.text() == want {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("never got {want:?}, last {:?}", h.text());
    }

    #[test]
    fn files_are_read_parsed_and_watched() {
        let dir = temp("in");
        std::fs::write(dir.join("words.csv"), "a,b\nc,d\n").unwrap();
        let mut h = Harness::new(file_in_schema());
        h.dir = Some(dir.clone());
        let mut op = create_file_in();
        h.cook(op.as_mut()).unwrap();
        assert_eq!(h.text(), "", "no file: empty, no error");
        h.set("file", json!("words.csv"));
        wait_for(&mut h, op.as_mut(), "a\tb\nc\td");
        assert!(!h.out.is_text());
        assert!(op.status().unwrap().contains("csv"));
        // Saved again: reloaded.
        std::fs::write(dir.join("words.csv"), "x,y\n").unwrap();
        wait_for(&mut h, op.as_mut(), "x\ty");
        // A format change re-parses what was read (on the worker).
        h.set("format", json!("text"));
        wait_for(&mut h, op.as_mut(), "x,y\n");
        assert!(h.out.is_text());
        // A missing file is an error.
        h.set("file", json!("missing.txt"));
        let mut err = None;
        for _ in 0..2000 {
            if let Err(e) = h.cook(op.as_mut()) {
                err = Some(e);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(err.unwrap().contains("missing.txt"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Cooks once as an offline render does.
    fn cook_offline(h: &mut Harness, op: &mut dyn DatOp) -> Result<(), String> {
        let params = lsr_gpu::engine::Params::new(&h.net, &h.registry, &h.sig, h.node)
            .with_project_dir(h.dir.as_deref())
            .with_mode(lsr_gpu::engine::CookMode::Offline { fps: 30.0 });
        let mut ctx = DatCtx {
            inputs: lsr_gpu::engine::DatInputs::none(),
            sig_inputs: lsr_gpu::engine::SigInputs::new(&[], &h.sig),
            output: &mut h.out,
            params,
            inputs_changed: true,
            time: 0.0,
            dt: 0.0,
            frame: 0,
            cook_again: false,
        };
        op.cook(&mut ctx)
    }

    #[test]
    fn offline_renders_read_before_the_first_frame() {
        let dir = temp("offline");
        std::fs::write(dir.join("t.txt"), "hello").unwrap();
        let mut h = Harness::new(file_in_schema());
        h.set("file", json!(dir.join("t.txt").to_string_lossy()));
        let mut op = create_file_in();
        h.out = Dat::default();
        cook_offline(&mut h, op.as_mut()).unwrap();
        assert_eq!(h.out.as_text(), "hello");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Offline, a change of format, file or a Reload shows in the same
    /// cook, whatever the worker is doing (renders are deterministic).
    #[test]
    fn offline_changes_apply_in_the_same_cook() {
        let dir = temp("offline-changes");
        std::fs::write(dir.join("a.csv"), "x,y\n").unwrap();
        std::fs::write(dir.join("b.csv"), "p,q\n").unwrap();
        let mut h = Harness::new(file_in_schema());
        h.dir = Some(dir.clone());
        let mut op = create_file_in();
        h.set("file", json!("a.csv"));
        cook_offline(&mut h, op.as_mut()).unwrap();
        assert_eq!(h.text(), "x\ty");
        for _ in 0..20 {
            h.set("format", json!("text"));
            cook_offline(&mut h, op.as_mut()).unwrap();
            assert_eq!(h.text(), "x,y\n");
            assert!(h.out.is_text());
            h.set("format", json!("csv"));
            cook_offline(&mut h, op.as_mut()).unwrap();
            assert_eq!(h.text(), "x\ty");
        }
        h.set("file", json!("b.csv"));
        cook_offline(&mut h, op.as_mut()).unwrap();
        assert_eq!(h.text(), "p\tq");
        std::fs::write(dir.join("b.csv"), "r,s\n").unwrap();
        h.set("reload", json!(true));
        cook_offline(&mut h, op.as_mut()).unwrap();
        assert_eq!(h.text(), "r\ts");
        // Later cooks keep it (nothing from the worker overrides it).
        for _ in 0..50 {
            cook_offline(&mut h, op.as_mut()).unwrap();
            assert_eq!(h.text(), "r\ts");
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Live, a file or format that changes on every cook still shows the
    /// newest result the worker finished.
    #[test]
    fn values_changing_every_cook_still_show() {
        let dir = temp("every-cook");
        std::fs::write(dir.join("a.txt"), "aaa").unwrap();
        std::fs::write(dir.join("b.txt"), "bbb").unwrap();
        let mut h = Harness::new(file_in_schema());
        h.dir = Some(dir.clone());
        let mut op = create_file_in();
        let mut shown = false;
        for i in 0..2000 {
            h.set("file", json!(if i % 2 == 0 { "a.txt" } else { "b.txt" }));
            let _ = h.cook(op.as_mut());
            if !h.text().is_empty() {
                shown = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(shown, "a file changing every cook never showed");
        std::fs::write(dir.join("t.csv"), "1,2\n").unwrap();
        h.set("file", json!("t.csv"));
        wait_for(&mut h, op.as_mut(), "1\t2");
        let mut text = false;
        for i in 0..2000 {
            h.set("format", json!(if i % 2 == 0 { "text" } else { "tsv" }));
            let _ = h.cook(op.as_mut());
            if h.out.is_text() {
                text = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(text, "a format changing every cook never showed");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn windows_devices_are_told_from_files() {
        for dev in [
            "NUL",
            "C:\\work\\con",
            "com1.txt",
            "D:/x/Lpt9.log",
            "aux.tar.gz",
            "nul:",
            "CONOUT$",
            "C:\\x\\prn .txt",
            "\\\\.\\COM1",
            "\\\\.\\pipe\\x",
            "//./pipe/x",
            "\\\\?\\GLOBALROOT\\Device\\Null",
            "\\\\.\\C:",
        ] {
            assert!(windows_device(dev), "{dev}");
        }
        for file in [
            "data.csv",
            "C:\\work\\console.txt",
            "com10.txt",
            "lpt0",
            "nullable.json",
            "\\\\.\\C:\\data\\a.txt",
            "\\\\?\\C:\\data\\a.txt",
            "\\\\?\\UNC\\server\\share\\a.txt",
            "\\\\server\\share\\a.txt",
            "/home/me/aux/notes.txt",
        ] {
            assert!(!windows_device(file), "{file}");
        }
    }

    #[test]
    fn the_worker_hands_over_a_parsed_value() {
        let dir = temp("parsed");
        let path = dir.join("rows.csv");
        let mut csv = String::new();
        for i in 0..20_000 {
            csv.push_str(&format!("{i},\"cell, {i}\"\n"));
        }
        std::fs::write(&path, &csv).unwrap();
        let reader = Reader::start(path, false, "csv");
        let mut got = None;
        for _ in 0..2000 {
            if let Some(r) = reader.shared.loaded.lock().unwrap().result.take() {
                got = Some(r);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // The cook takes a finished table: nothing is left to parse.
        let (dat, bytes, format) = got.expect("the worker answered").unwrap();
        assert!(!dat.is_text());
        assert_eq!((dat.rows(), bytes, format), (20_000, csv.len(), "csv"));
        assert_eq!(dat.cell(19_999, 1), Some("cell, 19999"));
        drop(reader);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Runs `f` on a thread and fails if it does not finish in time (a read
    /// that blocks or never ends).
    fn within<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(20))
            .expect("the read did not finish")
    }

    #[test]
    fn reads_are_capped_and_only_of_regular_files() {
        // A stream with no end (a growing file, a device): refused at the cap.
        let e = within(|| read_capped(std::io::repeat(b'a'), Path::new("endless")));
        assert!(e.unwrap_err().contains("File In reads up to 64 MB"));
        let dir = temp("special");
        let e = within({
            let dir = dir.clone();
            move || read(&dir)
        });
        assert!(e.unwrap_err().contains("not a regular file"));
        // A FIFO with no writer: opening it to read would wait for ever.
        #[cfg(unix)]
        {
            let fifo = dir.join("pipe");
            let made = std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap();
            assert!(made.success());
            let e = within(move || read(&fifo));
            assert!(e.unwrap_err().contains("not a regular file"));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn values_are_written_on_change_on_pulse_and_appended() {
        let dir = temp("out");
        let mut h = Harness::new(file_out_schema());
        h.dir = Some(dir.clone());
        let mut op = create_file_out();
        let table = Dat::table(Table::from_rows([["a", "b,c"]]));
        h.input(0, Some(table.clone()))
            .set("file", json!("sub/out.csv"));
        h.settle(op.as_mut(), 2000).unwrap();
        assert!(Dat::ptr_eq(&h.out, &table), "passes its input through");
        assert_eq!(
            std::fs::read_to_string(dir.join("sub/out.csv")).unwrap(),
            "a,\"b,c\"\n"
        );
        assert!(op.status().unwrap().contains("wrote"));
        // Append mode: a log of text values.
        h.set("file", json!("log.txt"))
            .set("append", json!(true))
            .input(0, Some(Dat::text("one")));
        h.settle(op.as_mut(), 2000).unwrap();
        h.input(0, Some(Dat::text("two")));
        h.settle(op.as_mut(), 2000).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("log.txt")).unwrap(),
            "one\ntwo\n"
        );
        // On pulse only: a new value is not written until the pulse.
        h.set("mode", json!("on_pulse"))
            .set("append", json!(false))
            .input(0, Some(Dat::text("three")));
        h.settle(op.as_mut(), 2000).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("log.txt")).unwrap(),
            "one\ntwo\n"
        );
        h.set("write", json!(true));
        h.settle(op.as_mut(), 2000).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("log.txt")).unwrap(),
            "three"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Cooks until the worker has answered every job; the node's result then.
    fn answered(h: &mut Harness, op: &mut FileOutOp) -> Result<(), String> {
        for _ in 0..5000 {
            let _ = h.cook(op);
            let idle = {
                let w = op.written.lock().unwrap();
                w.done == w.sent
            };
            if idle {
                return h.cook(op).map(|_| ());
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        Err("the worker did not answer".into())
    }

    #[test]
    fn a_file_outside_the_project_waits_for_approval() {
        use lsr_core::writes;
        let dir = temp("approval-project");
        let outside = temp("approval-outside");
        let victim = outside.join("victim.txt");
        std::fs::write(&victim, "keep\n").unwrap();
        let real_victim = writes::resolve(&victim).unwrap();
        let mut h = Harness::new(file_out_schema());
        h.dir = Some(dir.clone());
        let mut op = FileOutOp::default();
        // What a project from someone else could hold: a path that climbs
        // out of its folder, in append mode, written on the first cook.
        let climbing = format!(
            "../{}/victim.txt",
            outside.file_name().unwrap().to_string_lossy()
        );
        h.input(0, Some(Dat::text("added")))
            .set("file", json!(climbing))
            .set("append", json!(true));
        let e = answered(&mut h, &mut op).unwrap_err();
        assert!(e.starts_with(writes::NEEDS_APPROVAL), "{e}");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep\n");
        // The same file by its absolute path, and a new file there.
        h.set("file", json!(victim.to_string_lossy()));
        assert!(answered(&mut h, &mut op).is_err());
        h.set(
            "file",
            json!(outside.join("new/made.txt").to_string_lossy()),
        );
        assert!(answered(&mut h, &mut op).is_err());
        assert!(!outside.join("new").exists(), "no folder is made either");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep\n");
        assert!(writes::blocked().iter().any(|b| b.path == real_victim));
        // Approved: the waiting write goes out with no change to the node.
        h.set("file", json!(victim.to_string_lossy()));
        assert!(answered(&mut h, &mut op).is_err());
        writes::allow([real_victim]);
        answered(&mut h, &mut op).unwrap();
        // More cooks before and after the answer write nothing more.
        for _ in 0..3 {
            answered(&mut h, &mut op).unwrap();
        }
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep\nadded\n");
        // A link in the project to a file that is not there yet: writing
        // through it would create that file outside.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("planted.txt"), dir.join("log.txt")).unwrap();
            h.set("file", json!("log.txt"));
            let e = answered(&mut h, &mut op).unwrap_err();
            assert!(e.starts_with(writes::NEEDS_APPROVAL), "{e}");
            assert!(!outside.join("planted.txt").exists());
        }
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(outside);
    }
}
