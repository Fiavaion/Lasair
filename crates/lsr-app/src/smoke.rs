//! Smoke mode for CI and quick checks: `lasair-app --smoke [frames]
//! [--screenshot out.png]` renders the shell for a number of frames, takes a
//! screenshot, prints a one-line JSON report and exits. A failure to start,
//! render or capture exits non-zero, so CI proves the shell runs on each OS
//! (M0 AC2). It also prints `interactive_ms` when the second frame starts:
//! the first frame is on screen and the event loop takes input (PT-11,
//! timed from outside by `lasair bench`).
//!
//! `--block <ms>` proves PRD A78 with real windows: half way through, the
//! editor's thread sleeps that long, and the report says how many pictures
//! the show presented to the output windows meanwhile. With output windows
//! open, fewer than ten a second for each fails the run.
//!
//! `--wait-gpu` starts a frame of the editor's when the GPU has finished all
//! it was given, for a computer with no display to hold the editor back:
//! made as fast as they come, frames pile up on a software GPU by the
//! hundred, and the app draws them all before it ends.
//!
//! A run also fails if the show's thread ends or makes no frame for
//! [`STALL`], so a long run doubles as a soak of the show.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::ColorImage;

/// Default number of frames rendered before the screenshot.
const DEFAULT_FRAMES: u32 = 120;
/// Give up if no screenshot has arrived by then. The Windows runner draws
/// about one frame a second on WARP: 120 frames took 103, 107 and 120 s in
/// three CI runs, so the limit leaves room for a slow one.
const TIMEOUT: Duration = Duration::from_secs(300);

/// The show made no frame for this long: it is stuck.
const STALL: Duration = Duration::from_secs(30);
/// Pictures a second each output window must get while the editor is
/// blocked: far below any display's rate, far above the one or two a
/// show that waited for the editor would present after it.
const BLOCKED_RATE: u64 = 10;

/// The show as the editor sees it at a frame.
#[derive(Debug, Clone, Copy)]
pub struct ShowState {
    /// Frames the show has made.
    pub frames: u64,
    /// Its thread ended.
    pub stopped: bool,
    /// Output windows open, and pictures presented to them so far.
    pub windows: usize,
    pub presents: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmokeArgs {
    pub frames: u32,
    pub screenshot: Option<PathBuf>,
    /// Bring this tab (by its layout id, such as `stage`) to the front and
    /// leave the AI Hosts window closed, so a screenshot shows the tab.
    pub tab: Option<String>,
    /// Block the editor's thread for this many milliseconds half way
    /// through.
    pub block: Option<u64>,
    /// Wait for the GPU before each frame.
    pub wait_gpu: bool,
}

impl SmokeArgs {
    /// Parses `--smoke [frames]`, `--screenshot <path>`, `--tab <id>`,
    /// `--block <ms>` and `--wait-gpu`; `None` when `--smoke` is absent.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Option<Self>, String> {
        let mut args = args.into_iter().peekable();
        let mut smoke = None;
        let mut screenshot = None;
        let mut tab = None;
        let mut block = None;
        let mut wait_gpu = false;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--smoke" => {
                    let frames = match args.peek().and_then(|s| s.parse::<u32>().ok()) {
                        Some(n) => {
                            args.next();
                            n
                        }
                        None => DEFAULT_FRAMES,
                    };
                    if frames < 2 {
                        return Err("--smoke needs at least 2 frames".into());
                    }
                    smoke = Some(frames);
                }
                "--screenshot" => {
                    let path = args.next().ok_or("--screenshot needs a path")?;
                    screenshot = Some(PathBuf::from(path));
                }
                "--tab" => tab = Some(args.next().ok_or("--tab needs a tab id")?),
                "--block" => {
                    let ms = args.next().and_then(|s| s.parse::<u64>().ok());
                    block = Some(ms.ok_or("--block needs a time in milliseconds")?);
                }
                "--wait-gpu" => wait_gpu = true,
                other => return Err(format!("unknown argument `{other}`")),
            }
        }
        if screenshot.is_some() && smoke.is_none() {
            return Err("--screenshot is only valid with --smoke".into());
        }
        if tab.is_some() && smoke.is_none() {
            return Err("--tab is only valid with --smoke".into());
        }
        if block.is_some() && smoke.is_none() {
            return Err("--block is only valid with --smoke".into());
        }
        if wait_gpu && smoke.is_none() {
            return Err("--wait-gpu is only valid with --smoke".into());
        }
        Ok(smoke.map(|frames| SmokeArgs {
            frames,
            screenshot,
            tab,
            block,
            wait_gpu,
        }))
    }
}

