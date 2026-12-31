"""Attention for Apple's GPUs.

PyTorch's Metal backend has a fast kernel for attention heads of 64 numbers and a slow path for
others: SD 1.5's heads of 40 took 25 ms a block where 64 take 1.5 (torch 2.15, M5 Pro, 4096
tokens). Zeros at the end of queries, keys and values change no product and no sum, so small heads
are padded to 64 with the scale of their real size.

A host without PyTorch imports this module too (it still serves the built-in and ONNX models), so
torch is imported where it is used.
"""

from __future__ import annotations

from typing import TYPE_CHECKING

if TYPE_CHECKING:
    import torch

FAST_HEAD = 64


def attend(q, k, v):
    """Scaled dot-product attention of [B, heads, tokens, head size]."""
    import torch.nn.functional as F

    size = q.shape[-1]
    if q.device.type != "mps" or size >= FAST_HEAD:
        return F.scaled_dot_product_attention(q, k, v)
    pad = (0, FAST_HEAD - size)
    out = F.scaled_dot_product_attention(F.pad(q, pad), F.pad(k, pad), F.pad(v, pad), scale=size**-0.5)
    return out[..., :size]


def split_heads(attn, x):
    return x.unflatten(-1, (attn.heads, -1)).transpose(1, 2)


class SmallHeads:
    """The attention processor of a plain transformer block, through [`attend`]."""

    def __init__(self, base) -> None:
        self.base = base

    def __call__(self, attn, hidden_states, encoder_hidden_states=None, attention_mask=None, temb=None):
        if attention_mask is not None:
            return self.base(attn, hidden_states, encoder_hidden_states, attention_mask, temb)
        context = hidden_states if encoder_hidden_states is None else encoder_hidden_states
        q, k, v = (split_heads(attn, x) for x in (attn.to_q(hidden_states), attn.to_k(context), attn.to_v(context)))
        out = attend(q, k, v).transpose(1, 2).flatten(2)
        return attn.to_out[1](attn.to_out[0](out))


def speed_up(net: torch.nn.Module, device: str) -> int:
    """Installs [`SmallHeads`] where it helps in a U-Net or ControlNet; how many blocks took it."""
    if device != "mps":
        return 0
    modules = dict(net.named_modules())
    processors = dict(net.attn_processors)
    changed = 0
    for name, base in processors.items():
        attn = modules[name.removesuffix(".processor")]
        plain = (
            type(base).__name__ == "AttnProcessor2_0"
            and not attn.residual_connection
            and attn.rescale_output_factor == 1
            and all(
                getattr(attn, part, None) is None
                for part in ("group_norm", "spatial_norm", "norm_cross", "norm_q", "norm_k", "add_k_proj")
            )
        )
        if plain and attn.to_q.out_features // attn.heads < FAST_HEAD:
            processors[name] = SmallHeads(base)
            changed += 1
    if changed:
        net.set_attn_processor(processors)
    return changed
