//! Recording the moves of faders into a timeline (FR-T, PRD A100). Where
//! [`crate::record`] keeps what stepped parameters were (a layer's
//! `target`), a [`MoveRecorder`] keeps what a hand did to continuous ones:
//! the app records the Stage's crossfader, master and levels with it.
//!
//! **Touch.** A fader is recorded from the frame a hand moves it: its
//! stored value was edited, or something other than the timeline set a
//! live value on it (a mapped controller), since the last frame ended.
//! What the timeline itself does to a fader is no hand: its tracks, a
//! value it clears when its document changes, and a cue's `set`
//! ([`MoveRecorder::expect`]).
//! From there to the end of the pass (the take's end, a loop's wrap, a
//! jump of the playhead) the hand has the fader: the caller keeps the
//! timeline off it ([`MoveRecorder::held`], `Player::hold`) and each frame's
//! value is kept. A fader nobody touches is left alone, and so is its
//! track.
//!
//! [`write`] puts the finished [`Moves`] into a timeline document as
//! linear keys, as few as keep the recorded line within [`TOLERANCE`].

use lsr_core::graph::NodeId;
use lsr_format::timeline::{Interp, Key, TimelineDoc};

use crate::curve;
use crate::transport::Motion;

/// A number parameter a take can record the moves of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fader {
    pub node: NodeId,
    pub param: &'static str,
}

/// One fader in a hand over `[from, to]`: from the frame before its touch
/// to the end of the pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Run {
    pub fader: Fader,
    pub from: f64,
    pub to: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Sample {
    run: u32,
    t: f64,
    v: f64,
}

/// What a [`MoveRecorder`] recorded.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Moves {
    runs: Vec<Run>,
    /// Corners of each run's line, oldest first: the first is what the
    /// fader was at the frame before the touch.
    samples: Vec<Sample>,
}

impl Moves {
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// The runs in the order their faders were touched.
    pub fn runs(&self) -> &[Run] {
        &self.runs
    }

    /// The corners of run `run`'s line as (time, value), oldest first.
    pub fn points(&self, run: usize) -> impl Iterator<Item = (f64, f64)> + '_ {
        self.samples
            .iter()
            .filter(move |s| s.run as usize == run)
            .map(|s| (s.t, s.v))
    }

    /// The latest time recorded.
    pub fn end(&self) -> f64 {
        self.runs.iter().map(|r| r.to).fold(0.0, f64::max)
    }
}

/// What a take holds before its buffers grow: a fader that moves in every
/// frame of a 120 Hz show for more than nine hours. The 100 MB are only
/// addresses: the system gives a page its memory when it is written, 10 MB
/// for each hour of such a fader.
const SAMPLES: usize = 4_194_304;
const RUNS: usize = 4096;

/// A fader as it is now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    /// Its stored value.
    pub stored: f64,
    /// The live value on it that the timeline did not set (a mapped
    /// controller's), if there is one.
    pub hand: Option<f64>,
    /// What it is, live values included.
    pub value: f64,
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    fader: Fader,
    /// What it was when the last frame ended.
    before: Option<Reading>,
    /// It is among this frame's faders.
    seen: bool,
    /// A hand moved it since the last frame ended.
    touched: bool,
    /// Its run in the pass being recorded.
    run: Option<u32>,
    /// The last corner of its run.
    last: (f64, f64),
}

/// See the module docs. Each frame while armed: [`Self::touch`] before the
/// timeline sets its values, then keep the timeline off [`Self::held`],
/// then [`Self::frame`] when every value is set. A frame allocates
/// nothing until a take holds more than [`SAMPLES`] corners or [`RUNS`]
/// runs; from there its buffers double.
#[derive(Debug, Default)]
pub struct MoveRecorder {
    armed: bool,
    moves: Moves,
    slots: Vec<Slot>,
    /// Where the playhead is in the pass being recorded.
    at: Option<f64>,
    /// Stored values a cue of the timeline is about to set
    /// ([`Self::expect`]).
    expected: Vec<(Fader, f64)>,
}

/// How many cue edits may be on their way at once.
const EXPECTED: usize = 64;

