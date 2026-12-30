//! NDI Out and NDI In: pictures to and from other computers over the
//! network (PRD §6, A14, A122), through the optional plugin that
//! [`lsr_io::ndi`] loads. NDI® is a registered trademark of Vizrt NDI AB
//! (<https://ndi.video>).
//!
//! # Threads (CLAUDE.md rule 1)
//! Each node starts a worker thread on its first live cook. The worker
//! owns the node's NDI sender or receiver and makes every call to the
//! plugin: loading it, compressing a picture, asking for the next one. The
//! cook hands over with `try_send`/`try_recv` on bounded channels, so it
//! never waits.
//!
//! - **NDI Out**: the cook copies its result to the CPU through a
//!   [`Capture`], which skips a frame when all its buffers are in flight,
//!   and gives the rows to the worker in a buffer the worker gives back.
//!   A slow network costs pictures, never frames of the show.
//! - **NDI In**: after each submitted frame the cook asks the worker for a
//!   picture. The worker writes the newest into a mapped upload buffer and
//!   sends that; the cook records the copy into a texture of its own and
//!   returns the buffer.
//!
//! # Allocation (rule 2)
//! Buffers and textures are made on first use and when the size changes,
//! and go round after that; strings are built only when the state changes.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::time::{Duration, Instant};

use lsr_core::registry::{OpFamily, OperatorSchema, ParamSchema};
use lsr_gpu::capture::Capture;
use lsr_gpu::engine::{CookCtx, GpuOp, Params};
use lsr_gpu::fullscreen::FullscreenPass;
use lsr_io::ndi;
use lsr_io::video::record::Settings;

/// The suggestion list of source names (`lsr_io::ndi::sources`).
pub const SOURCES_KEY: &str = "ndi.sources";

/// How long a worker waits before it tries again what failed.
const RETRY: Duration = Duration::from_secs(1);
/// A picture that does not change is sent again this often, for receivers
/// that connected since.
const REPEAT: Duration = Duration::from_secs(1);
/// Copies to the CPU in flight, and upload buffers going round.
const BUFFERS: usize = 3;

const ATTRIBUTION: &str = "Needs the NDI runtime, a free download (docs/ndi.md). NDI® is a registered trademark of Vizrt NDI AB, https://ndi.video.";

pub fn out_schema() -> OperatorSchema {
    OperatorSchema {
        type_id: "img.ndi_out".into(),
        family: OpFamily::Img,
        label: "NDI Out".into(),
        summary: format!(
            "Sends its input over the local network as an NDI® source, for video mixers, recorders and other computers, and passes it through. Receivers get 8-bit pictures at the input's size, with its alpha unless Alpha is off. The panel shows the name the others see: this computer's, then Name in brackets. {ATTRIBUTION}"
        ),
        version: 1,
        params: vec![
            ParamSchema::string("name", "Name", "Lasair")
                .help("The source's name on the network. Give each NDI Out of this computer its own."),
            ParamSchema::toggle("enabled", "Enabled", true)
                .help("Send the input; off takes the source off the network."),
            ParamSchema::toggle("alpha", "Alpha", true)
                .help("Send the alpha channel, for a mixer that lays the picture over another. Off sends less data and an opaque picture."),
            ParamSchema::float("fps", "Frame Rate", 60.0, Some(1.0), Some(240.0))
                .help("The frame rate receivers are told, and the most pictures sent in a second."),
        ],
        inputs: vec![super::socket("in")],
        outputs: vec![super::socket("out")],
        capabilities: Vec::new(),
        cook_budget_us: 250,
        time_dependent: false,
        sink: true,
        grows: false,
    }
}

