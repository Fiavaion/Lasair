"""Test helpers: an in-process host, a protocol client and a slow test adapter."""

from __future__ import annotations

import os
import secrets
import shutil
import socket
import tempfile
import threading
import time
from typing import ClassVar

import pytest

from lsr_ai_host import PROTOCOL_VERSION
from lsr_ai_host.adapters import Adapter, register
from lsr_ai_host.frames import Frame
from lsr_ai_host.framing import encode_message, read_message
from lsr_ai_host.ring import FrameRing
from lsr_ai_host.server import serve
from lsr_ai_host.session import CLIENT_LABEL, HostContext, proof


class SlowAdapter(Adapter):
    """Copies its input after `params.sleep_ms`; records the order frames ran in."""

    kind = "test.slow"
    weight_options = ()
    order: ClassVar[list] = []
    # Tags of frames that have begun running (before their sleep).
    started: ClassVar[list] = []

    def __init__(self, model_id, path, options, progress):
        super().__init__(model_id, path, options, progress)
        progress("weights", 0.5)
        progress("ready", 1.0)

    def process(self, state, frame, params):
        SlowAdapter.started.append(params.get("tag"))
        time.sleep(params.get("sleep_ms", 0) / 1000)
        SlowAdapter.order.append(params.get("tag"))
        return Frame(frame.width, frame.height, bytes(frame.data)), False


register("test.slow", lambda: SlowAdapter)


class RpcFailure(Exception):
    def __init__(self, code, message):
        super().__init__(f"{code}: {message}")
        self.code = code


class Client:
    """A minimal engine-side client: pipelined requests, payloads, notifications."""

    def __init__(self, addr: tuple[str, int] | socket.socket) -> None:
        self.sock = addr if isinstance(addr, socket.socket) else socket.create_connection(addr)
        self.sock.settimeout(20)
        self.reader = self.sock.makefile("rb")
        self.next_id = 1
        self.inbox: dict[int, tuple[dict, bytes | None]] = {}
        self.arrivals: list = []  # ids (and notification methods) in arrival order
        self.notifications: list[dict] = []

    def send(self, method: str, params: dict | None = None, payload: bytes | None = None) -> int:
        rid = self.next_id
        self.next_id += 1
        msg = {"jsonrpc": "2.0", "id": rid, "method": method}
        if params is not None:
            msg["params"] = params
        for chunk in encode_message(msg, payload):
            self.sock.sendall(chunk)
        return rid

    def _read_one(self) -> None:
        got = read_message(self.reader)
        if got is None:
            raise ConnectionError("host closed the connection")
        msg, payload = got
        if "id" in msg and msg["id"] is not None:
            self.inbox[msg["id"]] = (msg, payload)
            self.arrivals.append(msg["id"])
        else:
            self.notifications.append(msg)
            self.arrivals.append(msg.get("method"))

    def wait(self, rid: int) -> tuple[dict, bytes | None]:
        while rid not in self.inbox:
            self._read_one()
        return self.inbox.pop(rid)

    def result(self, rid: int):
        msg, payload = self.wait(rid)
        if "error" in msg:
            raise RpcFailure(msg["error"]["code"], msg["error"]["message"])
        if payload is not None:
            return msg["result"], payload
        return msg["result"]

    def call(self, method: str, params: dict | None = None, payload: bytes | None = None):
        return self.result(self.send(method, params, payload))

    def close(self) -> None:
        try:
            self.reader.close()
            self.sock.close()
        except OSError:
            pass


class InProcessHost:
    def __init__(self, token: str | None = None) -> None:
        self.ctx = HostContext(token)
        self.server = socket.create_server(("127.0.0.1", 0))
        self.addr = self.server.getsockname()
        threading.Thread(target=serve, args=(self.server, self.ctx), daemon=True).start()

    def close(self) -> None:
        self.server.close()


@pytest.fixture
def host():
    h = InProcessHost()
    yield h
    h.close()


@pytest.fixture
def ring_path():
    """A path where nothing exists yet (rings are created new)."""
    folder = tempfile.mkdtemp(prefix="lsr-test-ring-")
    yield os.path.join(folder, "ring")
    shutil.rmtree(folder, ignore_errors=True)


def hello(client: Client, token: str | None = None, client_nonce: bytes | None = None) -> dict:
    """`session.hello`; returns its result plus `client_proof` for `token` (None without one)."""
    cn = client_nonce or secrets.token_bytes(16)
    result = client.call("session.hello", {"protocol_version": PROTOCOL_VERSION, "client_nonce": cn.hex()})
    hn = bytes.fromhex(result["host_nonce"])
    return {
        **result,
        "client_nonce": cn,
        "client_proof": None if token is None else proof(token, CLIENT_LABEL, cn, hn),
    }


def open_shm(client: Client, path: str, slots: int = 8, w: int = 4, h: int = 2, token=None) -> FrameRing:
    ring = FrameRing.create(path, slots, w, h)
    client.call(
        "session.open",
        {
            "protocol_version": PROTOCOL_VERSION,
            "client": "test",
            "transport": {"kind": "shm", "ring_path": path},
            "client_proof": hello(client, token)["client_proof"],
        },
    )
    return ring


def open_inline(client: Client, codecs=("rgba8",), token=None) -> dict:
    client_proof = hello(client, token)["client_proof"]
    return client.call(
        "session.open",
        {
            "protocol_version": PROTOCOL_VERSION,
            "client": "test",
            "transport": {"kind": "inline", "codecs": list(codecs)},
            "client_proof": client_proof,
        },
    )


def pixels(w: int, h: int, seed: int = 0) -> bytes:
    return bytes((i * 7 + seed) % 256 for i in range(w * h * 4))
