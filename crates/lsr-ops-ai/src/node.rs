//! The AI operator: sends its input to an AI Host through a [`Link`] and
//! shows results through the Output Governor (FR-A6).
//!
//! Each cook (render thread) it scales the input to the model size into a
//! small RGBA8 texture and records an asynchronous copy of it; finished
//! copies go to the link's mailbox; a newer result is uploaded into one of
//! two textures (the other keeps the previous result); and the governor
//! pass draws the output at the project frame rate from the input, the
//! previous and the newest result. Diffusion's `control` and `style` images
//! go the same way when a model uses them: scaled like the input and stacked
//! under it in one texture, so one copy holds the images of one frame. None of it waits (rule 1) and, once the
//! textures exist, none of it allocates (rule 2).
//!
//! Offline (`lasair render`), frame `i` shows the result for frame
//! `i - 1`'s input, waited for, like Analyze: deterministic for a
//! deterministic model.

use std::fmt::Write as _;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use lsr_ai::link::{
    Extras, FrameInfo, FrameParams, Link, LinkConfig, LinkState, ModelSpec, NoResult, PVal,
};
use lsr_ai::router::Route;
use lsr_ai::supervisor::Supervisor;
use lsr_gpu::capture::Capture;
use lsr_gpu::engine::{CookCtx, DatInputs, GpuOp, Params};
use lsr_gpu::fullscreen::FullscreenPass;

use crate::schemas::{
    Kind, PROMPTS, control_input_index, negative_input_index, prompt_input_index, style_input_index,
};
use crate::text::wired_prompt;

/// How often the status line is refreshed.
const STATUS_EVERY: Duration = Duration::from_millis(500);
/// A result older than this many AI intervals is stale (`passthrough`).
const STALE_INTERVALS: f64 = 3.0;
/// Offline: longest wait for a result.
const OFFLINE_WAIT: Duration = Duration::from_secs(120);
/// Motion field resolution for `flow`.
const FLOW_SIZE: (u32, u32) = (64, 36);
/// A refused model file is checked again after this long (it may have been
/// converted meanwhile).
const RECHECK_EVERY: Duration = Duration::from_secs(2);

/// Before what is wrong with the node's wiring or host, at the end of the
/// status line (the app's AI badge splits the line here).
pub const NOTE: &str = " · note: ";

const PREP: &str = "return textureSample(in0, samp, uv);";

const GOVERN: &str = r#"
    let mode = params.v[0].x;
    let t = params.v[0].y;
    let has = params.v[0].z;
    let has_prev = params.v[0].w;
    let effect = params.v[1].x;
    let fresh = params.v[1].y;
    let src = textureSample(in0, samp, uv);
    let cur = textureSample(in2, samp, uv);
    let prev = textureSample(in1, samp, uv);
    let f = textureSample(in3, samp, uv).xy;
    if (has < 0.5 || (mode > 2.5 && fresh < 0.5)) {
        let l = dot(src.rgb, vec3f(0.299, 0.587, 0.114));
        return vec4f(mix(src.rgb, vec3f(l * 0.8, l * 0.9, l * 1.1), effect), src.a);
    }
    if (mode < 0.5 || mode > 2.5 || has_prev < 0.5) {
        return cur;
    }
    if (mode < 1.5) {
        return mix(prev, cur, t);
    }
    let a = textureSample(in1, samp, uv - t * f);
    let b = textureSample(in2, samp, uv + (1.0 - t) * f);
    return mix(a, b, t);
"#;

/// Block matching between the previous (in0) and newest (in1) result: for
/// each texel, the displacement `d` such that content at `uv` in the newest
/// was at `uv - d` in the previous one.
const FLOW: &str = r#"
    let step = params.v[0].x;
    let px = params.v[0].yz;
    var best = 1e9;
    var bd = vec2f(0.0);
    for (var j = -6; j <= 6; j++) {
        for (var i = -6; i <= 6; i++) {
            let d = vec2f(f32(i), f32(j)) * step;
            var sad = 0.0;
            for (var y = -1; y <= 1; y++) {
                for (var x = -1; x <= 1; x++) {
                    let o = vec2f(f32(x), f32(y)) * px;
                    let p = textureSampleLevel(in0, samp, uv + o - d, 0.0).rgb;
                    let q = textureSampleLevel(in1, samp, uv + o, 0.0).rgb;
                    sad += dot(abs(p - q), vec3f(1.0));
                }
            }
            sad += length(d) * 0.5;
            if (sad < best) {
                best = sad;
                bd = d;
            }
        }
    }
    return vec4f(bd, 0.0, 1.0);
"#;

const PROMPT_TEXT: [&str; PROMPTS] = [
    "prompts.0.text",
    "prompts.1.text",
    "prompts.2.text",
    "prompts.3.text",
];
const PROMPT_WEIGHT: [&str; PROMPTS] = [
    "prompts.0.weight",
    "prompts.1.weight",
    "prompts.2.weight",
    "prompts.3.weight",
];
const PROMPT_PARAM: [(&str, &str); PROMPTS] = [
    ("prompt1", "weight1"),
    ("prompt2", "weight2"),
    ("prompt3", "weight3"),
    ("prompt4", "weight4"),
];
/// String parameters sent as they are, by kind.
const DIFFUSION_STRINGS: [(&str, &str); 3] =
    [("negative", "negative"), ("rcfg", "rcfg"), ("lora", "lora")];

