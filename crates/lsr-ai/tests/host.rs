//! AI Host Protocol v1 end to end: sessions, both frame transports,
//! pipelining, typed errors and a killed host, against the Rust reference
//! host and the Python host.

mod support;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use lsr_ai::hmac;
use lsr_ai::protocol::{FrameSubmit, codes};
use lsr_ai::{ClientError, FramePath, HostClient, HostCommand, PROTOCOL_VERSION, RingLayout};
use serde_json::{Value, json};
use support::{fill, inverted, listen};

const LAYOUT: RingLayout = RingLayout {
    slot_count: 4,
    width: 64,
    height: 48,
};

fn submit(seq: u64, w: u32, h: u32) -> FrameSubmit {
    FrameSubmit {
        seq,
        timestamp_us: seq * 16_667,
        model_id: "builtin.invert".into(),
        width: w,
        height: h,
        input_slot: None,
        output_slot: None,
        aux: Default::default(),
        aux_payload: vec![],
        params: serde_json::Value::Null,
    }
}

fn frames_through_both_transports(cmd: &HostCommand) {
    let host = listen(cmd, &["--token", "t0k"]);
    // Shared memory, frames smaller than the ring.
    let mut client = HostClient::connect(&host.addr, Some("t0k"), FramePath::Shm(LAYOUT)).unwrap();
    assert_eq!(client.session().protocol_version, PROTOCOL_VERSION);
    let caps = client.capabilities().unwrap();
    assert!(caps.transports.iter().any(|t| t == "shm"));
    assert!(caps.adapters.iter().any(|a| a == "builtin"));
    client.load_builtin("builtin.invert").unwrap();
    for seq in 1..=8u64 {
        let (w, h) = (32 + seq as u32, 16);
        let len = (w * h * 4) as usize;
        let k = (seq % 2) as u32;
        let ring = client.ring_mut().unwrap();
        fill(&mut ring.frame_mut(2 * k)[..len], seq);
        ring.set_seq(2 * k, seq);
        let mut s = submit(seq, w, h);
        s.input_slot = Some(2 * k);
        s.output_slot = Some(2 * k + 1);
        let reply = client.submit(&s, None).unwrap().wait().unwrap();
        let (r, _) = client.check_result(seq, reply).unwrap();
        assert_eq!((r.width, r.height), (w, h));
        let ring = client.ring().unwrap();
        assert_eq!(
            &ring.frame(2 * k + 1)[..len],
            inverted(&ring.frame(2 * k)[..len]).as_slice(),
            "frame {seq}"
        );
    }
    // Frames on the socket.
    let inline = HostClient::connect(&host.addr, Some("t0k"), FramePath::Inline).unwrap();
    inline.load_builtin("builtin.invert").unwrap();
    let mut px = vec![0; 20 * 10 * 4];
    fill(&mut px, 5);
    let reply = inline
        .submit(&submit(1, 20, 10), Some(&px))
        .unwrap()
        .wait()
        .unwrap();
    let (_, out) = inline.check_result(1, reply).unwrap();
    assert_eq!(out.unwrap(), inverted(&px));
    // Typed errors.
    let err = HostClient::connect(&host.addr, Some("wrong"), FramePath::Inline).unwrap_err();
    assert_eq!(err.code(), Some(codes::UNAUTHORIZED), "{err}");
    let err = inline.load_builtin("no.such").unwrap_err();
    assert_eq!(err.code(), Some(codes::UNKNOWN_MODEL), "{err}");
}

#[test]
fn reference_host_frames_through_both_transports() {
    frames_through_both_transports(&support::ref_host());
}

#[test]
fn python_host_frames_through_both_transports() {
    frames_through_both_transports(&support::python_host());
}

/// A hand-driven handshake on a raw socket, as an attacker would run it.
struct Raw {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    next_id: u64,
}

