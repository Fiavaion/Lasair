//! Autosave and crash recovery (docs/manual/10-shows-reliability.md).
//!
//! While the open project has unsaved changes, a copy is written every
//! [`INTERVAL`] in the normal project format: a titled project into
//! `<project>/.cache/autosave/` (`.cache/` is ignored by Git), an untitled
//! one into `<user settings folder>/autosave/<session>/`. The UI thread only
//! builds the [`Project`] value, as a save does; one worker thread does
//! every disk operation in order (write, remove, look for an autosave, move
//! one aside), so the patch never waits for the disk (rule 1) and a removal
//! never races a write. A save, Discard changes and a clean quit remove the
//! copy; after a crash it stays, and the next open offers it.
//!
//! Nothing writes into or removes a copy the user has not answered about:
//! one that is offered blocks autosave until it is answered, and one that
//! does not load or install is moved aside (`<name>-unreadable-<n>`) first.
//!
//! Locks tell a running app from one that is gone. The OS releases a file
//! lock however the app ends. A session folder holds a lock file the
//! running app keeps locked, so a session folder whose lock can be taken
//! belongs to an app that is no longer running. A titled project's
//! `.cache/autosave.lock` is held by the app that autosaves it: a second
//! window on the same project neither offers, writes nor removes its copy.

use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crate::session::Session;
use lsr_core::graph::Edit;
use lsr_format::{AiSettings, Mappings, ModelPin, Project, TimelineDoc};

use crate::project::ProjectState;

/// The least time between two autosaves.
pub const INTERVAL: Duration = Duration::from_secs(30);
/// In a session's folder: the path of the folder its project's files are in.
const FOLDER_FILE: &str = "folder.txt";
/// The folder of untitled autosaves in the user settings folder.
const SESSIONS: &str = "autosave";
/// The lock file the running app holds in its session folder.
const LOCK: &str = "session.lock";
/// The lock file, in a project's `.cache/`, of the app autosaving it.
const PROJECT_LOCK: &str = "autosave.lock";
/// Marks a copy moved aside; such folders are never offered.
const UNREADABLE: &str = "-unreadable-";
const PROJECT_FILE: &str = "project.toml";

/// Where the titled project at `dir` autosaves.
pub fn project_autosave(dir: &Path) -> PathBuf {
    dir.join(".cache").join("autosave")
}

/// Where an autosave goes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// The titled project in this folder.
    Project(PathBuf),
    /// This run's session folder (an untitled project).
    Session,
}

impl Target {
    fn of(project: &ProjectState) -> Self {
        project.dir.clone().map_or(Self::Session, Self::Project)
    }
}

/// Where an autosave that was found came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The titled project in this folder.
    Project(PathBuf),
    /// The session folder of an app that is no longer running.
    Session(PathBuf),
}

/// An autosave left by an app that did not close cleanly.
#[derive(Debug)]
pub struct Found {
    pub source: Source,
    pub project: Project,
    /// The example's copy an untitled project came from
    /// (`crate::examples`), if it is still there.
    pub folder: Option<PathBuf>,
    /// When it was written.
    pub when: SystemTime,
    /// The saved project changed after the copy was written (a pull, an
    /// edit elsewhere): recovering it would bring back older work.
    pub saved_newer: bool,
    /// `ProjectState::opened` when it was looked for; it is offered only
    /// while that project is still open.
    opened: u64,
}

impl Found {
    /// The question the recovery dialog asks.
    pub fn question(&self, name: &str) -> String {
        let when = SystemTime::now()
            .duration_since(self.when)
            .map_or_else(|_| "the last session".to_owned(), |age| ago(age.as_secs()));
        if self.saved_newer {
            format!(
                "Lasair closed before “{name}” was saved. The project on disk has been changed \
                 since. Recover the older unsaved changes from {when} anyway?"
            )
        } else {
            format!(
                "Lasair closed before “{name}” was saved. Recover the unsaved changes from {when}?"
            )
        }
    }
}

/// An age in words: "less than a minute ago", "12 minutes ago", "3 days
/// ago". Relative, so it needs no time zone.
fn ago(secs: u64) -> String {
    let count = |n: u64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match secs {
        0..60 => "less than a minute ago".to_owned(),
        60..3600 => count(secs / 60, "minute"),
        3600..86_400 => count(secs / 3600, "hour"),
        _ => count(secs / 86_400, "day"),
    }
}

/// What the user answered about a [`Found`] autosave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// It was installed: it is now this project's autosave.
    Recovered,
    /// Delete it.
    Discard,
    /// It could not be installed: move it aside, so nothing writes over it.
    Keep,
}

/// Work for the worker thread; each command gets one [`Reply`].
#[derive(Debug)]
enum Command {
    /// With the folder an untitled project's files are in.
    Write(Target, Box<Project>, Option<PathBuf>),
    Remove(Target),
    /// Let go of the previous project's lock; take the lock of the titled
    /// project in `dir` and look for its autosave (for `opened`).
    Bind {
        dir: Option<PathBuf>,
        opened: u64,
    },
    /// Find the newest autosave of a session no longer running.
    Scan(u64),
    /// Make the offered session folder this run's session folder.
    Adopt(PathBuf),
    /// Let go of the offered session folder, deleting it when `remove`.
    Release {
        dir: PathBuf,
        remove: bool,
    },
    /// Move a copy that could not be installed aside.
    Aside(Source),
}

#[derive(Debug)]
enum Reply {
    Written(Result<(), String>),
    Looked(Box<Looked>),
    /// Where a copy was moved, or why it could not be.
    Aside(Result<PathBuf, String>),
    Done,
}

/// What [`Command::Bind`] or [`Command::Scan`] found.
#[derive(Debug)]
struct Looked {
    opened: u64,
    /// The titled project bound; `None` for a scan.
    dir: Option<PathBuf>,
    /// Another app holds the project's lock.
    elsewhere: bool,
    /// The project's copy may be written: its lock is held here and no
    /// copy that could not be moved aside is in the way.
    writable: bool,
    found: Option<Found>,
    /// Something to tell the user (a copy moved aside).
    note: Option<String>,
}

/// What was last autosaved (or found to need no autosave): the engine
/// revision and the project settings a save writes. Compared instead of
/// the network, which would be walked every frame.
#[derive(Debug)]
struct Stamp {
    revision: u64,
    mappings: Mappings,
    timeline: Option<TimelineDoc>,
    ai: AiSettings,
    models: BTreeMap<String, ModelPin>,
}

