//! Client side of AI Host Protocol v1 (`docs/ai-host-protocol.md`): one
//! session with a host that is listening (the local host the supervisor
//! started, a LAN host or a cloud pod).
//!
//! Requests are pipelined: a reader thread matches responses to requests by
//! id, so several frames can be in flight while a `host.health` is answered.
//! Every call waits at most its timeout; a dead host surfaces as an error,
//! never a hang. Calls block their caller, so in the engine they run on AI
//! worker threads, never on the render thread (rule 1).

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::protocol::{
    AudioTranscribe, Capabilities, FrameCancel, FrameResult, FrameSubmit, Health, HelloInfo,
    Incoming, ModelInfo, ModelLoad, ModelRef, PROTOCOL_VERSION, Request, RpcError, SessionHello,
    SessionInfo, SessionOpen, Transport, codes,
};
use crate::ring::{FrameRing, RingLayout, default_ring_path};
use crate::{egress, hmac};

/// Per-call timeout; a hung host surfaces as an error instead of a stall.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// `model.load` may read gigabytes of weights.
pub const LOAD_TIMEOUT: Duration = Duration::from_secs(120);
/// An utterance of up to half a minute may take this long on a slow CPU.
pub const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(60);
/// Notifications kept for the UI.
const NOTES: usize = 32;
/// The longest control line, newline included (as `MAX_LINE` in the host's
/// `framing.py`).
pub const MAX_LINE: usize = 1 << 20;
/// The largest binary payload (as `MAX_PAYLOAD` in the host's `framing.py`):
/// an 8K RGBA8 frame is 132 MB.
pub const MAX_PAYLOAD: u64 = 256 << 20;

#[derive(Debug, Clone, thiserror::Error)]
pub enum ClientError {
    #[error("I/O error talking to AI host: {0}")]
    Io(String),
    #[error(transparent)]
    Rpc(#[from] RpcError),
    #[error("AI host protocol error: {0}")]
    Protocol(String),
    #[error("AI host did not answer within {0:?}")]
    Timeout(Duration),
    #[error("the AI host connection closed")]
    Disconnected,
    #[error(transparent)]
    Egress(Arc<egress::EgressError>),
}

impl From<std::io::Error> for ClientError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

impl From<egress::EgressError> for ClientError {
    fn from(e: egress::EgressError) -> Self {
        Self::Egress(Arc::new(e))
    }
}

impl ClientError {
    /// Whether the session is unusable (as opposed to one call failing).
    pub fn is_fatal(&self) -> bool {
        matches!(
            self,
            Self::Io(_) | Self::Disconnected | Self::Timeout(_) | Self::Egress(_)
        )
    }

    pub fn code(&self) -> Option<i64> {
        match self {
            Self::Rpc(e) => Some(e.code),
            _ => None,
        }
    }
}

/// How to launch a local host process (the supervisor appends the listen
/// and parent arguments, and passes the token in the environment).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCommand {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
}

impl HostCommand {
    /// `python -m lsr_ai_host` with `src` on `PYTHONPATH` (development layout).
    pub fn python_module(python: impl Into<OsString>, src: impl Into<PathBuf>) -> Self {
        Self {
            program: python.into(),
            args: vec!["-m".into(), "lsr_ai_host".into()],
            env: vec![("PYTHONPATH".into(), src.into().into_os_string())],
        }
    }
}

/// How frames travel in a session being opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramePath {
    /// A shared-memory ring of this capacity (local hosts only).
    Shm(RingLayout),
    /// Frames on the socket (LAN and cloud hosts).
    Inline,
}

type Reply = Result<(Value, Option<Vec<u8>>), ClientError>;

#[derive(Debug, Default)]
struct Shared {
    pending: Mutex<HashMap<u64, Sender<Reply>>>,
    notes: Mutex<Vec<(String, Value)>>,
    alive: AtomicBool,
}

/// A request in flight.
#[derive(Debug)]
pub struct Pending {
    rx: Receiver<Reply>,
    timeout: Duration,
}

