//! What a show test found: the verdict, the report (`show-test.md`) and
//! the frame-time log (`frames.csv`).

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

use super::fixture::Universe;
use super::log::{FrameRow, Parts, dropped};

/// Dropped frames listed one by one in the report (all are counted, and
/// all are in `frames.csv`).
pub const MAX_DROPS: usize = 50;
/// A universe is sent again every second even when nothing changes: a
/// longer silence than this is a show that stopped sending.
pub const DMX_GAP_S: f64 = 2.5;
/// An output window should get a picture for nearly every show frame.
const PRESENT_SHARE: f64 = 0.9;
/// A step carried out later than this was not played as written: the
/// editor's frames, which send the steps, stopped coming (a hidden or
/// covered main window is slowed down by the system).
pub const LATE_MS: f64 = 500.0;

/// Mean, median, 99th percentile and worst of a column, in milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Spread {
    pub mean: f64,
    pub median: f64,
    pub p99: f64,
    pub worst: f64,
    /// Seconds into the run of the worst.
    pub worst_at: f64,
}

impl Spread {
    fn of(values: impl Iterator<Item = (f64, f32)>) -> Self {
        let mut worst = (0.0f64, 0.0f32);
        let mut all: Vec<f32> = values
            .inspect(|v| {
                if v.1 > worst.1 {
                    worst = *v;
                }
            })
            .map(|v| v.1)
            .collect();
        if all.is_empty() {
            return Self::default();
        }
        all.sort_by(f32::total_cmp);
        let at = |p: f64| {
            let rank = ((p * all.len() as f64).ceil() as usize).clamp(1, all.len());
            f64::from(all[rank - 1])
        };
        Self {
            mean: all.iter().map(|v| f64::from(*v)).sum::<f64>() / all.len() as f64,
            median: at(0.5),
            p99: at(0.99),
            worst: f64::from(worst.1),
            worst_at: worst.0,
        }
    }
}

/// The frame a gap began with: the one whose time, with the pause after
/// it, the gap is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slow {
    /// The whole frame, in milliseconds.
    pub frame_ms: f32,
    pub parts: Parts,
}

/// A gap in which frames were dropped.
#[derive(Debug, Clone, PartialEq)]
pub struct Drop {
    /// When the gap ended: the start of the frame that came late.
    pub at: f64,
    pub gap_ms: f32,
    /// The frame the gap began with (none for a log's first row).
    pub slow: Option<Slow>,
    pub frames: u64,
    /// The script step carried out last before it, and how many seconds
    /// before.
    pub after: Option<(String, f64)>,
}

/// The frame log, counted.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frames {
    /// All the frames of the run, and those after the warm-up.
    pub frames: u64,
    pub measured: u64,
    /// Frames the log had no room for.
    pub missed: u64,
    pub gap: Spread,
    pub cook: Spread,
    pub dropped: u64,
    /// Frames that came late: after a gap of more than one and a half
    /// times the median gap, or one that dropped frames.
    pub late: u64,
    /// Gaps with dropped frames.
    pub gaps: u64,
    /// The first [`MAX_DROPS`] of them.
    pub drops: Vec<Drop>,
}