impl Stamp {
    fn of(revision: u64, meta: &Project) -> Self {
        Self {
            revision,
            mappings: meta.mappings.clone(),
            timeline: meta.timeline.clone(),
            ai: meta.ai.clone(),
            models: meta.models.clone(),
        }
    }

    fn matches(&self, revision: u64, meta: &Project) -> bool {
        self.revision == revision
            && self.mappings == meta.mappings
            && self.timeline == meta.timeline
            && self.ai == meta.ai
            && self.models == meta.models
    }
}

/// Autosave for the open project, and the recovery it offers.
#[derive(Debug)]
pub struct Autosave {
    tx: Option<Sender<Command>>,
    rx: Option<Receiver<Reply>>,
    worker: Option<JoinHandle<()>>,
    /// Untitled projects autosave (there is a user settings folder).
    untitled: bool,
    /// `(opened, saves)` of the project last seen.
    seen: Option<(u64, u64)>,
    /// Where the open project autosaves.
    target: Option<Target>,
    /// The open project's copy may be written (see [`Looked::writable`]);
    /// always for an untitled project.
    writable: bool,
    /// When the last autosave started, the project was opened, or a due
    /// autosave was found to have nothing to do.
    last: Instant,
    written: Option<Stamp>,
    /// A write is running.
    writing: bool,
    /// An autosave of the open project was written or recovered here.
    on_disk: bool,
    /// Binds and scans running.
    looking: u32,
    /// Commands sent and not answered yet.
    pending: u32,
    /// A failure was shown; the next is not, until one succeeds.
    failed: bool,
    /// An autosave to offer to recover.
    pub offer: Option<Found>,
}

impl Autosave {
    /// Autosave off (smoke runs, kiosk mode, no engine).
    pub fn off() -> Self {
        Self {
            tx: None,
            rx: None,
            worker: None,
            untitled: false,
            seen: None,
            target: None,
            writable: false,
            last: Instant::now(),
            written: None,
            writing: false,
            on_disk: false,
            looking: 0,
            pending: 0,
            failed: false,
            offer: None,
        }
    }

    /// Autosave on, with untitled autosaves in the user settings folder.
    /// `scan` looks for an untitled autosave to recover (start-up with no
    /// project to open).
    pub fn user(scan: bool) -> Self {
        let sessions = crate::settings::config_dir().map(|d| d.join(SESSIONS));
        Self::start(sessions, scan, Instant::now())
    }

    /// Autosave on, with untitled sessions in `sessions` (none: untitled
    /// projects do not autosave).
    fn start(sessions: Option<PathBuf>, scan: bool, now: Instant) -> Self {
        let (tx, commands) = channel();
        let (replies, rx) = channel();
        let worker = Worker {
            session: sessions.as_ref().map(|s| s.join(session_id())),
            sessions,
            lock: None,
            held: None,
            project_lock: None,
        };
        let untitled = worker.session.is_some();
        let spawned = std::thread::Builder::new()
            .name("lsr-autosave".into())
            .spawn(move || worker.run(commands, replies));
        let worker = match spawned {
            Ok(handle) => handle,
            Err(e) => {
                log::error!("autosave is off: {e}");
                return Self::off();
            }
        };
        let mut s = Self {
            tx: Some(tx),
            rx: Some(rx),
            worker: Some(worker),
            untitled,
            last: now,
            ..Self::off()
        };
        if scan && untitled {
            s.send(Command::Scan(0));
            s.looking += 1;
        }
        s
    }

    fn send(&mut self, command: Command) {
        if let Some(tx) = &self.tx {
            if tx.send(command).is_err() {
                self.tx = None;
            } else {
                self.pending += 1;
            }
        }
    }

    /// Follows the open project: when another one opened, the old one's
    /// autosave goes (it was saved or its changes discarded) and the new
    /// one's lock is taken and its autosave looked for; when it was saved,
    /// its autosave goes. Returns the project folder opened or saved, for
    /// the recent projects.
    pub fn track(&mut self, project: &ProjectState, now: Instant) -> Option<PathBuf> {
        let key = (project.opened, project.saves);
        if self.seen == Some(key) {
            return None;
        }
        let opened = self.seen.is_none_or(|(o, _)| o != key.0);
        self.seen = Some(key);
        let new = Target::of(project);
        let old = self.target.replace(new.clone());
        // Only a copy this run wrote or recovered goes: one still waiting
        // for an answer, one moved aside, or another window's stays.
        if let Some(old) = &old
            && self.on_disk
        {
            self.send(Command::Remove(old.clone()));
        }
        if opened {
            if let Some(found) = self.offer.take_if(|f| f.opened != project.opened)
                && let Source::Session(dir) = found.source
            {
                self.send(Command::Release { dir, remove: false });
            }
            self.last = now;
        }
        if opened || old.as_ref() != Some(&new) {
            // After the removal above, so the old lock is still held for it.
            let dir = project.dir.clone();
            self.writable = dir.is_none();
            if self.tx.is_some() {
                self.send(Command::Bind {
                    dir,
                    opened: project.opened,
                });
                self.looking += 1;
            }
        }
        self.written = None;
        self.on_disk = false;
        project.dir.clone()
    }

