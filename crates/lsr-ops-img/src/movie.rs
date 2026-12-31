//! Movie In (PRD §6): plays HAP movies (`lsr_io::video`).
//!
//! Decoding runs on the player's thread, and the cook only uploads ready
//! frames (rule 1). On devices with BC texture compression, frames upload
//! as-is; HAP Q's YCoCg becomes RGB in the shader. Without BC support, the
//! CPU decodes BC1/BC3/BC4 to RGBA (rule 6); HAP R (BC7) then reports an
//! error.
//!
//! In a 16-bit project (PRD A112) files of more than 8 bits a channel keep
//! them, uploaded as half floats. HDR movies (PQ, HLG) are turned into the
//! engine's values in the shader ([`HDR`]).
//!
//! Where the movie is in time is [`Transport`]'s business: it knows when
//! the movie was hidden and what the Stage said about its launch (PRD A97).

use lsr_core::registry::{OpFamily, OperatorSchema, ParamSchema, SocketSchema, WireType};
use lsr_gpu::engine::{CookCtx, GpuOp};
use lsr_gpu::fullscreen::FullscreenPass;
use lsr_io::video::hap::{HapFormat, HapFrame};
use lsr_io::video::{MoviePlayer, Transfer, bc};

use crate::stateful::clear;

/// Longest an offline render waits for a movie to open or a frame to
/// decode before the node reports an error (FR-H1).
const OFFLINE_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

pub fn schema() -> OperatorSchema {
    OperatorSchema {
        type_id: "img.movie_in".into(),
        family: OpFamily::Img,
        label: "Movie In".into(),
        summary: "Plays a movie or still image. HAP, HAP Alpha, HAP Q and HAP R are decoded natively and upload as GPU-compressed textures; PNG and JPEG stills load as one frame; other codecs (H.264, HEVC, ProRes, VP9 and more) decode through FFmpeg, with hardware decoding where the platform has it, in builds with FFmpeg. In a 16-bit project (`depth = 16`) files of more than 8 bits a channel keep them.".into(),
        version: 1,
        params: vec![
            ParamSchema::path("file", "File").help("Path to a movie (HAP family; H.264, HEVC, ProRes and more in builds with FFmpeg) or a PNG/JPEG still."),
            ParamSchema::toggle("play", "Play", true).help("Advance the playhead; off holds the frame at Cue."),
            ParamSchema::toggle("loop", "Loop", true).help("Restart at the end; off holds the last frame."),
            ParamSchema::float("speed", "Speed", 1.0, None, None)
                .help("Playback rate; negative plays backwards."),
            ParamSchema::float("cue", "Cue", 0.0, Some(0.0), None)
                .help("Position in seconds while stopped; playback starts from here."),
            ParamSchema::menu("size", "Size", &["native", "project"], "native")
                .help("`native` outputs at the file's resolution; `project` at the project resolution."),
            ParamSchema::menu("on_launch", "On Launch", ON_LAUNCH, "restart")
                .help("What playback does when the movie is shown again after a time in which nothing read it (its clip is launched on a Stage layer, or it is viewed again): `restart` starts at Cue, `continue` goes on where it stopped, `run_on` plays as if it had never been hidden. Not in `lasair render`, where the position follows the render's time."),
            ParamSchema::menu("hdr", "HDR Source", HDR_SOURCE, "convert")
                .help("How an HDR movie (HLG, as phones record it, or PQ) is read: `convert` gives the project's colours, with HDR reference white (203 cd/m²) at 1 and highlights above 1, which an 8-bit project clips to white; `as_stored` shows the values in the file, which look flat and grey. Other movies are not affected."),
            ParamSchema::float("launched", "Launched At", -1.0, None, None)
                .internal()
                .help("The Stage's, while the movie is a clip on a layer; leave it at −1. The show's time in seconds at which the clip was launched: a movie that restarts On Launch plays from Cue as of that time (with Legato on the layer, the time of the clip it took over from). A time still to come makes the movie wait: the clip is queued for its beat or bar."),
        ],
        inputs: vec![],
        outputs: vec![SocketSchema {
            name: "out".into(),
            wire: WireType::Img,
            optional: true,
            feedback: false,
        }],
        capabilities: vec![],
        cook_budget_us: 300,
        time_dependent: true,
        sink: false,
        grows: false,
    }
}

