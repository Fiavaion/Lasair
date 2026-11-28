//! The frame-time log of a show test: the show writes one row per frame
//! where it runs (`Show::frame`), the test reads them when the run ends.
//!
//! The log is made with room for the whole run, so a frame only writes a
//! row: nothing is allocated while the show plays. A run that outlasts
//! its room counts the frames it could not keep.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use crate::frame_stats::RATE;

/// Where a frame's time went, in milliseconds, as the show timed it
/// (`Show::frame`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Parts {
    /// From the frame's start to the cook: the editor's commands, the
    /// controls, the timeline and the Stage.
    pub before_ms: f32,
    /// The engine's cook: the graph's evaluation and its GPU commands.
    pub cook_ms: f32,
    /// Waiting for a picture to draw into, for the first output window:
    /// in step with its display, this is the wait that paces the show.
    /// With it, making the surface fit a new or resized window.
    pub acquire_first_ms: f32,
    /// The same wait for the other output windows together.
    pub acquire_rest_ms: f32,
    /// Drawing the windows' pictures: the commands and their submit.
    pub draw_ms: f32,
    /// Handing the pictures over to the windows.
    pub present_ms: f32,
    /// Waiting for the editor's thread (`lsr_gpu::gate`): for the turn
    /// on the GPU device, at the frame's start and after a display's
    /// wait, and while a surface is configured. Not part of the others.
    pub turn_ms: f32,
}

impl Parts {
    /// What a frame of `frame_ms` did besides: the report, the editor's
    /// pictures and the recording.
    pub fn rest_ms(&self, frame_ms: f32) -> f32 {
        let named = self.before_ms
            + self.cook_ms
            + self.acquire_first_ms
            + self.acquire_rest_ms
            + self.draw_ms
            + self.present_ms
            + self.turn_ms;
        (frame_ms - named).max(0.0)
    }
}

/// One frame of the show.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameRow {
    /// When the frame started, in seconds since the log did.
    pub at: f64,
    /// The time since the frame before started, in milliseconds (0 for
    /// the first): what the audience sees between two pictures.
    pub gap_ms: f32,
    pub parts: Parts,
    /// The whole frame, with the wait for the first output window's
    /// display when one paces the show.
    pub frame_ms: f32,
}

/// Frames dropped in a gap of `gap_ms` between two frame starts: each
/// 1/60 s slot that passed without a frame, once the gap is over one and
/// a half slots. The menu bar counts the same way
/// ([`crate::frame_stats::dropped_in_gap`]) but leaves out gaps of a
/// second and more as pauses; in a test such a gap is the worst failure.
pub fn dropped(gap_ms: f32) -> u64 {
    let slots = f64::from(gap_ms) / 1000.0 * RATE;
    if slots.is_nan() || slots <= 1.5 {
        return 0;
    }
    (slots.round() as u64).saturating_sub(1)
}

#[derive(Debug)]
pub struct FrameLog {
    started: Instant,
    last: Option<Instant>,
    rows: Vec<FrameRow>,
    /// Frames after the room ran out.
    missed: u64,
}

impl FrameLog {
    /// A log with room for `frames` rows, timed from now.
    pub fn with_room(frames: usize) -> Self {
        Self {
            started: Instant::now(),
            last: None,
            rows: Vec::with_capacity(frames),
            missed: 0,
        }
    }

    /// A frame that started at `began`, spent its time as `parts` say
    /// and is over now.
    pub fn frame(&mut self, began: Instant, parts: Parts) {
        let gap = self.last.map_or(0.0, |l| (began - l).as_secs_f64() * 1e3);
        self.last = Some(began);
        if self.rows.len() == self.rows.capacity() {
            self.missed += 1;
            return;
        }
        self.rows.push(FrameRow {
            at: began.saturating_duration_since(self.started).as_secs_f64(),
            gap_ms: gap as f32,
            parts,
            frame_ms: (began.elapsed().as_secs_f64() * 1e3) as f32,
        });
    }

    pub fn rows(&self) -> &[FrameRow] {
        &self.rows
    }

    pub fn missed(&self) -> u64 {
        self.missed
    }

    /// Seconds since the log started, on the clock the rows are timed by.
    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// Hands the rows over; frames after this are counted as missed.
    pub fn take_rows(&mut self) -> Vec<FrameRow> {
        std::mem::take(&mut self.rows)
    }
}

/// The log as the show and the test share it. The show holds the lock
/// for one row a frame; the test reads between frames.
#[derive(Debug, Clone)]
pub struct SharedLog(Arc<Mutex<FrameLog>>);

impl SharedLog {
    pub fn with_room(frames: usize) -> Self {
        Self(Arc::new(Mutex::new(FrameLog::with_room(frames))))
    }

    /// A row is whole whenever the lock is free, so a holder that
    /// panicked left nothing half done.
    pub fn lock(&self) -> MutexGuard<'_, FrameLog> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn cook(cook_ms: f32) -> Parts {
        Parts {
            cook_ms,
            ..Parts::default()
        }
    }

    #[test]
    fn what_is_not_named_is_the_rest() {
        let parts = Parts {
            before_ms: 0.5,
            cook_ms: 2.0,
            acquire_first_ms: 4.0,
            acquire_rest_ms: 0.25,
            draw_ms: 0.75,
            present_ms: 0.125,
            turn_ms: 0.125,
        };
        assert_eq!(parts.rest_ms(8.25), 0.5);
        // Timed separately, the parts can come to a hair more than the whole.
        assert_eq!(parts.rest_ms(7.7), 0.0);
    }

    #[test]
    fn a_gap_counts_the_slots_it_skipped() {
        assert_eq!(dropped(0.0), 0);
        assert_eq!(dropped(16.7), 0);
        // One and a half slots is still one frame, late.
        assert_eq!(dropped(25.0), 0);
        assert_eq!(dropped(26.0), 1);
        assert_eq!(dropped(33.3), 1);
        assert_eq!(dropped(50.0), 2);
        // No pause exemption: a second without a frame is 59 dropped.
        assert_eq!(dropped(1000.0), 59);
        assert_eq!(dropped(f32::NAN), 0);
    }

    #[test]
    fn rows_are_timed_from_frame_start_to_frame_start() {
        let mut log = FrameLog::with_room(4);
        let t0 = Instant::now();
        log.frame(t0, cook(1.5));
        log.frame(t0 + Duration::from_millis(20), cook(2.5));
        let rows = log.rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].gap_ms, 0.0, "nothing came before the first");
        assert!((rows[1].gap_ms - 20.0).abs() < 1e-3, "{}", rows[1].gap_ms);
        assert_eq!((rows[0].parts.cook_ms, rows[1].parts.cook_ms), (1.5, 2.5));
        assert!(rows[1].at >= rows[0].at);
    }

    #[test]
    fn a_full_log_counts_what_it_missed_and_does_not_grow() {
        let mut log = FrameLog::with_room(2);
        let room = log.rows.capacity();
        let t0 = Instant::now();
        for i in 0..room as u64 + 3 {
            log.frame(t0 + Duration::from_millis(16 * i), cook(1.0));
        }
        assert_eq!(log.rows().len(), room);
        assert_eq!(log.rows.capacity(), room);
        assert_eq!(log.missed(), 3);
    }
}