impl Raw {
    fn connect(addr: &str) -> Self {
        let stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        Self {
            stream,
            reader,
            next_id: 1,
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let msg = json!({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params});
        self.next_id += 1;
        self.stream
            .write_all(format!("{msg}\n").as_bytes())
            .unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// `session.hello` with `cn`; the host's nonce and proof.
    fn hello(&mut self, cn: &[u8; hmac::NONCE_LEN]) -> ([u8; hmac::NONCE_LEN], String) {
        let r = self.call(
            "session.hello",
            json!({"protocol_version": PROTOCOL_VERSION, "client_nonce": hmac::to_hex(cn)}),
        );
        let hn = hmac::from_hex(r["result"]["host_nonce"].as_str().unwrap()).unwrap();
        (hn, r["result"]["host_proof"].as_str().unwrap().to_owned())
    }

    fn open(&mut self, proof: &str) -> Value {
        self.call(
            "session.open",
            json!({"protocol_version": PROTOCOL_VERSION, "client": "raw",
                   "transport": {"kind": "inline", "codecs": ["rgba8"]}, "client_proof": proof}),
        )
    }

    /// Whether the host hung up.
    fn closed(&mut self) -> bool {
        let mut rest = String::new();
        self.reader.read_line(&mut rest).is_ok_and(|n| n == 0)
    }
}

/// The host proves the token, refuses a wrong proof and hangs up, and a
/// recorded proof does not open a session with a fresh host nonce. The
/// token reaches the host through `LSR_AI_HOST_TOKEN`.
fn the_host_checks_the_engines_proof(mut cmd: HostCommand) {
    let token = "env-t0k";
    cmd.env.push(("LSR_AI_HOST_TOKEN".into(), token.into()));
    let host = listen(&cmd, &[]);
    let cn = hmac::nonce().unwrap();
    // A wrong token.
    let mut raw = Raw::connect(&host.addr);
    let (hn, host_proof) = raw.hello(&cn);
    let want = hmac::proof(token, hmac::HOST_LABEL, &cn, &hn);
    assert_eq!(host_proof, hmac::to_hex(&want), "the host proves the token");
    let wrong = hmac::proof("wrong", hmac::CLIENT_LABEL, &cn, &hn);
    let r = raw.open(&hmac::to_hex(&wrong));
    assert_eq!(r["error"]["code"], codes::UNAUTHORIZED, "{r}");
    assert!(raw.closed(), "the host hangs up after a wrong proof");
    // The host's own proof reflected back.
    let mut raw = Raw::connect(&host.addr);
    let (hn, _) = raw.hello(&cn);
    let reflected = hmac::proof(token, hmac::HOST_LABEL, &cn, &hn);
    let r = raw.open(&hmac::to_hex(&reflected));
    assert_eq!(r["error"]["code"], codes::UNAUTHORIZED, "{r}");
    // A good proof, recorded...
    let mut raw = Raw::connect(&host.addr);
    let (hn, _) = raw.hello(&cn);
    let recorded = hmac::to_hex(&hmac::proof(token, hmac::CLIENT_LABEL, &cn, &hn));
    let r = raw.open(&recorded);
    assert_eq!(r["result"]["protocol_version"], PROTOCOL_VERSION, "{r}");
    // ...and replayed with the same client nonce: the host's nonce is new.
    let mut raw = Raw::connect(&host.addr);
    let (hn2, _) = raw.hello(&cn);
    assert_ne!(hn, hn2);
    let r = raw.open(&recorded);
    assert_eq!(r["error"]["code"], codes::UNAUTHORIZED, "{r}");
    // Nothing but the handshake before it.
    let mut raw = Raw::connect(&host.addr);
    let r = raw.call("host.capabilities", Value::Null);
    assert_eq!(r["error"]["code"], codes::UNAUTHORIZED, "{r}");
    // The engine connects with the token from the same environment.
    let client = HostClient::connect(&host.addr, Some(token), FramePath::Inline).unwrap();
    client.capabilities().unwrap();
}

#[test]
fn reference_host_checks_the_engines_proof() {
    the_host_checks_the_engines_proof(support::ref_host());
}

#[test]
fn python_host_checks_the_engines_proof() {
    the_host_checks_the_engines_proof(support::python_host());
}

/// Health is answered while frames are in flight; several frames pipeline.
#[test]
fn requests_pipeline() {
    let host = listen(&support::ref_host(), &["--delay-ms", "60"]);
    let client = HostClient::connect(&host.addr, None, FramePath::Inline).unwrap();
    client.load_builtin("builtin.echo").unwrap();
    let px = vec![7u8; 8 * 8 * 4];
    let mut s = submit(1, 8, 8);
    s.model_id = "builtin.echo".into();
    let t0 = Instant::now();
    let a = client.submit(&s, Some(&px)).unwrap();
    s.seq = 2;
    let b = client.submit(&s, Some(&px)).unwrap();
    let health = client.health();
    let health_ms = t0.elapsed().as_millis();
    assert!(health.is_ok());
    assert!(
        health_ms < 60,
        "health waited for the frames: {health_ms} ms"
    );
    client.check_result(1, a.wait().unwrap()).unwrap();
    client.check_result(2, b.wait().unwrap()).unwrap();
}

/// A host that dies surfaces as an error at once, never a hang.
#[test]
fn a_killed_host_fails_fast() {
    let mut host = listen(&support::ref_host(), &["--delay-ms", "2000"]);
    let client = HostClient::connect(&host.addr, None, FramePath::Inline).unwrap();
    client.load_builtin("builtin.echo").unwrap();
    let mut s = submit(1, 4, 4);
    s.model_id = "builtin.echo".into();
    let pending = client.submit(&s, Some(&[0; 64])).unwrap();
    let t0 = Instant::now();
    host.child.kill().unwrap();
    let err = pending.wait().unwrap_err();
    assert!(matches!(err, ClientError::Disconnected), "{err}");
    assert!(t0.elapsed() < Duration::from_secs(2));
    assert!(!client.alive());
}