impl Frames {
    /// Counts `rows`; those before `warmup` seconds are not judged. The
    /// run ended at `end` seconds: the time since the last frame started
    /// is a gap too, or a show that stopped making frames near the end
    /// would not be seen. `after` names the script step before a time.
    pub fn count(
        rows: &[FrameRow],
        missed: u64,
        warmup: f64,
        end: f64,
        after: impl Fn(f64) -> Option<(String, f64)>,
    ) -> Self {
        let measured = || rows.iter().filter(|r| r.at >= warmup);
        let mut out = Self {
            frames: rows.len() as u64 + missed,
            measured: measured().count() as u64,
            missed,
            gap: Spread::of(measured().map(|r| (r.at, r.gap_ms))),
            cook: Spread::of(measured().map(|r| (r.at, r.parts.cook_ms))),
            ..Self::default()
        };
        // The last gap is still open when the run ends: a row for it.
        let open = rows
            .last()
            .filter(|_| out.measured > 0)
            .map(|last| FrameRow {
                at: end,
                gap_ms: ((end - last.at) * 1e3) as f32,
                parts: Parts::default(),
                frame_ms: 0.0,
            });
        let late_over = out.gap.median * 1.5;
        // Each row with the one before it: the frame its gap began with.
        let before = std::iter::once(None).chain(rows.iter().map(Some));
        let judged = rows.iter().chain(&open).zip(before);
        for (r, slow) in judged.filter(|(r, _)| r.at >= warmup) {
            let n = dropped(r.gap_ms);
            if n > 0 || f64::from(r.gap_ms) > late_over {
                out.late += 1;
            }
            if n == 0 {
                continue;
            }
            out.dropped += n;
            out.gaps += 1;
            if f64::from(r.gap_ms) > out.gap.worst {
                out.gap.worst = f64::from(r.gap_ms);
                out.gap.worst_at = r.at;
            }
            if out.drops.len() < MAX_DROPS {
                out.drops.push(Drop {
                    at: r.at,
                    gap_ms: r.gap_ms,
                    slow: slow.map(|s| Slow {
                        frame_ms: s.frame_ms,
                        parts: s.parts,
                    }),
                    frames: n,
                    after: after(r.at),
                });
            }
        }
        out
    }
}

/// An output window at the end of the run.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowOut {
    pub name: String,
    pub size: (u32, u32),
    /// Pictures presented to it after the warm-up.
    pub presents: u64,
}

/// Everything a show test found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    pub project: String,
    pub platform: String,
    pub gpu: String,
    /// `YYYY-MM-DD HH:MM UTC`.
    pub started: String,
    pub resolution: [u32; 2],
    /// The Stage deck's layers and clips.
    pub deck: Option<(usize, usize)>,
    pub ran_s: f64,
    pub warmup_s: f64,
    pub frames: Frames,
    /// Script steps carried out, by kind.
    pub steps: Vec<(&'static str, u64)>,
    pub passes: u64,
    /// The longest a step waited for the editor's frame.
    pub late_ms: f64,
    /// What the script could not do.
    pub problems: Vec<String>,
    /// The timeline's playhead moved (when the script plays it).
    pub timeline: Option<bool>,
    /// Enabled Window nodes of the project (`None`: windows are not part
    /// of this run) and the windows that were open.
    pub windows_wanted: Option<usize>,
    pub windows: Vec<WindowOut>,
    /// The fixture's port and the universes it received.
    pub dmx: Option<(u16, Vec<(u16, Universe)>)>,
    /// The universes the script says must arrive.
    pub dmx_wanted: Vec<u16>,
    /// Nodes with an error when the run ended.
    pub errors: Vec<String>,
    pub show_stopped: bool,
}

impl Outcome {
    /// Why the test failed; empty when it passed.
    pub fn failures(&self) -> Vec<String> {
        let mut f = Vec::new();
        if self.show_stopped {
            f.push("the show's thread ended".to_owned());
        }
        let frames = &self.frames;
        if frames.measured == 0 {
            f.push("no frame was measured after the warm-up".to_owned());
        }
        if frames.dropped > 0 {
            f.push(format!(
                "{} frames dropped in {} gaps (the worst gap {:.1} ms at {})",
                frames.dropped,
                frames.gaps,
                frames.gap.worst,
                hms(frames.gap.worst_at)
            ));
        }
        if frames.missed > 0 {
            f.push(format!(
                "the frame log had no room for {} frames",
                frames.missed
            ));
        }
        if !self.errors.is_empty() {
            f.push(format!("{} nodes had errors at the end", self.errors.len()));
        }
        if let Some(first) = self.problems.first() {
            f.push(format!("the script could not do everything: {first}"));
        }
        if self.late_ms > LATE_MS {
            f.push(format!(
                "a script step was carried out {:.0} ms late: the script was not played as \
                 written (was the main window hidden?)",
                self.late_ms
            ));
        }
        if self.timeline == Some(false) {
            f.push("the timeline did not play".to_owned());
        }
        if let Some(wanted) = self.windows_wanted {
            if self.windows.len() < wanted {
                f.push(format!(
                    "{} of the project's {wanted} output windows were open",
                    self.windows.len()
                ));
            }
            for w in self.windows.iter().filter(|w| w.presents == 0) {
                f.push(format!("output window `{}` got no picture", w.name));
            }
        }
        if let Some((port, universes)) = &self.dmx {
            if universes.is_empty() {
                f.push(format!("no DMX reached the fixture on port {port}"));
            }
            for u in &self.dmx_wanted {
                if !universes.is_empty() && !universes.iter().any(|(seen, _)| seen == u) {
                    f.push(format!("universe {u}: no DMX reached the fixture"));
                }
            }
            for (u, seen) in universes {
                if seen.longest_gap_s > DMX_GAP_S {
                    f.push(format!(
                        "universe {u}: no DMX for {:.1} s",
                        seen.longest_gap_s
                    ));
                }
            }
        }
        f
    }

