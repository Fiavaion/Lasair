"""The session handshake (PRD A78) and the limits before a session is open."""

import json
import socket
import time

import pytest
from conftest import Client, InProcessHost, RpcFailure, hello, open_inline

from lsr_ai_host import PROTOCOL_VERSION, session
from lsr_ai_host.errors import INVALID_REQUEST, UNAUTHORIZED
from lsr_ai_host.session import CLIENT_LABEL, HOST_LABEL, proof

TOKEN = "s3cret-handshake-token"


@pytest.fixture
def tokened():
    h = InProcessHost(token=TOKEN)
    yield h
    h.close()


def open_with(c: Client, client_proof):
    return c.call(
        "session.open",
        {
            "protocol_version": PROTOCOL_VERSION,
            "client": "test",
            "transport": {"kind": "inline"},
            "client_proof": client_proof,
        },
    )


def hung_up(c: Client) -> bool:
    try:
        c.call("host.health")
    except (ConnectionError, OSError):
        return True
    except RpcFailure:
        return False
    return False


def test_host_proves_the_token_and_accepts_the_engines_proof(tokened):
    c = Client(tokened.addr)
    h = hello(c, TOKEN)
    assert h["auth"] is True and h["protocol_version"] == PROTOCOL_VERSION
    hn = bytes.fromhex(h["host_nonce"])
    assert len(hn) == 16
    assert h["host_proof"] == proof(TOKEN, HOST_LABEL, h["client_nonce"], hn)
    assert open_with(c, h["client_proof"])["transport"] == "inline"
    assert "builtin" in c.call("host.capabilities")["adapters"]


def test_a_wrong_proof_is_refused_and_the_host_hangs_up(tokened):
    c = Client(tokened.addr)
    h = hello(c, "wrong-token")
    with pytest.raises(RpcFailure) as e:
        open_with(c, h["client_proof"])
    assert e.value.code == UNAUTHORIZED
    assert hung_up(c)


@pytest.mark.parametrize("bad", [None, "", "zz", "é" * 64, 42])
def test_a_missing_or_malformed_proof_is_refused(tokened, bad):
    c = Client(tokened.addr)
    hello(c)
    with pytest.raises(RpcFailure) as e:
        open_with(c, bad)
    assert e.value.code == UNAUTHORIZED


def test_the_hosts_own_proof_cannot_be_reflected(tokened):
    c = Client(tokened.addr)
    h = hello(c)
    with pytest.raises(RpcFailure) as e:
        open_with(c, h["host_proof"])
    assert e.value.code == UNAUTHORIZED


def test_a_recorded_proof_does_not_replay(tokened):
    first = Client(tokened.addr)
    h = hello(first, TOKEN)
    open_with(first, h["client_proof"])
    # The same client nonce and the recorded proof: the host's nonce is fresh.
    again = Client(tokened.addr)
    h2 = hello(again, TOKEN, client_nonce=h["client_nonce"])
    assert h2["host_nonce"] != h["host_nonce"]
    with pytest.raises(RpcFailure) as e:
        open_with(again, h["client_proof"])
    assert e.value.code == UNAUTHORIZED


def test_nothing_but_the_handshake_before_the_session_is_open(tokened):
    c = Client(tokened.addr)
    with pytest.raises(RpcFailure) as e:
        c.call("host.capabilities")
    assert e.value.code == UNAUTHORIZED
    c = Client(tokened.addr)
    with pytest.raises(RpcFailure) as e:
        open_with(c, None)  # no session.hello
    assert e.value.code == UNAUTHORIZED
    c = Client(tokened.addr)
    hello(c)
    with pytest.raises(RpcFailure) as e:
        hello(c)
    assert e.value.code == INVALID_REQUEST


def test_a_host_without_a_token_asks_for_no_proof(host):
    c = Client(host.addr)
    h = hello(c)
    assert h["auth"] is False and h["host_proof"] is None
    assert open_with(c, None)["codec"] == "rgba8"


def raw(addr) -> socket.socket:
    s = socket.create_connection(addr)
    s.settimeout(10)
    return s


def closed(s: socket.socket) -> bool:
    """Reads until the host hangs up (an error line may come first)."""
    try:
        while s.recv(65536):
            pass
    except ConnectionResetError:
        pass
    return True


def test_an_oversized_line_before_open_drops_the_connection(tokened):
    s = raw(tokened.addr)
    line = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "session.hello", "params": {"pad": "x" * 5000}})
    s.sendall(line.encode() + b"\n")
    assert closed(s)


def test_a_payload_before_open_drops_the_connection_unread(tokened):
    s = raw(tokened.addr)
    s.sendall(b'{"jsonrpc":"2.0","id":1,"method":"session.hello","payload":100000000}\n')
    t0 = time.monotonic()
    assert closed(s)
    assert time.monotonic() - t0 < 5, "the host waited for the payload"


def test_after_open_the_normal_limits_apply(tokened):
    c = Client(tokened.addr)
    open_inline(c, token=TOKEN)
    assert c.call("host.health", {"pad": "x" * 100_000})["frames_processed"] == 0


def test_a_silent_connection_is_dropped_at_the_deadline(monkeypatch, tokened):
    monkeypatch.setattr(session, "HANDSHAKE_S", 0.3)
    s = raw(tokened.addr)
    t0 = time.monotonic()
    assert closed(s)
    assert time.monotonic() - t0 < 5
    # An open session is not.
    c = Client(tokened.addr)
    open_inline(c, token=TOKEN)
    time.sleep(0.6)
    assert c.call("host.health")["frames_processed"] == 0


def test_silent_connections_cannot_lock_the_engine_out(monkeypatch, tokened):
    monkeypatch.setattr(session, "MAX_UNOPENED", 3)
    silent = []
    for _ in range(3):
        silent.append(raw(tokened.addr))
        time.sleep(0.05)  # admitted in this order
    for s in silent:
        s.settimeout(0.3)
    # The cap is full; the engine still gets in, and the oldest silent one goes.
    c = Client(tokened.addr)
    open_inline(c, token=TOKEN)
    assert c.call("host.health")["frames_processed"] == 0
    assert closed(silent[0])
    for s in silent[1:]:
        with pytest.raises(TimeoutError):
            s.recv(1)  # still held
    # A flood of silent connections evicts silent ones, never open sessions.
    flood = [raw(tokened.addr) for _ in range(6)]
    time.sleep(0.2)
    assert c.call("host.health")["frames_processed"] == 0
    assert tokened.ctx.unopened == 3
    for s in flood:
        s.close()
