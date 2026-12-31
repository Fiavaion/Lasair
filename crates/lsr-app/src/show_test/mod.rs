//! The show test (M3 AC1, PRD A93, `docs/show-test.md`): plays a scripted
//! set on the app's own show and counts the frames it drops.
//!
//! `lasair-app <project> --show-test [script] [--minutes M] [--seconds S]
//! [--warmup S] [--out DIR]` opens the project as the app does, with its
//! output windows, and plays the script (`lsr_format::show_test`) from the
//! editor's side: launches as the Stage tab sends them, parameter moves
//! as edits, OSC as datagrams to the show's own input. The show times
//! every frame where it runs ([`log`]). A listener on this computer takes
//! the show's Art-Net as the test fixture ([`fixture`]). When the time is
//! up the run writes `<DIR>/show-test.md` and `<DIR>/frames.csv`
//! ([`report`]) and the app exits: 0 when no frame was dropped after the
//! warm-up and nothing else failed, 1 when the test failed, 2 when it
//! could not start.
//!
//! [`Run`] is the test itself, independent of windows and the command
//! line; [`ShowTest`] is the app's part around it.

pub mod fixture;
pub mod log;
pub mod perform;
pub mod report;

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lsr_core::graph::NodeId;
use lsr_format::Mappings;
use lsr_format::show_test::ShowTestDoc;
use lsr_format::timeline::TimelineDoc;
use lsr_stage::Stage;
use lsr_timeline::PlayState;

use crate::session::Session;
use crate::show::TransportCommand;
use fixture::Fixture;
use log::{FrameRow, SharedLog};
use perform::Performer;
use report::{Frames, Outcome, WindowOut};

/// The length of a run without `--minutes` or `--seconds`: the hour of
/// M3's acceptance criterion.
pub const DEFAULT_SECONDS: f64 = 3600.0;
/// Seconds at the start that are not judged: shaders compile, pools fill.
pub const DEFAULT_WARMUP: f64 = 10.0;
/// Rows of log kept per second of run: more than any display takes (the
/// room is address space until a row is written). A show that makes more
/// frames than this fails the test with the log full, not silently.
const ROWS_PER_SECOND: f64 = 1000.0;
/// How long the app may take to be ready for the script.
const READY: Duration = Duration::from_secs(30);
/// How long the output windows get to open before the run starts without
/// them (and fails for it).
const WINDOWS: Duration = Duration::from_secs(8);
/// Show frames before the run starts.
const FIRST_FRAMES: u64 = 30;
/// The show made no frame for this long: it is stuck.
const STALL: Duration = Duration::from_secs(30);

/// `--show-test` and its options.
#[derive(Debug, Clone, PartialEq)]
pub struct ShowTestArgs {
    /// The script; the project's `show-test.toml` when absent.
    pub script: Option<PathBuf>,
    pub seconds: f64,
    pub warmup: f64,
    /// Folder for `show-test.md` and `frames.csv`.
    pub out: PathBuf,
}

impl ShowTestArgs {
    /// Takes `--show-test [script]`, `--minutes M`, `--seconds S`,
    /// `--warmup S` and `--out DIR` out of `args`; `None` (and `args` as
    /// they were) without `--show-test`.
    pub fn take(args: &mut Vec<String>) -> Result<Option<Self>, String> {
        let Some(i) = args.iter().position(|a| a == "--show-test") else {
            return Ok(None);
        };
        args.remove(i);
        let script = (i < args.len() && !args[i].starts_with('-')).then(|| args.remove(i).into());
        let mut value = |name: &str| -> Result<Option<String>, String> {
            let Some(i) = args.iter().position(|a| a == name) else {
                return Ok(None);
            };
            args.remove(i);
            if i < args.len() && !args[i].starts_with("--") {
                Ok(Some(args.remove(i)))
            } else {
                Err(format!("{name} needs a value"))
            }
        };
        let mut seconds = |name: &str| -> Result<Option<f64>, String> {
            match value(name)? {
                None => Ok(None),
                Some(text) => text
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(Some)
                    .ok_or_else(|| format!("{name} needs a number of 0 or more")),
            }
        };
        let minutes = seconds("--minutes")?;
        let secs = seconds("--seconds")?;
        let warmup = seconds("--warmup")?.unwrap_or(DEFAULT_WARMUP);
        let out = value("--out")?.map_or_else(|| PathBuf::from("show-test"), PathBuf::from);
        let seconds = match (minutes, secs) {
            (None, None) => DEFAULT_SECONDS,
            (m, s) => m.unwrap_or(0.0) * 60.0 + s.unwrap_or(0.0),
        };
        if seconds <= warmup {
            return Err(format!(
                "the run ({seconds} s) must be longer than its warm-up ({warmup} s), or \
                 nothing is measured"
            ));
        }
        Ok(Some(Self {
            script,
            seconds,
            warmup,
            out,
        }))
    }
}