    /// Takes the worker's results: a failed write is shown once, an
    /// autosave found is offered, a copy moved aside or a project open in
    /// another window is reported.
    pub fn poll(&mut self, project: &mut ProjectState) {
        let Some(rx) = &self.rx else { return };
        let mut replies = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(reply) => replies.push(reply),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.tx = None;
                    project.message = Some(("Autosave stopped".into(), true));
                    break;
                }
            }
        }
        for reply in replies {
            self.pending = self.pending.saturating_sub(1);
            match reply {
                Reply::Written(Ok(())) => {
                    self.writing = false;
                    self.failed = false;
                }
                Reply::Written(Err(e)) => {
                    self.writing = false;
                    if !std::mem::replace(&mut self.failed, true) {
                        project.message = Some((format!("Autosave failed: {e}"), true));
                    }
                }
                Reply::Looked(looked) => {
                    self.looking = self.looking.saturating_sub(1);
                    self.looked(*looked, project);
                }
                Reply::Aside(Ok(to)) => {
                    let moved = format!("the autosave was moved to {} and kept", to.display());
                    project.message = Some(match project.message.take() {
                        // Why it could not be recovered, first.
                        Some((why, true)) => (format!("{why}; {moved}"), true),
                        _ => (format!("Not recovered: {moved}"), true),
                    });
                }
                Reply::Aside(Err(e)) => {
                    self.writable = false;
                    project.message = Some((e, true));
                }
                Reply::Done => {}
            }
        }
    }

    fn looked(&mut self, looked: Looked, project: &mut ProjectState) {
        let Looked {
            opened,
            dir,
            elsewhere,
            writable,
            found,
            note,
        } = looked;
        // For the project still open (a later Bind answers for a later one).
        let current = opened == project.opened
            && match &dir {
                Some(dir) => self.target == Some(Target::Project(dir.clone())),
                None => true,
            };
        if !current {
            if let Some(Found {
                source: Source::Session(dir),
                ..
            }) = found
            {
                self.send(Command::Release { dir, remove: false });
            }
            return;
        }
        if dir.is_some() {
            self.writable = writable;
        }
        if elsewhere {
            project.message = Some((
                format!(
                    "“{}” is open in another Lasair window, so autosave is off here",
                    project.meta.name
                ),
                true,
            ));
        }
        if let Some(note) = note {
            project.message = Some((note, true));
        }
        match found {
            Some(found) if self.offer.is_none() => self.offer = Some(Found { opened, ..found }),
            Some(Found {
                source: Source::Session(dir),
                ..
            }) => self.send(Command::Release { dir, remove: false }),
            _ => {}
        }
    }

    /// Starts an autosave when the project has unsaved changes, something
    /// changed since the last one, and [`INTERVAL`] has passed. Never for
    /// a project open in another window, nor while an autosave is offered
    /// or looked for. A
    /// write still running when the next is due skips that one. `store` is
    /// as for [`ProjectState::save`]. Returns whether a write started.
    pub fn tick(
        &mut self,
        now: Instant,
        engine: &Session,
        project: &mut ProjectState,
        store: impl FnOnce(&Session) -> Vec<Edit>,
    ) -> bool {
        if self.tx.is_none() || now.saturating_duration_since(self.last) < INTERVAL {
            return false;
        }
        let blocked = self.offer.is_some()
            || self.looking > 0
            || !self.writable
            || match &self.target {
                None => true,
                Some(Target::Session) => !self.untitled,
                Some(Target::Project(_)) => false,
            };
        // Look again an interval from now, not every frame: `wake` would
        // otherwise ask for a frame at once, for ever.
        self.last = now;
        if blocked {
            return false;
        }
        let Some(target) = self.target.clone() else {
            return false;
        };
        let revision = engine.revision();
        if self
            .written
            .as_ref()
            .is_some_and(|s| s.matches(revision, &project.meta))
            || self.writing
        {
            return false;
        }
        let stamp = Stamp::of(revision, &project.meta);
        if !project.dirty(engine) {
            // Back to the saved state (undone): a copy would only offer
            // what was undone.
            if std::mem::take(&mut self.on_disk) {
                self.send(Command::Remove(target));
            }
            self.written = Some(stamp);
            return false;
        }
        self.written = Some(stamp);
        let dir = project.dir.clone();
        let store = store(engine);
        match crate::project::snapshot(engine, &project.meta, dir.as_deref(), &store) {
            Ok(snapshot) => {
                let folder = engine.project_dir().filter(|_| dir.is_none());
                self.send(Command::Write(
                    target,
                    Box::new(snapshot),
                    folder.map(Path::to_owned),
                ));
                self.writing = true;
                self.on_disk = true;
                true
            }
            Err(e) => {
                if !std::mem::replace(&mut self.failed, true) {
                    project.message = Some((format!("Autosave failed: {e}"), true));
                }
                false
            }
        }
    }

    /// When the next frame is needed: to look again once an interval has
    /// passed, or soon while the worker has results to come.
    pub fn wake(&self, now: Instant) -> Option<Duration> {
        self.tx.as_ref()?;
        if self.pending > 0 {
            return Some(Duration::from_millis(250));
        }
        Some(INTERVAL.saturating_sub(now.saturating_duration_since(self.last)))
    }

    /// Records the answer about `found` (taken from [`Self::offer`]).
    /// `project` is the open project after it.
    pub fn answered(&mut self, found: Found, answer: Answer, project: &ProjectState, now: Instant) {
        if answer == Answer::Recovered {
            // Recovering opened nothing: no autosave is removed for it.
            self.seen = Some((project.opened, project.saves));
            self.written = None;
            self.last = now;
            self.on_disk = true;
        }
        match (found.source, answer) {
            (Source::Session(dir), Answer::Recovered) => self.send(Command::Adopt(dir)),
            (Source::Session(dir), Answer::Discard) => {
                self.send(Command::Release { dir, remove: true });
            }
            (Source::Project(dir), Answer::Discard) => {
                self.send(Command::Remove(Target::Project(dir)));
            }
            (source, Answer::Keep) => self.send(Command::Aside(source)),
            (Source::Project(_), Answer::Recovered) => {}
        }
    }

    /// A clean quit: removes the autosave this run wrote or recovered for
    /// the open project (one still waiting for an answer stays) and waits
    /// for the worker, which lets go of the locks. Only for the app's
    /// exit, never during a frame.
    pub fn finish(&mut self) {
        if let Some(target) = self.target.clone()
            && self.on_disk
        {
            self.send(Command::Remove(target));
        }
        self.tx = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// A name for this run's session folder, unique per run.
fn session_id() -> String {
    let since = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    format!(
        "{}-{:09}-{}",
        since.as_secs(),
        since.subsec_nanos(),
        std::process::id()
    )
}

/// The worker thread: every disk operation of autosave, in order.
#[derive(Debug)]
struct Worker {
    /// The folder of session folders.
    sessions: Option<PathBuf>,
    /// This run's session folder.
    session: Option<PathBuf>,
    /// This run's session lock, held while its folder exists.
    lock: Option<File>,
    /// A dead session's folder and lock, held while it is offered.
    held: Option<(PathBuf, File)>,
    /// The open titled project's folder and its autosave lock.
    project_lock: Option<(PathBuf, File)>,
}

impl Worker {
    fn run(mut self, commands: Receiver<Command>, replies: Sender<Reply>) {
        for command in commands {
            let reply = match command {
                Command::Write(target, project, folder) => {
                    Reply::Written(self.write(&target, &project, folder.as_deref()))
                }
                Command::Remove(target) => {
                    self.remove(&target);
                    Reply::Done
                }
                Command::Bind { dir, opened } => Reply::Looked(Box::new(self.bind(dir, opened))),
                Command::Scan(opened) => Reply::Looked(Box::new(self.scan(opened))),
                Command::Adopt(dir) => {
                    self.adopt(dir);
                    Reply::Done
                }
                Command::Release { dir, remove } => {
                    if self.held.as_ref().is_some_and(|(d, _)| *d == dir) {
                        self.held = None;
                    }
                    if remove {
                        remove_dir(&dir);
                    }
                    Reply::Done
                }
                Command::Aside(source) => Reply::Aside(self.aside(source)),
            };
            if replies.send(reply).is_err() {
                break;
            }
        }
        // Dropping the locks here ends the session.
    }

    /// This run's session folder, created and locked. Refused once the
    /// app data was removed this session ([`lsr_core::user_data`]).
    fn session(&mut self) -> Result<PathBuf, String> {
        let dir = self
            .session
            .clone()
            .ok_or("there is no user settings folder")?;
        if lsr_core::user_data::was_removed(&dir) {
            return Err(lsr_core::user_data::removed_error(&dir).to_string());
        }
        if self.lock.is_none() {
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            match try_lock(&dir.join(LOCK)) {
                Ok(Some(lock)) => self.lock = Some(lock),
                Ok(None) => return Err(format!("{} is in use", dir.display())),
                Err(e) => return Err(format!("{}: {e}", dir.display())),
            }
        }
        Ok(dir)
    }

    fn write(
        &mut self,
        target: &Target,
        project: &Project,
        folder: Option<&Path>,
    ) -> Result<(), String> {
        let dir = match target {
            Target::Project(dir) => {
                // Only with the project's lock (Bind took it).
                if self.project_lock.as_ref().is_none_or(|(d, _)| d != dir) {
                    return Err(format!("{} is not locked for autosave", dir.display()));
                }
                project_autosave(dir)
            }
            Target::Session => {
                let dir = self.session()?;
                let file = dir.join(FOLDER_FILE);
                match folder.and_then(Path::to_str) {
                    Some(folder) => std::fs::write(&file, folder)
                        .map_err(|e| format!("{}: {e}", file.display()))?,
                    None => drop(std::fs::remove_file(&file)),
                }
                dir
            }
        };
        lsr_format::save(&dir, project).map_err(|e| format!("{}: {e}", dir.display()))
    }

    fn remove(&mut self, target: &Target) {
        match target {
            Target::Project(dir) => {
                if self.project_lock.as_ref().is_some_and(|(d, _)| d == dir) {
                    remove_dir(&project_autosave(dir));
                }
            }
            Target::Session => {
                // Windows does not delete a file that is open.
                self.lock = None;
                if let Some(dir) = &self.session {
                    remove_dir(dir);
                }
            }
        }
    }

    /// Lets go of the previous project's lock, then takes `dir`'s and
    /// looks for its autosave. A copy that does not load is moved aside.
    fn bind(&mut self, dir: Option<PathBuf>, opened: u64) -> Looked {
        self.project_lock = None;
        let mut looked = Looked {
            opened,
            dir: dir.clone(),
            elsewhere: false,
            writable: false,
            found: None,
            note: None,
        };
        let Some(dir) = dir else {
            return looked;
        };
        let cache = dir.join(".cache");
        let lock =
            std::fs::create_dir_all(&cache).and_then(|()| try_lock(&cache.join(PROJECT_LOCK)));
        match lock {
            Ok(Some(lock)) => self.project_lock = Some((dir.clone(), lock)),
            Ok(None) => {
                looked.elsewhere = true;
                return looked;
            }
            Err(e) => {
                // A read-only project, say: there is nowhere to autosave.
                log::warn!("autosave: {}: {e}", cache.display());
                return looked;
            }
        }
        looked.writable = true;
        match probe(&dir) {
            Ok(found) => looked.found = found,
            Err(e) => {
                let copy = project_autosave(&dir);
                looked.note = Some(match aside(&copy) {
                    Ok(to) => format!("{e}; it was moved to {}", to.display()),
                    Err(why) => {
                        looked.writable = false;
                        format!(
                            "{e}; it could not be moved ({why}), so autosave is off for this project"
                        )
                    }
                });
            }
        }
        looked
    }

    fn scan(&mut self, opened: u64) -> Looked {
        self.held = None;
        let mut looked = Looked {
            opened,
            dir: None,
            elsewhere: false,
            writable: true,
            found: None,
            note: None,
        };
        let Some(sessions) = &self.sessions else {
            return looked;
        };
        let (found, notes) = scan(sessions, self.session.as_deref());
        if let Some((found, lock)) = found {
            if let Source::Session(dir) = &found.source {
                self.held = Some((dir.clone(), lock));
            }
            looked.found = Some(found);
        }
        if !notes.is_empty() {
            looked.note = Some(notes.join("\n"));
        }
        looked
    }

    /// Takes the dead session folder `dir` as this run's: its lock moves
    /// here, and this run's own (still empty) folder goes.
    fn adopt(&mut self, dir: PathBuf) {
        let Some((held, lock)) = self.held.take() else {
            return;
        };
        if held != dir {
            return;
        }
        self.lock = None;
        if let Some(own) = &self.session {
            remove_dir(own);
        }
        self.session = Some(dir);
        self.lock = Some(lock);
    }

    /// Moves a copy that could not be installed out of autosave's way.
    fn aside(&mut self, source: Source) -> Result<PathBuf, String> {
        let copy = match source {
            Source::Project(dir) => project_autosave(&dir),
            Source::Session(dir) => {
                // Windows does not rename a folder holding an open file.
                if self.held.as_ref().is_some_and(|(d, _)| *d == dir) {
                    self.held = None;
                }
                dir
            }
        };
        aside(&copy).map_err(|e| {
            format!(
                "The autosave in {} could not be moved aside ({e}), so autosave is off for this \
                 project",
                copy.display()
            )
        })
    }
}

/// The titled project at `dir`'s autosave, if it has one, and whether the
/// saved project changed after it. One that does not load is an error.
fn probe(dir: &Path) -> Result<Option<Found>, String> {
    let autosave = project_autosave(dir);
    let Ok(when) = modified(&autosave.join(PROJECT_FILE)) else {
        return Ok(None);
    };
    let project = lsr_format::load(&autosave).map_err(|e| not_loaded(&autosave, &e))?;
    Ok(Some(Found {
        source: Source::Project(dir.to_owned()),
        project,
        folder: None,
        when,
        saved_newer: newest_saved(dir).is_some_and(|saved| saved > when),
        opened: 0,
    }))
}

fn modified(path: &Path) -> std::io::Result<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified())
}

