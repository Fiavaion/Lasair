//! A reference AI Host in Rust: protocol v1 with the built-in models only
//! (`builtin.invert`, `builtin.echo`, `builtin.extras`, …). Engine tests and
//! CI use it to drive the client, supervisor and AI nodes without Python or
//! model weights, including killing it mid-run (PT-9). The real host is
//! `ai-host/`.
//!
//! Run as `lsr-ai-refhost --listen 127.0.0.1:0 [--token T] [--parent-pid P]
//! [--fake-vendor V] [--delay-ms N]` (or the token in `LSR_AI_HOST_TOKEN`);
//! it prints `lsr-ai-host listening on <addr>` like the Python host.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::client::MAX_LINE;
use crate::hmac;
use crate::protocol::{AUX_INLINE, PROTOCOL_VERSION, codes};
use crate::ring::FrameRing;

/// The longest line before the session is open (the handshake is small).
const PRE_OPEN_LINE: usize = 4096;
/// How long a connection may wait between reads before its session is open.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The models this host runs. `builtin.stt_echo` answers `audio.transcribe`.
const BUILTINS: [&str; 5] = [
    "builtin.echo",
    "builtin.extras",
    "builtin.invert",
    "builtin.prompts",
    "builtin.stt_echo",
];

/// Options of a reference host.
#[derive(Debug, Clone, Default)]
pub struct RefHostOptions {
    pub token: Option<String>,
    pub vendor: Option<String>,
    /// Added to every frame, to model a slow GPU.
    pub delay: Duration,
    /// Acts like a host from before `aux_payload`: it does not list
    /// `aux-inline` and does not read the extra images on the socket.
    pub no_aux_inline: bool,
}

/// Serves sessions on `listener` until the process ends. Without a token in
/// `opts`, the host takes `LSR_AI_HOST_TOKEN` as the Python host does (the
/// supervisor passes a local host its token there).
pub fn serve(listener: TcpListener, mut opts: RefHostOptions) {
    if opts.token.is_none() {
        opts.token = std::env::var("LSR_AI_HOST_TOKEN")
            .ok()
            .filter(|t| !t.is_empty());
    }
    let opts = Arc::new(opts);
    let started = Instant::now();
    let frames = Arc::new(AtomicU64::new(0));
    for conn in listener.incoming().flatten() {
        let opts = opts.clone();
        let frames = frames.clone();
        std::thread::spawn(move || session(conn, &opts, started, &frames));
    }
}

fn reply(id: &Value, result: Result<Value, (i64, String)>) -> Value {
    match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err((code, message)) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        }
    }
}

fn write(w: &Mutex<TcpStream>, msg: &Value, payload: Option<&[u8]>) {
    let mut msg = msg.clone();
    if let Some(p) = payload {
        msg["payload"] = json!(p.len());
    }
    let mut line = serde_json::to_vec(&msg).expect("json");
    line.push(b'\n');
    let mut w = w.lock().expect("writer");
    let _ = w.write_all(&line);
    if let Some(p) = payload {
        let _ = w.write_all(p);
    }
}

/// A frame's result and output pixels (inline), or an error code and message.
type FrameOutcome = Result<(Value, Option<Vec<u8>>), (i64, String)>;

struct Job {
    id: Value,
    params: Value,
    pixels: Option<Vec<u8>>,
}