/// What a run does, independent of the command line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    pub seconds: f64,
    pub warmup: f64,
    /// The project's output windows are part of the run: every enabled
    /// Window node must have its window, and each must get pictures.
    pub windows: bool,
}

/// The output windows open now, with the pictures presented to each.
fn presents(e: &Session) -> Vec<(NodeId, u64)> {
    e.outputs_report()
        .windows
        .iter()
        .map(|w| (w.node, w.presents))
        .collect()
}

/// The project's enabled Window nodes.
fn windows_wanted(e: &Session) -> usize {
    let net = e.network();
    net.nodes()
        .filter(|n| n.type_id == "cmp.window")
        .filter(|n| {
            net.param_value(e.registry(), n.id, "enabled")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true)
        })
        .count()
}

/// One show test, from the script's first step to the outcome.
#[derive(Debug)]
pub struct Run {
    opts: Options,
    timeline: bool,
    performer: Performer,
    fixture: Option<Fixture>,
    /// The universes the script says must reach the fixture.
    dmx_wanted: Vec<u16>,
    log: SharedLog,
    started: Instant,
    started_utc: String,
    /// The warm-up is over: the fixture counts from there, and so do the
    /// windows' pictures and the timeline's playhead.
    warm: bool,
    presents: Vec<(NodeId, u64)>,
    playhead: f64,
    /// Rows of the log looked at for [`Self::progress`], and the frames
    /// dropped in them.
    seen: (usize, u64),
}

impl Run {
    /// Looks the script up in the project `e` has open (`maps` are its
    /// mappings, `timeline` its timeline) and starts the fixture's
    /// listener. Nothing plays yet.
    pub fn new(
        doc: &ShowTestDoc,
        opts: Options,
        e: &Session,
        maps: &Mappings,
        timeline: Option<&TimelineDoc>,
    ) -> Result<Self, String> {
        let mut performer = Performer::new(doc, e, maps, timeline)?;
        performer.reserve(opts.seconds);
        let fixture = match doc.dmx_port {
            None => None,
            Some(port) => Some(Fixture::start(port).map_err(|err| {
                format!("the test fixture cannot listen on UDP port {port}: {err}")
            })?),
        };
        Ok(Self {
            opts,
            timeline: doc.timeline,
            performer,
            fixture,
            dmx_wanted: doc.dmx_universes.clone(),
            // Made again at the start, timed from there.
            log: SharedLog::with_room(0),
            started: Instant::now(),
            started_utc: String::new(),
            warm: false,
            presents: Vec::new(),
            playhead: 0.0,
            seen: (0, 0),
        })
    }

    /// Whether the show is ready for the script.
    pub fn ready(&mut self, e: &mut Session) -> Result<bool, String> {
        self.performer.ready(e)
    }

    /// The run begins now: the show logs its frames, and the timeline
    /// plays from its start if the script says so.
    pub fn start(&mut self, e: &mut Session) {
        let rows = ((self.opts.seconds + 5.0) * ROWS_PER_SECOND) as usize;
        self.log = SharedLog::with_room(rows);
        e.frame_log(Some(self.log.clone()));
        if self.timeline {
            e.transport(TransportCommand::Seek(0.0));
            if e.timeline_report().transport.state() != PlayState::Playing {
                e.transport(TransportCommand::Toggle);
            }
        }
        self.started = Instant::now();
        self.started_utc = report::utc(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        );
    }