    #[cfg(test)]
    pub fn passed(&self) -> bool {
        self.failures().is_empty()
    }

    /// Things worth knowing that do not fail the test.
    pub fn notes(&self) -> Vec<String> {
        let mut n = Vec::new();
        let frames = self.frames.measured;
        for w in &self.windows {
            if w.presents > 0 && (w.presents as f64) < frames as f64 * PRESENT_SHARE {
                n.push(format!(
                    "Output window `{}` got {} pictures for {frames} show frames (a covered \
                     or hidden window is not presented to).",
                    w.name, w.presents
                ));
            }
        }
        for (u, seen) in self.dmx.iter().flat_map(|d| &d.1) {
            if seen.lost > 0 {
                n.push(format!(
                    "Universe {u}: {} packets the show sent did not arrive.",
                    seen.lost
                ));
            }
            if seen.changes == 0 {
                n.push(format!("Universe {u} never changed."));
            }
        }
        if self.late_ms > 100.0 && self.late_ms <= LATE_MS {
            n.push(format!(
                "A script step waited {:.0} ms for the editor's frame.",
                self.late_ms
            ));
        }
        n
    }

    /// The report (`show-test.md`).
    pub fn markdown(&self) -> String {
        let verdict = |ok: bool| if ok { "pass" } else { "FAIL" };
        let failures = self.failures();
        let fr = &self.frames;
        let mut s = String::new();
        let _ = writeln!(s, "# Show test: {}\n", self.project);
        let _ = writeln!(
            s,
            "**{}** (no frame dropped after the warm-up, against 60 frames a second)\n",
            verdict(failures.is_empty())
        );
        for f in &failures {
            let _ = writeln!(s, "- {f}");
        }
        if !failures.is_empty() {
            s.push('\n');
        }
        let _ = writeln!(s, "| | |\n|---|---|");
        let _ = writeln!(s, "| Started | {} |", self.started);
        let _ = writeln!(
            s,
            "| Ran | {} (warm-up {}) |",
            hms(self.ran_s),
            hms(self.warmup_s)
        );
        let _ = writeln!(s, "| Platform | {} |", self.platform);
        let _ = writeln!(s, "| GPU | {} |", self.gpu);
        let _ = writeln!(
            s,
            "| Resolution | {} x {} |",
            self.resolution[0], self.resolution[1]
        );
        if let Some((layers, clips)) = self.deck {
            let _ = writeln!(s, "| Stage deck | {layers} layers, {clips} clips |");
        }
        let _ = writeln!(
            s,
            "| Show frames | {} ({} after the warm-up) |",
            fr.frames, fr.measured
        );
        let measured_s = (self.ran_s - self.warmup_s).max(0.0);
        if measured_s > 0.0 && fr.measured > 0 {
            let _ = writeln!(
                s,
                "| Frames a second | {:.1} |",
                fr.measured as f64 / measured_s
            );
        }
        let _ = writeln!(
            s,
            "| **Frames dropped** | **{}** ({}) |",
            fr.dropped,
            verdict(fr.dropped == 0 && fr.measured > 0)
        );

        let _ = writeln!(s, "\n## Frame times after the warm-up\n");
        let _ = writeln!(
            s,
            "The gap is the time from one show frame's start to the next: what the audience \
             sees between two pictures. A gap over 25 ms (one and a half frames at 60 a \
             second) drops frames: each 1/60 s it skipped counts one. The cook is the \
             engine's part of a frame.\n"
        );
        let _ = writeln!(s, "| ms | Gap | Cook |\n|---|---:|---:|");
        let _ = writeln!(s, "| Mean | {:.2} | {:.2} |", fr.gap.mean, fr.cook.mean);
        let _ = writeln!(
            s,
            "| Median | {:.2} | {:.2} |",
            fr.gap.median, fr.cook.median
        );
        let _ = writeln!(
            s,
            "| 99th percentile | {:.2} | {:.2} |",
            fr.gap.p99, fr.cook.p99
        );
        let _ = writeln!(
            s,
            "| Worst | {:.2} at {} | {:.2} at {} |",
            fr.gap.worst,
            hms(fr.gap.worst_at),
            fr.cook.worst,
            hms(fr.cook.worst_at)
        );
        let _ = writeln!(
            s,
            "\nFrames that came late (after a gap of more than one and a half times the \
             median): {}. Those that dropped frames are among them.",
            fr.late
        );
        if !fr.drops.is_empty() {
            let _ = writeln!(s, "\n## Dropped frames\n");
            let _ = writeln!(
                s,
                "A gap is the frame it began with and the pause after it. The columns from \
                 \"Frame\" to \"Rest\" are that frame, in milliseconds: all of it, then its \
                 parts. \"Before\" is what comes before the cook (commands, controls, the \
                 timeline, the Stage). The \
                 two waits are for a picture to draw into, for the first output window and \
                 for the others; in step with a display, that wait lasts until the display \
                 has taken the picture before, and for a new or resized window it has the \
                 time to make its surface fit. \"Draw\" is the \
                 windows' pictures (their commands and the submit), \"Hand-over\" is giving \
                 them to the windows. \"Editor\" is waiting for the editor's window: for \
                 the turn on the GPU, which the two share, or while a window's picture gets \
                 a new size. \"Rest\" is the report, \
                 the editor's pictures and the recording. \"Pause\" is the time from that \
                 frame's end to the next one's start.\n"
            );
            let _ = writeln!(
                s,
                "| At | Gap ms | Frames | Frame | Before | Cook | Wait, first | Wait, others | \
                 Draw | Hand-over | Editor | Rest | Pause | Last script step before |\n\
                 |---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|"
            );
            for d in &fr.drops {
                let after = d.after.as_ref().map_or_else(
                    || "none".to_owned(),
                    |(step, ago)| format!("`{step}`, {ago:.2} s before"),
                );
                let slow = d.slow.map_or_else(
                    || "| | | | | | | | | ".to_owned(),
                    |Slow { frame_ms, parts }| {
                        format!(
                            "{:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} \
                             | {:.1}",
                            frame_ms,
                            parts.before_ms,
                            parts.cook_ms,
                            parts.acquire_first_ms,
                            parts.acquire_rest_ms,
                            parts.draw_ms,
                            parts.present_ms,
                            parts.turn_ms,
                            parts.rest_ms(frame_ms),
                            (d.gap_ms - frame_ms).max(0.0)
                        )
                    },
                );
                let _ = writeln!(
                    s,
                    "| {} ({:.2} s) | {:.1} | {} | {slow} | {after} |",
                    hms(d.at),
                    d.at,
                    d.gap_ms,
                    d.frames
                );
            }
            if (fr.drops.len() as u64) < fr.gaps {
                let _ = writeln!(
                    s,
                    "\nThe first {MAX_DROPS} gaps are listed; frames.csv has them all."
                );
            }
        }

        let _ = writeln!(s, "\n## The script\n");
        if self.steps.is_empty() {
            let _ = writeln!(s, "The script has no steps: the set played as saved.");
        } else {
            let done: Vec<String> = self
                .steps
                .iter()
                .map(|(kind, n)| format!("{n} `{kind}`"))
                .collect();
            let _ = writeln!(
                s,
                "Steps carried out: {}. Passes of the script begun: {}. The longest a step \
                 waited for the editor's frame: {:.0} ms.",
                done.join(", "),
                self.passes,
                self.late_ms
            );
        }
        match self.timeline {
            Some(true) => {
                let _ = writeln!(s, "\nThe timeline played.");
            }
            Some(false) => {
                let _ = writeln!(s, "\nThe timeline did **not** play.");
            }
            None => {}
        }
        for p in &self.problems {
            let _ = writeln!(s, "- Problem: {p}");
        }

        if let Some(wanted) = self.windows_wanted {
            let _ = writeln!(s, "\n## Output windows\n");
            let _ = writeln!(
                s,
                "{} open of {wanted} enabled Window nodes.\n",
                self.windows.len()
            );
            if !self.windows.is_empty() {
                let _ = writeln!(
                    s,
                    "| Window | Size | Pictures after the warm-up |\n|---|---|---:|"
                );
                for w in &self.windows {
                    let _ = writeln!(
                        s,
                        "| {} | {} x {} | {} |",
                        w.name, w.size.0, w.size.1, w.presents
                    );
                }
            }
        }

        if let Some((port, universes)) = &self.dmx {
            let _ = writeln!(s, "\n## DMX at the test fixture\n");
            let _ = writeln!(
                s,
                "Art-Net received on UDP port {port} of this computer after the warm-up.\n"
            );
            if !universes.is_empty() {
                let _ = writeln!(
                    s,
                    "| Universe | Packets | Changed | Not arrived | Longest silence s | Slots (lit at the end) |\n|---|---:|---:|---:|---:|---|"
                );
                for (u, seen) in universes {
                    let _ = writeln!(
                        s,
                        "| {u} | {} | {} | {} | {:.2} | {} ({}) |",
                        seen.packets,
                        seen.changes,
                        seen.lost,
                        seen.longest_gap_s,
                        seen.slots,
                        seen.lit
                    );
                }
            }
        }

        if !self.errors.is_empty() {
            let _ = writeln!(s, "\n## Node errors at the end\n");
            for e in &self.errors {
                let _ = writeln!(s, "- {e}");
            }
        }
        let notes = self.notes();
        if !notes.is_empty() {
            let _ = writeln!(s, "\n## Notes\n");
            for n in &notes {
                let _ = writeln!(s, "- {n}");
            }
        }
        let _ = writeln!(
            s,
            "\nEvery frame is in frames.csv: when it started, the gap before it, where its \
             time went, and the frames dropped."
        );
        s
    }
}