impl Pending {
    /// Waits for the answer.
    pub fn wait(self) -> Reply {
        match self.rx.recv_timeout(self.timeout) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => Err(ClientError::Timeout(self.timeout)),
            Err(RecvTimeoutError::Disconnected) => Err(ClientError::Disconnected),
        }
    }

    /// The answer if it has arrived.
    pub fn try_take(&self) -> Option<Reply> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Some(Err(ClientError::Disconnected))
            }
        }
    }
}

/// One session with a listening host.
#[derive(Debug)]
pub struct HostClient {
    writer: Mutex<TcpStream>,
    shared: Arc<Shared>,
    next_id: AtomicU64,
    reader: Option<JoinHandle<()>>,
    ring: Option<FrameRing>,
    session: SessionInfo,
    peer: String,
}

impl HostClient {
    /// Connects to a host at `addr` (`host:port`) through the egress gate
    /// and opens a session.
    pub fn connect(addr: &str, token: Option<&str>, path: FramePath) -> Result<Self, ClientError> {
        let (host, port) = split_addr(addr)?;
        let stream = egress::connect(host, port, CALL_TIMEOUT)?;
        stream.set_nodelay(true)?;
        let shared = Arc::new(Shared {
            alive: AtomicBool::new(true),
            ..Shared::default()
        });
        let reader = {
            let stream = stream.try_clone()?;
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("lsr-ai-reader".into())
                .spawn(move || read_loop(stream, &shared))?
        };
        let mut client = Self {
            writer: Mutex::new(stream),
            shared,
            next_id: AtomicU64::new(1),
            reader: Some(reader),
            ring: None,
            session: SessionInfo::default(),
            peer: addr.to_owned(),
        };
        let client_proof = client.hello(token)?;
        // Only a host that passed the handshake learns where the ring is.
        if let FramePath::Shm(layout) = path {
            client.ring = Some(FrameRing::create(default_ring_path(), layout)?);
        }
        let transport = match &client.ring {
            Some(ring) => Transport::Shm {
                ring_path: ring.path().to_string_lossy().into_owned(),
            },
            None => Transport::Inline {
                codecs: vec!["rgba8".into()],
            },
        };
        let open = SessionOpen {
            protocol_version: PROTOCOL_VERSION.into(),
            client: format!("lasair {}", env!("CARGO_PKG_VERSION")),
            transport,
            client_proof,
        };
        client.session = client.call("session.open", &open)?;
        if client.session.protocol_version != PROTOCOL_VERSION {
            return Err(ClientError::Protocol(format!(
                "host speaks {}, this engine {PROTOCOL_VERSION}",
                client.session.protocol_version
            )));
        }
        // The host maps the ring before it answers.
        if let Some(ring) = &mut client.ring {
            ring.unlink();
        }
        Ok(client)
    }

    /// `session.hello` (PRD A81): checks the host's proof that it knows
    /// `token` and returns this engine's proof for `session.open`. The token
    /// itself never goes on the wire. With a token, a host that does not
    /// prove it (a wrong one, or one that asks for none) is refused before
    /// anything else is sent to it.
    fn hello(&self, token: Option<&str>) -> Result<Option<String>, ClientError> {
        let client_nonce = hmac::nonce()?;
        let hello: HelloInfo = self.call(
            "session.hello",
            &SessionHello {
                protocol_version: PROTOCOL_VERSION.into(),
                client_nonce: hmac::to_hex(&client_nonce),
            },
        )?;
        if hello.protocol_version != PROTOCOL_VERSION {
            return Err(ClientError::Protocol(format!(
                "host speaks {}, this engine {PROTOCOL_VERSION}",
                hello.protocol_version
            )));
        }
        let host_nonce = hmac::from_hex::<{ hmac::NONCE_LEN }>(&hello.host_nonce)
            .ok_or_else(|| ClientError::Protocol("the host sent a malformed nonce".into()))?;
        let peer = &self.peer;
        match (token, hello.auth) {
            (None, false) => Ok(None),
            (None, true) => Err(unauthorized(format!("the AI host at {peer} needs a token"))),
            (Some(_), false) => Err(unauthorized(format!(
                "the AI host at {peer} asks for no token, so it cannot prove it is the host this token is for"
            ))),
            (Some(token), true) => {
                let want = hmac::proof(token, hmac::HOST_LABEL, &client_nonce, &host_nonce);
                let got = hello
                    .host_proof
                    .as_deref()
                    .and_then(hmac::from_hex::<32>)
                    .unwrap_or_default();
                if !hmac::ct_eq(&got, &want) {
                    return Err(unauthorized(format!(
                        "the AI host at {peer} did not prove it knows the token"
                    )));
                }
                let mine = hmac::proof(token, hmac::CLIENT_LABEL, &client_nonce, &host_nonce);
                Ok(Some(hmac::to_hex(&mine)))
            }
        }
    }

