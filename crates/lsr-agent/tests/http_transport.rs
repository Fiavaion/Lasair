//! The HTTP transport (`lasair serve --http`) on a real loopback listener:
//! browsers are kept out (Origin, Host), the optional token is enforced,
//! limits close abusive connections, and the REST route calls the same
//! tools as MCP.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use lsr_agent::lock::Scope;
use lsr_agent::mcp::{self, HttpConfig, Request};
use lsr_agent::{Agent, NetworkWorkspace, ShowLock};
use lsr_core::Registry;
use serde_json::{Value, json};

/// A server with its own session (default scopes, image operators);
/// returns its port.
fn start(config: HttpConfig) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = channel::<Request>();
    mcp::serve_http(listener, tx, config).unwrap();
    std::thread::spawn(move || {
        let mut r = Registry::default();
        lsr_ops_img::register(&mut r);
        let mut ws = NetworkWorkspace::new(r);
        let mut agent = Agent::new(Scope::defaults(), ShowLock::default());
        for (msg, reply) in rx {
            let _ = reply.send(mcp::handle(&mut agent, &mut ws, &msg));
        }
    });
    port
}

fn connect(port: u16) -> TcpStream {
    let c = TcpStream::connect(("127.0.0.1", port)).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    c
}

/// Sends raw bytes on a new connection; everything the server writes
/// before it closes (or 5 s pass).
fn send_raw(port: u16, raw: &[u8]) -> String {
    let mut c = connect(port);
    c.write_all(raw).unwrap();
    let mut out = Vec::new();
    let _ = c.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

/// A `POST` with `Connection: close` and the given extra header lines.
fn post(port: u16, path: &str, headers: &[String], body: &str) -> String {
    let mut req = format!("POST {path} HTTP/1.1\r\nConnection: close\r\n");
    for h in headers {
        req.push_str(h);
        req.push_str("\r\n");
    }
    req.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    send_raw(port, req.as_bytes())
}

fn host(port: u16) -> String {
    format!("Host: 127.0.0.1:{port}")
}

const PING: &str = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

fn status(r: &str) -> &str {
    r.get(9..12).unwrap_or_default()
}

fn body(r: &str) -> Value {
    let (_, b) = r.split_once("\r\n\r\n").expect("a response");
    serde_json::from_str(b).unwrap_or(Value::Null)
}

#[test]
fn an_origin_header_is_refused() {
    let port = start(HttpConfig::default());
    let r = post(
        port,
        "/mcp",
        &[
            host(port),
            "Origin: http://evil.example".into(),
            "Content-Type: text/plain".into(),
        ],
        PING,
    );
    assert_eq!(status(&r), "403", "{r}");
    let r = post(
        port,
        "/api/tools/list_ops",
        &[host(port), "Origin: null".into()],
        "{}",
    );
    assert_eq!(status(&r), "403", "{r}");
}

#[test]
fn only_this_listeners_loopback_host_is_accepted() {
    let port = start(HttpConfig::default());
    for bad in [
        "Host: evil.example".to_owned(),
        format!("Host: evil.example:{port}"),
        format!("Host: 127.0.0.1:{}", port.wrapping_add(1)),
        format!("Host: 127.0.0.1.evil.example:{port}"),
        format!("Host: 10.0.0.5:{port}"),
        "Host: 127.0.0.1".to_owned(),
    ] {
        let r = post(port, "/mcp", std::slice::from_ref(&bad), PING);
        assert_eq!(status(&r), "403", "{bad}: {r}");
    }
    let r = post(port, "/mcp", &[], PING);
    assert_eq!(status(&r), "403", "no Host: {r}");
    for good in [
        format!("Host: 127.0.0.1:{port}"),
        format!("Host: localhost:{port}"),
        format!("Host: LOCALHOST:{port}"),
        // Any loopback address the listener may be bound to.
        format!("Host: 127.0.0.2:{port}"),
        format!("Host: [::1]:{port}"),
    ] {
        let r = post(port, "/mcp", std::slice::from_ref(&good), PING);
        assert_eq!(status(&r), "200", "{good}: {r}");
        assert_eq!(body(&r)["result"], json!({}));
    }
}

#[test]
fn a_token_is_enforced_only_when_set() {
    let open = start(HttpConfig::default());
    assert_eq!(status(&post(open, "/mcp", &[host(open)], PING)), "200");

    let port = start(HttpConfig {
        token: Some("s3cret-token".into()),
        ..HttpConfig::default()
    });
    let r = post(port, "/mcp", &[host(port)], PING);
    assert_eq!(status(&r), "401", "{r}");
    assert!(r.contains("WWW-Authenticate: Bearer"), "{r}");
    for wrong in ["Bearer s3cret-tokeX", "Bearer s3cret", "Basic s3cret-token"] {
        let r = post(
            port,
            "/mcp",
            &[host(port), format!("Authorization: {wrong}")],
            PING,
        );
        assert_eq!(status(&r), "401", "{wrong}: {r}");
    }
    let r = post(
        port,
        "/mcp",
        &[host(port), "Authorization: Bearer s3cret-token".into()],
        PING,
    );
    assert_eq!(status(&r), "200", "{r}");
}

#[test]
fn an_oversized_body_is_refused_and_the_server_carries_on() {
    let port = start(HttpConfig::default());
    let r = send_raw(
        port,
        format!(
            "POST /mcp HTTP/1.1\r\n{}\r\nContent-Length: {}\r\n\r\n",
            host(port),
            mcp::MAX_BODY + 1
        )
        .as_bytes(),
    );
    assert_eq!(status(&r), "413", "{r}");
    assert!(r.contains("Connection: close"), "{r}");
    assert_eq!(status(&post(port, "/mcp", &[host(port)], PING)), "200");
}

#[test]
fn a_body_needs_content_length() {
    let port = start(HttpConfig::default());
    let r = send_raw(
        port,
        format!("POST /mcp HTTP/1.1\r\n{}\r\n\r\n", host(port)).as_bytes(),
    );
    assert_eq!(status(&r), "411", "{r}");
    let r = send_raw(
        port,
        format!(
            "POST /mcp HTTP/1.1\r\n{}\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
            host(port)
        )
        .as_bytes(),
    );
    assert_eq!(status(&r), "411", "{r}");
}

#[test]
fn an_over_long_header_line_closes_the_connection() {
    let port = start(HttpConfig::default());
    let long = "a".repeat(mcp::MAX_LINE + 10);
    let started = Instant::now();
    let r = send_raw(
        port,
        format!(
            "POST /mcp HTTP/1.1\r\n{}\r\nX-Long: {long}\r\nContent-Length: 2\r\n\r\n{{}}",
            host(port)
        )
        .as_bytes(),
    );
    assert_eq!(status(&r), "431", "{r}");
    // Closed by the server, not by the client's 5 s read timeout.
    assert!(started.elapsed() < Duration::from_secs(4));
    // A header just under the limit is fine.
    let ok = "a".repeat(mcp::MAX_LINE - "X-Ok: ".len());
    let r = post(port, "/mcp", &[host(port), format!("X-Ok: {ok}")], PING);
    assert_eq!(status(&r), "200", "{r}");
}

#[test]
fn a_stalled_client_is_dropped() {
    let port = start(HttpConfig {
        idle_timeout: Duration::from_millis(200),
        ..HttpConfig::default()
    });
    let mut c = connect(port);
    // Half a request, then nothing.
    c.write_all(b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1")
        .unwrap();
    let started = Instant::now();
    let mut out = Vec::new();
    let n = c.read_to_end(&mut out);
    assert!(n.is_ok(), "{n:?}");
    assert!(out.is_empty());
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

/// A client trickling one byte every 200 ms (so the idle timeout never
/// fires) is closed by the request deadline; a normal request still works.
#[test]
fn a_trickling_client_is_closed_by_the_request_deadline() {
    let port = start(HttpConfig {
        request_deadline: Duration::from_secs(1),
        ..HttpConfig::default()
    });
    let mut c = connect(port);
    c.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let started = Instant::now();
    let mut closed = false;
    let mut b = [0u8; 256];
    while started.elapsed() < Duration::from_secs(15) {
        if c.write_all(b"X").is_err() {
            closed = true;
            break;
        }
        match c.read(&mut b) {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            _ => {
                closed = true;
                break;
            }
        }
    }
    assert!(closed, "still open after {:?}", started.elapsed());
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "{:?}",
        started.elapsed()
    );
    let r = post(port, "/mcp", &[host(port)], PING);
    assert_eq!(status(&r), "200", "{r}");
}

#[test]
fn too_many_connections_are_turned_away() {
    let port = start(HttpConfig {
        max_connections: 2,
        ..HttpConfig::default()
    });
    let held = [connect(port), connect(port)];
    // The two held connections are counted before the third is accepted.
    std::thread::sleep(Duration::from_millis(100));
    let r = post(port, "/mcp", &[host(port)], PING);
    assert_eq!(status(&r), "503", "{r}");
    drop(held);
    // The server frees a slot when it sees the connection close: soon,
    // but not at once on a busy machine.
    let freed = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        status(&post(port, "/mcp", &[host(port)], PING)) == "200"
    });
    assert!(freed, "a closed connection frees its slot");
}