/// The header of `frames.csv`.
pub const CSV_HEADER: &str = "t_s,phase,gap_ms,before_ms,cook_ms,acquire_first_ms,\
                              acquire_rest_ms,draw_ms,present_ms,turn_ms,frame_ms,dropped";

/// Writes the frame log to `path`, one row per frame.
pub fn write_csv(path: &Path, rows: &[FrameRow], warmup: f64) -> std::io::Result<()> {
    let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
    writeln!(file, "{CSV_HEADER}")?;
    for r in rows {
        let measured = r.at >= warmup;
        writeln!(
            file,
            "{:.4},{},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{}",
            r.at,
            if measured { "measured" } else { "warmup" },
            r.gap_ms,
            r.parts.before_ms,
            r.parts.cook_ms,
            r.parts.acquire_first_ms,
            r.parts.acquire_rest_ms,
            r.parts.draw_ms,
            r.parts.present_ms,
            r.parts.turn_ms,
            r.frame_ms,
            if measured { dropped(r.gap_ms) } else { 0 }
        )?;
    }
    file.flush()
}

/// `h:mm:ss`.
pub fn hms(s: f64) -> String {
    let s = s.max(0.0).round() as u64;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// `YYYY-MM-DD HH:MM UTC` from seconds since the Unix epoch.
pub fn utc(secs: u64) -> String {
    // Civil from days (H. Hinnant), for days since 1970-01-01.
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let t = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        t / 3600,
        t / 60 % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(at: f64, gap_ms: f32, cook_ms: f32) -> FrameRow {
        FrameRow {
            at,
            gap_ms,
            parts: Parts {
                cook_ms,
                ..Parts::default()
            },
            frame_ms: gap_ms,
        }
    }

    /// A run that passes in every respect.
    fn good() -> Outcome {
        let rows: Vec<FrameRow> = (0..600)
            .map(|i| row(f64::from(i) / 60.0, 16.7, 3.0))
            .collect();
        Outcome {
            project: "test-set".into(),
            ran_s: 10.0,
            warmup_s: 2.0,
            frames: Frames::count(&rows, 0, 2.0, 10.0, |_| None),
            steps: vec![("column", 4)],
            passes: 1,
            timeline: Some(true),
            windows_wanted: Some(1),
            windows: vec![WindowOut {
                name: "left".into(),
                size: (640, 360),
                presents: 480,
            }],
            dmx: Some((
                16454,
                vec![(
                    1,
                    Universe {
                        packets: 300,
                        changes: 290,
                        lost: 0,
                        longest_gap_s: 0.05,
                        slots: 220,
                        lit: 100,
                    },
                )],
            )),
            ..Outcome::default()
        }
    }

    #[test]
    fn frames_before_the_warm_up_are_not_judged() {
        let rows = [
            row(0.0, 0.0, 1.0),
            row(0.5, 500.0, 400.0),
            row(1.0, 16.0, 2.0),
            row(1.05, 50.0, 30.0),
            row(1.07, 17.0, 4.0),
        ];
        let f = Frames::count(&rows, 0, 1.0, 1.08, |t| Some(("column 2".into(), t - 0.9)));
        assert_eq!((f.frames, f.measured), (5, 3));
        // The half second in the warm-up is not a drop; the 50 ms is two.
        assert_eq!(f.dropped, 2);
        assert_eq!(f.drops.len(), 1);
        let d = &f.drops[0];
        assert_eq!((d.at, d.gap_ms, d.frames), (1.05, 50.0, 2));
        // The gap began with the frame before: its time is what is shown.
        let slow = d.slow.unwrap();
        assert_eq!((slow.frame_ms, slow.parts.cook_ms), (16.0, 2.0));
        // Late: over one and a half times the median gap of 17 ms.
        assert_eq!(f.late, 1);
        let (step, ago) = d.after.as_ref().unwrap();
        assert_eq!(step, "column 2");
        assert!((ago - 0.15).abs() < 1e-9);
        assert_eq!((f.gap.worst, f.gap.worst_at), (50.0, 1.05));
        assert_eq!(f.gap.median, 17.0);
        assert_eq!(f.cook.worst, 30.0);
    }

    #[test]
    fn a_good_run_passes_and_each_fault_fails_it() {
        let ok = good();
        assert_eq!(ok.failures(), Vec::<String>::new());
        assert!(ok.passed() && ok.notes().is_empty());
        assert!(ok.markdown().contains("**pass**"));

        let failing = |change: &dyn Fn(&mut Outcome)| {
            let mut o = good();
            change(&mut o);
            assert!(!o.passed());
            assert!(o.markdown().contains("**FAIL**"));
            o.failures().join("; ")
        };
        assert!(failing(&|o| o.show_stopped = true).contains("thread ended"));
        assert!(
            failing(&|o| o.frames = Frames::default()).contains("no frame was measured"),
            "a run inside its warm-up is not a pass"
        );
        let dropped = failing(&|o| {
            let rows = [row(3.0, 16.7, 3.0), row(3.1, 100.0, 80.0)];
            o.frames = Frames::count(&rows, 0, 2.0, 3.11, |_| None);
        });
        assert!(dropped.contains("5 frames dropped in 1 gaps"), "{dropped}");
        assert!(failing(&|o| o.frames.missed = 3).contains("no room for 3"));
        assert!(failing(&|o| o.errors.push("noise1: bad".into())).contains("1 nodes had errors"));
        assert!(failing(&|o| o.problems.push("set x: refused".into())).contains("set x: refused"));
        assert!(failing(&|o| o.timeline = Some(false)).contains("timeline did not play"));
        assert!(failing(&|o| o.windows_wanted = Some(2)).contains("1 of the project's 2"));
        assert!(failing(&|o| o.windows[0].presents = 0).contains("`left` got no picture"));
        assert!(
            failing(&|o| o.dmx.as_mut().unwrap().1.clear()).contains("no DMX reached the fixture")
        );
        assert!(
            failing(&|o| o.dmx.as_mut().unwrap().1[0].1.longest_gap_s = 3.0)
                .contains("universe 1: no DMX for 3.0 s")
        );
        assert!(
            failing(&|o| o.dmx_wanted = vec![1, 2]).contains("universe 2: no DMX reached"),
            "a universe the script names must arrive"
        );
        assert!(failing(&|o| o.late_ms = 800.0).contains("800 ms late"));
    }

    /// A show that stops making frames near the end of the run has no
    /// later frame to show the gap: the time to the end counts.
    #[test]
    fn a_show_that_stops_before_the_end_drops_frames() {
        let rows: Vec<FrameRow> = (0..300)
            .map(|i| row(f64::from(i) / 60.0, 16.7, 3.0))
            .collect();
        // The last frame started at 4.98 s; the run ended at 5.0 s.
        let ok = Frames::count(&rows, 0, 1.0, 5.0, |_| None);
        assert_eq!((ok.dropped, ok.gaps), (0, 0));
        // The same frames, and then nothing for two seconds.
        let frozen = Frames::count(&rows, 0, 1.0, 7.0, |_| Some(("column 1".into(), 0.5)));
        assert_eq!(frozen.gaps, 1);
        assert_eq!(frozen.dropped, 120, "{frozen:?}");
        let d = &frozen.drops[0];
        assert_eq!(d.at, 7.0);
        assert_eq!(d.slow.map(|s| s.parts.cook_ms), Some(3.0));
        assert!((d.gap_ms - 2016.7).abs() < 0.1, "{}", d.gap_ms);
        assert!((frozen.gap.worst - 2016.7).abs() < 0.1);
        assert_eq!(frozen.gap.worst_at, 7.0);
        // Nothing was measured: nothing is made up.
        let short = Frames::count(&rows, 0, 6.0, 7.0, |_| None);
        assert_eq!((short.measured, short.dropped), (0, 0));
    }

    #[test]
    fn notes_do_not_fail_a_run() {
        let mut o = good();
        o.windows[0].presents = 100;
        o.dmx.as_mut().unwrap().1[0].1.lost = 2;
        o.late_ms = 250.0;
        assert!(o.passed(), "{:?}", o.failures());
        let notes = o.notes().join("\n");
        assert!(notes.contains("`left` got 100 pictures for 480 show frames"));
        assert!(notes.contains("2 packets the show sent did not arrive"));
        assert!(notes.contains("waited 250 ms"));
        assert!(o.markdown().contains("## Notes"));
    }

    /// Every row of the table of dropped frames has the header's cells,
    /// with the frame the gap began with and without one.
    #[test]
    fn the_table_of_dropped_frames_is_even() {
        let mut rows: Vec<FrameRow> = (0..120)
            .map(|i| row(f64::from(i) / 60.0, 16.7, 3.0))
            .collect();
        // The first has no frame before it; the other's waited for the
        // editor.
        (rows[0].gap_ms, rows[60].gap_ms) = (40.0, 40.0);
        rows[59].parts.turn_ms = 2.5;
        let mut o = good();
        o.frames = Frames::count(&rows, 0, 0.0, 2.0, |_| None);
        let text = o.markdown();
        let table: Vec<&str> = text
            .lines()
            .skip_while(|l| !l.starts_with("| At |"))
            .take_while(|l| l.starts_with('|'))
            .collect();
        assert_eq!(table.len(), 4, "{table:#?}");
        assert!(table[0].contains("| Hand-over | Editor | Rest |"));
        let cells = |l: &str| l.matches('|').count();
        assert!(
            table.iter().all(|l| cells(l) == cells(table[0])),
            "{table:#?}"
        );
        // Hand-over, the wait for the editor, the rest.
        assert!(table[3].contains("| 0.0 | 2.5 | 11.2 |"), "{}", table[3]);
    }

    #[test]
    fn the_csv_has_a_row_per_frame() {
        let dir = std::env::temp_dir().join(format!("lsr-show-test-csv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("frames.csv");
        let rows = [row(0.5, 40.0, 1.0), row(1.5, 40.0, 2.5)];
        write_csv(&path, &rows, 1.0).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], CSV_HEADER);
        // A gap in the warm-up drops nothing; the same gap after it does.
        assert_eq!(
            lines[1],
            "0.5000,warmup,40.000,0.000,1.000,0.000,0.000,0.000,0.000,0.000,40.000,0"
        );
        assert_eq!(
            lines[2],
            "1.5000,measured,40.000,0.000,2.500,0.000,0.000,0.000,0.000,0.000,40.000,1"
        );
    }

    #[test]
    fn dates_and_clock_times() {
        assert_eq!(utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc(1_793_444_400), "2026-10-31 11:00 UTC");
        assert_eq!(hms(3723.4), "1:02:03");
    }
}