const HDR_SOURCE: &[&str] = &["convert", "as_stored"];

/// HDR values to the engine's: sRGB-encoded with BT.709 primaries, HDR
/// reference white (203 cd/m², ITU-R BT.2408) at 1, highlights above it.
/// HLG takes its nominal 1000 cd/m² display (system gamma 1.2, BT.2100).
/// Colours outside BT.709 clip at 0. `lsr_gpu::capture` writes PQ with the
/// inverse of this.
const HDR: &str = r#"
fn pq_light(e: vec3f) -> vec3f {
    let p = pow(clamp(e, vec3f(0.0), vec3f(1.0)), vec3f(1.0 / 78.84375));
    let n = max(p - 0.8359375, vec3f(0.0)) / (18.8515625 - 18.6875 * p);
    return 10000.0 * pow(n, vec3f(1.0 / 0.1593017578125));
}

fn hlg_light(e: vec3f) -> vec3f {
    let v = clamp(e, vec3f(0.0), vec3f(1.0));
    let low = v * v / 3.0;
    let high = (exp((v - 0.55991073) / 0.17883277) + 0.28466892) / 12.0;
    let scene = select(high, low, v <= vec3f(0.5));
    let y = dot(scene, vec3f(0.2627, 0.6780, 0.0593));
    return 1000.0 * pow(max(y, 1e-6), 0.2) * scene;
}

fn from_hdr(e: vec3f, hlg: bool) -> vec3f {
    var light: vec3f;
    if (hlg) { light = hlg_light(e); } else { light = pq_light(e); }
    let v = max(vec3f(
        dot(light, vec3f(1.660491, -0.587641, -0.072850)),
        dot(light, vec3f(-0.124550, 1.132900, -0.008349)),
        dot(light, vec3f(-0.018151, -0.100579, 1.118730)),
    ) / 203.0, vec3f(0.0));
    return select(1.055 * pow(v, vec3f(1.0 / 2.4)) - 0.055, v * 12.92, v <= vec3f(0.0031308));
}
"#;

const BODY: &str = r#"
    let c = textureSample(in0, samp, uv * params.v[0].yz);
    let mode = params.v[0].x;
    if (params.v[0].w > 0.5) {
        return vec4f(from_hdr(c.rgb, params.v[0].w > 1.5), c.a);
    }
    if (mode > 1.5) {
        return vec4f(c.rrr, 1.0);
    }
    if (mode > 0.5) {
        // HAP Q: scaled YCoCg (Co, Cg, scale, Y).
        let cocg = c.xy - vec2f(0.50196078);
        let scale = c.z * (255.0 / 8.0) + 1.0;
        let co = cocg.x / scale;
        let cg = cocg.y / scale;
        let y = c.w;
        return vec4f(y + co - cg, y + cg, y - co - cg, 1.0);
    }
    return c;
"#;

pub(crate) const ON_LAUNCH: &[&str] = &["restart", "continue", "run_on"];

/// The shortest time without a cook that counts as having been hidden: a
/// few frames missed are not a launch.
const HIDDEN: f64 = 0.1;

/// One cook, as the [`Transport`] sees it.
#[derive(Debug, Clone, Copy)]
struct Step {
    time: f64,
    frame: u64,
    offline: bool,
    play: bool,
    cue: f64,
    speed: f64,
    /// Index into [`ON_LAUNCH`].
    on_launch: usize,
    /// `launched`, when the Stage set it.
    launched: Option<f64>,
    duration: f64,
    looped: bool,
}

