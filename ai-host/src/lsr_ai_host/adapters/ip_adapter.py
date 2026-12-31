"""IP-Adapter for `diffusion.sd`: a style image steers the U-Net through its own attention.

Clean-room implementation of decoupled cross-attention (Ye et al., arXiv 2308.06721) from the
paper's equations; transformers is used only to load the CLIP image encoder.

- image tokens:  c_i = LayerNorm(reshape(W * clip_embed(image))), a few tokens of the text width
- attention:     Z = Attention(Q, K_text, V_text) + scale * Attention(Q, K_image, V_image)
  in every cross-attention block, with K_image and V_image from the adapter's own weights
- the "no image" side of guidance uses the tokens of an all-zero CLIP embedding

Only the base adapter (one linear projection of the pooled CLIP embedding) is supported; the
"plus", "full" and "face" variants have another projection network and are refused.

Imported only when a model is loaded with `ip_adapter`, so torch may be imported here.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

import numpy as np
import torch
from safetensors import safe_open
from torch.nn import functional as F
from transformers import CLIPVisionModelWithProjection

from ..errors import MODEL_LOAD_FAILED, RpcError
from .attention import attend, split_heads
from .diffusion import family_name, on_disk, read_config, safetensors_only

# The published CLIP preprocessing constants (Radford et al., arXiv 2103.00020).
CLIP_MEAN = (0.48145466, 0.4578275, 0.40821073)
CLIP_STD = (0.26862954, 0.26130258, 0.27577711)


@dataclass(frozen=True)
class AdapterFiles:
    weights: Path
    encoder: Path
    width: int  # the U-Net's cross-attention width
    tokens: int
    clip: int  # the image encoder's embedding width


def find(target: Path) -> AdapterFiles:
    """Checks an `ip_adapter` option before any network is loaded: a `.safetensors` file with
    `image_encoder/` beside it, or a folder holding that pair (or `models/` holding it)."""
    on_disk(target, "ip_adapter")
    weights = target
    if target.is_dir():
        folder = target / "models" if (target / "models").is_dir() else target
        safetensors_only(folder)
        found = sorted(folder.glob("*.safetensors"))
        if len(found) != 1:
            what = "holds several adapters: name one file" if found else "holds no .safetensors adapter"
            raise RpcError(MODEL_LOAD_FAILED, f"ip_adapter {folder} {what}")
        weights = found[0]
    else:
        safetensors_only(weights)
    encoder = weights.parent / "image_encoder"
    on_disk(encoder, "ip_adapter image encoder")
    safetensors_only(encoder)
    with safe_open(weights, framework="pt") as f:
        keys = set(f.keys())
        if not {"image_proj.proj.weight", "image_proj.norm.weight"} <= keys:
            raise RpcError(
                MODEL_LOAD_FAILED,
                f"{weights} is not a base IP-Adapter (image_proj.proj, image_proj.norm); "
                "the plus, full and face variants are not supported",
            )
        out, clip = f.get_slice("image_proj.proj.weight").get_shape()
        (width,) = f.get_slice("image_proj.norm.weight").get_shape()
    encoder_width = read_config(encoder).get("projection_dim", 512)
    if encoder_width != clip:
        raise RpcError(
            MODEL_LOAD_FAILED, f"{weights} needs an image encoder of width {clip}; {encoder} has {encoder_width}"
        )
    return AdapterFiles(weights, encoder, width, out // width, clip)


def check_family(files: AdapterFiles, unet_width: int) -> None:
    if files.width != unet_width:
        raise RpcError(
            MODEL_LOAD_FAILED,
            f"ip_adapter {files.weights} is for {family_name(files.width)}, the model is {family_name(unet_width)}: "
            "choose an adapter made for the model's family",
        )


class ImageProjection(torch.nn.Module):
    def __init__(self, files: AdapterFiles) -> None:
        super().__init__()
        self.tokens = files.tokens
        self.proj = torch.nn.Linear(files.clip, files.tokens * files.width)
        self.norm = torch.nn.LayerNorm(files.width)

    def forward(self, embeds):
        return self.norm(self.proj(embeds).reshape(embeds.shape[0], self.tokens, -1))


class StyleAttention(torch.nn.Module):
    """The attention processor of one cross-attention block. `ip_hidden_states` is
    (image tokens [B, T, D], scale [B, 1, 1]); without it the block's own processor runs."""

    def __init__(self, base, to_k_ip, to_v_ip) -> None:
        super().__init__()
        self.base = base
        self.to_k_ip = torch.nn.Parameter(to_k_ip, requires_grad=False)
        self.to_v_ip = torch.nn.Parameter(to_v_ip, requires_grad=False)

    # diffusers reads this signature to decide which arguments to pass, so not `forward`.
    def __call__(
        self, attn, hidden_states, encoder_hidden_states=None, attention_mask=None, temb=None, ip_hidden_states=None
    ):
        if ip_hidden_states is None:
            return self.base(attn, hidden_states, encoder_hidden_states, attention_mask, temb)
        tokens, scale = ip_hidden_states

        def look(q, k, v):
            return attend(q, split_heads(attn, k), split_heads(attn, v)).transpose(1, 2).flatten(2)

        q = split_heads(attn, attn.to_q(hidden_states))
        out = look(q, attn.to_k(encoder_hidden_states), attn.to_v(encoder_hidden_states))
        out = out + scale * look(q, F.linear(tokens, self.to_k_ip), F.linear(tokens, self.to_v_ip))
        return attn.to_out[1](attn.to_out[0](out))