#[derive(Debug)]
pub struct Smoke {
    args: SmokeArgs,
    frame: u32,
    launched: Instant,
    started: Instant,
    shot: Arc<Mutex<Option<Arc<ColorImage>>>>,
    /// Pictures presented to the output windows when the block began.
    blocked_at: Option<u64>,
    /// Pictures presented during the block.
    while_blocked: Option<u64>,
    /// The show's frame count when it last moved, and when that was.
    show_moved: (u64, Instant),
}

impl Smoke {
    /// `launched` is the first instant of `main`.
    pub fn new(args: SmokeArgs, launched: Instant) -> Self {
        Self {
            args,
            frame: 0,
            launched,
            started: Instant::now(),
            shot: Arc::default(),
            blocked_at: None,
            while_blocked: None,
            show_moved: (0, Instant::now()),
        }
    }

    /// When to give up: [`TIMEOUT`], or longer for a long run (an hour's
    /// soak asks for hundreds of thousands of frames) at the same slowest
    /// rate, plus the time the run is asked to block.
    fn timeout(&self) -> Duration {
        let frames = Duration::from_millis(u64::from(self.args.frames) * 2500);
        TIMEOUT.max(frames) + Duration::from_millis(self.args.block.unwrap_or(0))
    }

    /// Called once per frame, with the show as it is now (`None` without a
    /// GPU: there is no show).
    pub fn tick(
        &mut self,
        ctx: &egui::Context,
        device: Option<&wgpu::Device>,
        show: Option<ShowState>,
    ) {
        self.frame += 1;
        ctx.request_repaint();
        if self.args.wait_gpu
            && let Some(device) = device
        {
            let _aside = lsr_gpu::gate::aside();
            let all = wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(STALL),
            };
            if let Err(e) = device.poll(all) {
                fail(&format!("waiting for the GPU: {e}"));
            }
        }
        let (windows, presents) = show.map_or((0, 0), |s| (s.windows, s.presents));
        if let Some(show) = show {
            if show.stopped {
                fail("the show's thread ended");
            }
            if show.frames != self.show_moved.0 {
                self.show_moved = (show.frames, Instant::now());
            } else if self.show_moved.1.elapsed() > STALL {
                fail(&format!("the show made no frame for {STALL:?}"));
            }
        }
        if let (Some(before), None) = (self.blocked_at, self.while_blocked) {
            // The first frame after the block: the show's report is new.
            let during = presents.saturating_sub(before);
            self.while_blocked = Some(during);
            let wanted = windows as u64 * self.args.block.unwrap_or(0) * BLOCKED_RATE / 1000;
            if during < wanted {
                fail(&format!(
                    "{during} pictures reached the output windows while the editor was \
                     blocked; a show that keeps running presents at least {wanted}"
                ));
            }
        }
        if let Some(ms) = self.args.block
            && self.blocked_at.is_none()
            && self.frame == self.args.frames / 2
        {
            self.blocked_at = Some(presents);
            std::thread::sleep(Duration::from_millis(ms));
            // The show had no editor frame to tell it apart from stuck.
            self.show_moved.1 = Instant::now();
        }
        if self.frame == 2 {
            use std::io::Write as _;
            println!(
                "{}",
                serde_json::json!({
                    "interactive_ms": self.launched.elapsed().as_millis() as u64,
                })
            );
            let _ = std::io::stdout().flush();
        }