/// Number parameters of Diffusion as (parameter, key, lowest, highest). The
/// range is the schema's: an expression or a binding can leave it, and the
/// host refuses the whole frame then.
const DIFFUSION_NUMBERS: [(&str, &str, f32, f32); 7] = [
    ("strength", "strength", 0.0, 1.0),
    ("guidance", "guidance", 0.0, 10.0),
    ("delta", "delta", 0.0, 2.0),
    ("similarity", "similarity", 0.0, 1.0),
    ("lora_weight", "lora_weight", 0.0, 2.0),
    ("control_strength", "control_scale", 0.0, 2.0),
    ("style_strength", "style_scale", 0.0, 2.0),
];
const STEPS: (i64, i64) = (1, 4);

/// `v` within `lo..=hi`; not a number is `lo`.
fn within(v: f32, lo: f32, hi: f32) -> PVal {
    PVal::F(f64::from(if v.is_nan() { lo } else { v.clamp(lo, hi) }))
}

/// What the extra images lack: a picture without a model, or the reverse.
fn mismatches(wired: Extras, takes: Extras) -> [(bool, &'static str); 4] {
    [
        (
            wired.control && !takes.control,
            "control is wired, but ControlNet names no model",
        ),
        (
            takes.control && !wired.control,
            "ControlNet is set, but no picture comes into control",
        ),
        (
            wired.style && !takes.style,
            "style is wired, but Style Model names no model",
        ),
        (
            takes.style && !wired.style,
            "Style Model is set, but no picture comes into style",
        ),
    ]
}

/// The parameters that decide the link's configuration, as last applied.
#[derive(Debug, Default, PartialEq)]
struct Applied {
    route: String,
    model: String,
    adapter: String,
    task: String,
    size: (u32, u32),
    in_flight: u32,
    budget_ms: f64,
    controlnet: String,
    style_model: String,
}

impl Applied {
    /// The extra images the models in use take.
    fn takes(&self) -> Extras {
        Extras {
            control: !self.controlnet.is_empty(),
            style: !self.style_model.is_empty(),
        }
    }
}

/// The path sent to the host for a model, or why the model is refused.
type Resolved = Result<Option<String>, String>;

/// Resolving a model that needs the disk: an ONNX model ID (its folder may
/// hold `model.onnx`) or a model from outside the catalogue, whose files are
/// checked ([`lsr_ai::models::check_local_model`]). Live it runs on a worker
/// thread; the result is kept per adapter and model, so a frame spent
/// waiting for it or showing its refusal touches no disk. A node has one for
/// each of its models.
enum PathCheck {
    Running {
        adapter: String,
        model: String,
        rx: mpsc::Receiver<Resolved>,
    },
    Done {
        adapter: String,
        model: String,
        result: Resolved,
        at: Instant,
    },
}

pub struct AiOp {
    kind: Kind,
    supervisor: &'static Supervisor,
    link: Option<Link>,
    applied: Applied,
    /// A model in use is outside the catalogue (no licence record).
    outside: bool,
    /// Of the model, the ControlNet and the style model.
    path_checks: [Option<PathCheck>; 3],
    error: Option<String>,
    prep: FullscreenPass,
    govern: FullscreenPass,
    flow: FullscreenPass,
    flow_tex: Option<wgpu::Texture>,
    send: Option<wgpu::Texture>,
    /// With extra images: the input and them, one under the other.
    stack: Option<wgpu::Texture>,
    capture: Option<Capture>,
    /// The extra images `capture` copies with the input.
    captured: Extras,
    /// The extra images that are wired and give a picture.
    wired: Extras,
    /// Two result textures: `results[cur]` is the newest.
    results: [Option<wgpu::Texture>; 2],
    cur: usize,
    have: u32,
    seen: u64,
    latest_at: Option<Instant>,
    params: FrameParams,
    texts: [Arc<str>; PROMPTS],
    strings: [Arc<str>; 3],
    /// The LoRA's path as the host gets it: relative to the project folder.
    lora: Arc<str>,
    /// Offline: a mismatch of the extra images was logged.
    warned: bool,
    status: String,
    status_at: Option<Instant>,
    /// Offline: the sequence number of the frame sent last.
    offline_sent: Option<u64>,
}

impl std::fmt::Debug for AiOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiOp")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

pub fn create(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    kind: Kind,
    supervisor: &'static Supervisor,
) -> Box<dyn GpuOp> {
    Box::new(AiOp::new(device, format, kind, supervisor))
}

fn texture(
    device: &wgpu::Device,
    label: &str,
    (w, h): (u32, u32),
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: w.max(1),
            height: h.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

/// A model given as an id resolves to its folder in the model cache; one
/// given as a path (or a built-in) is used as it is. For an ONNX model ID
/// it reads the disk, so live it runs only through [`resolve`] on a worker.
fn model_path(adapter: &str, model: &str) -> Option<String> {
    if adapter == "builtin" || model.is_empty() {
        return None;
    }
    let p = std::path::Path::new(model);
    if p.is_absolute() || model.contains('/') || model.contains('\\') {
        return Some(model.to_owned());
    }
    let dir = lsr_ai::models::model_dir(model);
    // An ONNX model folder holds `model.onnx`.
    let onnx = dir.join("model.onnx");
    Some(
        if adapter == "onnx" && onnx.exists() {
            onnx
        } else {
            dir
        }
        .to_string_lossy()
        .into_owned(),
    )
}

/// Where `model` resolves to, after the file check of a model from outside
/// the catalogue. Reads the disk: off the render thread when live.
fn resolve(adapter: &str, model: &str) -> Resolved {
    let path = model_path(adapter, model);
    if outside_catalogue(adapter, model)
        && let Some(p) = &path
    {
        lsr_ai::models::check_local_model(std::path::Path::new(p))?;
    }
    Ok(path)
}

/// A model the catalogue does not pin (a path, or an ID it does not have):
/// it has no licence record and no hash, so its files are checked before
/// anything is sent to a host. Built-ins and streaming video services name
/// no file.
fn outside_catalogue(adapter: &str, model: &str) -> bool {
    !matches!(adapter, "builtin" | "video.v2v")
        && !model.is_empty()
        && lsr_ai::models::catalogue().get(model).is_none()
}

impl AiOp {
    fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        kind: Kind,
        supervisor: &'static Supervisor,
    ) -> Self {
        let empty: Arc<str> = Arc::from("");
        Self {
            kind,
            supervisor,
            link: None,
            applied: Applied::default(),
            outside: false,
            path_checks: [None, None, None],
            error: None,
            prep: FullscreenPass::new(
                device,
                "ai.prep",
                wgpu::TextureFormat::Rgba8Unorm,
                1,
                "",
                PREP,
            ),
            govern: FullscreenPass::new(device, "ai.govern", format, 4, "", GOVERN),
            flow: FullscreenPass::new(
                device,
                "ai.flow",
                wgpu::TextureFormat::Rgba16Float,
                2,
                "",
                FLOW,
            ),
            flow_tex: None,
            send: None,
            stack: None,
            capture: None,
            captured: Extras::default(),
            wired: Extras::default(),
            results: [None, None],
            cur: 0,
            have: 0,
            seen: 0,
            latest_at: None,
            params: FrameParams::with_capacity(32),
            texts: std::array::from_fn(|_| empty.clone()),
            strings: std::array::from_fn(|_| empty.clone()),
            lora: empty.clone(),
            warned: false,
            status: String::with_capacity(320),
            status_at: None,
            offline_sent: None,
        }
    }

    fn adapter_and_task<'a>(&self, p: &Params<'a>) -> (&'a str, &'a str) {
        match self.kind {
            Kind::Diffusion => ("diffusion.sd", ""),
            Kind::Model => (p.str("adapter"), p.str("task")),
            Kind::Vision(task) => ("onnx", task),
            Kind::Video => ("video.v2v", ""),
        }
    }

    /// The ControlNet and the style model the node names; empty for none.
    fn extra_models<'a>(&self, p: &Params<'a>) -> (&'a str, &'a str) {
        match self.kind {
            Kind::Diffusion => (p.str("controlnet"), p.str("style_model")),
            Kind::Model | Kind::Vision(_) | Kind::Video => ("", ""),
        }
    }

    /// The options `model.load` is sent.
    fn load_options(&self, p: &Params<'_>) -> serde_json::Value {
        let (_, task) = self.adapter_and_task(p);
        let (controlnet, style_model) = self.extra_models(p);
        let mut options = serde_json::Map::new();
        for (key, value) in [
            ("task", task),
            ("controlnet", controlnet),
            ("ip_adapter", style_model),
        ] {
            if !value.is_empty() {
                options.insert(key.into(), value.into());
            }
        }
        if self.kind == Kind::Vision("generic") {
            options.insert(
                "input".into(),
                serde_json::json!({
                    "name": p.str("input_name"),
                    "layout": p.str("layout"),
                }),
            );
        }
        serde_json::Value::Object(options)
    }

    /// The path to send for `model`: `Ok(None)` while it is being resolved
    /// (live, on a worker thread); offline it is resolved here, since an
    /// offline render waits for its frames anyway. A refusal is kept for
    /// [`RECHECK_EVERY`], then checked again (the file may have been
    /// converted meanwhile).
    fn resolved(
        check: &mut Option<PathCheck>,
        adapter: &str,
        model: &str,
        offline: bool,
    ) -> Result<Option<Option<String>>, String> {
        if !(adapter == "onnx" || outside_catalogue(adapter, model)) {
            // No disk involved.
            return Ok(Some(model_path(adapter, model)));
        }
        let now = Instant::now();
        match &*check {
            Some(PathCheck::Done {
                adapter: a,
                model: m,
                result,
                at,
            }) if a == adapter
                && m == model
                && (result.is_ok() || now.duration_since(*at) < RECHECK_EVERY) =>
            {
                return result.clone().map(Some);
            }
            Some(PathCheck::Running {
                adapter: a,
                model: m,
                rx,
            }) if a == adapter && m == model => {
                let result = match rx.try_recv() {
                    Ok(r) => r,
                    Err(mpsc::TryRecvError::Empty) => return Ok(None),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        Err("the model file check stopped unexpectedly".to_owned())
                    }
                };
                *check = Some(PathCheck::Done {
                    adapter: adapter.to_owned(),
                    model: model.to_owned(),
                    result: result.clone(),
                    at: now,
                });
                return result.map(Some);
            }
            _ => {}
        }
        if offline {
            let result = resolve(adapter, model);
            *check = Some(PathCheck::Done {
                adapter: adapter.to_owned(),
                model: model.to_owned(),
                result: result.clone(),
                at: now,
            });
            return result.map(Some);
        }
        let (tx, rx) = mpsc::channel();
        let (a, m) = (adapter.to_owned(), model.to_owned());
        std::thread::Builder::new()
            .name("lsr-ai-model-check".into())
            .spawn(move || {
                let _ = tx.send(resolve(&a, &m));
            })
            .map_err(|e| format!("cannot check the model file: {e}"))?;
        *check = Some(PathCheck::Running {
            adapter: adapter.to_owned(),
            model: model.to_owned(),
            rx,
        });
        Ok(None)
    }

    /// Re-configures the link when a parameter that decides it changed.
    /// Compares in place, so a steady frame allocates nothing. `Ok(false)`:
    /// the model is still being resolved, and nothing was sent to a host
    /// yet. While it is, or while it stays refused, a frame reads no disk
    /// and allocates nothing beyond the error it returns.
    fn configure(&mut self, p: &Params<'_>, offline: bool) -> Result<bool, String> {
        let (adapter, task) = self.adapter_and_task(p);
        let size = (
            p.i64("width").clamp(8, 2048) as u32,
            p.i64("height").clamp(8, 2048) as u32,
        );
        let in_flight = p.i64("in_flight").clamp(1, 4) as u32;
        let budget = f64::from(p.f32("budget_ms"));
        let (controlnet, style_model) = self.extra_models(p);
        let a = &self.applied;
        if self.link.is_some()
            && a.route == p.str("route")
            && a.model == p.str("model")
            && a.adapter == adapter
            && a.task == task
            && a.size == size
            && a.in_flight == in_flight
            && a.budget_ms == budget
            && a.controlnet == controlnet
            && a.style_model == style_model
        {
            return Ok(true);
        }
        let model = p.str("model");
        // The host finds the ControlNet and the style model itself; their
        // files are checked here like the model's.
        let models = [model, controlnet, style_model];
        let [path, control_path, style_path] = std::array::from_fn(|i| {
            Self::resolved(&mut self.path_checks[i], adapter, models[i], offline)
        });
        let (Some(path), Some(_), Some(_)) = (path?, control_path?, style_path?) else {
            return Ok(false);
        };
        let route = Route::parse(p.str("route"))?;
        let outside = models.iter().any(|m| outside_catalogue(adapter, m));
        let applied = Applied {
            route: p.str("route").to_owned(),
            model: model.to_owned(),
            adapter: adapter.to_owned(),
            task: task.to_owned(),
            size,
            in_flight,
            budget_ms: budget,
            controlnet: controlnet.to_owned(),
            style_model: style_model.to_owned(),
        };
        let config = LinkConfig {
            route,
            model: ModelSpec {
                model_id: model.to_owned(),
                adapter: adapter.to_owned(),
                path,
                options: self.load_options(p),
            },
            realtime_vendor: matches!(self.kind, Kind::Diffusion | Kind::Video)
                .then(|| "nvidia".to_owned()),
            in_flight,
            budget_ms: budget,
            max_size: size,
            extras: applied.takes(),
        };
        match &self.link {
            Some(link) => link.set_config(config),
            None => self.link = Some(Link::new(self.supervisor, config)),
        }
        self.applied = applied;
        self.outside = outside;
        Ok(true)
    }

    /// Fills the per-frame parameters in place. A text wired into a prompt
    /// input or the negative takes that parameter's place while it is not
    /// blank. Allocates only when a text changes.
    fn frame_params(&mut self, p: &Params<'_>, dats: DatInputs<'_>) {
        let wired = |input: Option<usize>| wired_prompt(input.and_then(|i| dats.get(i)));
        let set_text = |slot: &mut Arc<str>, text: &str| {
            if &**slot != text {
                *slot = Arc::from(text);
            }
        };
        match self.kind {
            Kind::Diffusion | Kind::Video => {
                for (i, (prompt, weight)) in PROMPT_PARAM.iter().enumerate() {
                    let input = prompt_input_index(self.kind).map(|first| first + i);
                    let text = wired(input).unwrap_or_else(|| p.str(prompt));
                    set_text(&mut self.texts[i], text);
                    self.params
                        .set(PROMPT_TEXT[i], PVal::S(self.texts[i].clone()));
                    self.params
                        .set(PROMPT_WEIGHT[i], within(p.f32(weight), 0.0, 1.0));
                }
                self.params.set("seed", PVal::I(p.i64("seed").max(0)));
            }
            Kind::Model | Kind::Vision(_) => {}
        }
        if self.kind == Kind::Diffusion {
            for (i, (param, key)) in DIFFUSION_STRINGS.iter().enumerate() {
                let input = negative_input_index(self.kind).filter(|_| *param == "negative");
                let text = wired(input).unwrap_or_else(|| p.str(param));
                if *param == "lora" && *text != *self.strings[i] {
                    self.lora = match text.trim() {
                        "" => Arc::from(""),
                        path => Arc::from(p.resolve(path).to_string_lossy()),
                    };
                }
                set_text(&mut self.strings[i], text);
                let sent = match *param {
                    "lora" => &self.lora,
                    _ => &self.strings[i],
                };
                self.params.set(key, PVal::S(sent.clone()));
            }
            for (param, key, lo, hi) in DIFFUSION_NUMBERS {
                self.params.set(key, within(p.f32(param), lo, hi));
            }
            let steps = p.i64("steps").clamp(STEPS.0, STEPS.1);
            self.params.set("steps", PVal::I(steps));
        }
        if self.kind == Kind::Vision("generic") {
            let (m, s) = (p.vec4("mean"), p.vec4("std"));
            for (i, key) in ["mean.r", "mean.g", "mean.b"].iter().enumerate() {
                self.params.set(key, PVal::F(f64::from(m[i])));
            }
            for (i, key) in ["std.r", "std.g", "std.b"].iter().enumerate() {
                self.params.set(key, PVal::F(f64::from(s[i])));
            }
        }
    }

    /// Draws the input with the waiting effect (no result will come).
    fn govern_blocked(&mut self, ctx: &mut CookCtx<'_>) -> Result<(), String> {
        let input = ctx.input_or_black(0).clone();
        let black = ctx.black;
        self.govern.draw(
            ctx.device,
            ctx.queue,
            ctx.encoder,
            &[&input, black, black, black],
            &[
                [0.0, 1.0, 0.0, 0.0],
                [ctx.params.f32("effect"), 0.0, 0.0, 0.0],
            ],
            ctx.output,
        );
        Ok(())
    }

    fn refresh_status(&mut self, now: Instant) {
        if self
            .status_at
            .is_some_and(|t| now.duration_since(t) < STATUS_EVERY)
        {
            return;
        }
        self.status_at = Some(now);
        let Some(link) = &self.link else { return };
        let outside = self.outside;
        let (wired, takes) = (self.wired, self.applied.takes());
        let s = &mut self.status;
        s.clear();
        link.with_status(|st| {
            let host = st.target.as_ref().map(lsr_ai::router::Target::host_name);
            let _ = match &st.state {
                LinkState::Running => write!(
                    s,
                    "{} · {:.1} AI fps · {:.0} ms{}{}",
                    host.as_deref().unwrap_or("?"),
                    st.ai_fps,
                    st.latency_ms,
                    if st.realtime { "" } else { " · interactive" },
                    st.vram_mb.map(|v| format!(" · {v} MB")).unwrap_or_default(),
                ),
                LinkState::Routing => write!(s, "routing…"),
                LinkState::Loading => {
                    write!(s, "{}: loading the model…", host.as_deref().unwrap_or("?"))
                }
                LinkState::Waiting(why) => write!(s, "waiting: {why}"),
            };
            // A host that refuses the frames is still connected.
            if let (LinkState::Running, Some(e)) = (&st.state, &st.error) {
                let _ = write!(s, " · {e}");
            }
            if st.cost_usd > 0.0 {
                let _ = write!(s, " · ${:.2}", st.cost_usd);
            }
            if outside {
                s.push_str(" · model outside the catalogue, no licence record");
            }
            let mut separator = NOTE;
            let too_old = (
                st.extras_left_out,
                "this host needs a newer AI Host to take control and style pictures",
            );
            for (on, note) in mismatches(wired, takes).into_iter().chain([too_old]) {
                if on {
                    s.push_str(separator);
                    s.push_str(note);
                    separator = "; ";
                }
            }
        });
    }
}