    pub fn session(&self) -> &SessionInfo {
        &self.session
    }

    /// The address this session is connected to.
    pub fn peer(&self) -> &str {
        &self.peer
    }

    /// Whether the connection is still open.
    pub fn alive(&self) -> bool {
        self.shared.alive.load(Ordering::Acquire)
    }

    /// The shared-memory ring, on `shm` sessions.
    pub fn ring(&self) -> Option<&FrameRing> {
        self.ring.as_ref()
    }

    pub fn ring_mut(&mut self) -> Option<&mut FrameRing> {
        self.ring.as_mut()
    }

    /// Notifications received so far (oldest first), emptied.
    pub fn take_notes(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut *self.shared.notes.lock().expect("notes"))
    }

    /// Sends a request (with an optional binary payload) without waiting.
    pub fn send<P: Serialize>(
        &self,
        method: &str,
        params: &P,
        payload: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<Pending, ClientError> {
        if !self.alive() {
            return Err(ClientError::Disconnected);
        }
        let id = self.next_id.fetch_add(1, Ordering::AcqRel);
        let mut request = Request::new(id, method, serde_json::to_value(params).map_err(proto)?);
        request.payload = payload.map(|p| p.len() as u64);
        let mut bytes = serde_json::to_vec(&request).map_err(proto)?;
        bytes.push(b'\n');
        let (tx, rx) = channel();
        {
            let mut pending = self.shared.pending.lock().expect("pending");
            // The reader marks the connection dead and then answers what is
            // pending: a request added after that would wait out its whole
            // timeout.
            if !self.alive() {
                return Err(ClientError::Disconnected);
            }
            pending.insert(id, tx);
        }
        let written = {
            let mut w = self.writer.lock().expect("writer");
            w.write_all(&bytes)
                .and_then(|()| payload.map_or(Ok(()), |p| w.write_all(p)))
        };
        if let Err(e) = written {
            self.shared.pending.lock().expect("pending").remove(&id);
            return Err(e.into());
        }
        Ok(Pending { rx, timeout })
    }

    /// Sends one request and waits for its response.
    pub fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<R, ClientError> {
        self.call_timeout(method, params, CALL_TIMEOUT)
    }

    pub fn call_timeout<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
        timeout: Duration,
    ) -> Result<R, ClientError> {
        let (value, _) = self.send(method, params, None, timeout)?.wait()?;
        serde_json::from_value(value).map_err(proto)
    }

    pub fn capabilities(&self) -> Result<Capabilities, ClientError> {
        self.call("host.capabilities", &Value::Null)
    }

    pub fn health(&self) -> Result<Health, ClientError> {
        self.call("host.health", &Value::Null)
    }

    pub fn load_model(&self, load: &ModelLoad) -> Result<ModelInfo, ClientError> {
        self.call_timeout("model.load", load, LOAD_TIMEOUT)
    }

    /// Loads a built-in model (`builtin.invert`, `builtin.echo`).
    pub fn load_builtin(&self, model_id: &str) -> Result<ModelInfo, ClientError> {
        self.load_model(&ModelLoad {
            model_id: model_id.into(),
            adapter: "builtin".into(),
            path: None,
            options: Value::Null,
        })
    }

    pub fn unload_model(&self, model_id: &str) -> Result<(), ClientError> {
        let _: Value = self.call(
            "model.unload",
            &ModelRef {
                model_id: model_id.into(),
            },
        )?;
        Ok(())
    }

    /// Submits a frame. On `shm` sessions the input is already in its slot
    /// (stamped with `submit.seq`); on `inline` sessions `pixels` carries it.
    pub fn submit(
        &self,
        submit: &FrameSubmit,
        pixels: Option<&[u8]>,
    ) -> Result<Pending, ClientError> {
        self.send("frame.submit", submit, pixels, CALL_TIMEOUT)
    }

    /// Checks a frame answer: the result's seq and, on `shm`, the output
    /// slot's stamp must be the frame's, which catches stale or torn frames.
    pub fn check_result(
        &self,
        seq: u64,
        reply: (Value, Option<Vec<u8>>),
    ) -> Result<(FrameResult, Option<Vec<u8>>), ClientError> {
        let (value, payload) = reply;
        let result: FrameResult = serde_json::from_value(value).map_err(proto)?;
        let stamped = match (&self.ring, result.output_slot) {
            (Some(ring), Some(slot)) if slot < ring.layout().slot_count => ring.seq(slot) == seq,
            (Some(_), _) => false,
            (None, _) => payload.is_some(),
        };
        if result.seq != seq || !stamped {
            return Err(ClientError::Protocol(format!(
                "stale result for frame {seq}"
            )));
        }
        let want = result.width as usize * result.height as usize * 4;
        if let Some(p) = &payload
            && p.len() != want
        {
            return Err(ClientError::Protocol(format!(
                "frame {seq}: {} bytes for {}×{}",
                p.len(),
                result.width,
                result.height
            )));
        }
        Ok((result, payload))
    }

    /// Sends an utterance for speech-to-text: `pcm` is mono little-endian
    /// f32 samples at `request.sample_rate`.
    pub fn transcribe(
        &self,
        request: &AudioTranscribe,
        pcm: &[u8],
    ) -> Result<Pending, ClientError> {
        self.send("audio.transcribe", request, Some(pcm), TRANSCRIBE_TIMEOUT)
    }

    pub fn cancel(&self, seq: u64) -> Result<Pending, ClientError> {
        self.send("frame.cancel", &FrameCancel { seq }, None, CALL_TIMEOUT)
    }

    /// Ends the session politely.
    pub fn close(self) -> Result<(), ClientError> {
        let _: Value = self.call("session.close", &Value::Null)?;
        Ok(())
    }
}