/// Where the movie is in time. Pure, so it is tested without a file.
#[derive(Debug, Default)]
struct Transport {
    playhead: f64,
    /// Play was on at the last cook.
    playing: bool,
    /// Time and frame of the last cook.
    last: Option<(f64, u64)>,
    /// The Stage's launch acted on last.
    launched: Option<f64>,
}

impl Transport {
    /// Advances to this cook and returns the position to show.
    fn step(&mut self, s: &Step) -> f64 {
        let (dt, hidden) = match self.last {
            Some((t, f)) => {
                let dt = (s.time - t).max(0.0);
                (dt, s.frame > f + 1 && dt > HIDDEN)
            }
            None => (0.0, false),
        };
        self.last = Some((s.time, s.frame));
        // Queued on a Stage layer: the launch is still to come.
        let waiting = s.launched.is_some_and(|l| s.time < l);
        // A launch not acted on yet. The Stage tells it a frame late, and
        // with legato it lies further back: a clip that comes back on a
        // legato layer is told the same time again, so a movie that was
        // hidden takes whatever it is told for a launch.
        if hidden {
            self.launched = None;
        }
        let launch = s.launched.filter(|l| !waiting && self.launched != Some(*l));
        self.launched = if waiting { None } else { s.launched };
        let start = !self.playing;
        self.playing = s.play;
        let run = dt * s.speed;
        self.playhead = if s.offline {
            // A function of time alone (FR-H1): Cue plus the time since
            // the start of the render's timeline, times Speed.
            if s.play {
                s.cue + s.time * s.speed
            } else {
                s.cue
            }
        } else if !s.play {
            s.cue
        } else {
            match (s.on_launch, launch) {
                (0, Some(l)) => s.cue + (s.time - l) * s.speed,
                (0, None) if waiting || hidden || start => s.cue,
                (2, _) if !start => self.playhead + run,
                (1, _) if !start && (waiting || hidden) => self.playhead,
                _ if start => s.cue,
                _ => self.playhead + run,
            }
        };
        self.playhead = if s.looped {
            self.playhead.rem_euclid(s.duration)
        } else {
            self.playhead.clamp(0.0, s.duration - 1e-6)
        };
        self.playhead
    }
}

/// The texture holding the current frame.
#[derive(Debug)]
struct Upload {
    texture: wgpu::Texture,
    /// Shader mode: 0 RGBA, 1 YCoCg, 2 single channel.
    mode: f32,
    /// Fraction of the texture covered by the picture (BC pads to 4×4).
    uv: [f32; 2],
}

#[derive(Debug)]
pub struct MovieIn {
    pass: FullscreenPass,
    bc: bool,
    path: String,
    player: Option<MoviePlayer>,
    transport: Transport,
    shown: Option<usize>,
    upload: Option<Upload>,
    rgba: Vec<u8>,
    /// The images are 16-bit: deep files keep their depth.
    deep: bool,
}

pub fn create(device: &wgpu::Device, format: wgpu::TextureFormat) -> Box<dyn GpuOp> {
    Box::new(MovieIn {
        pass: FullscreenPass::new(device, "img.movie_in", format, 1, HDR, BODY),
        bc: device
            .features()
            .contains(wgpu::Features::TEXTURE_COMPRESSION_BC),
        path: String::new(),
        player: None,
        transport: Transport::default(),
        shown: None,
        upload: None,
        rgba: Vec::new(),
        deep: format == wgpu::TextureFormat::Rgba16Float,
    })
}