impl GpuOp for AiOp {
    fn cook(&mut self, ctx: &mut CookCtx<'_>) -> Result<(), String> {
        let offline = ctx.params.mode().is_offline();
        if ctx.params.str("model").trim().is_empty() {
            // No host is asked for a model without a name.
            if self.link.take().is_some() {
                // A later model starts afresh: its results count from 0.
                self.applied = Applied::default();
                (self.send, self.capture) = (None, None);
                (self.seen, self.have, self.offline_sent) = (0, 0, None);
                self.latest_at = None;
            }
            self.error = None;
            if offline {
                return Err("Model is empty: name the model to run".into());
            }
            self.status.clear();
            self.status
                .push_str("choose a model: a name or a file's path in Model");
            return self.govern_blocked(ctx);
        }
        match self.configure(&ctx.params, offline) {
            Ok(true) => {}
            Ok(false) => {
                self.status.clear();
                self.status.push_str("checking the model file…");
                self.error = None;
                return self.govern_blocked(ctx);
            }
            Err(e) => {
                self.error = Some(e.clone());
                return Err(e);
            }
        }
        self.frame_params(&ctx.params, ctx.dat_inputs);
        let size = self.applied.size;
        let extra_inputs = [control_input_index(self.kind), style_input_index(self.kind)];
        let has = |i: Option<usize>| i.is_some_and(|i| matches!(ctx.inputs.get(i), Some(Some(_))));
        self.wired = Extras {
            control: has(extra_inputs[0]),
            style: has(extra_inputs[1]),
        };
        let takes = self.applied.takes();
        // Live, the status line says it; a render has none.
        if offline && !self.warned {
            for (_, note) in mismatches(self.wired, takes).iter().filter(|m| m.0) {
                log::warn!("AI node: {note}");
                self.warned = true;
            }
        }
        // An image that is not wired, or that no model uses, costs nothing.
        let extras = Extras {
            control: self.wired.control && takes.control,
            style: self.wired.style && takes.style,
        };
        if self.captured != extras
            || self
                .send
                .as_ref()
                .is_none_or(|t| (t.width(), t.height()) != size)
        {
            self.send = Some(texture(
                ctx.device,
                "ai.send",
                size,
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            ));
            let stacked = (size.0, size.1 * (1 + extras.count() as u32));
            self.stack = (!extras.is_empty()).then(|| {
                texture(
                    ctx.device,
                    "ai.stack",
                    stacked,
                    wgpu::TextureFormat::Rgba8Unorm,
                    wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
                )
            });
            self.capture = Some(Capture::new(ctx.device, stacked.0, stacked.1, 3));
            self.captured = extras;
        }
        let link = self.link.as_ref().expect("configured");
        let capture = self.capture.as_mut().expect("capture");

        // Hand finished copies of the input to the link.
        if offline && capture.busy() {
            let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
        }
        if capture.ready() {
            let row = size.0 as usize * 4;
            let frame = FrameInfo {
                width: size.0,
                height: size.1,
                timestamp_us: (ctx.time * 1e6) as u64,
                extras,
            };
            let mut fill = |px: &mut [u8]| {
                capture.poll(ctx.device, |r, y| {
                    px[y as usize * row..][..row].copy_from_slice(r);
                });
            };
            if offline {
                self.offline_sent = Some(link.offer_blocking(frame, &self.params, &mut fill));
            } else {
                // Busy mailbox: this frame is dropped, the newest goes next.
                let _ = link.offer(frame, &self.params, &mut fill);
            }
        }

        // Newest result, uploaded into the texture that is not the newest.
        let mut got: Option<Instant> = None;
        {
            let (device, queue) = (ctx.device, ctx.queue);
            let (cur, results, have) = (&mut self.cur, &mut self.results, &mut self.have);
            let mut up = |out: &lsr_ai::link::OutSlot| {
                let (w, h) = (out.width, out.height);
                let next = 1 - *cur;
                if results[next]
                    .as_ref()
                    .is_none_or(|t| (t.width(), t.height()) != (w, h))
                {
                    results[next] = Some(texture(
                        device,
                        "ai.result",
                        (w, h),
                        wgpu::TextureFormat::Rgba8Unorm,
                        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    ));
                }
                let tex = results[next].as_ref().expect("result texture");
                queue.write_texture(
                    tex.as_image_copy(),
                    &out.pixels,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(w * 4),
                        rows_per_image: None,
                    },
                    tex.size(),
                );
                *cur = next;
                *have = (*have + 1).min(2);
                got = Some(out.at.unwrap_or_else(Instant::now));
            };
            match (offline, self.offline_sent) {
                (true, Some(seq)) => {
                    match link.wait_result(seq, OFFLINE_WAIT, &mut up) {
                        Ok(()) => {
                            self.seen = link.result_seq();
                            // Live, the status line says so and the show goes
                            // on; a file must not quietly lack them.
                            if link.with_status(|s| s.extras_left_out) {
                                return Err(
                                    "the AI host is too old to take the control and style \
                                     pictures: update the AI Host on that machine, or unwire them"
                                        .into(),
                                );
                            }
                        }
                        // Refused by policy (Sovereign mode, spend cap):
                        // the render goes on with the passthrough picture.
                        Err(NoResult::Blocked) => {
                            self.offline_sent = None;
                            return self.govern_blocked(ctx);
                        }
                        Err(NoResult::Unreachable(why)) => {
                            return Err(format!(
                                "no AI host can run this node ({why}). Start or configure an \
                                 AI host for route `{}` (the AI Hosts window, `[[ai.hosts]]` \
                                 in the project, or `LSR_AI_HOST_CMD` for the local host), or \
                                 change the node's route",
                                self.applied.route
                            ));
                        }
                        Err(NoResult::Lost(why)) => {
                            return Err(format!(
                                "the AI host was lost before it answered this frame ({why}); \
                                 render again once it is back"
                            ));
                        }
                        Err(NoResult::Refused(why)) => {
                            return Err(format!("the AI host refused the frame: {why}"));
                        }
                        Err(NoResult::TimedOut(why)) => {
                            return Err(format!("the AI host gave no result: {why}"));
                        }
                    }
                }
                (true, None) => {}
                (false, _) => {
                    link.take(&mut self.seen, &mut up);
                }
            }
        }
        if got.is_some() {
            self.latest_at = got;
        }