impl MoveRecorder {
    /// Starts a take.
    pub fn arm(&mut self) {
        if self.armed {
            return;
        }
        *self = Self {
            armed: true,
            ..Self::default()
        };
        self.moves.runs.reserve(RUNS);
        self.moves.samples.reserve(SAMPLES);
        self.slots.reserve(256);
        self.expected.reserve(EXPECTED);
    }

    /// A cue of the timeline sets `fader`'s stored value to `stored`: when
    /// that arrives, it is not a hand.
    pub fn expect(&mut self, fader: Fader, stored: f64) {
        if !self.armed {
            return;
        }
        if self.expected.len() >= EXPECTED {
            self.expected.remove(0);
        }
        self.expected.push((fader, stored));
    }

    pub fn armed(&self) -> bool {
        self.armed
    }

    /// How many times a fader was taken in hand in this take.
    pub fn runs(&self) -> usize {
        self.moves.runs.len()
    }

    /// The frame's faders, before the timeline sets its values. One whose
    /// stored value, or whose value from another writer than the timeline,
    /// differs from what it was when the last frame ended was moved by a
    /// hand.
    pub fn touch(
        &mut self,
        faders: impl IntoIterator<Item = Fader>,
        read: impl Fn(Fader) -> Option<Reading>,
    ) {
        if !self.armed {
            return;
        }
        let Self {
            slots, expected, ..
        } = self;
        for s in slots.iter_mut() {
            s.seen = false;
        }
        for fader in faders {
            let Some(now) = read(fader) else { continue };
            match slots.iter_mut().find(|s| s.fader == fader) {
                Some(s) => {
                    s.seen = true;
                    let Some(b) = s.before else { continue };
                    if b.hand != now.hand {
                        s.touched = true;
                    } else if b.stored != now.stored {
                        // A cue's edit, come back from the document.
                        let cue = expected
                            .iter()
                            .position(|e| e.0 == fader && e.1 == now.stored);
                        match cue {
                            Some(i) => {
                                expected.remove(i);
                            }
                            None => s.touched = true,
                        }
                    }
                }
                None => slots.push(Slot {
                    fader,
                    before: None,
                    seen: true,
                    touched: false,
                    run: None,
                    last: (0.0, 0.0),
                }),
            }
        }
    }

    /// The faders a hand has: the timeline must not set them this frame.
    pub fn held(&self) -> impl Iterator<Item = Fader> + '_ {
        self.slots
            .iter()
            .filter(|s| s.seen && (s.touched || s.run.is_some()))
            .map(|s| s.fader)
    }

    /// The frame's values, when the timeline and everything else has set
    /// them: `motion` is how the playhead moved to where it is, `read` as
    /// in [`Self::touch`].
    pub fn frame(&mut self, motion: Motion, read: impl Fn(Fader) -> Option<Reading>) {
        if !self.armed {
            return;
        }
        // A fader that is gone (its layer unwired): its run ends here.
        self.slots.retain(|s| s.seen);
        // The time of the frame before in this pass, and of this frame.
        let times = match motion {
            Motion::Still => self.at.map(|t| (t, t)),
            // Every hand lets go; one that moves a fader in this frame,
            // or while the playhead stands here, has it from here.
            Motion::Jumped { to, .. } => {
                self.close(None);
                Some((to, to))
            }
            Motion::Forward { from, to, .. } => Some((self.at.unwrap_or(from), to)),
            Motion::Wrapped { end, start, to, .. } => {
                self.close(Some(end));
                Some((start, to))
            }
        };
        self.at = times.map(|t| t.1);
        let Moves { runs, samples } = &mut self.moves;
        for s in &mut self.slots {
            let now = read(s.fader);
            if let (Some((before, t)), Some(v)) = (times, now.map(|n| n.value)) {
                if s.touched && s.run.is_none() {
                    // What it was before the hand came: the line begins
                    // there, so that the track up to it stays as it is.
                    let was = s.before.map_or(v, |b| b.value);
                    let run = runs.len() as u32;
                    runs.push(Run {
                        fader: s.fader,
                        from: before,
                        to: t,
                    });
                    samples.push(Sample {
                        run,
                        t: before,
                        v: was,
                    });
                    s.run = Some(run);
                    s.last = (before, was);
                }
                if let Some(run) = s.run {
                    runs[run as usize].to = t;
                    if v != s.last.1 {
                        // It stood until the frame before, unless this is
                        // the next step of one move (a controller's fade
                        // arrives in steps, some frames apart).
                        let step = before - s.last.0 < STAND && (v - s.last.1).abs() <= STEP;
                        if s.last.0 < before && !step {
                            samples.push(Sample {
                                run,
                                t: before,
                                v: s.last.1,
                            });
                        }
                        samples.push(Sample { run, t, v });
                        s.last = (t, v);
                    }
                }
            }
            s.touched = false;
            s.before = now;
        }
    }

    /// Ends the pass: every hand lets go, at `to` when given.
    fn close(&mut self, to: Option<f64>) {
        for s in &mut self.slots {
            if let Some(run) = s.run.take()
                && let Some(to) = to
            {
                self.moves.runs[run as usize].to = to;
            }
        }
    }

    /// Ends the take and hands it over.
    pub fn finish(&mut self) -> Moves {
        std::mem::take(self).moves
    }
}