#[test]
fn rest_calls_the_same_tool_as_mcp() {
    let args = json!({"type": "img.noise", "name": "noise1"});
    let rest = start(HttpConfig::default());
    let r = post(
        rest,
        "/api/tools/create_node",
        &[host(rest)],
        &args.to_string(),
    );
    assert_eq!(status(&r), "200", "{r}");
    let rest_result = body(&r);

    let mcp_port = start(HttpConfig::default());
    let call = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": "create_node", "arguments": args}});
    let r = post(mcp_port, "/mcp", &[host(mcp_port)], &call.to_string());
    assert_eq!(status(&r), "200", "{r}");
    assert_eq!(rest_result, body(&r)["result"]);
    assert!(rest_result["isError"].is_null(), "{rest_result}");

    // The node is staged on the REST server's session.
    let r = post(rest, "/api/tools/review_changes", &[host(rest)], "");
    assert_eq!(status(&r), "200", "{r}");
    assert!(body(&r).to_string().contains("noise1"), "{r}");
    // The same name again is the tool's own error, answered 400.
    let r = post(
        rest,
        "/api/tools/create_node",
        &[host(rest)],
        &args.to_string(),
    );
    assert_eq!(status(&r), "400", "{r}");
    assert_eq!(body(&r)["isError"], true);
}

#[test]
fn rest_refuses_unknown_tools_and_bad_bodies() {
    let port = start(HttpConfig::default());
    let r = post(port, "/api/tools/rm_rf", &[host(port)], "{}");
    assert_eq!(status(&r), "404", "{r}");
    let r = post(port, "/api/tools/create_node", &[host(port)], "{not json");
    assert_eq!(status(&r), "400", "{r}");
    let r = post(port, "/api/tools/create_node", &[host(port)], "[1, 2]");
    assert_eq!(status(&r), "400", "{r}");
    let r = post(port, "/elsewhere", &[host(port)], "{}");
    assert_eq!(status(&r), "404", "{r}");
}