        // Copy this frame's input for the host, with its extra images.
        let input = ctx.input_or_black(0).clone();
        let send = self.send.as_ref().expect("send texture");
        let sent = [
            Some(0),
            extra_inputs[0].filter(|_| extras.control),
            extra_inputs[1].filter(|_| extras.style),
        ];
        for (place, i) in (0..).zip(sent.into_iter().flatten()) {
            self.prep.draw(
                ctx.device,
                ctx.queue,
                ctx.encoder,
                &[ctx
                    .inputs
                    .get(i)
                    .and_then(Option::as_ref)
                    .unwrap_or(ctx.black)],
                &[],
                send,
            );
            if let Some(stack) = &self.stack {
                let mut to = stack.as_image_copy();
                to.origin.y = place * size.1;
                ctx.encoder
                    .copy_texture_to_texture(send.as_image_copy(), to, send.size());
            }
        }
        self.capture
            .as_mut()
            .expect("capture")
            .record(ctx.encoder, self.stack.as_ref().unwrap_or(send));

        // Govern.
        let now = Instant::now();
        let mode = match ctx.params.str("policy") {
            "hold" => 0.0,
            "flow" => 2.0,
            "passthrough" => 3.0,
            _ => 1.0,
        };
        let fps = link.with_status(|s| s.ai_fps);
        let interval = if fps > 0.0 { 1.0 / fps } else { 0.1 };
        let age = self
            .latest_at
            .map_or(f64::INFINITY, |t| now.duration_since(t).as_secs_f64());
        let t = if offline {
            1.0
        } else {
            (age / interval).clamp(0.0, 1.0) as f32
        };
        let fresh = age < interval * STALE_INTERVALS;
        if mode == 2.0 && got.is_some() && self.have == 2 {
            let flow = self.flow_tex.get_or_insert_with(|| {
                texture(
                    ctx.device,
                    "ai.flow",
                    FLOW_SIZE,
                    wgpu::TextureFormat::Rgba16Float,
                    wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                )
            });
            let (prev, cur) = (
                self.results[1 - self.cur].as_ref().expect("previous"),
                self.results[self.cur].as_ref().expect("newest"),
            );
            let px = [1.0 / cur.width() as f32, 1.0 / cur.height() as f32];
            self.flow.draw(
                ctx.device,
                ctx.queue,
                ctx.encoder,
                &[prev, cur],
                &[[0.01, px[0] * 2.0, px[1] * 2.0, 0.0]],
                flow,
            );
        }
        let black = ctx.black;
        let newest = self.results[self.cur].as_ref().unwrap_or(black);
        let previous = if self.have == 2 {
            self.results[1 - self.cur].as_ref().unwrap_or(black)
        } else {
            black
        };
        let flow = if mode == 2.0 {
            self.flow_tex.as_ref().unwrap_or(black)
        } else {
            black
        };
        self.govern.draw(
            ctx.device,
            ctx.queue,
            ctx.encoder,
            &[&input, previous, newest, flow],
            &[
                [mode, t, f32::from(self.have > 0), f32::from(self.have == 2)],
                [ctx.params.f32("effect"), f32::from(fresh), 0.0, 0.0],
            ],
            ctx.output,
        );
        if !offline {
            self.refresh_status(now);
        }
        self.error = None;
        Ok(())
    }

    fn after_submit(&mut self) {
        if let Some(c) = &mut self.capture {
            c.after_submit();
        }
    }

    fn status(&self) -> Option<&str> {
        (!self.status.is_empty()).then_some(self.status.as_str())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use lsr_core::dat::{Dat, Table};
    use lsr_core::graph::{Edit, Network, Node, NodeId, Param};
    use lsr_core::registry::{ParamKind, Registry};

    use super::*;

    fn gpu() -> Option<lsr_gpu::GpuContext> {
        let gpu = lsr_gpu::GpuContext::headless().ok();
        let required = std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0");
        assert!(
            gpu.is_some() || !required,
            "LSR_REQUIRE_GPU is set but there is no GPU adapter"
        );
        gpu
    }

    /// The ControlNet and the style model are load options (changing one
    /// configures the link again), their strengths go with each frame, and
    /// their files are checked like the model's.
    #[test]
    fn extra_models_are_load_options_and_checked() {
        let Some(gpu) = gpu() else { return };
        let sup: &'static Supervisor = Box::leak(Box::new(Supervisor::new()));
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut reg = Registry::default();
        crate::register(&mut reg);
        let mut op = AiOp::new(&gpu.device, format, Kind::Diffusion, sup);
        let mut net = Network::default();
        let id = net.alloc_id();
        let node = Node::new(id, "ai.diffusion", "node1");
        net.apply(&reg, Edit::AddNode { node }).unwrap();
        let set = |net: &mut Network, param: &str, value: serde_json::Value| {
            let edit = Edit::SetParam {
                node: id,
                param: param.into(),
                value: Some(Param::constant(value)),
            };
            net.apply(&reg, edit).unwrap();
        };
        let sig = HashMap::new();
        macro_rules! params {
            () => {
                Params::new(&net, &reg, &sig, id)
            };
        }
        assert_eq!(op.load_options(&params!()), serde_json::json!({}));
        assert_eq!(op.configure(&params!(), true), Ok(true));
        assert_eq!(op.applied.takes(), Extras::default());

        // An id goes to the host as it is; the project's catalogue has no
        // such model, so the status will say it has no licence record.
        set(&mut net, "controlnet", "edges-for-tests".into());
        set(&mut net, "style_model", "/no/such/adapter".into());
        set(&mut net, "control_strength", 1.5.into());
        assert_eq!(
            op.load_options(&params!()),
            serde_json::json!({"controlnet": "edges-for-tests", "ip_adapter": "/no/such/adapter"})
        );
        assert_eq!(op.configure(&params!(), true), Ok(true));
        assert!(op.applied.takes().control && op.applied.takes().style && op.outside);
        op.frame_params(&params!(), DatInputs::default());
        assert_eq!(op.params.get("control_scale"), Some(&PVal::F(1.5)));
        let style = f64::from(0.6f32);
        assert_eq!(op.params.get("style_scale"), Some(&PVal::F(style)));

        // Out of range or not, the host gets numbers it takes.
        for (param, _, lo, hi) in DIFFUSION_NUMBERS {
            let schema = reg.get("ai.diffusion").unwrap();
            let schema = schema.params.iter().find(|p| p.name == param).unwrap();
            let (min, max) = (Some(lo.into()), Some(hi.into()));
            assert_eq!(schema.kind, ParamKind::Float { min, max }, "{param}");
        }
        assert_eq!(within(9.0, 0.0, 2.0), PVal::F(2.0));
        assert_eq!(within(f32::NEG_INFINITY, 0.0, 2.0), PVal::F(0.0));
        assert_eq!(within(f32::NAN, 1.0, 2.0), PVal::F(1.0));

        // A LoRA's path is relative to the project folder.
        let project = std::env::temp_dir().join("lsr-lora-project");
        for (text, want) in [
            ("ink.safetensors", project.join("ink.safetensors")),
            (" ", "".into()),
        ] {
            set(&mut net, "lora", text.into());
            let params = params!().with_project_dir(Some(&project));
            op.frame_params(&params, DatInputs::default());
            let want = PVal::S(want.to_string_lossy().into());
            assert_eq!(op.params.get("lora"), Some(&want));
        }

        // A pickle-format file is refused, live from a worker thread.
        let dir = std::env::temp_dir().join(format!("lsr-pickle-extra-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for param in ["controlnet", "style_model"] {
            let file = dir.join(format!("{param}.bin"));
            std::fs::write(&file, b"x").unwrap();
            set(&mut net, param, file.to_string_lossy().into());
            let start = Instant::now();
            let error = loop {
                match op.configure(&params!(), false) {
                    Ok(ready) => assert!(!ready, "{param} was accepted"),
                    Err(e) => break e,
                }
                assert!(start.elapsed() < Duration::from_secs(5), "{param}");
                std::thread::sleep(Duration::from_millis(1));
            };
            assert!(error.contains(&format!("{param}.bin")), "{error}");
            set(&mut net, param, "".into());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every text input of an operator takes its parameter's place while its
    /// text is not blank; a table does not. A frame whose texts did not
    /// change keeps the strings it has (rule 2).
    #[test]
    fn wired_texts_take_their_parameters_place() {
        let Some(gpu) = gpu() else { return };
        let sup: &'static Supervisor = Box::leak(Box::new(Supervisor::new()));
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut reg = Registry::default();
        crate::register(&mut reg);
        for (type_id, kind) in [
            ("ai.diffusion", Kind::Diffusion),
            ("ai.video_model", Kind::Video),
        ] {
            let mut op = AiOp::new(&gpu.device, format, kind, sup);
            let mut net = Network::default();
            let id = net.alloc_id();
            let node = Node::new(id, type_id, "node1");
            net.apply(&reg, Edit::AddNode { node }).unwrap();
            // The parameter, the host's key and the input of each text.
            let prompts = prompt_input_index(kind).unwrap();
            let mut texts: Vec<(&str, &str, usize)> = (0..PROMPTS)
                .map(|i| (PROMPT_PARAM[i].0, PROMPT_TEXT[i], prompts + i))
                .collect();
            texts.extend(negative_input_index(kind).map(|i| ("negative", "negative", i)));
            for (param, ..) in &texts {
                let edit = Edit::SetParam {
                    node: id,
                    param: (*param).into(),
                    value: Some(Param::constant(format!("{param} set").into())),
                };
                net.apply(&reg, edit).unwrap();
            }
            let sig = HashMap::new();
            let params = Params::new(&net, &reg, &sig, id);
            let source = NodeId(99);
            let inputs = crate::schemas::schema(type_id).inputs.len();
            let sent = |op: &AiOp, key| match op.params.get(key) {
                Some(PVal::S(s)) => s.clone(),
                other => panic!("{key}: {other:?}"),
            };
            for (_, wired, input) in &texts {
                let mut sources = vec![None; inputs];
                sources[*input] = Some(source);
                for (dat, taken) in [
                    (Dat::text(" by wire\n"), true),
                    (Dat::text(" \n"), false),
                    (Dat::table(Table::parse("a,b", ',')), false),
                ] {
                    let dats = HashMap::from([(source, dat)]);
                    op.frame_params(&params, DatInputs::new(&sources, &dats));
                    for (param, key, _) in &texts {
                        let got = sent(&op, key);
                        if taken && key == wired {
                            assert_eq!(&*got, "by wire", "{key}");
                        } else {
                            assert_eq!(*got, format!("{param} set"), "{key}");
                        }
                    }
                    let before: Vec<_> = texts.iter().map(|t| sent(&op, t.1)).collect();
                    op.frame_params(&params, DatInputs::new(&sources, &dats));
                    for (t, before) in texts.iter().zip(&before) {
                        assert!(Arc::ptr_eq(before, &sent(&op, t.1)), "{}", t.1);
                    }
                }
            }
        }
    }
}