class IpAdapter:
    """The loaded adapter: its blocks are installed in `unet`, `tokens` encodes a style image."""

    def __init__(self, files: AdapterFiles, unet, device: str, dtype) -> None:
        self.device, self.dtype = device, dtype
        with safe_open(files.weights, framework="pt") as f:
            state = {k: f.get_tensor(k) for k in f.keys()}  # noqa: SIM118 - not a dict
        self.proj = ImageProjection(files)
        self.proj.load_state_dict({k.removeprefix("image_proj."): v for k, v in state.items() if k[:6] == "image_"})
        self.proj.to(device, dtype).eval()
        self._install(files, unet, state)
        self.encoder = (
            CLIPVisionModelWithProjection.from_pretrained(
                files.encoder, dtype=dtype, use_safetensors=True, local_files_only=True
            )
            .to(device)
            .eval()
        )
        self.size = self.encoder.config.image_size
        with torch.inference_mode():
            self.no_image = self.proj(torch.zeros((1, files.clip), device=device, dtype=dtype))

    def _install(self, files: AdapterFiles, unet, state: dict) -> None:
        """Weights are numbered by the position of each processor in the U-Net: self-attention
        blocks are even, cross-attention blocks odd."""
        processors = dict(unet.attn_processors)
        modules = dict(unet.named_modules())
        cross = [(i, name) for i, name in enumerate(processors) if name.endswith("attn2.processor")]
        for i, name in cross:
            attn = modules[name.removesuffix(".processor")]
            pair = [state.get(f"ip_adapter.{i}.{part}.weight") for part in ("to_k_ip", "to_v_ip")]
            want = (attn.to_k.out_features, files.width)
            if any(w is None or tuple(w.shape) != want for w in pair):
                raise RpcError(
                    MODEL_LOAD_FAILED,
                    f"ip_adapter {files.weights} does not fit this U-Net: block {i} needs weights of shape {want}",
                )
            processors[name] = StyleAttention(processors[name], *(w.to(self.device, self.dtype) for w in pair))
        extra = sum(k.endswith(".to_k_ip.weight") for k in state) - len(cross)
        if extra:
            raise RpcError(MODEL_LOAD_FAILED, f"ip_adapter {files.weights} has {extra} more blocks than this U-Net")
        unet.set_attn_processor(processors)

    def tokens(self, rgb: np.ndarray):
        """[H, W, 3] uint8 → the image tokens [1, T, D]. CLIP's preprocessing: the short side is
        resized to the encoder's size, then the centre square is taken."""
        h, w = rgb.shape[:2]
        x = torch.from_numpy(rgb).permute(2, 0, 1).unsqueeze(0).float().div_(255)
        k = self.size / min(h, w)
        rh, rw = max(self.size, round(h * k)), max(self.size, round(w * k))
        x = F.interpolate(x, size=(rh, rw), mode="bicubic", antialias=True, align_corners=False).clamp_(0, 1)
        top, left = (rh - self.size) // 2, (rw - self.size) // 2
        x = x[..., top : top + self.size, left : left + self.size]
        x = (x - torch.tensor(CLIP_MEAN).view(1, 3, 1, 1)) / torch.tensor(CLIP_STD).view(1, 3, 1, 1)
        return self.proj(self.encoder(x.to(self.device, self.dtype)).image_embeds)