    /// Seconds since the start.
    pub fn elapsed(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// The editor's frame: plays what the script has due. True when the
    /// run is over.
    pub fn tick(&mut self, e: &mut Session) -> bool {
        let t = self.elapsed();
        if !self.warm && t >= self.opts.warmup {
            self.warm = true;
            if let Some(f) = &self.fixture {
                f.reset();
            }
            self.presents = presents(e);
            self.playhead = e.timeline_report().transport.time();
        }
        if t >= self.opts.seconds {
            return true;
        }
        self.performer.tick(t, e);
        false
    }

    /// Show frames so far and frames dropped after the warm-up so far.
    pub fn progress(&mut self) -> (usize, u64) {
        let log = self.log.lock();
        let rows = log.rows();
        for r in &rows[self.seen.0..] {
            if r.at >= self.opts.warmup {
                self.seen.1 += log::dropped(r.gap_ms);
            }
        }
        self.seen.0 = rows.len();
        self.seen
    }

    /// Ends the run: the outcome and the frame log. `project`, `platform`
    /// and `gpu` are for the report's head.
    pub fn finish(
        self,
        e: &mut Session,
        project: &str,
        platform: &str,
        gpu: &str,
    ) -> (Outcome, Vec<FrameRow>) {
        let ran_s = self.elapsed();
        e.frame_log(None);
        // The end of the run on the log's own clock: the show's last gap
        // is open until here.
        let (rows, missed, end) = {
            let mut log = self.log.lock();
            let (missed, end) = (log.missed(), log.now());
            (log.take_rows(), missed, end)
        };
        let performer = &self.performer;
        // What the script did must have arrived: a test that plays to a
        // show that does not listen proves nothing.
        let mut problems = performer.problems().to_vec();
        let written = e.control_written();
        for address in performer.unheard(&written) {
            problems.push(format!(
                "OSC sent to `{address}` moved no parameter (is the mapping's node still there?)"
            ));
        }
        for control in performer.unheard_midi(&written) {
            problems.push(format!(
                "MIDI sent as {control} on `{}` moved no parameter (did the show open the \
                 port? is the mapping's node still there?)",
                performer.midi_port().unwrap_or_default()
            ));
        }
        if performer.used_the_stage() && e.stage_report().launched.is_empty() {
            problems.push("no launch of the script reached the Stage".to_owned());
        }
        let frames = Frames::count(&rows, missed, self.opts.warmup, end, |t| {
            performer
                .before(t)
                .map(|(step, ago)| (step.to_owned(), ago))
        });
        let net = e.network();
        let stage = Stage::read(net, e.registry());
        let deck = stage
            .deck()
            .map(|d| (d.layers.len(), d.layers.iter().map(|l| l.clips.len()).sum()));
        let name = |id: NodeId| {
            net.node(id)
                .map_or_else(|| id.to_string(), |n| n.name.clone())
        };
        let windows = e
            .outputs_report()
            .windows
            .iter()
            .map(|w| {
                let before = self
                    .presents
                    .iter()
                    .find(|(n, _)| *n == w.node)
                    .map_or(0, |(_, p)| *p);
                WindowOut {
                    name: name(w.node),
                    size: w.size,
                    presents: w.presents.saturating_sub(before),
                }
            })
            .collect();
        let transport = &e.timeline_report().transport;
        let played = transport.state() == PlayState::Playing && transport.time() != self.playhead;
        let config = e.config();
        let outcome = Outcome {
            project: project.to_owned(),
            platform: platform.to_owned(),
            gpu: gpu.to_owned(),
            started: self.started_utc.clone(),
            resolution: [config.width, config.height],
            deck,
            ran_s,
            warmup_s: self.opts.warmup,
            frames,
            steps: performer.done().to_vec(),
            passes: performer.passes(),
            late_ms: performer.late_ms(),
            problems,
            timeline: self.timeline.then_some(played),
            windows_wanted: self.opts.windows.then(|| windows_wanted(e)),
            windows,
            dmx: self.fixture.as_ref().map(|f| (f.port(), f.universes())),
            dmx_wanted: self.dmx_wanted.clone(),
            errors: net
                .nodes()
                .filter_map(|n| e.error(n.id).map(|err| format!("{}: {err}", n.name)))
                .collect(),
            show_stopped: e.show_stopped(),
        };
        (outcome, rows)
    }
}

/// The app's part of a show test.
#[derive(Debug)]
pub struct ShowTest {
    args: ShowTestArgs,
    state: State,
    /// When the app started waiting to be ready.
    since: Instant,
    /// The show's frame count when it last moved.
    moved: (u64, Instant),
    /// When progress was last printed (seconds into the run).
    told: f64,
}

#[derive(Debug)]
enum State {
    /// The project is open; the show and its windows are starting.
    Waiting(Option<Box<Run>>),
    Running(Box<Run>),
    Done,
}

/// The test could not run.
fn stop(msg: &str) -> ! {
    eprintln!("show-test: error: {msg}");
    std::process::exit(2);
}

impl ShowTest {
    pub fn new(args: ShowTestArgs) -> Self {
        Self {
            args,
            state: State::Waiting(None),
            since: Instant::now(),
            moved: (0, Instant::now()),
            told: 0.0,
        }
    }

    /// Whether the test ran to its end (and passed: a failed test ends
    /// the app where it fails).
    pub fn done(&self) -> bool {
        matches!(self.state, State::Done)
    }