fn texture(device: &wgpu::Device, w: u32, h: u32, format: wgpu::TextureFormat) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("lsr-movie-frame"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

impl MovieIn {
    /// Uploads `frame`, reusing the texture when its shape is unchanged.
    fn upload(
        &mut self,
        ctx: &CookCtx<'_>,
        frame: &HapFrame,
        w: u32,
        h: u32,
    ) -> Result<(), String> {
        let (format, mode, bytes, tw, th, rows, bpr) = if frame.format == HapFormat::Rgba8 {
            (
                wgpu::TextureFormat::Rgba8Unorm,
                0.0,
                &frame.data[..],
                w,
                h,
                h,
                w * 4,
            )
        } else if frame.format == HapFormat::Rgba16F {
            let f = wgpu::TextureFormat::Rgba16Float;
            (f, 0.0, &frame.data[..], w, h, h, w * 8)
        } else if self.bc {
            let (fmt, mode) = match frame.format {
                HapFormat::Bc1 => (wgpu::TextureFormat::Bc1RgbaUnorm, 0.0),
                HapFormat::Bc3 => (wgpu::TextureFormat::Bc3RgbaUnorm, 0.0),
                HapFormat::YCoCgBc3 => (wgpu::TextureFormat::Bc3RgbaUnorm, 1.0),
                HapFormat::Bc7 => (wgpu::TextureFormat::Bc7RgbaUnorm, 0.0),
                HapFormat::Bc4 => (wgpu::TextureFormat::Bc4RUnorm, 2.0),
                HapFormat::Rgba8 | HapFormat::Rgba16F => unreachable!("handled above"),
            };
            let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
            let bpr = bw * frame.format.block_bytes() as u32;
            (fmt, mode, &frame.data[..], bw * 4, bh * 4, bh, bpr)
        } else {
            bc::to_rgba(frame, w, h, &mut self.rgba)
                .ok_or_else(|| "HAP R (BC7) needs a GPU with BC texture compression".to_owned())?;
            (
                wgpu::TextureFormat::Rgba8Unorm,
                0.0,
                &self.rgba[..],
                w,
                h,
                h,
                w * 4,
            )
        };
        let reuse = self.upload.as_ref().is_some_and(|u| {
            u.texture.format() == format && u.texture.width() == tw && u.texture.height() == th
        });
        if !reuse {
            self.upload = Some(Upload {
                texture: texture(ctx.device, tw, th, format),
                mode,
                uv: [w as f32 / tw as f32, h as f32 / th as f32],
            });
        }
        let upload = self.upload.as_mut().expect("set above");
        upload.mode = mode;
        ctx.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &upload.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bpr),
                rows_per_image: Some(rows),
            },
            wgpu::Extent3d {
                width: tw,
                height: th,
                depth_or_array_layers: 1,
            },
        );
        Ok(())
    }
}

impl GpuOp for MovieIn {
    fn output_size(
        &self,
        p: &lsr_gpu::engine::Params<'_>,
        _input: Option<(u32, u32)>,
        _project: (u32, u32),
    ) -> Option<(u32, u32)> {
        if p.str("size") != "native" {
            return None;
        }
        if p.mode().is_offline() {
            // Offline the size is the file's from the first frame on
            // (FR-H1): wait for the header, opening the file to read it if
            // the cook has not opened it yet.
            let file = p.str("file");
            return match self.player.as_ref().filter(|_| self.path == file) {
                Some(player) => {
                    player.wait_ready(OFFLINE_WAIT);
                    player.info().map(|i| (i.width, i.height))
                }
                None if !file.is_empty() => {
                    let probe = MoviePlayer::open(p.resolve(file), self.deep);
                    probe.wait_ready(OFFLINE_WAIT);
                    probe.info().map(|i| (i.width, i.height))
                }
                None => None,
            };
        }
        let info = self.player.as_ref()?.info()?;
        Some((info.width, info.height))
    }