pub fn in_schema() -> OperatorSchema {
    OperatorSchema {
        type_id: "img.ndi_in".into(),
        family: OpFamily::Img,
        label: "NDI In".into(),
        summary: format!(
            "Receives an NDI® source from the local network: a camera, a video mixer or another computer. The output takes the source's size and follows it when it changes; before the first picture it is black. It connects again by itself when a source comes back. {ATTRIBUTION}"
        ),
        version: 1,
        params: vec![
            ParamSchema::string("source", "Source", "")
                .help("The source's full name, \"COMPUTER (name)\". The list fills a few seconds after it is first opened.")
                .suggest(SOURCES_KEY),
            ParamSchema::toggle("preview", "Preview Stream", false)
                .help("Receive the source's small preview picture, which takes far less of the network."),
            ParamSchema::toggle("hold", "Hold Last Picture", true)
                .help("Keep showing the last picture while the source is gone; off goes black."),
        ],
        inputs: vec![],
        outputs: vec![super::socket("out")],
        capabilities: Vec::new(),
        cook_budget_us: 250,
        time_dependent: true,
        sink: false,
        grows: false,
    }
}

/// The cook's ends of a worker's channels.
type Link<M, R> = (SyncSender<M>, Receiver<R>);

fn spawn<M: Send + 'static, R: Send + 'static>(
    name: &str,
    f: impl FnOnce(Receiver<M>, SyncSender<R>) + Send + 'static,
) -> Result<Link<M, R>, String> {
    let (tx, worker_rx) = std::sync::mpsc::sync_channel(4);
    let (worker_tx, rx) = std::sync::mpsc::sync_channel(4);
    super::spawn_worker(name, move || f(worker_rx, worker_tx))?;
    Ok((tx, rx))
}

fn stopped() -> String {
    "the NDI\u{ae} thread stopped".to_owned()
}

// ------------------------------------------------------------------ NDI Out

/// A picture on its way to NDI: tightly packed RGBA.
#[derive(Debug, Default)]
struct Pixels {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

/// What NDI Out sends under; `None` in [`OutMsg::Config`] is disabled.
#[derive(Debug, Clone, PartialEq)]
struct OutConfig {
    name: String,
    alpha: bool,
    rate: (u32, u32),
}

#[derive(Debug)]
enum OutMsg {
    Config(Option<OutConfig>),
    Picture(Pixels),
}

#[derive(Debug)]
enum OutReply {
    /// A buffer to fill again.
    Spare(Pixels),
    /// Announced as this, or why not.
    State(Result<String, String>),
}

pub(super) fn create_out(device: &wgpu::Device, format: wgpu::TextureFormat) -> Box<dyn GpuOp> {
    Box::new(NdiOut {
        pass: FullscreenPass::new(
            device,
            "img.ndi_out",
            format,
            1,
            "",
            "return textureSample(in0, samp, uv);",
        ),
        link: None,
        capture: None,
        spare: Vec::new(),
        waiting: None,
        recorded: false,
        pending: false,
        due: None,
        sent: None,
        last: None,
        status: String::new(),
        error: None,
    })
}

#[derive(Debug)]
struct NdiOut {
    pass: FullscreenPass,
    link: Option<Link<OutMsg, OutReply>>,
    /// Copies the result to the CPU; made for its size and format.
    capture: Option<(Capture, wgpu::TextureFormat)>,
    spare: Vec<Pixels>,
    /// A picture the worker had no room for yet: the newest one.
    waiting: Option<Pixels>,
    /// A copy was recorded this frame.
    recorded: bool,
    /// The input changed and its picture is not on its way.
    pending: bool,
    /// When the next picture may be sent.
    due: Option<Instant>,
    /// The configuration the worker has: `Some(None)` is disabled.
    sent: Option<Option<OutConfig>>,
    /// The input texture last sent: a new result is a new texture.
    last: Option<Option<wgpu::Texture>>,
    status: String,
    error: Option<String>,
}

impl NdiOut {
    fn take_replies(&mut self, rx: &Receiver<OutReply>) -> Result<(), String> {
        loop {
            match rx.try_recv() {
                Ok(OutReply::Spare(pixels)) => self.spare.push(pixels),
                // For a source since disabled it says nothing.
                Ok(OutReply::State(_)) if !matches!(self.sent, Some(Some(_))) => {}
                Ok(OutReply::State(Ok(name))) => {
                    self.error = None;
                    self.status = format!("Sending as \"{name}\"");
                }
                Ok(OutReply::State(Err(e))) => {
                    self.status.clear();
                    self.error = Some(e);
                }
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => return Err(stopped()),
            }
        }
    }