impl Drop for HostClient {
    fn drop(&mut self) {
        if let Ok(w) = self.writer.lock() {
            let _ = w.shutdown(Shutdown::Both);
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Reads responses and notifications until the connection closes, then
/// fails every request still waiting. A line over [`MAX_LINE`] or a payload
/// over [`MAX_PAYLOAD`] closes the connection before anything of that size
/// is read or allocated.
fn read_loop(stream: TcpStream, shared: &Shared) {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut reader)
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if line.len() > MAX_LINE || line.last() != Some(&b'\n') {
            if line.len() > MAX_LINE {
                log::warn!("AI host sent a control line over {MAX_LINE} bytes: closing");
                let _ = reader.get_ref().shutdown(Shutdown::Both);
            }
            break;
        }
        let Ok(msg) = serde_json::from_slice::<Incoming>(&line) else {
            log::warn!("AI host sent a malformed line");
            break;
        };
        let payload = match msg.payload {
            Some(n) if n > MAX_PAYLOAD => {
                log::warn!("AI host announced a {n}-byte payload (limit {MAX_PAYLOAD}): closing");
                let _ = reader.get_ref().shutdown(Shutdown::Both);
                break;
            }
            Some(n) => {
                let mut buf = vec![0; n as usize];
                if reader.read_exact(&mut buf).is_err() {
                    break;
                }
                Some(buf)
            }
            None => None,
        };
        match msg.id {
            Some(id) => {
                let tx = shared.pending.lock().expect("pending").remove(&id);
                if let Some(tx) = tx {
                    let reply = match msg.error {
                        Some(e) => Err(ClientError::Rpc(e)),
                        None => Ok((msg.result.unwrap_or(Value::Null), payload)),
                    };
                    let _ = tx.send(reply);
                }
            }
            None => {
                let mut notes = shared.notes.lock().expect("notes");
                if notes.len() >= NOTES {
                    notes.remove(0);
                }
                notes.push((msg.method.unwrap_or_default(), msg.params));
            }
        }
    }
    shared.alive.store(false, Ordering::Release);
    for (_, tx) in shared.pending.lock().expect("pending").drain() {
        let _ = tx.send(Err(ClientError::Disconnected));
    }
}

/// Splits `host:port` (IPv6 hosts in brackets).
pub fn split_addr(addr: &str) -> Result<(&str, u16), ClientError> {
    let bad = || ClientError::Protocol(format!("not a host:port address: {addr}"));
    let (host, port) = addr.rsplit_once(':').ok_or_else(bad)?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port = port.parse().map_err(|_| bad())?;
    if host.is_empty() {
        return Err(bad());
    }
    Ok((host, port))
}

fn proto(e: serde_json::Error) -> ClientError {
    ClientError::Protocol(e.to_string())
}

fn unauthorized(message: String) -> ClientError {
    ClientError::Rpc(RpcError {
        code: codes::UNAUTHORIZED,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host that dies while a session is being opened: the engine knows
    /// at once, and does not wait for an answer until the call times out.
    /// (Which comes first, the request or the end, differs each time.)
    #[test]
    fn a_host_that_hangs_up_is_noticed_at_once() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        const TIMES: usize = 300;
        let host = std::thread::spawn(move || {
            for _ in 0..TIMES {
                drop(listener.accept().unwrap());
            }
        });
        for i in 0..TIMES {
            let began = std::time::Instant::now();
            assert!(HostClient::connect(&addr, None, FramePath::Inline).is_err());
            let took = began.elapsed();
            assert!(took < CALL_TIMEOUT / 2, "noticed after {took:?} (time {i})");
        }
        host.join().unwrap();
    }

    #[test]
    fn addresses_split() {
        assert_eq!(split_addr("127.0.0.1:7420").unwrap(), ("127.0.0.1", 7420));
        assert_eq!(split_addr("[::1]:80").unwrap(), ("::1", 80));
        assert_eq!(
            split_addr("studio.local:7420").unwrap(),
            ("studio.local", 7420)
        );
        assert!(split_addr("nohost").is_err());
        assert!(split_addr(":80").is_err());
    }

    /// A fake host answering `session.open` with `reply`; returns its
    /// address and, once the client closed, the bytes it read after the
    /// request line (0 when the client closed the connection).
    fn fake_host(reply: Vec<u8>) -> (String, JoinHandle<usize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (conn, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut conn = conn;
            // The client may close while this is being written.
            let _ = conn.write_all(&reply);
            conn.set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut rest = Vec::new();
            reader.read_to_end(&mut rest).map_or(usize::MAX, |n| n)
        });
        (addr, server)
    }

    /// How a fake host answers `session.hello`.
    #[derive(Clone, Copy)]
    enum Fake {
        /// Knows the token.
        Honest,
        /// Claims a token but proves it with another one.
        WrongProof,
        /// Asks for no token.
        NoAuth,
    }

    /// A fake host that runs the handshake for `token` as `mode` says and
    /// answers `session.open` if the engine's proof checks out. Returns its
    /// address and, once the client closed, every byte it received and
    /// whether a valid engine proof arrived.
    fn handshake_host(token: &'static str, mode: Fake) -> (String, JoinHandle<(Vec<u8>, bool)>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut conn = conn;
            let mut seen = Vec::new();
            let mut line = Vec::new();
            reader.read_until(b'\n', &mut line).unwrap();
            seen.extend_from_slice(&line);
            let hello: Value = serde_json::from_slice(&line).unwrap();
            let cn: [u8; hmac::NONCE_LEN] =
                hmac::from_hex(hello["params"]["client_nonce"].as_str().unwrap()).unwrap();
            let hn = hmac::nonce().unwrap();
            let host_proof = match mode {
                Fake::Honest => Some(hmac::proof(token, hmac::HOST_LABEL, &cn, &hn)),
                Fake::WrongProof => Some(hmac::proof("guess", hmac::HOST_LABEL, &cn, &hn)),
                Fake::NoAuth => None,
            };
            let reply = serde_json::json!({"jsonrpc": "2.0", "id": hello["id"], "result": {
                "protocol_version": PROTOCOL_VERSION,
                "host_nonce": hmac::to_hex(&hn),
                "auth": host_proof.is_some(),
                "host_proof": host_proof.map(|p| hmac::to_hex(&p)),
            }});
            conn.write_all(format!("{reply}\n").as_bytes()).unwrap();
            line.clear();
            let _ = reader.read_until(b'\n', &mut line);
            seen.extend_from_slice(&line);
            let mut proved = false;
            if let Ok(open) = serde_json::from_slice::<Value>(&line) {
                let want = hmac::to_hex(&hmac::proof(token, hmac::CLIENT_LABEL, &cn, &hn));
                proved = open["params"]["client_proof"] == want.as_str();
                let reply = serde_json::json!({"jsonrpc": "2.0", "id": open["id"], "result": {
                    "session_id": "fake", "protocol_version": PROTOCOL_VERSION,
                    "host_name": "fake", "host_version": "0", "transport": "inline",
                }});
                let _ = conn.write_all(format!("{reply}\n").as_bytes());
            }
            let _ = reader.read_to_end(&mut seen);
            (seen, proved)
        });
        (addr, server)
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn the_token_never_crosses_the_wire() {
        let token = "tok-5f1d9c-never-on-the-wire";
        let (addr, server) = handshake_host(token, Fake::Honest);
        let client = HostClient::connect(&addr, Some(token), FramePath::Inline).unwrap();
        drop(client);
        let (seen, proved) = server.join().unwrap();
        assert!(proved, "the engine proved it knows the token");
        assert!(contains(&seen, b"session.open"));
        assert!(!contains(&seen, token.as_bytes()), "the token was sent");
        assert!(!contains(&seen, b"\"token\""));
    }

