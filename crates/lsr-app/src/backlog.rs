//! The show's frames the GPU has not finished (PRD A124).
//!
//! An output window holds the show to what its display takes. A show
//! without one is timed by a clock, and a clock does not know that the
//! GPU is behind: frames would be handed over faster than they are drawn,
//! without end. The pictures in the editor get older and older, memory
//! grows, and the app cannot quit until all of them are drawn. So such a
//! show waits while [`FRAMES`] of its frames are unfinished.
//!
//! Finished frames are counted in a callback of wgpu's. Waiting for a
//! submission by its index would need no callback, but on Metal wgpu 30
//! can take the device for lost when the submission finishes just then
//! (`Fence::maintain` forgets it before the wait hears of it).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// How many frames may be unfinished before the show waits: one on the
/// GPU, one ready for it, and one for a hiccup.
const FRAMES: u32 = 3;

#[derive(Default)]
pub struct Backlog {
    unfinished: Arc<AtomicU32>,
}

/// One unfinished frame. Dropped when the GPU is done with it, or with
/// the callback when wgpu loses that (`lsr_gpu::gate`): either way it no
/// longer counts.
struct Frame(Arc<AtomicU32>);

impl Drop for Frame {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Backlog {
    fn frame(&self) -> Frame {
        self.unfinished.fetch_add(1, Ordering::Relaxed);
        Frame(self.unfinished.clone())
    }

    /// Counts all that was submitted so far as one more frame.
    pub fn add(&self, queue: &wgpu::Queue) {
        let frame = self.frame();
        queue.on_submitted_work_done(move || drop(frame));
    }

    /// The GPU has enough to do. Does not wait for it.
    pub fn full(&self, device: &wgpu::Device) -> bool {
        if self.unfinished.load(Ordering::Relaxed) < FRAMES {
            return false;
        }
        // Calls the callbacks of what is finished.
        let _working = lsr_gpu::gate::working(crate::show::TURN);
        let _ = device.poll(wgpu::PollType::Poll);
        self.unfinished.load(Ordering::Relaxed) >= FRAMES
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn a_frame_counts_until_the_gpu_is_done_with_it() {
        let Some(e) = crate::project::tests::engine() else {
            return;
        };
        let engine = e.engine();
        let (device, queue) = (engine.device(), engine.queue());
        let backlog = Backlog::default();
        assert!(!backlog.full(device));

        // Frames nothing finishes.
        let mut held: Vec<Frame> = (0..FRAMES).map(|_| backlog.frame()).collect();
        assert!(backlog.full(device));
        held.pop();
        assert!(!backlog.full(device));

        // Real ones take the last place, and give it back when drawn.
        for _ in 0..5 {
            queue.submit([device.create_command_encoder(&Default::default()).finish()]);
            backlog.add(queue);
            let began = Instant::now();
            while backlog.full(device) {
                assert!(began.elapsed() < Duration::from_secs(20), "never done");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}