    /// Tells the worker about changed parameters. Returns whether it knows
    /// them all.
    fn configure(&mut self, tx: &SyncSender<OutMsg>, p: &Params<'_>) -> Result<bool, String> {
        let (enabled, name, alpha) = (p.bool("enabled"), p.str("name"), p.bool("alpha"));
        let rate = Settings::fps_fraction(f64::from(p.f32("fps")).clamp(1.0, 240.0));
        let current = match &self.sent {
            Some(Some(c)) => enabled && c.name == name && c.alpha == alpha && c.rate == rate,
            Some(None) => !enabled,
            None => false,
        };
        if current {
            return Ok(true);
        }
        let want = enabled.then(|| OutConfig {
            name: name.to_owned(),
            alpha,
            rate,
        });
        match tx.try_send(OutMsg::Config(want.clone())) {
            Ok(()) => {
                self.sent = Some(want);
                self.last = None;
                self.error = None;
                self.status.clear();
                if !enabled {
                    self.status.push_str("Disabled: not sent");
                }
                Ok(true)
            }
            Err(TrySendError::Full(_)) => Ok(false),
            Err(TrySendError::Disconnected(_)) => Err(stopped()),
        }
    }

    /// Whether a picture may go now, at `rate` a second. The show's frames
    /// do not fall exactly on the rate's: one that is a little early goes,
    /// and the next is counted from where this one belonged.
    fn is_due(&mut self, now: Instant, rate: (u32, u32)) -> bool {
        let period = Duration::from_secs_f64(f64::from(rate.1) / f64::from(rate.0.max(1)));
        let due = self.due.unwrap_or(now);
        if now + period / 4 < due {
            return false;
        }
        let kept_up = now < due + period;
        self.due = Some(if kept_up { due } else { now } + period);
        true
    }

    /// Takes the finished copies and gives the newest to the worker.
    fn hand_over(&mut self, device: &wgpu::Device, tx: &SyncSender<OutMsg>) -> Result<(), String> {
        if let Some((capture, _)) = &mut self.capture {
            let (width, height) = capture.size();
            let (spare, waiting) = (&mut self.spare, &mut self.waiting);
            capture.poll(device, |row, y| {
                if y == 0 {
                    let mut pixels = waiting.take().or_else(|| spare.pop()).unwrap_or_default();
                    pixels.rgba.clear();
                    (pixels.width, pixels.height) = (width, height);
                    *waiting = Some(pixels);
                }
                if let Some(pixels) = waiting {
                    pixels.rgba.extend_from_slice(row);
                }
            });
        }
        if let Some(pixels) = self.waiting.take() {
            match tx.try_send(OutMsg::Picture(pixels)) {
                Ok(()) => {}
                Err(TrySendError::Full(OutMsg::Picture(pixels))) => self.waiting = Some(pixels),
                Err(_) => return Err(stopped()),
            }
        }
        Ok(())
    }