        if self.frame == self.args.frames {
            let slot = Arc::clone(&self.shot);
            let repaint = ctx.clone();
            ctx.request_screenshot(move |image| {
                *slot.lock().expect("screenshot slot") = Some(image);
                // Called on whichever thread the read-back comes home on.
                crate::wake::editor(&repaint);
            });
        }

        let image = self.shot.lock().expect("screenshot slot").take();
        if let Some(image) = image {
            if let Some(path) = &self.args.screenshot
                && let Err(e) = write_png(path, &image)
            {
                fail(&format!("writing {}: {e}", path.display()));
            }
            println!(
                "{}",
                serde_json::json!({
                    "smoke": "ok",
                    "frames": self.frame,
                    "elapsed_ms": self.started.elapsed().as_millis() as u64,
                    "screenshot_size": image.size,
                    "show_frames": show.map(|s| s.frames),
                    "output_windows": windows,
                    "presents": presents,
                    "blocked_ms": self.args.block,
                    "presents_while_blocked": self.while_blocked,
                })
            );
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if self.started.elapsed() > self.timeout() {
            fail(&format!(
                "no screenshot after {} frames in {:?}",
                self.frame,
                self.timeout()
            ));
        }
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("smoke: FAILED: {msg}");
    std::process::exit(1);
}

fn write_png(path: &Path, image: &ColorImage) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let [w, h] = image.size;
    let mut encoder = png::Encoder::new(file, w as u32, h as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(image.as_raw())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Option<SmokeArgs>, String> {
        SmokeArgs::parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn no_args_means_interactive() {
        assert_eq!(parse(&[]), Ok(None));
    }

    #[test]
    fn smoke_with_and_without_frames() {
        assert_eq!(
            parse(&["--smoke"]),
            Ok(Some(SmokeArgs {
                frames: DEFAULT_FRAMES,
                screenshot: None,
                tab: None,
                block: None,
                wait_gpu: false,
            }))
        );
        assert_eq!(
            parse(&["--smoke", "30", "--screenshot", "a.png"]),
            Ok(Some(SmokeArgs {
                frames: 30,
                screenshot: Some("a.png".into()),
                tab: None,
                block: None,
                wait_gpu: false,
            }))
        );
        assert_eq!(
            parse(&["--screenshot", "a.png", "--smoke"]),
            Ok(Some(SmokeArgs {
                frames: DEFAULT_FRAMES,
                screenshot: Some("a.png".into()),
                tab: None,
                block: None,
                wait_gpu: false,
            }))
        );
        assert_eq!(
            parse(&["--smoke", "--tab", "stage"]).unwrap().unwrap().tab,
            Some("stage".into())
        );
        let blocked = parse(&["--smoke", "60", "--block", "2000"]);
        assert_eq!(blocked.unwrap().unwrap().block, Some(2000));
        let waits = parse(&["--smoke", "60", "--wait-gpu"]);
        assert!(waits.unwrap().unwrap().wait_gpu);
    }

    #[test]
    fn a_long_run_is_given_longer() {
        let smoke = |frames, block| {
            let args = SmokeArgs {
                frames,
                screenshot: None,
                tab: None,
                block,
                wait_gpu: false,
            };
            Smoke::new(args, Instant::now()).timeout()
        };
        assert_eq!(smoke(DEFAULT_FRAMES, None), TIMEOUT);
        assert_eq!(smoke(2, Some(2000)), TIMEOUT + Duration::from_secs(2));
        assert_eq!(smoke(432_000, None), Duration::from_secs(1_080_000));
    }

    #[test]
    fn rejects_bad_args() {
        assert!(parse(&["--smoke", "1"]).is_err());
        assert!(parse(&["--screenshot"]).is_err());
        assert!(parse(&["--screenshot", "a.png"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["--tab", "stage"]).is_err());
        assert!(parse(&["--smoke", "--tab"]).is_err());
        assert!(parse(&["--block", "100"]).is_err());
        assert!(parse(&["--wait-gpu"]).is_err());
        assert!(parse(&["--smoke", "--block", "soon"]).is_err());
    }
}
