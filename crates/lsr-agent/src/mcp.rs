//! The MCP server (FR-G1, A15): the agent's typed tools offered to any
//! Model Context Protocol client (Claude Code, other editors and agents).
//!
//! [`handle`] answers one JSON-RPC message (`initialize`, `ping`,
//! `tools/list`, `tools/call`); transports call it from the thread that owns
//! the workspace. Two transports: newline-delimited JSON on stdio
//! ([`read_stdio`]), and HTTP on a loopback port ([`serve_http`]: `POST
//! /mcp` with a JSON-RPC body, and `POST /api/tools/<tool>` translated into
//! the same `tools/call`).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::tools::{Agent, Output, output_text, specs};
use crate::workspace::Workspace;

/// The MCP revision this server speaks.
pub const PROTOCOL: &str = "2025-06-18";

/// Answers one message; `None` for notifications.
pub fn handle(agent: &mut Agent, ws: &mut dyn Workspace, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let method = msg
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL),
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "lasair", "version": env!("CARGO_PKG_VERSION")},
            "instructions": INSTRUCTIONS,
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({
            "tools": agent.tools().iter().map(|t| json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": t.schema,
            })).collect::<Vec<_>>()
        })),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let out = agent.call(ws, name, &args);
            Ok(match &out {
                Output::Png(png, what) => json!({
                    "content": [
                        {"type": "image", "data": base64(png), "mimeType": "image/png"},
                        {"type": "text", "text": what},
                    ]
                }),
                Output::Error(e) => {
                    json!({"content": [{"type": "text", "text": e}], "isError": true})
                }
                Output::Json(_) => {
                    json!({"content": [{"type": "text", "text": output_text(&out)}]})
                }
            })
        }
        other => Err((-32601, format!("unknown method {other}"))),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err((code, message)) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        }
    })
}

/// What the server tells a client about working with Lasair.
const INSTRUCTIONS: &str = "Lasair is a node-based real-time visual instrument. Build patches with list_ops / get_schema / create_node / connect / set_param. Changes are staged: review_changes shows them; accept_changes (when offered) applies them as one undo step and returns node errors to fix. Wire types must match (IMG→IMG, SIG→SIG, GEO→GEO). Image operators are img.*, channel (audio/control) operators sig.*, points pnt.*, meshes msh.*. Use screenshot_viewer to look at an image node. create_pack turns nodes into a reusable Pack (staged like other edits). During a show, cue turns a performer's words (`darker, slower on the next drop`) into moves of whitelisted parameters, fired on the beat.";

/// A request from a transport, with where to send the answer.
pub type Request = (Value, Sender<Option<Value>>);

/// Reads newline-delimited JSON-RPC from stdin on a thread; each message is
/// sent with a reply channel, and answers are written to stdout in order.
pub fn read_stdio() -> Receiver<Request> {
    let (tx, rx) = channel::<Request>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut out = std::io::stdout();
        for line in stdin.lock().lines().map_while(Result::ok) {
            if line.trim().is_empty() {
                continue;
            }
            let msg: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(e) => {
                    let err = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}});
                    let _ = writeln!(out, "{err}");
                    let _ = out.flush();
                    continue;
                }
            };
            let (rtx, rrx) = channel();
            if tx.send((msg, rtx)).is_err() {
                break;
            }
            if let Ok(Some(answer)) = rrx.recv() {
                let _ = writeln!(out, "{answer}");
                let _ = out.flush();
            }
        }
    });
    rx
}

/// The longest start line or header line, in bytes (without CRLF).
pub const MAX_LINE: usize = 8 << 10;
/// The most header lines a request may carry.
pub const MAX_HEADERS: usize = 100;
/// The largest request body, in bytes.
pub const MAX_BODY: usize = 16 << 20;

/// The HTTP transport's token and limits.
#[derive(Clone, Debug)]
pub struct HttpConfig {
    /// When set, every request needs `Authorization: Bearer <token>`.
    pub token: Option<String>,
    /// A connection that sends nothing for this long is dropped.
    pub idle_timeout: Duration,
    /// One request (waiting for it, reading it, writing the answer) must
    /// finish in this time, however slowly the client trickles bytes; then
    /// the connection is dropped.
    pub request_deadline: Duration,
    /// Connections served at once; more are answered 503 and closed.
    pub max_connections: usize,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            token: None,
            idle_timeout: Duration::from_secs(10),
            request_deadline: Duration::from_secs(30),
            max_connections: 32,
        }
    }
}