    fn work(
        &mut self,
        ctx: &mut CookCtx<'_>,
        (tx, rx): &Link<OutMsg, OutReply>,
    ) -> Result<(), String> {
        self.take_replies(rx)?;
        let configured = self.configure(tx, &ctx.params)?;
        self.hand_over(ctx.device, tx)?;
        if configured && let Some(Some(config)) = &self.sent {
            let rate = config.rate;
            let input = ctx.inputs.first().and_then(Option::as_ref);
            if self.last.as_ref().map(Option::as_ref) != Some(input) {
                self.last = Some(input.cloned());
                self.pending = true;
            }
            if self.pending && self.is_due(Instant::now(), rate) {
                let (w, h) = (ctx.output.width(), ctx.output.height());
                let format = ctx.output.format();
                let fits = self
                    .capture
                    .as_ref()
                    .is_some_and(|(c, f)| c.size() == (w, h) && *f == format);
                if !fits {
                    let capture =
                        Capture::from_format(ctx.device, ctx.queue, w, h, BUFFERS, format);
                    self.capture = Some((capture, format));
                }
                if let Some((capture, _)) = &mut self.capture
                    && capture.record(ctx.encoder, ctx.output)
                {
                    self.recorded = true;
                    self.pending = false;
                }
            }
        } else {
            self.pending = false;
        }
        // Until the last picture is with the worker and it has a source
        // (after an error it goes on trying).
        let answered = !self.status.is_empty();
        let busy = self.capture.as_ref().is_some_and(|(c, _)| c.busy());
        ctx.cook_again |=
            !configured || !answered || busy || self.pending || self.waiting.is_some();
        Ok(())
    }
}

impl GpuOp for NdiOut {
    fn cook(&mut self, ctx: &mut CookCtx<'_>) -> Result<(), String> {
        let input = ctx.input_or_black(0).clone();
        self.pass.draw(
            ctx.device,
            ctx.queue,
            ctx.encoder,
            &[&input],
            &[],
            ctx.output,
        );
        // Passed through, whatever becomes of the sending.
        ctx.output_stands = true;
        if ctx.params.mode().is_offline() {
            // Sinks do not emit in an offline render (FR-H1).
            if self.status.is_empty() {
                self.status.push_str("Offline render: not sent");
            }
            return Ok(());
        }
        if self.link.is_none() {
            self.link = Some(spawn("lsr-ndi-out", |rx, tx| {
                OutWorker::default().run(&rx, &tx);
            })?);
        }
        let Some(link) = self.link.take() else {
            unreachable!("started above");
        };
        let worked = self.work(ctx, &link);
        self.link = Some(link);
        worked?;
        match &self.error {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }

    fn after_submit(&mut self) {
        if std::mem::take(&mut self.recorded)
            && let Some((capture, _)) = &mut self.capture
        {
            capture.after_submit();
        }
    }

    fn status(&self) -> Option<&str> {
        (!self.status.is_empty()).then_some(self.status.as_str())
    }
}

/// NDI Out's worker: owns the sender.
#[derive(Debug, Default)]
struct OutWorker {
    config: Option<OutConfig>,
    sender: Option<ndi::Sender>,
    /// The last picture, to send again while nothing changes.
    last: Option<Pixels>,
    /// The last answer sent to the cook.
    reported: Option<Result<String, String>>,
    retry_at: Option<Instant>,
}

impl OutWorker {
    fn run(mut self, rx: &Receiver<OutMsg>, tx: &SyncSender<OutReply>) {
        loop {
            // Disabled, there is nothing to repeat.
            let msg = if self.config.is_some() {
                rx.recv_timeout(REPEAT)
            } else {
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match msg {
                Ok(OutMsg::Config(config)) => {
                    let name = |c: &Option<OutConfig>| c.as_ref().map(|c| c.name.clone());
                    if name(&config) != name(&self.config) {
                        self.sender = None;
                        self.retry_at = None;
                    }
                    self.config = config;
                    // Said again: the cook forgot it with the old one.
                    self.reported = None;
                    self.announce(tx);
                }
                Ok(OutMsg::Picture(pixels)) => {
                    if let Some(old) = self.last.replace(pixels) {
                        // The cook lost interest only if it is gone.
                        let _ = tx.try_send(OutReply::Spare(old));
                    }
                    self.announce(tx);
                    self.send(tx);
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.announce(tx);
                    self.send(tx);
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Has a sender under the configured name, and tells the cook.
    fn announce(&mut self, tx: &SyncSender<OutReply>) {
        let Some(config) = &self.config else {
            return;
        };
        if self.sender.is_none() {
            if self.retry_at.is_some_and(|at| Instant::now() < at) {
                return;
            }
            match ndi::Sender::new(&config.name) {
                Ok(sender) => self.sender = Some(sender),
                Err(e) => {
                    self.retry_at = Some(Instant::now() + RETRY);
                    self.report(tx, Err(e));
                    return;
                }
            }
        }
        if let Some(sender) = &self.sender
            && !matches!(&self.reported, Some(Ok(name)) if name == sender.name())
        {
            let name = sender.name().to_owned();
            self.report(tx, Ok(name));
        }
    }

    fn send(&mut self, tx: &SyncSender<OutReply>) {
        let (Some(config), Some(sender), Some(pixels)) =
            (&self.config, &mut self.sender, &self.last)
        else {
            return;
        };
        let picture = ndi::Picture {
            width: pixels.width,
            height: pixels.height,
            stride: pixels.width * 4,
            alpha: config.alpha,
            pixels: &pixels.rgba,
        };
        if let Err(e) = sender.send(&picture, config.rate) {
            self.report(tx, Err(e));
        }
    }

    fn report(&mut self, tx: &SyncSender<OutReply>, state: Result<String, String>) {
        if self.reported.as_ref() != Some(&state)
            && tx.try_send(OutReply::State(state.clone())).is_ok()
        {
            self.reported = Some(state);
        }
    }
}

// ------------------------------------------------------------------- NDI In

const MAPPING: u8 = 0;
const MAPPED: u8 = 1;
const FAILED: u8 = 2;

/// A mapped buffer the worker writes a picture into, and the cook copies
/// from.
#[derive(Debug)]
struct Upload {
    buffer: wgpu::Buffer,
    /// [`MAPPING`], [`MAPPED`] (the worker may write) or [`FAILED`].
    state: Arc<AtomicU8>,
    /// When the map was asked for.
    since: Instant,
    width: u32,
    height: u32,
    /// Bytes a row, to wgpu's copy alignment.
    row: u32,
    alpha: bool,
}

impl Upload {
    fn new(device: &wgpu::Device, width: u32, height: u32) -> Self {
        let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        Self {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("lsr-ndi-in"),
                size: u64::from(row) * u64::from(height),
                usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: true,
            }),
            state: Arc::new(AtomicU8::new(MAPPED)),
            since: Instant::now(),
            width,
            height,
            row,
            alpha: true,
        }
    }

    /// Asks for the buffer back from the GPU, which has read it.
    fn map(&mut self) {
        self.since = Instant::now();
        self.state.store(MAPPING, Ordering::Release);
        let state = self.state.clone();
        self.buffer
            .slice(..)
            .map_async(wgpu::MapMode::Write, move |r| {
                state.store(if r.is_ok() { MAPPED } else { FAILED }, Ordering::Release);
            });
    }

    fn mapped(&self) -> bool {
        self.state.load(Ordering::Acquire) == MAPPED
    }

    /// Its map failed, or never reported ([`lsr_gpu::MAP_LOST`]): another
    /// takes its place.
    fn lost(&self) -> bool {
        match self.state.load(Ordering::Acquire) {
            MAPPED => false,
            MAPPING => self.since.elapsed() > lsr_gpu::MAP_LOST,
            _ => true,
        }
    }

    /// Writes `picture`, of this buffer's size, and lets the GPU have it.
    fn write(&mut self, picture: &ndi::Picture<'_>) -> Result<(), String> {
        let line = self.width as usize * 4;
        let mut view = self
            .buffer
            .slice(..)
            .get_mapped_range_mut()
            .map_err(|e| format!("NDI\u{ae} picture not taken: {e}"))?;
        for (y, from) in picture
            .pixels
            .chunks(picture.stride as usize)
            .take(self.height as usize)
            .enumerate()
        {
            let at = y * self.row as usize;
            view.slice(at..at + line).copy_from_slice(&from[..line]);
        }
        drop(view);
        self.buffer.unmap();
        self.alpha = picture.alpha;
        Ok(())
    }
}

#[derive(Debug)]
enum InMsg {
    /// Receive this source (`None`: none), its preview stream or the full.
    /// The number comes back with every answer about it.
    Follow(Option<String>, bool, u64),
    /// Is there a new picture?
    Poll,
    /// The GPU is done with it.
    Used(Upload),
}

#[derive(Debug)]
struct InReply {
    /// The [`InMsg::Follow`] this is about.
    follow: u64,
    picture: Option<Upload>,
    /// Whether the source is there, or why it cannot be.
    connected: Result<bool, String>,
}

pub(super) fn create_in(device: &wgpu::Device, format: wgpu::TextureFormat) -> Box<dyn GpuOp> {
    Box::new(NdiIn {
        pass: FullscreenPass::new(
            device,
            "img.ndi_in",
            format,
            1,
            "",
            "let c = textureSample(in0, samp, uv); return vec4f(c.rgb, max(c.a, params.v[0].x));",
        ),
        link: None,
        away: false,
        follows: None,
        follow: 0,
        ready: None,
        used: Vec::with_capacity(BUFFERS),
        held: None,
        connected: Ok(false),
        status: String::new(),
    })
}

#[derive(Debug)]
struct NdiIn {
    pass: FullscreenPass,
    link: Option<Link<InMsg, InReply>>,
    /// The worker has a poll it has not answered.
    away: bool,
    /// The source and stream the worker follows.
    follows: Option<(String, bool)>,
    /// The number of the last [`InMsg::Follow`]: an answer to an older one
    /// is about a source no longer wanted.
    follow: u64,
    /// A picture to copy, which the frame has not taken yet.
    ready: Option<Upload>,
    /// To give back once the frame is submitted: the one copied in it, and
    /// any of an older source.
    used: Vec<Upload>,
    /// The last picture, and whether it has alpha.
    held: Option<(wgpu::Texture, bool)>,
    connected: Result<bool, String>,
    status: String,
}

impl NdiIn {
    fn follow(&mut self, tx: &SyncSender<InMsg>, p: &Params<'_>) -> Result<(), String> {
        let (source, preview) = (p.str("source"), p.bool("preview"));
        if let Some((s, v)) = &self.follows
            && s == source
            && *v == preview
        {
            return Ok(());
        }
        let wanted = (!source.is_empty()).then(|| source.to_owned());
        match tx.try_send(InMsg::Follow(wanted, preview, self.follow + 1)) {
            Ok(()) => {
                self.follow += 1;
                self.used.extend(self.ready.take());
                // The same source's other stream carries on from its picture.
                if self.follows.as_ref().is_none_or(|(s, _)| s != source) {
                    self.held = None;
                }
                self.follows = Some((source.to_owned(), preview));
                self.connected = Ok(false);
                self.say();
                Ok(())
            }
            // It cooks every frame: again in the next.
            Err(TrySendError::Full(_)) => Ok(()),
            Err(TrySendError::Disconnected(_)) => Err(stopped()),
        }
    }

    fn take_replies(&mut self, rx: &Receiver<InReply>) -> Result<(), String> {
        loop {
            match rx.try_recv() {
                Ok(reply) => {
                    self.away = false;
                    if reply.follow != self.follow {
                        self.used.extend(reply.picture);
                        continue;
                    }
                    if reply.picture.is_some() {
                        self.ready = reply.picture;
                    }
                    if reply.connected != self.connected {
                        self.connected = reply.connected;
                        self.say();
                    }
                }
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => return Err(stopped()),
            }
        }
    }

    fn say(&mut self) {
        let source = self.follows.as_ref().map_or("", |(s, _)| s.as_str());
        let size = self.held.as_ref().map(|(t, _)| (t.width(), t.height()));
        self.status = match (source, &self.connected, size) {
            ("", ..) => "Choose a source".into(),
            (s, Ok(true), Some((w, h))) => format!("Receiving \"{s}\" ({w}×{h})"),
            (s, Ok(true), None) => format!("Connected to \"{s}\""),
            (s, Ok(false), _) => format!("Waiting for \"{s}\""),
            (_, Err(_), _) => String::new(),
        };
    }

    /// Records the copy of a new picture into the texture that keeps it.
    fn keep(&mut self, ctx: &mut CookCtx<'_>) {
        let Some(upload) = self.ready.take() else {
            return;
        };
        let (w, h) = (upload.width, upload.height);
        let fits = self
            .held
            .as_ref()
            .is_some_and(|(t, _)| (t.width(), t.height()) == (w, h));
        let size = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        if !fits {
            let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("lsr-ndi-in"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            self.held = Some((texture, upload.alpha));
            self.say();
        }
        if let Some((texture, alpha)) = &mut self.held {
            *alpha = upload.alpha;
            ctx.encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer: &upload.buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(upload.row),
                        rows_per_image: None,
                    },
                },
                texture.as_image_copy(),
                size,
            );
        }
        self.used.push(upload);
    }
}

impl GpuOp for NdiIn {
    fn output_size(
        &self,
        _params: &Params<'_>,
        _input: Option<(u32, u32)>,
        _project: (u32, u32),
    ) -> Option<(u32, u32)> {
        self.held.as_ref().map(|(t, _)| (t.width(), t.height()))
    }