fn session(conn: TcpStream, opts: &RefHostOptions, started: Instant, frames: &AtomicU64) {
    let _ = conn.set_nodelay(true);
    let Ok(w) = conn.try_clone() else { return };
    let writer = Arc::new(Mutex::new(w));
    let ring: Arc<Mutex<Option<FrameRing>>> = Arc::default();
    let models: Arc<Mutex<Vec<String>>> = Arc::default();
    let (jobs, rx) = channel::<Job>();
    // Frames run in order on their own thread so health stays answered.
    let worker = {
        let writer = writer.clone();
        let ring = ring.clone();
        let models = models.clone();
        let delay = opts.delay;
        let aux_inline = !opts.no_aux_inline;
        std::thread::spawn(move || {
            for job in rx {
                let t0 = Instant::now();
                std::thread::sleep(delay);
                let mut ring = ring.lock().expect("ring");
                let r = frame(
                    &job,
                    ring.as_mut(),
                    &models.lock().expect("models"),
                    aux_inline,
                );
                let host_ms = t0.elapsed().as_secs_f64() * 1e3;
                match r {
                    Ok((mut result, out)) => {
                        result["host_ms"] = json!(host_ms);
                        write(&writer, &reply(&job.id, Ok(result)), out.as_deref());
                    }
                    Err(e) => write(&writer, &reply(&job.id, Err(e)), None),
                }
            }
        })
    };
    // Until the session is open: short lines, no payloads, a deadline.
    let _ = conn.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let mut reader = BufReader::new(conn);
    let mut line = Vec::new();
    let mut open = false;
    // The client's and this host's nonces once `session.hello` was answered.
    let mut nonces: Option<([u8; hmac::NONCE_LEN], [u8; hmac::NONCE_LEN])> = None;
    loop {
        line.clear();
        let limit = if open { MAX_LINE } else { PRE_OPEN_LINE };
        match (&mut reader)
            .take(limit as u64 + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) | Err(_) => break,
            Ok(n) if n > limit => break,
            Ok(_) => {}
        }
        let Ok(msg) = serde_json::from_slice::<Value>(&line) else {
            break;
        };
        let id = msg["id"].clone();
        let p = msg["params"].clone();
        let pixels = match msg["payload"].as_u64() {
            Some(_) if !open => break,
            Some(n) => {
                let mut buf = vec![0; n as usize];
                if reader.read_exact(&mut buf).is_err() {
                    break;
                }
                Some(buf)
            }
            None => None,
        };
        let method = msg["method"].as_str().unwrap_or_default();
        if !open && method != "session.hello" && method != "session.open" {
            write(
                &writer,
                &reply(
                    &id,
                    Err((codes::UNAUTHORIZED, "open a session first".into())),
                ),
                None,
            );
            continue;
        }
        let r: Result<Value, (i64, String)> = match method {
            "session.hello" => {
                let client_nonce = p["client_nonce"]
                    .as_str()
                    .and_then(hmac::from_hex::<{ hmac::NONCE_LEN }>);
                if open || nonces.is_some() {
                    Err((-32600, "session.hello was already sent".into()))
                } else if p["protocol_version"] != PROTOCOL_VERSION {
                    Err((
                        codes::VERSION_MISMATCH,
                        format!("host speaks {PROTOCOL_VERSION}"),
                    ))
                } else if let Some(cn) = client_nonce {
                    let Ok(hn) = hmac::nonce() else { break };
                    nonces = Some((cn, hn));
                    let proof = opts
                        .token
                        .as_deref()
                        .map(|t| hmac::to_hex(&hmac::proof(t, hmac::HOST_LABEL, &cn, &hn)));
                    Ok(json!({
                        "protocol_version": PROTOCOL_VERSION,
                        "host_nonce": hmac::to_hex(&hn),
                        "auth": proof.is_some(),
                        "host_proof": proof,
                    }))
                } else {
                    Err((-32602, "client_nonce must be 32 hex digits".into()))
                }
            }
            "session.open" => {
                let proved = match (&opts.token, nonces) {
                    (_, None) => false,
                    (None, Some(_)) => true,
                    (Some(t), Some((cn, hn))) => {
                        let want = hmac::proof(t, hmac::CLIENT_LABEL, &cn, &hn);
                        let got = p["client_proof"]
                            .as_str()
                            .and_then(hmac::from_hex::<32>)
                            .unwrap_or_default();
                        hmac::ct_eq(&got, &want)
                    }
                };
                if open {
                    Err((-32600, "session already open".into()))
                } else if !proved {
                    // No second guess on the same connection.
                    write(
                        &writer,
                        &reply(
                            &id,
                            Err((
                                codes::UNAUTHORIZED,
                                "send session.hello, then prove the token".into(),
                            )),
                        ),
                        None,
                    );
                    break;
                } else if p["protocol_version"] != PROTOCOL_VERSION {
                    Err((
                        codes::VERSION_MISMATCH,
                        format!("host speaks {PROTOCOL_VERSION}"),
                    ))
                } else {
                    let kind = p["transport"]["kind"].as_str().unwrap_or_default();
                    let mut r = Ok(());
                    if kind == "shm" {
                        match FrameRing::open(
                            p["transport"]["ring_path"].as_str().unwrap_or_default(),
                        ) {
                            Ok(opened) => *ring.lock().expect("ring") = Some(opened),
                            Err(e) => r = Err((codes::UNSUPPORTED, e.to_string())),
                        }
                    }
                    r.map(|()| {
                        open = true;
                        json!({
                            "session_id": format!("ref-{}", std::process::id()),
                            "protocol_version": PROTOCOL_VERSION,
                            "host_name": "lsr-ai-refhost",
                            "host_version": env!("CARGO_PKG_VERSION"),
                            "transport": kind,
                            "codec": if kind == "inline" { json!("rgba8") } else { Value::Null },
                        })
                    })
                }
            }
            "host.capabilities" => {
                let vendor = opts.vendor.clone().unwrap_or_else(|| "cpu".into());
                let mut caps = json!({
                    "vendor": vendor,
                    "devices": [{"name": "reference", "vendor": vendor, "vram_mb": null}],
                    "vram_mb": null,
                    "runtimes": ["cpu-reference"],
                    "transports": ["shm", "inline"],
                    "adapters": ["builtin", "diffusion.sd"],
                    "models": BUILTINS,
                });
                if !opts.no_aux_inline {
                    caps["features"] = json!([AUX_INLINE]);
                }
                Ok(caps)
            }
            "host.health" => Ok(json!({
                "uptime_s": started.elapsed().as_secs_f64(),
                "frames_processed": frames.load(Ordering::Acquire),
                "loaded_models": *models.lock().expect("models"),
                "queue_depth": 0,
                "gpu_mem_mb": null,
            })),
            "model.load" => {
                let m = p["model_id"].as_str().unwrap_or_default().to_owned();
                if BUILTINS.contains(&m.as_str()) {
                    let mut models = models.lock().expect("models");
                    if !models.contains(&m) {
                        models.push(m.clone());
                    }
                    Ok(
                        json!({"model_id": m, "load_ms": 0.0, "adapter": "builtin", "device": "cpu"}),
                    )
                } else {
                    Err((codes::UNKNOWN_MODEL, format!("unknown model {m:?}")))
                }
            }
            "model.unload" => {
                let m = p["model_id"].as_str().unwrap_or_default();
                models.lock().expect("models").retain(|x| x != m);
                Ok(Value::Null)
            }
            "frame.submit" => {
                frames.fetch_add(1, Ordering::AcqRel);
                let _ = jobs.send(Job {
                    id,
                    params: p,
                    pixels,
                });
                continue;
            }
            "audio.transcribe" => {
                let m = p["model_id"].as_str().unwrap_or_default();
                if m != "builtin.stt_echo" || !models.lock().expect("models").iter().any(|x| x == m)
                {
                    Err((codes::UNKNOWN_MODEL, format!("model {m:?} not loaded")))
                } else {
                    match &pixels {
                        Some(pcm) if pcm.len() % 4 == 0 => Ok(json!({
                            "seq": p["seq"],
                            "text": describe_audio(pcm, p["sample_rate"].as_u64().unwrap_or(0)),
                            "language": null,
                            "host_ms": 0.0,
                        })),
                        _ => Err((-32602, "a payload of f32le samples is needed".into())),
                    }
                }
            }
            "frame.cancel" | "session.close" => Ok(Value::Null),
            other => Err((-32601, format!("unknown method {other:?}"))),
        };
        write(&writer, &reply(&id, r), None);
        if open {
            let _ = reader.get_ref().set_read_timeout(None);
        }
        if method == "session.close" {
            break;
        }
    }
    drop(jobs);
    let _ = worker.join();
}

