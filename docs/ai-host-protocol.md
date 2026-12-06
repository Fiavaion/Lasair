# AI Host Protocol v2

The contract between the Lasair engine and an AI Host: the local Python host
(`ai-host/`), the same host listening on a LAN machine, or a Runpod pod running
the host's container (FR-A1, PRD §5.1). It replaces the M0 prototype (`0.1`,
`docs/spikes/d-ai-host-protocol.md`) and v1 (2026-10-30, which sent the token
in `session.open`); version strings must match exactly.

`PROTOCOL_VERSION = "2.0"`

## Connection

- **Local:** the engine's supervisor starts the host with
  `--listen 127.0.0.1:0 --parent-pid <engine>` and a fresh random token in
  the environment (`LSR_AI_HOST_TOKEN`, never on the command line, where
  other users of the machine could read it), reads the address it prints and
  connects. Frames go through a shared-memory ring (`transport.kind =
  "shm"`): a file the engine creates new (never an existing file or link)
  under a random 128-bit name in the temp directory (`/dev/shm` on Linux),
  owner-only on Unix, removed when the session ends; `transport.ring_path`
  names it. (`--connect <addr>`, where the host dials an engine that listens,
  still works for one session without a token; the engine does not use it.)
- **LAN / cloud:** the host runs `LSR_AI_HOST_TOKEN=<t> lsr-ai-host --listen
  <addr>:<port>` (`--token <t>` also works, but shows the token in the
  process list) and the engine connects to it. Frames travel on the socket
  (`transport.kind = "inline"`). A host listening on anything but loopback
  refuses to start without a token, or with one shorter than 16 characters:
  any peer that reaches the port receives a `host_proof` and can test
  guesses against it offline, so the token must be long and random (make one
  with `python -c "import secrets; print(secrets.token_urlsafe(24))"`; the
  engine's own tokens are 32 hex characters).
  The engine keeps each token per user in `hosts.toml` with the address it
  was entered for (`addr`), and uses it only with that address (PRD A76); the
  client refuses a line over 1 MiB or a payload over 256 MiB, the host's own
  limits.
- **Frames are not encrypted.** The handshake below keeps the token off the
  wire, but pixels, prompts and results travel in clear. That is acceptable on
  a LAN; reach a cloud host through an SSH or WireGuard tunnel (PRD A81).
- One TCP stream per session. `TCP_NODELAY` on both ends; the host also turns
  on TCP keepalive, so a session whose engine vanished ends within minutes.

## Handshake

Every session starts with `session.hello` and `session.open`, in that order,
before any other method (PRD A81). The token never crosses the wire: each
side proves it knows it with HMAC-SHA-256 (RFC 2104) over two fresh 16-byte
nonces from the operating system's random source.

```text
engine → session.hello { protocol_version: "2.0", client_nonce: hex(16 bytes) }
host   ← HelloInfo     { protocol_version: "2.0", host_nonce: hex(16 bytes),
                         auth: bool,                     // the host has a token
                         host_proof: hex(32 bytes) | null }
engine → session.open  { ..., client_proof: hex(32 bytes) | null }

host_proof   = HMAC-SHA-256(token, "lsr-host"   || client_nonce || host_nonce)
client_proof = HMAC-SHA-256(token, "lsr-client" || client_nonce || host_nonce)
```

The key is the token's UTF-8 bytes; the nonces enter the HMAC as raw bytes,
and travel as lower-case hex.

- The engine checks `host_proof` before it sends anything else. With a token
  it refuses a host whose proof is wrong **or** that asks for none
  (`auth: false`): a host at the wrong address cannot pass as the real one.
  Without a token it refuses a host that asks for one. Either refusal
  surfaces as `UNAUTHORIZED`. The engine creates the shared-memory ring only
  after the host has proved itself.
- The host checks `client_proof` in constant time before anything else in
  `session.open`. A wrong or missing proof is `UNAUTHORIZED` and the host
  hangs up. A recorded proof is useless: the host's nonce is new on every
  connection. The two labels differ, so the host's proof cannot be sent back
  as the engine's.
- A host without a token (only on loopback, or `--connect`) answers
  `auth: false, host_proof: null` and takes `client_proof: null`.

Until `session.open` has succeeded the host accepts only these two messages,
each on a line of at most 4 KiB with no binary payload; it drops a
connection that has not opened its session within 10 s, and holds at most 16
such connections at once: a new one evicts the one that has waited longest,
so silent connections cannot lock the engine out (it opens within one round
trip). These drops are logged below warning level, so they are not
broadcast as `host.log`. After that the limits
of [Framing](#framing) apply.

## Framing

Messages are JSON-RPC 2.0 objects, one per line (`\n`). A message may carry a
binary payload: its JSON has `"payload": <bytes>` at the top level, and exactly
that many raw bytes follow the newline. Frame messages use payloads on the
`inline` transport only; `audio.transcribe` carries its samples as a payload
on both transports (audio is small, so it never goes through the ring).

Requests may be pipelined: the engine can have several requests in flight and
the host answers each by `id`, possibly out of order (a `host.health` is
answered while a frame is being processed). Frames for one model are processed
in submission order.

The host may send **notifications** (no `id`): `host.log {level, message}`
and `model.progress {model_id, stage, fraction}`.

## Methods

| Method | Params | Result |
|---|---|---|
| `session.hello` | `SessionHello` | `HelloInfo` (see [Handshake](#handshake)) |
| `session.open` | `SessionOpen` | `SessionInfo` |
| `host.capabilities` | – | `Capabilities` |
| `host.health` | – | `Health` |
| `model.load` | `ModelLoad` | `ModelInfo` |
| `model.unload` | `{model_id}` | `null` |
| `frame.submit` | `FrameSubmit` | `FrameResult` |
| `frame.cancel` | `{seq}` | `null` |
| `audio.transcribe` | `AudioTranscribe` | `Transcript` |
| `session.close` | – | `null` |

```text
SessionHello { protocol_version: "2.0", client_nonce: str }
HelloInfo    { protocol_version: "2.0", host_nonce: str, auth: bool, host_proof: str | null }
SessionOpen  { protocol_version: "2.0", client: str,
               transport: { kind: "shm", ring_path: str } | { kind: "inline", codecs: [str] },
               client_proof: str | null }
SessionInfo  { session_id, protocol_version, host_name, host_version,
               transport: "shm" | "inline", codec: "rgba8" | "jpeg" | null }

Capabilities { vendor: "nvidia"|"amd"|"intel"|"apple"|"cpu",
               devices: [{ name: str, vendor: str, vram_mb: int|null }],
               vram_mb: int|null,                  // largest device
               runtimes: [str],                    // "torch-cuda","torch-mps","tensorrt","onnxruntime-coreml","onnxruntime-cpu","cpu-reference",...
               transports: ["shm","inline"],
               adapters: [str],                    // adapter kinds this host can run, see below
               models: [str] }                     // model ids loadable without a path (built-ins)

Health       { uptime_s, frames_processed, loaded_models: [str], queue_depth: int, gpu_mem_mb: int|null }

ModelLoad    { model_id: str, adapter: str, path: str|null, options: object }
ModelInfo    { model_id, load_ms, adapter, device: str }

FrameSubmit  { seq: u64, timestamp_us: u64, model_id: str,
               width: u32, height: u32,
               input_slot: u32|null, output_slot: u32|null,   // shm only
               aux: { <name>: slot },                          // shm: extra inputs (e.g. "control")
               params: object,                                  // per-adapter, see below
               payload?: bytes }                                // inline: input pixels follow (codec from session)
FrameResult  { seq, width, height, output_slot: u32|null, host_ms: f64,
               skipped: bool,           // the similarity filter reused the previous output
               cost_s?: f64,            // optional: seconds a metered cloud service billed since the previous result
               payload?: bytes }        // inline: output pixels follow

AudioTranscribe { seq: u64, model_id: str, sample_rate: u32,   // 8000–192000; speech models want 16000
                  params: object,                               // per-adapter, see below
                  payload: bytes }                              // mono f32 little-endian samples, both transports
Transcript      { seq, text: str, language: str|null, host_ms: f64 }
```

`audio.transcribe` (FR-A13, added to v1 on 2026-10-30, kept in v2; a host
without it answers `-32601`) runs on the model's worker in order with that model's other work,
like a frame. The engine's Speech to Text node sends one utterance per request:
it gates the input with a level threshold and sends what was said once the
speaker pauses, so a request holds at most a few tens of seconds of audio.
Adapters without speech support answer `UNSUPPORTED`.

Pixels are RGBA8, unpremultiplied, rows top to bottom, tightly packed
(`width * 4` bytes a row). On `inline` with codec `jpeg` the payload is a JPEG
(alpha is 255 on return). Aux inputs on `inline` are not supported in v1.

### Error codes

| Code | Name | Meaning |
|---|---|---|
| -32001 | `VERSION_MISMATCH` | `protocol_version` differs |
| -32002 | `UNKNOWN_MODEL` | model not loaded / unknown built-in |
| -32003 | `BAD_SLOT` | slot out of range or holds another seq |
| -32004 | `STALE_FRAME` | frame cancelled or superseded |
| -32005 | `UNAUTHORIZED` | missing or wrong token proof, a method before the session is open on a host with a token, or (raised by the engine) a host that did not prove the token |
| -32006 | `BUSY` | queue full; resubmit later |
| -32007 | `MODEL_LOAD_FAILED` | adapter missing, weights unreadable, out of memory |
| -32008 | `UNSUPPORTED` | adapter or transport not available on this host |

## Adapters and their `params`

| Adapter | Model ids | `FrameSubmit.params` |
|---|---|---|
| `builtin` | `builtin.invert`, `builtin.echo`, `builtin.stt_echo` | – (`echo` returns its input; `stt_echo` answers `audio.transcribe` with `"<n> samples at <rate> Hz, peak <p>"`; used by tests) |
| `stt.whisper` | `whisper-base`, `whisper-small` (path = the model folder; the adapter never downloads) | `audio.transcribe` only: `language: str` (ISO code, empty = detect), `task: "transcribe"\|"translate"`, `prompt: str` (initial prompt), `beam_size: int` (1–10), `vad: bool` (faster-whisper's VAD filter). Load options `device`, `compute_type` (default `auto`). Needs the `stt` extra (faster-whisper, CTranslate2: MIT). |
| `diffusion.sd` | e.g. `sd-turbo` (path = the model folder) | `prompts: [{text, weight}]`, `negative: str`, `seed: int`, `strength: f32` (0–1), `steps: int` (1–4), `guidance: f32`, `rcfg: "none"\|"self"\|"onetime"`, `delta: f32`, `similarity: f32` (0 = off, else η), `lora: [{path, weight}]` |
| `onnx` | any (path = the `.onnx` file) | `task: "generic"\|"depth"\|"segment"\|"pose"\|"flow"\|"background"\|"upscale"`, `input: {name, layout, mean, std, size}` (generic only) |
| `video.v2v` | per model; `decart/lucy-2.6` with the `cloud` extra (`options.api_key` only when `DECART_API_KEY` is not set on the host) | `prompts`, `seed` (Decart: one prompt, the highest-weight text) |

`cost_s` is sent by hosts whose adapter pays a metered service (Decart, billed
per second of generation): the engine's spend meter charges it at the host's
rate instead of the time between results. Older engines ignore it.

`prompts` is the Prompt Blend (FR-A4): the host encodes each distinct text once,
caches the embedding and uses the weighted sum (weights normalised to sum 1).

## Timing and liveness

- Every call has a read timeout of 5 s (60 s for `model.load`).
- The supervisor sends `host.health` every second; two missed answers, a
  closed socket or a dead process mean the host has failed. A local host is
  restarted (PT-9: producing frames again within 5 s); the node holds its last
  good frame meanwhile.