    fn cook(&mut self, ctx: &mut CookCtx<'_>) -> Result<(), String> {
        let offline = ctx.params.mode().is_offline();
        if offline {
            // A live input is idle in an offline render (FR-H1).
            if self.status.is_empty() {
                self.status.push_str("Offline render: not received");
            }
        } else {
            if self.link.is_none() {
                let device = ctx.device.clone();
                self.link = Some(spawn("lsr-ndi-in", move |rx, tx| {
                    InWorker {
                        device,
                        follows: None,
                        follow: 0,
                        receiver: None,
                        free: Vec::new(),
                        out: 0,
                        failed: None,
                    }
                    .run(&rx, &tx);
                })?);
            }
            let Some((tx, rx)) = self.link.take() else {
                unreachable!("started above");
            };
            let worked = self
                .take_replies(&rx)
                .and_then(|()| self.follow(&tx, &ctx.params));
            self.link = Some((tx, rx));
            worked?;
            self.keep(ctx);
        }
        let shown = self
            .held
            .as_ref()
            .filter(|_| !offline)
            .filter(|_| self.connected == Ok(true) || ctx.params.bool("hold"));
        let (source, opaque) = match shown {
            Some((texture, alpha)) => (texture, if *alpha { 0.0 } else { 1.0 }),
            None => (ctx.black, 0.0),
        };
        self.pass.draw(
            ctx.device,
            ctx.queue,
            ctx.encoder,
            &[source],
            &[[opaque, 0.0, 0.0, 0.0]],
            ctx.output,
        );
        ctx.output_stands = true;
        match &self.connected {
            Err(e) if !offline => Err(e.clone()),
            _ => Ok(()),
        }
    }