/// The extra images of a frame, by name.
type ExtraImages = Vec<(String, Vec<u8>)>;

/// The frame's extra images on the socket: those `aux_payload` names, each
/// `len` bytes, after the input in the payload.
fn inline_extras(p: &Value, pixels: &[u8], len: usize) -> Result<ExtraImages, (i64, String)> {
    let invalid = |why: &str| (-32602, why.to_owned());
    let names: Vec<String> = match &p["aux_payload"] {
        Value::Null => vec![],
        names => serde_json::from_value(names.clone())
            .map_err(|_| invalid("aux_payload must be a list of names"))?,
    };
    if (1..names.len()).any(|i| names[..i].contains(&names[i])) {
        return Err(invalid("aux_payload repeats a name"));
    }
    if !names.is_empty() && pixels.len() != len * (1 + names.len()) {
        return Err(invalid(
            "the payload does not hold the input and its extra images",
        ));
    }
    let image = |i: usize| pixels[len * i..][..len].to_vec();
    Ok((1..).zip(names).map(|(i, n)| (n, image(i))).collect())
}

fn frame(
    job: &Job,
    ring: Option<&mut FrameRing>,
    models: &[String],
    aux_inline: bool,
) -> FrameOutcome {
    let p = &job.params;
    let model = p["model_id"].as_str().unwrap_or_default();
    if !models.iter().any(|m| m == model) {
        return Err((codes::UNKNOWN_MODEL, format!("model {model:?} not loaded")));
    }
    // As the diffusion adapter does with a number out of its range.
    let strength = p["params"]["strength"].as_f64().unwrap_or(0.0);
    if !(0.0..=1.0).contains(&strength) {
        return Err((-32602, "strength must be a number in [0, 1]".into()));
    }
    let seq = p["seq"].as_u64().unwrap_or(0);
    let (w, h) = (
        p["width"].as_u64().unwrap_or(0),
        p["height"].as_u64().unwrap_or(0),
    );
    let len = (w * h * 4) as usize;
    let invert = model == "builtin.invert";
    // `builtin.prompts` stands in for a diffusion model in tests: it paints
    // the weighted mix of a colour per prompt, so a prompt blend shows.
    let prompted = (model == "builtin.prompts").then(|| prompt_colour(&p["params"]["prompts"]));
    let apply = |src: &[u8], extras: &ExtraImages, dst: &mut [u8]| {
        if model == "builtin.extras" {
            show_extras(src, extras, w as usize * 4, dst);
            return;
        }
        for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
            if let Some(c) = prompted {
                d.copy_from_slice(&c);
            } else if invert {
                d.copy_from_slice(&[255 - s[0], 255 - s[1], 255 - s[2], s[3]]);
            } else {
                d.copy_from_slice(s);
            }
        }
    };
    let mut result = json!({"seq": seq, "width": w, "height": h, "skipped": false});
    match (ring, &job.pixels) {
        (Some(ring), None) => {
            if p["aux_payload"].as_array().is_some_and(|a| !a.is_empty()) {
                return Err((-32602, "aux_payload is for the inline transport".into()));
            }
            let (Some(src), Some(dst)) = (p["input_slot"].as_u64(), p["output_slot"].as_u64())
            else {
                return Err((
                    codes::BAD_SLOT,
                    "shm frames need input and output slots".into(),
                ));
            };
            let count = u64::from(ring.layout().slot_count);
            if src >= count || dst >= count || len > ring.layout().frame_bytes() {
                return Err((codes::BAD_SLOT, "slot or size out of range".into()));
            }
            if ring.seq(src as u32) != seq {
                return Err((codes::BAD_SLOT, format!("slot {src} holds another frame")));
            }
            let input = ring.frame(src as u32)[..len].to_vec();
            let mut extras = vec![];
            for (name, slot) in p["aux"].as_object().into_iter().flatten() {
                match slot.as_u64().filter(|s| *s < count) {
                    Some(s) if ring.seq(s as u32) == seq => {
                        extras.push((name.clone(), ring.frame(s as u32)[..len].to_vec()));
                    }
                    _ => {
                        return Err((
                            codes::BAD_SLOT,
                            format!("aux slot `{name}` is out of range or holds another frame"),
                        ));
                    }
                }
            }
            apply(&input, &extras, &mut ring.frame_mut(dst as u32)[..len]);
            ring.set_seq(dst as u32, seq);
            result["output_slot"] = json!(dst);
            Ok((result, None))
        }
        (_, Some(pixels)) => {
            let extras = if aux_inline {
                inline_extras(p, pixels, len)?
            } else {
                vec![]
            };
            if pixels.len() != len * (1 + extras.len()) {
                return Err((codes::BAD_SLOT, "frame size does not match".into()));
            }
            let mut out = vec![0; len];
            apply(&pixels[..len], &extras, &mut out);
            Ok((result, Some(out)))
        }
        _ => Err((codes::BAD_SLOT, "frame size does not match".into())),
    }
}