    /// Once per app frame. `project` is the open project's folder name,
    /// `dir` its folder, `maps` its mappings and `timeline` its timeline;
    /// `gpu` names the adapter.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        ctx: &egui::Context,
        e: Option<&mut Session>,
        project: &str,
        dir: Option<&std::path::Path>,
        maps: &Mappings,
        timeline: Option<&TimelineDoc>,
        gpu: &str,
    ) {
        // The editor keeps drawing, as it does with an operator at it.
        ctx.request_repaint();
        let Some(e) = e else {
            stop("the app has no GPU engine");
        };
        if e.show_stopped() {
            eprintln!("show-test: FAILED: the show's thread ended");
            std::process::exit(1);
        }
        if e.frame() != self.moved.0 {
            self.moved = (e.frame(), Instant::now());
        } else if self.moved.1.elapsed() > STALL {
            eprintln!("show-test: FAILED: the show made no frame for {STALL:?}");
            std::process::exit(1);
        }
        match std::mem::replace(&mut self.state, State::Done) {
            State::Waiting(None) => {
                let Some(dir) = dir else {
                    stop("give the project folder before --show-test");
                };
                let path = self
                    .args
                    .script
                    .clone()
                    .unwrap_or_else(|| dir.join(lsr_format::show_test::FILE));
                let doc = lsr_format::show_test::load_show_test(&path).unwrap_or_else(|err| {
                    stop(&err.to_string());
                });
                let opts = Options {
                    seconds: self.args.seconds,
                    warmup: self.args.warmup,
                    windows: true,
                };
                let run = Run::new(&doc, opts, e, maps, timeline).unwrap_or_else(|err| {
                    stop(&format!("{}: {err}", path.display()));
                });
                self.since = Instant::now();
                self.state = State::Waiting(Some(Box::new(run)));
            }
            State::Waiting(Some(mut run)) => {
                let waited = self.since.elapsed();
                let ready = run.ready(e).unwrap_or_else(|err| stop(&err));
                let windows = e.outputs_report().windows.len() >= windows_wanted(e);
                let settled = e.frame() >= FIRST_FRAMES && !e.waiting();
                if settled && ready && (windows || waited > WINDOWS) {
                    run.start(e);
                    eprintln!(
                        "show-test: {project} for {} (warm-up {}), report in {}",
                        report::hms(self.args.seconds),
                        report::hms(self.args.warmup),
                        self.args.out.display()
                    );
                    self.state = State::Running(run);
                } else if waited > READY {
                    stop(&format!(
                        "the show was not ready after {READY:?} (frames {}, waiting for {}, \
                         commands {})",
                        e.frame(),
                        run.performer.waiting_for(e),
                        if e.waiting() { "waiting" } else { "done" }
                    ));
                } else {
                    self.state = State::Waiting(Some(run));
                }
            }
            State::Running(mut run) => {
                if !run.tick(e) {
                    let t = run.elapsed();
                    if t - self.told >= 60.0 {
                        self.told = t;
                        let (frames, dropped) = run.progress();
                        eprintln!(
                            "show-test: {} of {}, {frames} frames, {dropped} dropped",
                            report::hms(t),
                            report::hms(self.args.seconds)
                        );
                    }
                    self.state = State::Running(run);
                    return;
                }
                let platform = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
                let (outcome, rows) = run.finish(e, project, &platform, gpu);
                let out = &self.args.out;
                let written = std::fs::create_dir_all(out)
                    .and_then(|()| std::fs::write(out.join("show-test.md"), outcome.markdown()))
                    .and_then(|()| {
                        report::write_csv(&out.join("frames.csv"), &rows, self.args.warmup)
                    });
                if let Err(err) = written {
                    stop(&format!("writing the report to {}: {err}", out.display()));
                }
                let failures = outcome.failures();
                println!(
                    "show-test {}: {} frames dropped in {} measured ({:.1} a second), worst \
                     gap {:.1} ms; {}",
                    if failures.is_empty() { "pass" } else { "FAIL" },
                    outcome.frames.dropped,
                    outcome.frames.measured,
                    outcome.frames.measured as f64 / (outcome.ran_s - outcome.warmup_s).max(1e-9),
                    outcome.frames.gap.worst,
                    out.join("show-test.md").display()
                );
                if !failures.is_empty() {
                    for f in &failures {
                        eprintln!("show-test: FAILED: {f}");
                    }
                    std::process::exit(1);
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            State::Done => {}
        }
    }
}

#[cfg(test)]
mod tests;