    fn after_submit(&mut self) {
        let Some((tx, _)) = &self.link else { return };
        while let Some(upload) = self.used.pop() {
            if let Err(TrySendError::Full(InMsg::Used(upload))) = tx.try_send(InMsg::Used(upload)) {
                self.used.push(upload);
                break;
            }
        }
        if !self.away && self.ready.is_none() && tx.try_send(InMsg::Poll).is_ok() {
            self.away = true;
        }
    }

    fn status(&self) -> Option<&str> {
        (!self.status.is_empty()).then_some(self.status.as_str())
    }
}

/// NDI In's worker: owns the receiver and the upload buffers.
struct InWorker {
    device: wgpu::Device,
    follows: Option<(String, bool)>,
    follow: u64,
    receiver: Option<ndi::Receiver>,
    /// Buffers here, mapped or about to be.
    free: Vec<Upload>,
    /// Buffers with the cook.
    out: usize,
    /// Why there is no receiver, and when.
    failed: Option<(Instant, String)>,
}

impl InWorker {
    fn run(mut self, rx: &Receiver<InMsg>, tx: &SyncSender<InReply>) {
        while let Ok(msg) = rx.recv() {
            match msg {
                InMsg::Follow(source, preview, number) => {
                    self.follow = number;
                    self.receiver = None;
                    self.failed = None;
                    self.follows = source.map(|s| (s, preview));
                }
                InMsg::Used(mut upload) => {
                    self.out = self.out.saturating_sub(1);
                    upload.map();
                    self.free.push(upload);
                }
                InMsg::Poll => {
                    let reply = self.poll();
                    self.out += usize::from(reply.picture.is_some());
                    if tx.send(reply).is_err() {
                        return;
                    }
                }
            }
        }
    }