/// What `builtin.extras` draws: rows 0, 3, 6, … of the input, rows 1, 4, …
/// of the `control` image and rows 2, 5, … of the `style` image, each at its
/// own place; an image the frame did not bring is opaque black.
fn show_extras(input: &[u8], extras: &ExtraImages, row: usize, dst: &mut [u8]) {
    let extra = |name: &str| extras.iter().find(|e| e.0 == name).map(|e| e.1.as_slice());
    let images = [Some(input), extra("control"), extra("style")];
    for (y, out) in dst.chunks_exact_mut(row.max(1)).enumerate() {
        match images[y % 3] {
            Some(px) => out.copy_from_slice(&px[y * row..][..row]),
            None => out.as_chunks_mut::<4>().0.fill([0, 0, 0, 255]),
        }
    }
}

/// What `builtin.stt_echo` "hears" (the Python host's text, to the digit):
/// the sample count, rate and peak level.
pub fn describe_audio(pcm: &[u8], rate: u64) -> String {
    let peak = pcm
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs())
        .fold(0.0f32, f32::max);
    format!("{} samples at {rate} Hz, peak {peak:.3}", pcm.len() / 4)
}

/// The weighted mix of each prompt's colour (an FNV-1a hash of its text).
fn prompt_colour(prompts: &Value) -> [u8; 4] {
    let mut sum = [0.0f64; 3];
    let mut total = 0.0;
    for p in prompts.as_array().into_iter().flatten() {
        let w = p["weight"].as_f64().unwrap_or(0.0);
        let mut h: u32 = 0x811c_9dc5;
        for b in p["text"].as_str().unwrap_or_default().bytes() {
            h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
        }
        for (i, s) in sum.iter_mut().enumerate() {
            *s += w * f64::from((h >> (8 * i)) as u8);
        }
        total += w;
    }
    if total <= 0.0 {
        return [0, 0, 0, 255];
    }
    let c = |i: usize| (sum[i] / total).round() as u8;
    [c(0), c(1), c(2), 255]
}

/// Exits the process once `pid` is gone (checked every second), so a host
/// never outlives a crashed engine.
pub fn watch_parent(pid: u32) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(1));
            if !process_alive(pid) {
                std::process::exit(0);
            }
        }
    });
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    // `kill -0` semantics without libc: /proc is not on macOS, so ask ps.
    std::process::Command::new("ps")
        .args(["-p", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
}