/// Serves on `listener`, which the caller binds to loopback:
/// `POST /mcp` (a JSON-RPC body, a JSON answer) and `POST
/// /api/tools/<tool>` (the tool's arguments as a JSON object; the answer is
/// the `tools/call` result). Each request goes through `tx`.
///
/// Browsers cannot reach it: a request with an `Origin` header, or with a
/// `Host` other than this listener's loopback address, is refused (403),
/// which stops cross-site requests and DNS rebinding. Bodies need
/// `Content-Length` (no chunked bodies) and are at most [`MAX_BODY`].
pub fn serve_http(
    listener: TcpListener,
    tx: Sender<Request>,
    config: HttpConfig,
) -> std::io::Result<()> {
    let port = listener.local_addr()?.port();
    let live = Arc::new(AtomicUsize::new(0));
    let config = Arc::new(config);
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            if live.fetch_add(1, Ordering::SeqCst) >= config.max_connections {
                live.fetch_sub(1, Ordering::SeqCst);
                // On this thread, briefly (no thread per refused client).
                let _ = conn.set_write_timeout(Some(Duration::from_secs(1)));
                let _ = reject(conn, "503 Service Unavailable", "too many connections");
                continue;
            }
            let slot = Slot(live.clone());
            let (tx, config) = (tx.clone(), config.clone());
            std::thread::spawn(move || {
                let _slot = slot;
                let _ = http_conn(conn, &tx, &config, port);
            });
        }
    });
    Ok(())
}

/// One open connection, counted until dropped.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A request's start line and the headers the server reads.
#[derive(Default)]
struct Head {
    method: String,
    target: String,
    close: bool,
    hosts: Vec<String>,
    origin: bool,
    authorization: Option<String>,
    length: Option<usize>,
    chunked: bool,
}

/// Why a request head was not read.
enum HeadError {
    /// The connection failed, timed out or ended mid-request: drop it.
    Io,
    /// Answer this status and close.
    Reject(&'static str, String),
}

fn http_conn(
    conn: TcpStream,
    tx: &Sender<Request>,
    config: &HttpConfig,
    port: u16,
) -> std::io::Result<()> {
    conn.set_read_timeout(Some(config.idle_timeout))?;
    conn.set_write_timeout(Some(config.idle_timeout))?;
    let mut reader = BufReader::new(Timed {
        conn: conn.try_clone()?,
        idle: config.idle_timeout,
        until: Instant::now(),
    });
    let mut out = conn;
    loop {
        reader.get_mut().until = Instant::now() + config.request_deadline;
        let head = match read_head(&mut reader) {
            Ok(Some(h)) => h,
            Ok(None) | Err(HeadError::Io) => return Ok(()),
            Err(HeadError::Reject(status, why)) => return reject(out, status, &why),
        };
        if head.chunked {
            return reject(
                out,
                "411 Length Required",
                "chunked bodies are not accepted",
            );
        }
        let len = match head.length {
            Some(n) => n,
            None if head.method == "POST" => {
                return reject(out, "411 Length Required", "Content-Length is required");
            }
            None => 0,
        };
        if len > MAX_BODY {
            return reject(
                out,
                "413 Content Too Large",
                &format!("the body is over {MAX_BODY} bytes"),
            );
        }
        if head.origin {
            return reject(
                out,
                "403 Forbidden",
                "requests from web pages (with an Origin header) are refused",
            );
        }
        if !host_allowed(&head.hosts, port) {
            return reject(
                out,
                "403 Forbidden",
                &format!("Host must be localhost:{port} or a loopback address with port {port}"),
            );
        }
        if let Some(token) = &config.token
            && !bearer_matches(head.authorization.as_deref(), token)
        {
            return reject(out, "401 Unauthorized", "a bearer token is required");
        }
        let mut body = vec![0; len];
        if reader.read_exact(&mut body).is_err() {
            return Ok(());
        }
        let (status, answer) = route(&head.method, &head.target, &body, tx);
        // The answer is written within what is left of the deadline.
        let left = reader.get_ref().left()?;
        out.set_write_timeout(Some(left.min(config.idle_timeout)))?;
        respond(&mut out, status, &answer, head.close)?;
        if head.close {
            return Ok(());
        }
    }
}

/// The reading side of a connection: each read waits at most the idle
/// timeout, and never past the current request's deadline, so a client
/// trickling bytes cannot hold a connection slot longer.
struct Timed {
    conn: TcpStream,
    idle: Duration,
    until: Instant,
}

impl Timed {
    fn left(&self) -> std::io::Result<Duration> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "request deadline",
            ));
        }
        Ok(left)
    }
}

impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.left()?;
        self.conn.set_read_timeout(Some(left.min(self.idle)))?;
        self.conn.read(buf)
    }
}

/// Reads one request head; `None` when the client closed between requests.
fn read_head(r: &mut impl BufRead) -> Result<Option<Head>, HeadError> {
    let Some(start) = read_line(r, "414 URI Too Long")? else {
        return Ok(None);
    };
    let mut parts = start.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(HeadError::Reject(
            "400 Bad Request",
            "bad request line".into(),
        ));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(HeadError::Reject(
            "505 HTTP Version Not Supported",
            "HTTP/1.x only".into(),
        ));
    }
    let mut head = Head {
        method: method.to_owned(),
        target: target.to_owned(),
        close: version == "HTTP/1.0",
        ..Head::default()
    };
    let mut count = 0;
    loop {
        let line = read_line(r, "431 Request Header Fields Too Large")?.ok_or(HeadError::Io)?;
        if line.is_empty() {
            return Ok(Some(head));
        }
        count += 1;
        if count > MAX_HEADERS {
            return Err(HeadError::Reject(
                "431 Request Header Fields Too Large",
                format!("more than {MAX_HEADERS} headers"),
            ));
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(HeadError::Reject(
                "400 Bad Request",
                "bad header line".into(),
            ));
        };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "host" => head.hosts.push(v.to_owned()),
            "origin" => head.origin = true,
            "authorization" => head.authorization = Some(v.to_owned()),
            "connection" => {
                if v.split(',').any(|t| t.trim().eq_ignore_ascii_case("close")) {
                    head.close = true;
                }
            }
            "transfer-encoding" => head.chunked = true,
            "content-length" => {
                let n: usize = v.parse().map_err(|_| {
                    HeadError::Reject("400 Bad Request", "bad Content-Length".into())
                })?;
                if head.length.is_some_and(|l| l != n) {
                    return Err(HeadError::Reject(
                        "400 Bad Request",
                        "conflicting Content-Length".into(),
                    ));
                }
                head.length = Some(n);
            }
            _ => {}
        }
    }
}

/// One CRLF- or LF-terminated line of at most [`MAX_LINE`] bytes; a longer
/// one is refused with `too_long`. `None` at end of stream.
fn read_line(r: &mut impl BufRead, too_long: &'static str) -> Result<Option<String>, HeadError> {
    let mut buf = Vec::new();
    let n = r
        .by_ref()
        .take(MAX_LINE as u64 + 2)
        .read_until(b'\n', &mut buf)
        .map_err(|_| HeadError::Io)?;
    if n == 0 {
        return Ok(None);
    }
    if !buf.ends_with(b"\n") {
        return Err(if buf.len() >= MAX_LINE + 2 {
            HeadError::Reject(too_long, format!("a line is over {MAX_LINE} bytes"))
        } else {
            HeadError::Io
        });
    }
    let line = String::from_utf8(buf)
        .map_err(|_| HeadError::Reject("400 Bad Request", "the head is not UTF-8".into()))?;
    Ok(Some(line.trim_end_matches(['\r', '\n']).to_owned()))
}

/// Exactly one `Host` header, naming this listener on loopback:
/// `localhost` or a loopback IP address (never another name, which is
/// what a DNS-rebinding page would send), with this port.
fn host_allowed(hosts: &[String], port: u16) -> bool {
    let [host] = hosts else {
        return false;
    };
    host.eq_ignore_ascii_case(&format!("localhost:{port}"))
        || host
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|a| a.ip().is_loopback() && a.port() == port)
}