    fn poll(&mut self) -> InReply {
        let follow = self.follow;
        let none = |connected| InReply {
            follow,
            picture: None,
            connected,
        };
        let Some((source, preview)) = &self.follows else {
            return none(Ok(false));
        };
        if self.receiver.is_none() {
            if let Some((at, why)) = &self.failed
                && at.elapsed() < RETRY
            {
                return none(Err(why.clone()));
            }
            match ndi::Receiver::new(source, *preview) {
                Ok(receiver) => self.receiver = Some(receiver),
                Err(e) => {
                    self.failed = Some((Instant::now(), e.clone()));
                    return none(Err(e));
                }
            }
        }
        let Some(receiver) = &mut self.receiver else {
            return none(Ok(false));
        };
        let connected = receiver.connected();
        // With every buffer still at the GPU the picture stays with NDI,
        // which gives the newest at the next poll.
        let _ = self.device.poll(wgpu::PollType::Poll);
        self.free.retain(|u| !u.lost());
        let ready = self.free.iter().position(Upload::mapped);
        if ready.is_none() && self.free.len() + self.out >= BUFFERS {
            return none(Ok(connected));
        }
        let Some(picture) = receiver.picture(Duration::ZERO) else {
            return none(Ok(connected));
        };
        let size = (picture.width, picture.height);
        let limit = self.device.limits().max_texture_dimension_2d;
        if size.0 == 0 || size.1 == 0 || size.0.max(size.1) > limit {
            return none(Err(format!(
                "NDI\u{ae} picture of {}×{}: this GPU takes up to {limit}×{limit}",
                size.0, size.1
            )));
        }
        // Of another size: those that are here go, the others when they
        // come back.
        self.free.retain(|u| (u.width, u.height) == size);
        let mut upload = match self.free.iter().position(Upload::mapped) {
            Some(i) => self.free.swap_remove(i),
            None => Upload::new(&self.device, size.0, size.1),
        };
        match upload.write(&picture) {
            Ok(()) => InReply {
                follow,
                picture: Some(upload),
                connected: Ok(true),
            },
            Err(e) => none(Err(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buffer whose map never reports, or fails, is given up for another.
    #[test]
    fn a_lost_buffer_is_given_up() {
        let Ok(gpu) = lsr_gpu::GpuContext::headless() else {
            return;
        };
        let mut upload = Upload::new(&gpu.device, 4, 4);
        assert!(upload.mapped() && !upload.lost());
        upload.buffer.unmap();
        upload.map();
        // The callback writes a state nobody reads.
        upload.state = Arc::new(AtomicU8::new(MAPPING));
        assert!(!upload.mapped() && !upload.lost());
        upload.since -= lsr_gpu::MAP_LOST * 2;
        assert!(upload.lost());
        upload.state = Arc::new(AtomicU8::new(FAILED));
        assert!(upload.lost());
    }

    /// 60 a second from a show at 120 is every other frame, though the
    /// frames come a little early or late; a pause does not store up a
    /// burst.
    #[test]
    fn pictures_are_sent_at_the_rate_and_not_faster() {
        let mut op = NdiOut {
            pass: match lsr_gpu::GpuContext::headless() {
                Ok(gpu) => FullscreenPass::new(
                    &gpu.device,
                    "t",
                    wgpu::TextureFormat::Rgba8Unorm,
                    1,
                    "",
                    "return textureSample(in0, samp, uv);",
                ),
                Err(_) => return,
            },
            link: None,
            capture: None,
            spare: Vec::new(),
            waiting: None,
            recorded: false,
            pending: false,
            due: None,
            sent: None,
            last: None,
            status: String::new(),
            error: None,
        };
        let start = Instant::now();
        let at = |ms: f64| start + Duration::from_secs_f64(ms / 1000.0);
        let mut count = |from: f64, frames: u32, fps: f64| {
            (0..frames)
                .filter(|i| {
                    let jitter = if i % 3 == 0 { 0.6 } else { 0.0 };
                    op.is_due(at(from + f64::from(*i) * 1000.0 / fps + jitter), (60, 1))
                })
                .count()
        };
        let sent = count(0.0, 240, 120.0);
        assert!((119..=121).contains(&sent), "{sent} of 240");
        let sent = count(5000.0, 60, 60.0);
        assert!((59..=60).contains(&sent), "{sent} of 60");
    }
}
