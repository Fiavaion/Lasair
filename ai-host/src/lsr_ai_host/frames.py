"""Frames and the inline payload codecs."""

from __future__ import annotations

import importlib.util
import io
from dataclasses import dataclass, field

from .errors import INVALID_PARAMS, UNSUPPORTED, RpcError


@dataclass
class Frame:
    """RGBA8, unpremultiplied, rows top to bottom, tightly packed.

    `data` may be a view into shared memory: adapters must copy anything they
    keep beyond one `process` call.
    """

    width: int
    height: int
    data: bytes | bytearray | memoryview
    # Extra inputs by name ("control", "style"), the same size as this frame.
    aux: dict[str, Frame] = field(default_factory=dict)

    @property
    def nbytes(self) -> int:
        return self.width * self.height * 4


def available_codecs() -> list[str]:
    codecs = ["rgba8"]
    if importlib.util.find_spec("PIL") is not None:
        codecs.append("jpeg")
    return codecs


def negotiate_codec(client_codecs: list[str]) -> str | None:
    """The first codec in the client's preference list that this host supports."""
    ours = available_codecs()
    return next((c for c in client_codecs if c in ours), None)


def decode(codec: str, payload: bytes, width: int, height: int) -> Frame:
    if codec == "rgba8":
        if len(payload) != width * height * 4:
            raise RpcError(
                INVALID_PARAMS, f"payload is {len(payload)} bytes, a {width}x{height} frame is {width * height * 4}"
            )
        return Frame(width, height, payload)
    from PIL import Image

    try:
        img = Image.open(io.BytesIO(payload))
        img.load()
    except (OSError, ValueError, Image.DecompressionBombError) as e:
        raise RpcError(INVALID_PARAMS, f"undecodable JPEG payload: {e}") from None
    if img.size != (width, height):
        raise RpcError(INVALID_PARAMS, f"JPEG is {img.size[0]}x{img.size[1]}, frame says {width}x{height}")
    return Frame(width, height, img.convert("RGBA").tobytes())


def decode_with_aux(codec: str, payload: bytes, width: int, height: int, names: list) -> Frame:
    """The frame of an inline payload followed by the extra images `names` (`aux_payload`)."""
    if not isinstance(names, list) or not all(isinstance(n, str) for n in names):
        raise RpcError(INVALID_PARAMS, "aux_payload must be a list of names")
    if not names:
        return decode(codec, payload, width, height)
    if codec != "rgba8":
        raise RpcError(UNSUPPORTED, f"extra images need the rgba8 codec, this session uses {codec}")
    if len(set(names)) != len(names):
        raise RpcError(INVALID_PARAMS, "aux_payload names an image twice")
    size = width * height * 4
    if len(payload) != size * (1 + len(names)):
        raise RpcError(
            INVALID_PARAMS,
            f"payload is {len(payload)} bytes, a {width}x{height} frame with {len(names)} extra images is "
            f"{size * (1 + len(names))}",
        )
    view = memoryview(payload)
    images = [Frame(width, height, view[i * size : (i + 1) * size]) for i in range(1 + len(names))]
    images[0].aux = dict(zip(names, images[1:], strict=True))
    return images[0]


def encode(codec: str, frame: Frame, quality: int = 90) -> bytes | memoryview:
    if codec == "rgba8":
        return memoryview(frame.data).cast("B")
    from PIL import Image

    img = Image.frombuffer("RGBA", (frame.width, frame.height), bytes(frame.data), "raw", "RGBA", 0, 1)
    out = io.BytesIO()
    img.convert("RGB").save(out, format="JPEG", quality=quality)
    return out.getvalue()