    fn cook(&mut self, ctx: &mut CookCtx<'_>) -> Result<(), String> {
        let p = ctx.params;
        let path = p.str("file");
        if path != self.path {
            self.path = path.to_owned();
            self.player = (!path.is_empty()).then(|| MoviePlayer::open(p.resolve(path), self.deep));
            self.shown = None;
            self.upload = None;
            self.transport.playing = false;
        }
        let offline = p.mode().is_offline();
        let Some(player) = &self.player else {
            clear(ctx.encoder, ctx.output);
            return Ok(());
        };
        if offline {
            player.wait_ready(OFFLINE_WAIT);
        }
        if let Some(e) = player.error() {
            clear(ctx.encoder, ctx.output);
            return Err(e.to_owned());
        }
        let Some(info) = player.info() else {
            clear(ctx.encoder, ctx.output);
            if offline {
                return Err(format!("the movie did not open within {OFFLINE_WAIT:?}"));
            }
            return Ok(());
        };

        let on_launch = p.str("on_launch");
        let playhead = self.transport.step(&Step {
            time: ctx.time,
            frame: ctx.frame,
            offline,
            play: p.bool("play"),
            cue: f64::from(p.f32("cue")),
            speed: f64::from(p.f32("speed")),
            on_launch: ON_LAUNCH.iter().position(|o| *o == on_launch).unwrap_or(0),
            launched: p.number("launched").filter(|l| *l >= 0.0),
            duration: info.duration.max(1e-6),
            looped: p.bool("loop"),
        });
        let index = info.frame_at(playhead);
        let (w, h) = (info.width, info.height);
        let hdr = match info.transfer {
            _ if p.str("hdr") == "as_stored" => 0.0,
            Transfer::Sdr => 0.0,
            Transfer::Pq => 1.0,
            Transfer::Hlg => 2.0,
        };
        player.request(index);
        if self.shown != Some(index) {
            // Offline every frame shows the picture for its own time.
            let frame = if offline {
                let Some(frame) = player.wait_frame(index, OFFLINE_WAIT) else {
                    clear(ctx.encoder, ctx.output);
                    return Err(player.error().map_or_else(
                        || format!("movie frame {index} did not decode within {OFFLINE_WAIT:?}"),
                        str::to_owned,
                    ));
                };
                Some(frame)
            } else {
                player.frame(index)
            };
            if let Some(frame) = frame {
                self.upload(ctx, &frame, w, h)?;
                self.shown = Some(index);
            }
        }
        let Some(upload) = &self.upload else {
            // First frame still decoding.
            clear(ctx.encoder, ctx.output);
            return Ok(());
        };
        self.pass.draw(
            ctx.device,
            ctx.queue,
            ctx.encoder,
            &[&upload.texture],
            &[[upload.mode, upload.uv[0], upload.uv[1], hdr]],
            ctx.output,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cook at `time` on frame `frame` of a playing 10-second loop.
    fn at(time: f64, frame: u64, on_launch: usize) -> Step {
        Step {
            time,
            frame,
            offline: false,
            play: true,
            cue: 1.0,
            speed: 1.0,
            on_launch,
            launched: None,
            duration: 10.0,
            looped: true,
        }
    }

    /// A transport that has played two seconds from Cue, frame after frame.
    fn played(on_launch: usize) -> Transport {
        let mut t = Transport::default();
        assert_eq!(t.step(&at(0.0, 0, on_launch)), 1.0, "starts at Cue");
        assert_eq!(
            t.step(&at(2.0, 1, on_launch)),
            3.0,
            "a slow frame is no gap"
        );
        t
    }

    #[test]
    fn a_hidden_movie_restarts_continues_or_runs_on() {
        // Not cooked from frame 1 to frame 300, five seconds later.
        assert_eq!(played(0).step(&at(7.0, 300, 0)), 1.0, "restart");
        assert_eq!(played(1).step(&at(7.0, 300, 1)), 3.0, "continue");
        assert_eq!(played(2).step(&at(7.0, 300, 2)), 8.0, "run on");
        // It plays on from there.
        let mut t = played(0);
        t.step(&at(7.0, 300, 0));
        assert_eq!(t.step(&at(7.5, 301, 0)), 1.5);
        // A few frames missed are not a launch.
        assert_eq!(played(0).step(&at(2.05, 4, 0)), 3.05);
    }

    #[test]
    fn a_queued_movie_waits_and_starts_at_its_launch() {
        let wait = |time, frame, on_launch| Step {
            launched: Some(1e18),
            ..at(time, frame, on_launch)
        };
        // Pressed at 7 s, launched by the layer at 8 s; the Stage tells
        // the launch a frame later.
        let mut t = played(0);
        assert_eq!(t.step(&wait(7.0, 300, 0)), 1.0, "prerolls at Cue");
        assert_eq!(t.step(&wait(8.0, 360, 0)), 1.0, "shown at Cue");
        let told = Step {
            launched: Some(8.0),
            ..at(8.02, 361, 0)
        };
        assert!(
            (t.step(&told) - 1.02).abs() < 1e-9,
            "counts from the launch"
        );
        let next = Step {
            launched: Some(8.0),
            ..at(8.04, 362, 0)
        };
        assert!((t.step(&next) - 1.04).abs() < 1e-9, "the launch acts once");

        // A movie that continues stays where it stopped while it waits.
        let mut t = played(1);
        assert_eq!(t.step(&wait(7.0, 300, 1)), 3.0);
        assert_eq!(t.step(&wait(8.0, 360, 1)), 3.0);
        let told = Step {
            launched: Some(8.0),
            ..at(8.02, 361, 1)
        };
        assert!((t.step(&told) - 3.02).abs() < 1e-9);

        // One that runs on does not listen to the Stage.
        let mut t = played(2);
        assert_eq!(t.step(&wait(7.0, 300, 2)), 8.0);
    }

    #[test]
    fn a_legato_launch_counts_from_the_clip_before() {
        // Never cooked before; the clip it replaces was launched at 4 s.
        let mut t = Transport::default();
        let legato = |time, frame| Step {
            launched: Some(4.0),
            ..at(time, frame, 0)
        };
        assert_eq!(t.step(&legato(7.0, 300)), 4.0, "Cue plus three seconds");
        assert_eq!(t.step(&legato(7.5, 301)), 4.5);
        // Launched again with the same origin after a wait: it acts again.
        let wait = Step {
            launched: Some(1e18),
            ..at(20.0, 900, 0)
        };
        assert_eq!(t.step(&wait), 1.0);
        assert_eq!(t.step(&legato(21.0, 901)), 8.0, "1 + 17 s, in a 10 s loop");
    }

    #[test]
    fn a_clip_that_comes_back_on_a_legato_layer_keeps_the_origin() {
        // Launched at 4 s, played, then hidden for five seconds behind
        // another clip of the layer. It comes back with the same time,
        // whether the Stage took the value away meanwhile or not.
        let legato = |time, frame| Step {
            launched: Some(4.0),
            ..at(time, frame, 0)
        };
        let mut t = Transport::default();
        assert_eq!(t.step(&legato(7.0, 300)), 4.0);
        assert_eq!(t.step(&legato(7.5, 301)), 4.5);
        assert_eq!(t.step(&legato(12.5, 600)), 9.5, "1 + 8.5 s, not Cue");
        assert_eq!(t.step(&legato(13.0, 601)), 0.0, "and loops on");
        // A movie that is only looked at again has no launch: Cue.
        let mut t = Transport::default();
        t.step(&legato(7.0, 300));
        t.step(&legato(7.5, 301));
        assert_eq!(t.step(&at(12.5, 600, 0)), 1.0);
    }

    #[test]
    fn play_off_holds_cue_and_offline_follows_time() {
        let mut t = played(0);
        let stopped = Step {
            play: false,
            ..at(2.5, 2, 0)
        };
        assert_eq!(t.step(&stopped), 1.0);
        assert_eq!(t.step(&at(3.0, 3, 0)), 1.0, "playback starts from Cue");
        assert_eq!(t.step(&at(3.5, 4, 0)), 1.5);
        let offline = Step {
            offline: true,
            launched: Some(1e18),
            ..at(4.0, 900, 0)
        };
        assert_eq!(Transport::default().step(&offline), 5.0);
        // A movie that does not loop stops on its last frame.
        let end = Step {
            looped: false,
            ..at(60.0, 2, 2)
        };
        assert!(played(2).step(&end) > 9.99);
    }
}
