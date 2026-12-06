//! The frame-rate and dropped-frame readout in the menu bar (audit F4).
//!
//! It times the app's own frames: the UI thread draws the window, cooks
//! the network and presents the outputs once per frame, so the time
//! between two frames is what the audience sees. Nothing else in the app
//! keeps this (the heartbeat only counts frames, and the recorder's
//! "dropped" counts frames the encoder skipped).
//!
//! **A dropped frame**, here: while the app is animating (the frame before
//! asked for the next one at once: something plays, cooks or moves), each
//! 1/60 s frame slot that passed without a frame being drawn. A gap of `dt`
//! seconds between two such frames counts `round(dt × 60) − 1` dropped
//! frames once it is longer than 1.5/60 s. Gaps while idle (nothing asked
//! for a frame) are not drops, and gaps over [`PAUSE`] are a pause (the
//! window was hidden, the computer slept), not counted either. 60 frames a
//! second is the output rate the PRD's targets are set at.
//!
//! The text is rebuilt about twice a second into one reused buffer; a
//! frame only adds a few numbers.

use std::fmt::Write as _;

/// The frame rate drops are counted against.
pub const RATE: f64 = 60.0;
/// A gap at least this long is a pause, not dropped frames (seconds).
pub const PAUSE: f64 = 1.0;
/// How often the text is rebuilt (seconds).
const UPDATE: f64 = 0.5;

/// What the hover text says (kept beside the definition above).
pub const HOVER: &str = "Frames drawn per second, and frames dropped since the count was \
     reset. A frame is dropped when the app is busy showing something (it asked for the next \
     frame at once) and a 1/60 s frame slot passes without a frame: a gap of 50 ms counts 2. \
     Idle time and pauses over 1 s (a hidden window, sleep) are not counted. Click to reset \
     the count.";

/// Dropped frames in a gap of `dt` seconds between two animating frames.
pub fn dropped_in_gap(dt: f64) -> u64 {
    // NaN fails the range test too.
    if !(1.5 / RATE..PAUSE).contains(&dt) || dt == 1.5 / RATE {
        return 0;
    }
    ((dt * RATE).round() as u64).saturating_sub(1)
}

#[derive(Debug, Default)]
pub struct FrameStats {
    /// The time of the last frame (seconds).
    last: Option<f64>,
    /// Where the current half-second window started, and frames in it.
    window: Option<f64>,
    frames: u32,
    /// Frames in this window that followed an animating frame.
    busy: u32,
    dropped: u64,
    text: String,
}

impl FrameStats {
    /// Once per frame: `now` in seconds, and whether the frame before
    /// asked for this one at once. Returns whether the text changed.
    pub fn tick(&mut self, now: f64, animating: bool) -> bool {
        if let Some(last) = self.last
            && animating
        {
            self.dropped += dropped_in_gap(now - last);
        }
        self.last = Some(now);
        self.frames += 1;
        self.busy += u32::from(animating);
        let start = *self.window.get_or_insert(now);
        let span = now - start;
        if span < UPDATE && !self.text.is_empty() {
            return false;
        }
        self.text.clear();
        if self.busy == 0 || span <= 0.0 {
            self.text.push_str("idle");
        } else {
            // Frames after the first, over the time they took.
            let fps = f64::from(self.frames.saturating_sub(1)) / span;
            let _ = write!(self.text, "{fps:.0} fps");
        }
        let _ = write!(self.text, " · {} dropped", self.dropped);
        self.window = Some(now);
        self.frames = 1;
        self.busy = 0;
        true
    }

    #[cfg(test)]
    /// The readout ("60 fps · 0 dropped", or "idle · 0 dropped").
    pub fn text(&self) -> &str {
        &self.text
    }

    #[cfg(test)]
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Starts the dropped count again (a click on the readout).
    pub fn reset(&mut self) {
        self.dropped = 0;
        self.text.clear();
    }

    /// The readout in the menu bar, with its hover text and accessible
    /// label. A click resets the count.
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let r = ui
            .add(
                egui::Label::new(egui::RichText::new(self.text.as_str()).weak())
                    .sense(egui::Sense::click()),
            )
            .on_hover_text(HOVER);
        if r.clicked() {
            self.reset();
        }
        // Rebuild "idle" or a new rate even when nothing else asks for frames.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(UPDATE));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: f64 = 1.0 / RATE;

    #[test]
    fn gaps_count_the_frame_slots_they_missed() {
        assert_eq!(dropped_in_gap(F), 0);
        assert_eq!(dropped_in_gap(1.4 * F), 0, "jitter is not a drop");
        assert_eq!(dropped_in_gap(2.0 * F), 1);
        assert_eq!(dropped_in_gap(0.050), 2);
        assert_eq!(dropped_in_gap(0.1), 5);
        assert_eq!(dropped_in_gap(PAUSE), 0, "a pause");
        assert_eq!(dropped_in_gap(f64::NAN), 0);
        assert_eq!(dropped_in_gap(-1.0), 0);
    }

    #[test]
    fn only_animating_frames_count_and_the_text_follows_twice_a_second() {
        let mut s = FrameStats::default();
        let mut t = 0.0;
        assert!(s.tick(t, false));
        assert_eq!(s.text(), "idle · 0 dropped");
        // 60 fps for half a second, then one 50 ms hitch.
        for _ in 0..31 {
            t += F;
            s.tick(t, true);
        }
        assert_eq!(s.text(), "60 fps · 0 dropped");
        t += 0.050;
        s.tick(t, true);
        assert_eq!(s.dropped(), 2);
        // Idle: the readout's own half-second wake-ups are no drops.
        for _ in 0..2 {
            t += 0.5;
            s.tick(t, false);
        }
        assert_eq!(s.dropped(), 2);
        assert_eq!(s.text(), "idle · 2 dropped");
        // A pause (a hidden window) is not counted either.
        t += 2.0;
        s.tick(t, true);
        assert_eq!(s.dropped(), 2);
        // Inside half a second the text does not change.
        t += F;
        assert!(!s.tick(t, true));
        s.reset();
        assert_eq!(s.dropped(), 0);
        assert!(s.tick(t + F, true), "a reset shows at once");
        assert!(s.text().ends_with("0 dropped"), "{}", s.text());
    }
}