/// When the saved project at `dir` last changed: the newest of its
/// `project.toml` and `networks/*.toml`.
fn newest_saved(dir: &Path) -> Option<SystemTime> {
    let networks = std::fs::read_dir(dir.join("networks"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml"));
    std::iter::once(dir.join(PROJECT_FILE))
        .chain(networks)
        .filter_map(|p| modified(&p).ok())
        .max()
}

fn not_loaded(dir: &Path, e: &dyn std::fmt::Display) -> String {
    format!("The autosave in {} does not load ({e})", dir.display())
}

/// Renames `copy` to a free `<name>-unreadable-<n>` beside it.
fn aside(copy: &Path) -> Result<PathBuf, String> {
    let (Some(parent), Some(name)) = (copy.parent(), copy.file_name()) else {
        return Err(format!("{} has no folder", copy.display()));
    };
    let name = name.to_string_lossy();
    for n in 1..1000 {
        let to = parent.join(format!("{name}{UNREADABLE}{n}"));
        if to.symlink_metadata().is_ok() {
            continue;
        }
        return std::fs::rename(copy, &to)
            .map(|()| to)
            .map_err(|e| e.to_string());
    }
    Err("no free name".into())
}

/// The newest autosave in `sessions` that loads and whose app is no longer
/// running (its lock can be taken), with that lock held; `own` is this
/// run's folder. Dead sessions that autosaved nothing are removed; ones
/// that do not load are moved aside, with a note for each.
fn scan(sessions: &Path, own: Option<&Path>) -> (Option<(Found, File)>, Vec<String>) {
    let mut notes = Vec::new();
    let Ok(entries) = std::fs::read_dir(sessions) else {
        return (None, notes);
    };
    let mut dead: Vec<(SystemTime, PathBuf, File)> = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let aside = entry.file_name().to_string_lossy().contains(UNREADABLE);
        if aside || !dir.is_dir() || Some(dir.as_path()) == own {
            continue;
        }
        // Running, or not readable: left alone.
        let Ok(Some(lock)) = try_lock(&dir.join(LOCK)) else {
            continue;
        };
        match modified(&dir.join(PROJECT_FILE)) {
            Ok(when) => dead.push((when, dir, lock)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                drop(lock);
                remove_dir(&dir);
            }
            Err(_) => {}
        }
    }
    dead.sort_by_key(|d| std::cmp::Reverse(d.0));
    for (when, dir, lock) in dead {
        match lsr_format::load(&dir) {
            Ok(project) => {
                // Only one of the examples' copies: nothing else is
                // written there.
                let folder = std::fs::read_to_string(dir.join(FOLDER_FILE))
                    .map(PathBuf::from)
                    .ok()
                    .filter(|f| crate::examples::is_copy(f) && f.is_dir());
                let found = Found {
                    source: Source::Session(dir),
                    project,
                    folder,
                    when,
                    saved_newer: false,
                    opened: 0,
                };
                return (Some((found, lock)), notes);
            }
            Err(e) => {
                let e = not_loaded(&dir, &e);
                drop(lock);
                notes.push(match aside(&dir) {
                    Ok(to) => format!("{e}; it was moved to {}", to.display()),
                    Err(why) => format!("{e}; it could not be moved ({why})"),
                });
            }
        }
    }
    (None, notes)
}

/// The lock file `path`, locked here; `None` when a running app holds it.
fn try_lock(path: &Path) -> std::io::Result<Option<File>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

fn remove_dir(dir: &Path) {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("autosave: could not remove {}: {e}", dir.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Action;
    use crate::project::tests::{engine, python_flag};
    use lsr_core::graph::{Network, Node, Param};
    use serde_json::json;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lsr-autosave-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Takes the worker's results until every command sent is answered
    /// (tests only; a generous deadline, no fixed sleeps).
    fn settle(a: &mut Autosave, project: &mut ProjectState) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            a.poll(project);
            if a.pending == 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the autosave worker did not finish");
    }

    fn add_noise(e: &mut Session, name: &str) {
        let id = e.alloc_id();
        let mut node = Node::new(id, "img.noise", name);
        node.params
            .insert("scale".into(), Param::constant(json!(2.5)));
        e.edit("add", vec![Edit::AddNode { node }]).unwrap();
    }

    /// A titled project with one node, saved and open.
    fn saved_project(e: &mut Session, dir: &Path) -> ProjectState {
        let mut state = ProjectState::untitled(&Network::default());
        add_noise(e, "noise1");
        state.save_to(e, dir, Vec::new());
        assert!(!state.dirty(e), "{:?}", state.message);
        state
    }

    /// The main network's node names in the project saved at `dir`.
    fn names(dir: &Path) -> Vec<String> {
        let p = lsr_format::load(dir).unwrap();
        p.main().unwrap().nodes().map(|n| n.name.clone()).collect()
    }

    /// The folders beside the project's autosave that were moved aside.
    fn moved_aside(dir: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = std::fs::read_dir(dir.join(".cache"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.to_string_lossy().contains(UNREADABLE))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn writes_only_when_dirty_changed_and_due() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = temp("write");
        let dir = root.join("show.lasair");
        let mut state = saved_project(&mut e, &dir);
        let t0 = Instant::now();
        let mut a = Autosave::start(Some(root.join("sessions")), false, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        let later = t0 + INTERVAL;
        // Clean: nothing to write.
        assert!(!a.tick(later, &e, &mut state, |_| Vec::new()));
        add_noise(&mut e, "noise2");
        // Dirty but not due: the next look is an interval after the last.
        assert!(!a.tick(later + INTERVAL / 2, &e, &mut state, |_| Vec::new()));
        // Dirty and due.
        let later = later + INTERVAL;
        assert!(a.tick(later, &e, &mut state, |_| Vec::new()));
        settle(&mut a, &mut state);
        assert!(names(&project_autosave(&dir)).contains(&"noise2".to_owned()));
        // The saved project is untouched.
        assert!(!names(&dir).contains(&"noise2".to_owned()));
        // Nothing changed since: not again, however long it waits.
        assert!(!a.tick(later + INTERVAL * 3, &e, &mut state, |_| Vec::new()));
        // While nothing changes and the worker is idle, the next frame is
        // asked for an interval after the last look, not at once.
        assert_eq!(a.wake(later + INTERVAL * 3), Some(INTERVAL));
        // A settings change counts, once due again.
        state.meta.ai.commercial_safe_only = true;
        assert!(
            !a.tick(later + INTERVAL * 3 + INTERVAL / 2, &e, &mut state, |_| {
                Vec::new()
            })
        );
        assert!(a.tick(later + INTERVAL * 4, &e, &mut state, |_| Vec::new()));
        settle(&mut a, &mut state);
        assert!(
            lsr_format::load(&project_autosave(&dir))
                .unwrap()
                .ai
                .commercial_safe_only
        );
        // Saving removes it.
        state.save_to(&mut e, &dir, Vec::new());
        assert!(
            a.track(&state, later).is_some(),
            "a save is a recent project"
        );
        settle(&mut a, &mut state);
        assert!(!project_autosave(&dir).exists());
        a.finish();
        e.set_project_dir(None);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_running_write_skips_the_next_and_off_never_writes() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = temp("skip");
        let dir = root.join("show.lasair");
        let mut state = saved_project(&mut e, &dir);
        let t0 = Instant::now();
        let mut off = Autosave::off();
        off.track(&state, t0);
        add_noise(&mut e, "noise2");
        assert!(!off.tick(t0 + INTERVAL, &e, &mut state, |_| Vec::new()));
        let mut a = Autosave::start(None, false, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        assert!(a.tick(t0 + INTERVAL, &e, &mut state, |_| Vec::new()));
        add_noise(&mut e, "noise3");
        // Pretend the first write is still running when the next is due.
        a.writing = true;
        assert!(!a.tick(t0 + INTERVAL * 2, &e, &mut state, |_| Vec::new()));
        a.writing = false;
        assert!(
            !a.tick(t0 + INTERVAL * 2, &e, &mut state, |_| Vec::new()),
            "skipped, not queued"
        );
        assert!(a.tick(t0 + INTERVAL * 3, &e, &mut state, |_| Vec::new()));
        settle(&mut a, &mut state);
        a.finish();
        e.set_project_dir(None);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Every case where `tick` has nothing it may do asks for one frame
    /// per interval, not one at once for ever.
    #[test]
    fn blocked_autosaves_wake_once_an_interval() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = temp("wake");
        let t0 = Instant::now();
        let quiet = |a: &mut Autosave, e: &Session, state: &mut ProjectState, at: Instant| {
            settle(a, state);
            assert!(!a.tick(at, e, state, |_| Vec::new()));
            assert_eq!(a.wake(at), Some(INTERVAL));
        };
        // An untitled project with no settings folder.
        let mut untitled = ProjectState::untitled(e.network());
        let mut a = Autosave::start(None, false, t0);
        a.track(&untitled, t0);
        add_noise(&mut e, "sketch");
        quiet(&mut a, &e, &mut untitled, t0 + INTERVAL);
        a.finish();
        // The recovery dialog open.
        let dir = root.join("show.lasair");
        let mut state = saved_project(&mut e, &dir);
        lsr_format::save(&project_autosave(&dir), &lsr_format::load(&dir).unwrap()).unwrap();
        state.run(&mut e, Action::OpenDir(dir.clone()));
        let mut a = Autosave::start(None, false, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        assert!(a.offer.is_some());
        add_noise(&mut e, "asking");
        quiet(&mut a, &e, &mut state, t0 + INTERVAL);
        // The project open in another window.
        let mut b = Autosave::start(None, false, t0);
        b.track(&state, t0);
        quiet(&mut b, &e, &mut state, t0 + INTERVAL);
        b.finish();
        a.finish();
        e.set_project_dir(None);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A project with Packs is autosaved as written, with its Packs, and
    /// recovered as that.
    #[test]
    fn a_project_with_packs_is_autosaved_and_recovered_with_them() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = temp("packs");
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/pack-chromatic-aberration.lasair");
        let dir = root.join("packs.lasair");
        lsr_format::save(&dir, &lsr_format::load(&src).unwrap()).unwrap();
        let mut state = ProjectState::untitled(&Network::default());
        state.run(&mut e, Action::OpenDir(dir.clone()));
        let t0 = Instant::now();
        let mut a = Autosave::start(Some(root.join("sessions")), false, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        add_noise(&mut e, "extra");
        assert!(a.tick(t0 + INTERVAL, &e, &mut state, |_| Vec::new()));
        settle(&mut a, &mut state);
        let copy = lsr_format::load(&project_autosave(&dir)).unwrap();
        assert_eq!(copy.main().unwrap(), e.network());
        assert_eq!(&copy.packs, e.packs());
        assert!(copy.main().unwrap().node_by_name("aberration1").is_some());
        // Recovered into a session that has moved on.
        let before = e.network().clone();
        e.undo().unwrap();
        state.recover(&mut e, copy, None).unwrap();
        assert_eq!(*e.network(), before);
        assert_eq!(e.packs().len(), 1);
        a.finish();
        e.set_project_dir(None);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn recovery_restores_the_changes_unsaved_in_the_same_folder() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = temp("recover");
        let dir = root.join("show.lasair");
        let mut state = saved_project(&mut e, &dir);
        let t0 = Instant::now();
        // A session that autosaves, then "crashes" (its locks go with it).
        let mut a = Autosave::start(None, false, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        add_noise(&mut e, "noise2");
        state.meta.ai.commercial_safe_only = true;
        assert!(a.tick(t0 + INTERVAL, &e, &mut state, |_| Vec::new()));
        settle(&mut a, &mut state);
        crash(a);
        // The next run opens the project and is offered the autosave.
        let mut state = ProjectState::untitled(&Network::default());
        state.run(&mut e, Action::OpenDir(dir.clone()));
        assert!(e.network().node_by_name("noise2").is_none());
        let mut a = Autosave::start(None, false, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        let found = a.offer.take().expect("the autosave is offered");
        assert!(!found.saved_newer);
        assert!(
            found
                .question("show")
                .contains("Recover the unsaved changes from")
        );
        let before = state.opened;
        let recovered = state.recover(&mut e, found.project.clone(), found.folder.as_deref());
        assert!(recovered.is_ok(), "{recovered:?}");
        a.answered(found, Answer::Recovered, &state, t0);
        assert!(e.network().node_by_name("noise2").is_some());
        assert!(state.meta.ai.commercial_safe_only);
        assert!(state.dirty(&e), "recovered changes are unsaved");
        assert_eq!(state.dir.as_deref(), Some(dir.as_path()));
        assert_eq!(e.project_dir(), Some(dir.as_path()));
        assert!(state.opened > before);
        // Recovering is not opening another project: the autosave stays.
        assert!(a.track(&state, t0).is_none());
        settle(&mut a, &mut state);
        assert!(project_autosave(&dir).join(PROJECT_FILE).exists());
        // Save writes to the same folder and removes the autosave.
        state.save_to(&mut e, &dir, Vec::new());
        a.track(&state, t0);
        settle(&mut a, &mut state);
        assert!(names(&dir).contains(&"noise2".to_owned()));
        assert!(!project_autosave(&dir).exists());
        a.finish();
        e.set_project_dir(None);
        std::fs::remove_dir_all(&root).ok();
    }

    /// The worker ends without removing anything, as when the app dies.
    fn crash(mut a: Autosave) {
        a.tx = None;
        a.worker.take().unwrap().join().unwrap();
    }

    /// A copy that does not load, or does not install, is moved aside and
    /// kept; the next autosave writes a fresh copy, never over it.
    #[test]
    fn copies_that_do_not_load_or_install_are_moved_aside_not_written_over() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = temp("damaged");
        let dir = root.join("show.lasair");
        let mut state = saved_project(&mut e, &dir);
        let t0 = Instant::now();
        let copy = project_autosave(&dir);
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::write(copy.join(PROJECT_FILE), "not toml [[[").unwrap();
        state.run(&mut e, Action::OpenDir(dir.clone()));
        let mut a = Autosave::start(None, false, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        assert!(a.offer.is_none());
        let aside = moved_aside(&dir);
        assert_eq!(aside.len(), 1);
        let (msg, error) = state.message.clone().unwrap();
        assert!(error && msg.contains("does not load"), "{msg}");
        assert!(msg.contains(&aside[0].display().to_string()), "{msg}");
        // Editing autosaves a fresh copy; the damaged one is untouched.
        add_noise(&mut e, "noise2");
        assert!(a.tick(t0 + INTERVAL, &e, &mut state, |_| Vec::new()));
        settle(&mut a, &mut state);
        assert_eq!(
            std::fs::read_to_string(aside[0].join(PROJECT_FILE)).unwrap(),
            "not toml [[["
        );
        assert!(names(&copy).contains(&"noise2".to_owned()));
        crash(a);
        // One that loads but does not install (Keep): moved aside too.
        let mut state = ProjectState::untitled(&Network::default());
        state.run(&mut e, Action::OpenDir(dir.clone()));
        let mut a = Autosave::start(None, false, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        let found = a.offer.take().expect("offered");
        a.answered(found, Answer::Keep, &state, t0);
        settle(&mut a, &mut state);
        let aside = moved_aside(&dir);
        assert_eq!(aside.len(), 2);
        assert!(names(&aside[1]).contains(&"noise2".to_owned()));
        let (msg, _) = state.message.clone().unwrap();
        assert!(msg.contains(&aside[1].display().to_string()), "{msg}");
        add_noise(&mut e, "noise3");
        assert!(a.tick(t0 + INTERVAL, &e, &mut state, |_| Vec::new()));
        settle(&mut a, &mut state);
        assert!(!names(&aside[1]).contains(&"noise3".to_owned()));
        a.finish();
        e.set_project_dir(None);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A copy waiting for an answer is never written over or removed:
    /// not when the 30 s come round, nor when another project opens.
    #[test]
    fn an_offered_copy_is_never_written_over_or_removed() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = temp("offered");
        let dir = root.join("show.lasair");
        let other = root.join("other.lasair");
        let mut state = saved_project(&mut e, &dir);
        state.save_to(&mut e, &other, Vec::new());
        let t0 = Instant::now();
        let mut crashed = Project::new("show");
        crashed
            .networks
            .insert(lsr_format::MAIN.to_owned(), Network::default());
        lsr_format::save(&project_autosave(&dir), &crashed).unwrap();
        let before = std::fs::read(project_autosave(&dir).join(PROJECT_FILE)).unwrap();
        state.run(&mut e, Action::OpenDir(dir.clone()));
        let mut a = Autosave::start(None, false, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        assert!(a.offer.is_some());
        add_noise(&mut e, "edit");
        assert!(!a.tick(t0 + INTERVAL * 2, &e, &mut state, |_| Vec::new()));
        state.run(&mut e, Action::OpenDir(other.clone()));
        a.track(&state, t0);
        settle(&mut a, &mut state);
        assert!(a.offer.is_none(), "the offer was for the other project");
        a.finish();
        assert_eq!(
            std::fs::read(project_autosave(&dir).join(PROJECT_FILE)).unwrap(),
            before
        );
        e.set_project_dir(None);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A copy older than the saved project is still offered, but the
    /// question says the project changed since.
    #[test]
    fn a_copy_older_than_the_saved_project_says_so() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = temp("older");
        let dir = root.join("show.lasair");
        let mut state = saved_project(&mut e, &dir);
        let t0 = Instant::now();
        let copy = project_autosave(&dir);
        lsr_format::save(&copy, &lsr_format::load(&dir).unwrap()).unwrap();
        let hour_ago = SystemTime::now() - Duration::from_secs(3600);
        File::options()
            .write(true)
            .open(copy.join(PROJECT_FILE))
            .unwrap()
            .set_modified(hour_ago)
            .unwrap();
        state.run(&mut e, Action::OpenDir(dir.clone()));
        let mut a = Autosave::start(None, false, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        let found = a.offer.take().expect("still offered");
        assert!(found.saved_newer);
        let q = found.question("show");
        assert!(q.contains("has been changed since"), "{q}");
        assert!(
            q.contains("older unsaved changes from 1 hour ago anyway?"),
            "{q}"
        );
        a.finish();
        e.set_project_dir(None);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Two windows on one project: the second neither offers, writes nor
    /// removes the first one's copy, and says autosave is off.
    #[test]
    fn a_second_window_leaves_the_first_ones_copy_alone() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = temp("second");
        let dir = root.join("show.lasair");
        let mut state = saved_project(&mut e, &dir);
        let t0 = Instant::now();
        let mut first = Autosave::start(None, false, t0);
        first.track(&state, t0);
        settle(&mut first, &mut state);
        add_noise(&mut e, "first");
        assert!(first.tick(t0 + INTERVAL, &e, &mut state, |_| Vec::new()));
        settle(&mut first, &mut state);
        let mut second_state = ProjectState::untitled(&Network::default());
        second_state.run(&mut e, Action::OpenDir(dir.clone()));
        let mut second = Autosave::start(None, false, t0);
        second.track(&second_state, t0);
        settle(&mut second, &mut second_state);
        assert!(second.offer.is_none(), "the live copy is not offered");
        let (msg, _) = second_state.message.clone().unwrap();
        assert!(msg.contains("open in another Lasair window"), "{msg}");
        add_noise(&mut e, "second");
        assert!(!second.tick(t0 + INTERVAL, &e, &mut second_state, |_| Vec::new()));
        // The second window's clean quit leaves the first's copy.
        second.finish();
        assert!(names(&project_autosave(&dir)).contains(&"first".to_owned()));
        assert!(!names(&project_autosave(&dir)).contains(&"second".to_owned()));
        // The first lets go on quit: the project autosaves again elsewhere.
        first.finish();
        assert!(!project_autosave(&dir).exists());
        let mut third = Autosave::start(None, false, t0);
        third.track(&second_state, t0);
        settle(&mut third, &mut second_state);
        assert!(third.tick(t0 + INTERVAL, &e, &mut second_state, |_| Vec::new()));
        third.finish();
        e.set_project_dir(None);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn discard_removes_the_copy() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = temp("discard");
        let dir = root.join("show.lasair");
        let mut state = saved_project(&mut e, &dir);
        let t0 = Instant::now();
        let copy = project_autosave(&dir);
        lsr_format::save(&copy, &lsr_format::load(&dir).unwrap()).unwrap();
        state.run(&mut e, Action::OpenDir(dir.clone()));
        let mut a = Autosave::start(None, false, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        let found = a.offer.take().expect("offered");
        a.answered(found, Answer::Discard, &state, t0);
        settle(&mut a, &mut state);
        assert!(!copy.exists());
        a.finish();
        e.set_project_dir(None);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_lock_tells_a_live_session_from_a_dead_one() {
        let sessions = temp("sessions");
        let project = Project::new("Untitled");
        let live = sessions.join("1-live");
        let dead = sessions.join("2-dead");
        let empty = sessions.join("3-empty");
        let broken = sessions.join("4-broken");
        for dir in [&live, &dead, &empty, &broken] {
            std::fs::create_dir_all(dir).unwrap();
        }
        lsr_format::save(&live, &project).unwrap();
        lsr_format::save(&dead, &Project::new("Lost work")).unwrap();
        // The newest, but it does not load: moved aside, the next offered.
        lsr_format::save(&broken, &project).unwrap();
        std::fs::write(broken.join(PROJECT_FILE), "not toml [[[").unwrap();
        let soon = SystemTime::now() + Duration::from_secs(60);
        File::options()
            .write(true)
            .open(broken.join(PROJECT_FILE))
            .unwrap()
            .set_modified(soon)
            .unwrap();
        // The live app holds its lock; the dead one's went with it.
        let held = try_lock(&live.join(LOCK)).unwrap().expect("not held yet");
        assert!(
            try_lock(&live.join(LOCK)).unwrap().is_none(),
            "held: a running app"
        );
        let (found, notes) = scan(&sessions, None);
        let (found, lock) = found.expect("the dead session");
        assert_eq!(found.source, Source::Session(dead.clone()));
        assert_eq!(found.project.name, "Lost work");
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(!broken.exists() && sessions.join(format!("4-broken{UNREADABLE}1")).exists());
        assert!(
            !empty.exists(),
            "a dead session that saved nothing is removed"
        );
        // While it is offered, another app does not take it; one moved
        // aside is never offered.
        assert!(scan(&sessions, None).0.is_none());
        drop(lock);
        // Its own folder is never offered to the running app.
        assert!(scan(&sessions, Some(&dead)).0.is_none());
        drop(held);
        assert_eq!(
            scan(&sessions, Some(&dead)).0.map(|(f, _)| f.source),
            Some(Source::Session(live))
        );
        std::fs::remove_dir_all(&sessions).ok();
    }

    #[test]
    fn an_untitled_session_autosaves_is_recovered_and_cleaned_up() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = temp("untitled");
        let sessions = root.join("sessions");
        let t0 = Instant::now();
        let mut state = ProjectState::untitled(e.network());
        let mut a = Autosave::start(Some(sessions.clone()), true, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        assert!(a.offer.is_none(), "nothing to recover yet");
        add_noise(&mut e, "sketch");
        assert!(a.tick(t0 + INTERVAL, &e, &mut state, |_| Vec::new()));
        settle(&mut a, &mut state);
        // The session's folder is locked while the app runs.
        let session = std::fs::read_dir(&sessions)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(try_lock(&session.join(LOCK)).unwrap().is_none());
        crash(a);
        // The next run, with the demo patch, finds it.
        e.load(Network::default()).unwrap();
        let mut state = ProjectState::untitled(e.network());
        let mut b = Autosave::start(Some(sessions.clone()), true, t0);
        b.track(&state, t0);
        settle(&mut b, &mut state);
        let found = b.offer.take().expect("the dead session is offered");
        assert_eq!(found.source, Source::Session(session.clone()));
        state
            .recover(&mut e, found.project.clone(), found.folder.as_deref())
            .unwrap();
        b.answered(found, Answer::Recovered, &state, t0);
        assert!(e.network().node_by_name("sketch").is_some());
        assert!(state.dirty(&e) && state.dir.is_none());
        settle(&mut b, &mut state);
        // It is this run's session now: locked, and the only one.
        assert!(try_lock(&session.join(LOCK)).unwrap().is_none());
        assert_eq!(std::fs::read_dir(&sessions).unwrap().count(), 1);
        // A clean quit removes it.
        b.finish();
        assert!(!session.exists());
        std::fs::remove_dir_all(&root).ok();
    }

    /// After Remove app data, untitled autosaves write nothing in the
    /// settings folder again this session.
    #[test]
    fn untitled_autosaves_stop_once_app_data_is_removed() {
        let _flag = python_flag();
        let Some(mut e) = engine() else { return };
        let root = temp("removed");
        let config = root.join("config");
        let sessions = config.join(SESSIONS);
        lsr_core::user_data::mark_removed(&config);
        let t0 = Instant::now();
        let mut state = ProjectState::untitled(e.network());
        let mut a = Autosave::start(Some(sessions.clone()), false, t0);
        a.track(&state, t0);
        settle(&mut a, &mut state);
        add_noise(&mut e, "sketch");
        a.tick(t0 + INTERVAL, &e, &mut state, |_| Vec::new());
        settle(&mut a, &mut state);
        let (msg, error) = state.message.clone().unwrap();
        assert!(error && msg.contains("removed this session"), "{msg}");
        assert!(!sessions.exists());
        a.finish();
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn ages_read_as_words() {
        assert_eq!(ago(0), "less than a minute ago");
        assert_eq!(ago(60), "1 minute ago");
        assert_eq!(ago(12 * 60 + 59), "12 minutes ago");
        assert_eq!(ago(3600), "1 hour ago");
        assert_eq!(ago(3 * 86_400 + 5), "3 days ago");
    }
}