/// How far the written line may be from the recorded one: half of one
/// percent of a fader's travel, less than a step of a MIDI controller.
pub const TOLERANCE: f64 = 0.005;

/// A change of no more than [`STEP`] that comes less than [`STAND`]
/// seconds after the one before is the next step of one move, and the line
/// runs straight between the two: a fade from a controller with 127
/// steps is a ramp, not stairs. A larger or later change is a jump after
/// a stand.
pub const STEP: f64 = 1.0 / 64.0;
pub const STAND: f64 = 0.25;

/// Leaves of `points` (in time order) those a straight line between their
/// neighbours would miss by more than `tolerance`, and the two ends.
fn thin(points: &mut Vec<(f64, f64)>, tolerance: f64) {
    let n = points.len();
    if n < 3 {
        return;
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    let mut todo = vec![(0, n - 1)];
    while let Some((a, b)) = todo.pop() {
        let ((ta, va), (tb, vb)) = (points[a], points[b]);
        let mut worst = (tolerance, None);
        for (i, &(t, v)) in points.iter().enumerate().take(b).skip(a + 1) {
            let x = if tb > ta { (t - ta) / (tb - ta) } else { 0.0 };
            let off = (v - (va + (vb - va) * x)).abs();
            if off > worst.0 {
                worst = (off, Some(i));
            }
        }
        if let Some(i) = worst.1 {
            keep[i] = true;
            todo.push((a, i));
            todo.push((i, b));
        }
    }
    let mut i = 0;
    points.retain(|_| {
        i += 1;
        keep[i - 1]
    });
}

/// Puts `moves` into `doc`, run by run in the order recorded, so a later
/// run over the same stretch (a loop) replaces the earlier one.
///
/// In a run's stretch the track's old keys go and the recorded line comes
/// as linear keys, the first of them what the fader was at the frame
/// before the touch (in a later pass of a loop, what the earlier pass
/// wrote there), so the track before it plays as it did. One frame after
/// the stretch the track plays again what it has there. A track
/// with no keys keeps the run's last value. The document grows to hold
/// the take. Returns how many keys were written.
pub fn write(moves: &Moves, doc: &mut TimelineDoc) -> usize {
    let frame = 1.0 / doc.fps.max(1.0);
    let length = doc.length.max(moves.end().ceil());
    let mut written = 0;
    // Runs in order, each one's corners as they came (a stable sort): a
    // long take of many runs is read once, not once a run.
    let mut samples = moves.samples.clone();
    samples.sort_by_key(|s| s.run);
    let mut points: Vec<(f64, f64)> = Vec::new();
    let mut keys: Vec<Key> = Vec::new();
    for (i, run) in moves.runs.iter().enumerate() {
        points.clear();
        let first = samples.partition_point(|s| (s.run as usize) < i);
        let of_run = samples[first..].iter().take_while(|s| s.run as usize == i);
        for (t, v) in of_run.map(|s| (s.t, s.v)) {
            let n = points.len();
            if n == 0 || t > points[n - 1].0 {
                points.push((t, v));
                continue;
            }
            // Not later than the corner before it: the playhead stood.
            // Where the fader stood until this move (the line's first
            // point, or the end of a stand), that corner is a frame
            // earlier, so the move is a jump where the playhead is.
            if n == 1 || points[n - 1].1 == points[n - 2].1 {
                let back = t - frame;
                if n == 1 || back > points[n - 2].0 {
                    points[n - 1].0 = back;
                    points.push((t, v));
                } else {
                    // It stood for less than a frame.
                    points[n - 1] = (t, v);
                }
            } else {
                // Several moves at one time: the last one holds.
                points[n - 1].1 = v;
            }
        }
        // Touched, and never different from what it was (an edit under a
        // controller's value).
        if points.len() < 2 {
            continue;
        }
        // It stood where the hand left it to the end of the stretch.
        let last = points[points.len() - 1];
        if last.0 < run.to {
            points.push((run.to, last.1));
        }
        // An earlier run of the take over this fader reaches the start of
        // this one (a loop): the track there is what that run wrote, which
        // did not play back while the take ran. The line begins with it.
        let from = points[0].0;
        let over = moves.runs[..i]
            .iter()
            .any(|r| r.fader == run.fader && r.from <= from && from <= r.to);
        if over
            && let Some(track) = doc.track(run.fader.node, run.fader.param, None)
            && let Some(v) = curve::sample(&track.keys, from)
        {
            points[0].1 = v;
        }
        thin(&mut points, TOLERANCE);
        let to = points[points.len() - 1].0;
        let back = to + frame;
        let track = doc.track_mut(run.fader.node, run.fader.param, None);
        track.keys.sort_by(|a, b| a.t.total_cmp(&b.t));
        // What the track plays after the stretch, and whether it holds
        // there.
        let resume = curve::sample(&track.keys, back).map(|v| {
            let held = track.keys.iter().rfind(|k| k.t <= back);
            (v, held.is_some_and(|k| k.interp == Interp::Step))
        });
        let later = track.keys.iter().find(|k| k.t > to).map(|k| k.t);
        track.keys.retain(|k| k.t < from || k.t > to);
        keys.clear();
        keys.extend(
            points
                .iter()
                .map(|&(t, v)| Key::new(t, v).with_interp(Interp::Linear)),
        );
        // Not where a key of the track's own takes over within the frame,
        // and not past the end of the timeline.
        if let Some((old, held)) = resume
            && later.is_none_or(|l| l > back)
            && back < length
        {
            let interp = if held { Interp::Step } else { Interp::Linear };
            keys.push(Key::new(back, old).with_interp(interp));
        }
        written += keys.len();
        let at = track.keys.partition_point(|k| k.t < from);
        track.keys.splice(at..at, keys.drain(..));
    }
    doc.length = length;
    doc.canonicalize();
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Fader = Fader {
        node: NodeId(1),
        param: "master",
    };
    const B: Fader = Fader {
        node: NodeId(1),
        param: "crossfader",
    };
    const DT: f64 = 1.0 / 64.0;

    /// A fader with nothing live on it.
    fn reading(stored: f64) -> Reading {
        Reading {
            stored,
            hand: None,
            value: stored,
        }
    }

    fn forward(from: f64, to: f64) -> Motion {
        Motion::Forward {
            from,
            to,
            include_from: false,
        }
    }

    /// A take of A and B over frames of [`DT`] from time 0: `hand(f)`
    /// gives what a hand sets A and B to at frame `f` (their stored
    /// values), `track(f)` what the timeline plays on A when it is not
    /// held. Returns the take and, per frame, whether A was held.
    fn take(
        frames: u32,
        hand: impl Fn(u32) -> (f64, f64),
        track: impl Fn(u32) -> Option<f64>,
    ) -> (Moves, Vec<bool>) {
        let mut r = MoveRecorder::default();
        r.arm();
        let mut held = Vec::new();
        let mut live: Option<f64> = None;
        for f in 0..frames {
            let (a, b) = hand(f);
            let stored = |x: Fader| if x == A { a } else { b };
            // What the timeline set is no hand's.
            let read = |live: Option<f64>| {
                move |x: Fader| {
                    Some(Reading {
                        stored: stored(x),
                        hand: None,
                        value: live.filter(|_| x == A).unwrap_or(stored(x)),
                    })
                }
            };
            r.touch([A, B], read(live));
            let hold = r.held().any(|x| x == A);
            held.push(hold);
            // The timeline's tick: it sets A unless a hand has it.
            live = if hold { None } else { track(f) };
            let t = f64::from(f) * DT;
            let motion = if f == 0 {
                Motion::Still
            } else {
                forward(t - DT, t)
            };
            r.frame(motion, read(live));
        }
        (r.finish(), held)
    }

    fn keys(doc: &TimelineDoc, fader: Fader) -> Vec<(f64, f64)> {
        doc.track(fader.node, fader.param, None)
            .map_or_else(Vec::new, |t| t.keys.iter().map(|k| (k.t, k.v)).collect())
    }

    fn doc() -> TimelineDoc {
        TimelineDoc {
            fps: 64.0,
            length: 10.0,
            ..TimelineDoc::default()
        }
    }

    /// A fader nobody moves is not recorded, whatever the timeline plays
    /// on it; one a hand moves is, from the frame before the move.
    #[test]
    fn a_fader_is_recorded_from_its_touch() {
        // B is moved at frame 32 and again from frame 64 to 96.
        let hand = |f: u32| {
            let b = match f {
                0..32 => 0.0,
                32..64 => 0.5,
                64..96 => 0.5 + f64::from(f - 63) / 64.0,
                _ => 1.0,
            };
            (1.0, b)
        };
        let (moves, held) = take(128, hand, |f| Some(f64::from(f) / 128.0));
        assert!(held.iter().all(|h| !h), "A plays on");
        assert_eq!(moves.runs().len(), 1);
        let run = moves.runs()[0];
        assert_eq!((run.fader, run.from, run.to), (B, 31.0 * DT, 127.0 * DT));
        let mut d = doc();
        assert_eq!(write(&moves, &mut d), 5);
        assert_eq!(
            keys(&d, B),
            [
                (31.0 * DT, 0.0),
                (32.0 * DT, 0.5),
                (63.0 * DT, 0.5),
                (95.0 * DT, 1.0),
                (127.0 * DT, 1.0),
            ],
            "a jump, a hold and a ramp, in corners"
        );
        assert!(keys(&d, A).is_empty());
    }

    /// From the touch on the timeline is kept off the fader, and the
    /// track goes back to its own keys one frame after the stretch.
    #[test]
    fn a_touched_track_is_replaced_in_the_stretch_only() {
        let mut d = doc();
        let track = d.track_mut(A.node, A.param, None);
        // A ramp from 0 to 1 over 4 s.
        track.keys.push(Key::new(0.0, 0.0));
        track.keys.push(Key::new(4.0, 1.0));
        let old = d.clone();
        let playing = |f: u32| {
            curve::sample(
                &old.track(A.node, A.param, None).unwrap().keys,
                f64::from(f) * DT,
            )
        };
        // The hand takes A at frame 64 (1 s) and holds it at 0.9 until
        // the take ends at frame 127.
        let hand = |f: u32| (if f < 64 { 0.3 } else { 0.9 }, 0.0);
        let (moves, held) = take(128, hand, playing);
        assert_eq!(held.iter().position(|h| *h), Some(64));
        assert!(held[64..].iter().all(|h| *h), "to the end of the pass");
        write(&moves, &mut d);
        let got = keys(&d, A);
        let (before, at, end, back) = (63.0 * DT, 64.0 * DT, 127.0 * DT, 128.0 * DT);
        assert_eq!(
            got,
            [
                (0.0, 0.0),
                // What the ramp played at the frame before the touch.
                (before, before / 4.0),
                (at, 0.9),
                (end, 0.9),
                // The ramp again.
                (back, back / 4.0),
                (4.0, 1.0),
            ]
        );
        // The track before the touch and after the stretch plays as it did.
        let new = &d.track(A.node, A.param, None).unwrap().keys;
        for t in [0.25, 0.5, before, back, 3.0, 4.0] {
            let was = curve::sample(&old.track(A.node, A.param, None).unwrap().keys, t).unwrap();
            let is = curve::sample(new, t).unwrap();
            assert!((was - is).abs() < 1e-9, "at {t}: {was} and {is}");
        }
    }

    /// A fade by a controller with 127 steps is a few keys, and the
    /// written line is within a step and the tolerance of what was played.
    #[test]
    fn a_fade_is_thinned_within_the_tolerance() {
        let steps = |f: u32| (f64::from(f.min(600)) / 600.0 * 127.0).round() / 127.0;
        let (moves, _) = take(640, |f| (steps(f), 0.0), |_| None);
        let mut d = doc();
        let n = write(&moves, &mut d);
        assert!(n <= 6, "{n} keys for one fade");
        let track = &d.track(A.node, A.param, None).unwrap().keys;
        for f in 1..640 {
            let is = curve::sample(track, f64::from(f) * DT).unwrap();
            assert!(
                (is - steps(f)).abs() <= 1.0 / 127.0 + TOLERANCE,
                "frame {f}: {is} for {}",
                steps(f)
            );
        }
    }

    /// A loop's wrap and a jump end every run: the hand has to come
    /// again. A later run over a stretch replaces the earlier one.
    #[test]
    fn a_wrap_lets_go_and_a_later_pass_replaces_the_earlier() {
        let mut r = MoveRecorder::default();
        r.arm();
        let stored = std::cell::Cell::new(0.0);
        let read = |_: Fader| Some(reading(stored.get()));
        let step = |r: &mut MoveRecorder, v: f64, motion: Motion| {
            stored.set(v);
            r.touch([A], read);
            let held = r.held().count();
            r.frame(motion, read);
            held
        };
        step(&mut r, 0.0, Motion::Still);
        step(&mut r, 0.0, forward(0.0, 0.5));
        assert_eq!(step(&mut r, 0.4, forward(0.5, 1.0)), 1, "touched");
        assert_eq!(step(&mut r, 0.4, forward(1.0, 1.5)), 1, "still in hand");
        let wrap = Motion::Wrapped {
            from: 1.5,
            end: 2.0,
            start: 0.0,
            to: 0.25,
        };
        step(&mut r, 0.4, wrap);
        assert_eq!(
            step(&mut r, 0.4, forward(0.25, 0.5)),
            0,
            "let go at the wrap"
        );
        assert_eq!(step(&mut r, 0.8, forward(0.5, 0.75)), 1, "touched again");
        step(&mut r, 0.8, forward(0.75, 1.25));
        assert_eq!(r.runs(), 2);
        let moves = r.finish();
        let spans: Vec<(f64, f64)> = moves.runs().iter().map(|r| (r.from, r.to)).collect();
        assert_eq!(spans, [(0.5, 2.0), (0.5, 1.25)]);
        let mut d = doc();
        write(&moves, &mut d);
        let frame = 1.0 / 64.0;
        assert_eq!(
            keys(&d, A),
            [
                // What the first pass wrote there, where the second began.
                (0.5, 0.0),
                (0.75, 0.8),
                (1.25, 0.8),
                // The first pass again, to its end.
                (1.25 + frame, 0.4),
                (2.0, 0.4),
            ]
        );

        // A jump lets go too, and a take with no touch writes nothing.
        let mut r = MoveRecorder::default();
        r.arm();
        step(&mut r, 0.0, forward(0.0, 0.5));
        step(&mut r, 0.3, forward(0.5, 1.0));
        let jump = Motion::Jumped {
            to: 5.0,
            chase: false,
        };
        step(&mut r, 0.3, jump);
        assert_eq!(step(&mut r, 0.3, forward(5.0, 5.5)), 0);
        assert_eq!(r.finish().runs().len(), 1);
        let mut r = MoveRecorder::default();
        r.arm();
        step(&mut r, 0.0, forward(0.0, 0.5));
        step(&mut r, 0.0, forward(0.5, 1.0));
        let mut d = doc();
        assert_eq!(write(&r.finish(), &mut d), 0);
        assert!(d.tracks.is_empty());
    }

    /// A move while the playhead stands in a pass is at that time, with
    /// the line beginning a frame before it.
    #[test]
    fn a_move_while_paused_is_a_jump_where_the_playhead_stands() {
        let mut r = MoveRecorder::default();
        r.arm();
        let stored = std::cell::Cell::new(0.2);
        let read = |_: Fader| Some(reading(stored.get()));
        let step = |r: &mut MoveRecorder, v: f64, motion: Motion| {
            stored.set(v);
            r.touch([A], read);
            r.frame(motion, read);
        };
        step(&mut r, 0.2, forward(0.0, 1.0));
        step(&mut r, 0.6, Motion::Still);
        step(&mut r, 0.7, Motion::Still);
        step(&mut r, 0.7, forward(1.0, 2.0));
        let mut d = doc();
        write(&r.finish(), &mut d);
        let frame = 1.0 / 64.0;
        assert_eq!(keys(&d, A), [(1.0 - frame, 0.2), (1.0, 0.7), (2.0, 0.7)]);
    }

    /// A second move while the playhead stands is a jump there too: the
    /// fader stood where the first move left it until then.
    #[test]
    fn a_move_while_paused_after_an_earlier_move_keeps_the_stand() {
        let mut r = MoveRecorder::default();
        r.arm();
        let stored = std::cell::Cell::new(0.0);
        let read = |_: Fader| Some(reading(stored.get()));
        let step = |r: &mut MoveRecorder, v: f64, motion: Motion| {
            stored.set(v);
            r.touch([A], read);
            r.frame(motion, read);
        };
        step(&mut r, 0.0, forward(0.0, 0.5));
        step(&mut r, 0.3, forward(0.5, 1.0));
        step(&mut r, 0.3, forward(1.0, 2.0));
        step(&mut r, 0.3, forward(2.0, 3.0));
        step(&mut r, 0.9, Motion::Still);
        step(&mut r, 0.8, Motion::Still);
        step(&mut r, 0.8, forward(3.0, 4.0));
        let mut d = doc();
        write(&r.finish(), &mut d);
        let frame = 1.0 / 64.0;
        assert_eq!(
            keys(&d, A),
            [
                (0.5, 0.0),
                (1.0, 0.3),
                (3.0 - frame, 0.3),
                (3.0, 0.8),
                (4.0, 0.8)
            ]
        );
    }

    /// A hand that comes while the playhead stands after a jump has the
    /// fader from there, and so has one that comes in the frame of a jump.
    #[test]
    fn a_touch_after_a_jump_is_kept() {
        let jump = |to: f64| Motion::Jumped { to, chase: false };
        for in_the_jump in [false, true] {
            let mut r = MoveRecorder::default();
            r.arm();
            let stored = std::cell::Cell::new(0.0);
            let read = |_: Fader| Some(reading(stored.get()));
            let step = |r: &mut MoveRecorder, v: f64, motion: Motion| {
                stored.set(v);
                r.touch([A], read);
                let held = r.held().count();
                r.frame(motion, read);
                held
            };
            step(&mut r, 0.0, forward(0.0, 1.0));
            if in_the_jump {
                step(&mut r, 0.6, jump(5.0));
            } else {
                step(&mut r, 0.0, jump(5.0));
                step(&mut r, 0.6, Motion::Still);
            }
            assert_eq!(step(&mut r, 0.6, Motion::Still), 1, "in hand");
            assert_eq!(step(&mut r, 0.6, forward(5.0, 6.0)), 1);
            let mut d = doc();
            write(&r.finish(), &mut d);
            let frame = 1.0 / 64.0;
            assert_eq!(keys(&d, A), [(5.0 - frame, 0.0), (5.0, 0.6), (6.0, 0.6)]);
        }
    }

    /// In a loop the timeline plays the old track again after the wrap,
    /// and not what the pass before recorded. The second pass's line
    /// begins with what the first wrote, and with nothing nobody played.
    #[test]
    fn a_later_pass_goes_on_from_what_the_earlier_wrote() {
        let mut r = MoveRecorder::default();
        r.arm();
        // (stored, what the timeline plays unless a hand has the fader)
        let now = std::cell::Cell::new((0.0, Some(0.0)));
        let held = std::cell::Cell::new(false);
        let read = |_: Fader| {
            let (stored, track) = now.get();
            Some(Reading {
                stored,
                hand: None,
                value: track.filter(|_| !held.get()).unwrap_or(stored),
            })
        };
        let step = |r: &mut MoveRecorder, stored: f64, motion: Motion| {
            now.set((stored, Some(0.0)));
            // Before the tick the timeline's value of the frame before
            // is still on the fader.
            r.touch([A], read);
            held.set(r.held().count() > 0);
            r.frame(motion, read);
        };
        step(&mut r, 0.2, forward(0.0, 0.5));
        step(&mut r, 1.0, forward(0.5, 1.0));
        step(&mut r, 1.0, forward(1.0, 1.5));
        let wrap = Motion::Wrapped {
            from: 1.5,
            end: 2.0,
            start: 0.0,
            to: 0.5,
        };
        step(&mut r, 1.0, wrap);
        step(&mut r, 1.0, forward(0.5, 1.0));
        step(&mut r, 1.0, forward(1.0, 1.5));
        step(&mut r, 0.5, forward(1.5, 2.0));
        let mut d = doc();
        d.track_mut(A.node, A.param, None)
            .keys
            .push(Key::new(0.0, 0.0));
        write(&r.finish(), &mut d);
        let got = keys(&d, A);
        let track = &d.track(A.node, A.param, None).unwrap().keys;
        // The first pass's 1.0 holds up to the second's touch.
        for t in [1.0, 1.25, 1.5] {
            assert_eq!(curve::sample(track, t), Some(1.0), "at {t}: {got:?}");
        }
        assert_eq!(curve::sample(track, 2.0), Some(0.5), "{got:?}");
    }

    /// What the timeline does to a fader is no hand: its own value on it,
    /// that value cleared (its document changed), and a cue's edit.
    #[test]
    fn the_timeline_s_own_changes_are_no_touch() {
        let mut r = MoveRecorder::default();
        r.arm();
        let now = std::cell::Cell::new(reading(0.5));
        let read = |_: Fader| Some(now.get());
        let step = |r: &mut MoveRecorder, before: Reading, after: Reading, t: f64| {
            now.set(before);
            r.touch([A], read);
            let held = r.held().count();
            now.set(after);
            r.frame(forward(t, t + 1.0), read);
            held
        };
        let playing = |value: f64| Reading {
            stored: 0.5,
            hand: None,
            value,
        };
        // A track plays; then the player lets its value go for a frame.
        assert_eq!(step(&mut r, playing(0.5), playing(0.1), 0.0), 0);
        assert_eq!(step(&mut r, playing(0.1), playing(0.2), 1.0), 0);
        assert_eq!(step(&mut r, playing(0.5), playing(0.3), 2.0), 0, "cleared");
        // A cue sets the stored value; the edit comes back a frame later.
        r.expect(A, 0.9);
        let cue = Reading {
            stored: 0.9,
            hand: None,
            value: 0.3,
        };
        assert_eq!(step(&mut r, playing(0.3), playing(0.4), 3.0), 0);
        assert_eq!(step(&mut r, cue, cue, 4.0), 0, "the cue's edit");
        assert_eq!(r.runs(), 0);
        // An edit no cue announced is a hand's.
        let hand = Reading { stored: 0.7, ..cue };
        assert_eq!(step(&mut r, hand, hand, 5.0), 1);
        // A controller under the track: a hand when its value changes.
        let mut r = MoveRecorder::default();
        r.arm();
        let under = |hand: Option<f64>, value: f64| Reading {
            stored: 0.5,
            hand,
            value,
        };
        assert_eq!(step(&mut r, playing(0.1), playing(0.2), 0.0), 0);
        assert_eq!(
            step(&mut r, under(Some(0.8), 0.8), under(Some(0.8), 0.8), 1.0),
            1
        );
        assert_eq!(r.runs(), 1);
    }

    /// The recorder allocates nothing in a frame, with faders moving.
    #[test]
    fn frames_stay_within_the_reserved_buffers() {
        let mut r = MoveRecorder::default();
        r.arm();
        let (runs, samples, slots) = (
            r.moves.runs.capacity(),
            r.moves.samples.capacity(),
            r.slots.capacity(),
        );
        for f in 0..10_000u32 {
            let v = f64::from(f % 100) / 100.0;
            let read = |_: Fader| Some(reading(v));
            r.touch([A, B], read);
            let t = f64::from(f) * DT;
            r.frame(forward(t, t + DT), read);
        }
        assert_eq!(r.runs(), 2);
        assert_eq!(
            (
                r.moves.runs.capacity(),
                r.moves.samples.capacity(),
                r.slots.capacity()
            ),
            (runs, samples, slots)
        );
    }
}