    #[test]
    fn a_host_that_does_not_know_the_token_is_refused() {
        for mode in [Fake::WrongProof, Fake::NoAuth] {
            let (addr, server) = handshake_host("the-real-token", mode);
            let err =
                HostClient::connect(&addr, Some("the-real-token"), FramePath::Inline).unwrap_err();
            assert_eq!(err.code(), Some(codes::UNAUTHORIZED), "{err}");
            let (seen, proved) = server.join().unwrap();
            assert!(!proved);
            assert!(
                !contains(&seen, b"session.open"),
                "nothing after the hello reached an impostor"
            );
        }
    }

    #[test]
    fn a_host_that_needs_a_token_is_refused_without_one() {
        let (addr, server) = handshake_host("t", Fake::Honest);
        let err = HostClient::connect(&addr, None, FramePath::Inline).unwrap_err();
        assert_eq!(err.code(), Some(codes::UNAUTHORIZED), "{err}");
        assert!(!contains(&server.join().unwrap().0, b"session.open"));
    }

    #[test]
    fn an_oversized_payload_closes_the_connection_unallocated() {
        // Allocating this would abort the test process.
        let reply = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{}},\"payload\":{}}}\n",
            u64::MAX / 2
        );
        let (addr, server) = fake_host(reply.into_bytes());
        let started = std::time::Instant::now();
        let err = HostClient::connect(&addr, None, FramePath::Inline).unwrap_err();
        assert!(matches!(err, ClientError::Disconnected), "{err}");
        assert!(started.elapsed() < CALL_TIMEOUT, "it waited for a timeout");
        assert_eq!(
            server.join().unwrap(),
            0,
            "the client closed the connection"
        );
    }

    #[test]
    fn an_over_long_line_closes_the_connection() {
        // A line one byte over the limit, still going: the client stops
        // reading at the limit.
        let reply = vec![b' '; MAX_LINE + 1];
        let (addr, server) = fake_host(reply);
        let started = std::time::Instant::now();
        let err = HostClient::connect(&addr, None, FramePath::Inline).unwrap_err();
        assert!(matches!(err, ClientError::Disconnected), "{err}");
        assert!(started.elapsed() < CALL_TIMEOUT, "it waited for a timeout");
        assert_eq!(
            server.join().unwrap(),
            0,
            "the client closed the connection"
        );
    }
}