/// `Authorization: Bearer <token>`, compared in constant time.
fn bearer_matches(header: Option<&str>, token: &str) -> bool {
    let Some((scheme, given)) = header.and_then(|h| h.split_once(' ')) else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer")
        && constant_time_eq(given.trim().as_bytes(), token.as_bytes())
}

/// Equal bytes, in time that depends only on the lengths.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff = a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y));
    std::hint::black_box(diff) == 0
}

/// The answer to a well-formed request.
fn route(method: &str, target: &str, body: &[u8], tx: &Sender<Request>) -> (&'static str, String) {
    let path = target.split('?').next().unwrap_or_default();
    if method != "POST" {
        return ("404 Not Found", error_body("not found"));
    }
    if path == "/mcp" {
        return match serde_json::from_slice::<Value>(body) {
            Err(e) => (
                "400 Bad Request",
                json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}}).to_string(),
            ),
            Ok(msg) => match ask(tx, msg) {
                Some(a) => ("200 OK", a.to_string()),
                None => ("202 Accepted", String::new()),
            },
        };
    }
    match path.strip_prefix("/api/tools/") {
        Some(tool) => rest(tool, body, tx),
        None => ("404 Not Found", error_body("not found")),
    }
}

/// `POST /api/tools/<tool>`: the same `tools/call` an MCP client makes, on
/// the same session. 200 with the result; 400 when the body is not a JSON
/// object or the tool answers an error (bad arguments, a refusal), with the
/// result too; 404 for a tool that does not exist.
fn rest(tool: &str, body: &[u8], tx: &Sender<Request>) -> (&'static str, String) {
    if !specs().iter().any(|t| t.name == tool) {
        return (
            "404 Not Found",
            error_body(&format!("unknown tool `{tool}`")),
        );
    }
    let args = if body.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        match serde_json::from_slice::<Value>(body) {
            Ok(v) => v,
            Err(e) => return ("400 Bad Request", error_body(&e.to_string())),
        }
    };
    if !args.is_object() {
        return (
            "400 Bad Request",
            error_body("the body must be a JSON object of the tool's arguments"),
        );
    }
    let call = json!({"jsonrpc": "2.0", "id": "rest", "method": "tools/call",
        "params": {"name": tool, "arguments": args}});
    let Some(result) = ask(tx, call).and_then(|mut a| a.get_mut("result").map(Value::take)) else {
        return (
            "503 Service Unavailable",
            error_body("the engine did not answer"),
        );
    };
    let status = if result["isError"] == true {
        "400 Bad Request"
    } else {
        "200 OK"
    };
    (status, result.to_string())
}

/// Sends one JSON-RPC message to the session and waits for its answer.
fn ask(tx: &Sender<Request>, msg: Value) -> Option<Value> {
    let (rtx, rrx) = channel();
    tx.send((msg, rtx)).ok()?;
    rrx.recv().ok().flatten()
}

fn error_body(why: &str) -> String {
    json!({"error": why}).to_string()
}

fn respond(out: &mut TcpStream, status: &str, body: &str, close: bool) -> std::io::Result<()> {
    let extra = match (close, status.starts_with("401")) {
        (true, true) => "Connection: close\r\nWWW-Authenticate: Bearer\r\n",
        (true, false) => "Connection: close\r\n",
        (false, _) => "",
    };
    write!(
        out,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}\r\n{body}",
        body.len()
    )?;
    out.flush()
}

/// Answers `status` and closes the connection, reading briefly what the
/// client already sent (at most 64 KiB, 200 ms) so the close does not
/// reset the answer away.
fn reject(mut out: TcpStream, status: &'static str, why: &str) -> std::io::Result<()> {
    respond(&mut out, status, &error_body(why), true)?;
    let _ = out.shutdown(Shutdown::Write);
    let _ = out.set_read_timeout(Some(Duration::from_millis(100)));
    let deadline = Instant::now() + Duration::from_millis(200);
    let mut buf = [0u8; 8192];
    let mut drained = 0;
    while drained < 64 << 10 && Instant::now() < deadline {
        match out.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
    Ok(())
}

/// Standard base64 (for images in tool results).
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }
}
