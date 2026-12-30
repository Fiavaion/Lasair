"""`diffusion.sd`: real-time Stable Diffusion img2img (SD-Turbo, SD 1.5 LCM and SDXL-Turbo class models).

Clean-room implementation of the StreamDiffusion techniques (Kodaira et al.,
arXiv 2312.12491) from the paper's equations; diffusers and transformers are
used only to load the networks (UNet2DConditionModel, ControlNetModel, the CLIP
encoders, AutoencoderTiny / AutoencoderKL).

With alpha_t = sqrt(abar_t) and beta_t = sqrt(1 - abar_t):

- SDEdit:            x_t0 = alpha_t0 * x0 + beta_t0 * eps0
- CFG:               eps = eps_u + g * (eps_c - eps_u)
- virtual residual:  eps'_i = (x_ti - alpha_ti * ref_i) / beta_ti
- R-CFG:             eps = d * eps'_i + g * (eps_c - d * eps'_i)
    self:     ref_i = x0 (the element's input latent), no negative pass
    onetime:  one real negative pass on the newest element gives
              ref_0 = (x_t0 - beta_t0 * eps_u) / alpha_t0
- stream batch: one U-Net pass denoises a batch whose elements sit at
  different steps; element i predicts x0_i = (x_ti - beta_ti * eps_i) / alpha_ti
  and moves to the next step with x_t(i+1) = alpha_t(i+1) * x0_i + beta_t(i+1) * eps_i
  (deterministic DDIM). The oldest element's x0 is the output.
- similarity filter (SSF): S = <I, I_ref> / (|I| |I_ref|);
  P(skip) = max(0, (S - eta) / (1 - eta)); a frame that is not skipped becomes the reference.
  Nothing is skipped until a changed prompt, guidance, LoRA or extra image has left the batch.
- v-prediction models (Salimans & Ho, arXiv 2202.00512; the scheduler's `prediction_type`):
  eps = alpha_t * v + beta_t * x_t.

Extra images belong to the frame they came with: each element of the stream batch carries its own
control image, style tokens and scales until it leaves the batch.

- ControlNet (Zhang et al., arXiv 2302.05543), load option `controlnet`, frame image `control`:
  its residuals, times `control_scale`, are added to the U-Net's skip connections. They are added
  in the negative pass too (the paper's default), with that pass's own prompt: the structure then
  holds on both sides of the guidance difference, which guides only the prompt. The virtual
  negative of `self` and `onetime` needs no pass; the real one of `onetime` gets the newest
  element's control image.
- IP-Adapter (`ip_adapter.py`), load option `ip_adapter`, frame image `style`, `style_scale`. A
  negative pass sees the tokens of the zero image embedding at the same scale.
- An extra image that is absent, has scale 0 or has no network loaded costs and changes nothing.

Model classes, told apart by the model's own config files:

- SDXL (U-Net `addition_embed_type: text_time`; Podell et al., arXiv 2307.01952): two text encoders
  (penultimate layers, concatenated), the second one's pooled embedding, and size/crop time ids.
- Latent consistency models (Luo et al., arXiv 2310.04378; `LCMScheduler`, or a U-Net with
  `time_cond_proj_dim`): with s = timestep_scaling and sigma = 0.5,
      x0 = c_out * x0_eps + c_skip * x_t,
      c_skip = sigma^2 / ((s t)^2 + sigma^2),  c_out = s t / sqrt((s t)^2 + sigma^2),
  timesteps on the solver grid the model was distilled on, and multistep consistency sampling:
  x_t(i+1) = alpha * x0 + beta * noise_i, with a noise per step that is fixed for the stream so a
  still input gives a still picture.
- A U-Net with `time_cond_proj_dim` takes the guidance as an input (w = guidance - 1), so it runs
  one conditional pass whatever `rcfg` says, and the negative prompt has no effect.

Weights (model, VAE, LoRA, ControlNet, IP-Adapter) load as safetensors only: a project can name any folder, and a
pickle-format checkpoint runs code when it is loaded, so those are refused with advice to convert.
They load only from this host's disk (`local_files_only=True`, and a path that is not there is
refused first): a name like `someone/repo` is never fetched from a model hub.
"""

from __future__ import annotations

import json
import logging
import math
import random
from collections import OrderedDict
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from ..capabilities import installed
from ..errors import INVALID_PARAMS, MODEL_LOAD_FAILED, UNSUPPORTED, RpcError
from ..frames import Frame
from ..paths import resolve_model
from . import Adapter, Progress, attention

log = logging.getLogger("lsr_ai_host.diffusion")

EMBED_CACHE = 64
RCFG_MODES = ("none", "self", "onetime")
# Weight formats loaded through pickle: never loaded here (a project could name one).
PICKLE_SUFFIXES = (".ckpt", ".pt", ".pth", ".bin", ".pkl", ".pickle")


def pick_device(torch) -> str:
    if torch.cuda.is_available():
        return "cuda"
    if torch.backends.mps.is_available():
        return "mps"
    return "cpu"


def turbo_timesteps(steps: int, strength: float, train_steps: int = 1000) -> list[int]:
    """`steps` denoising timesteps, trailing spacing, starting at `strength` of the schedule.

    strength 1.0 starts from (almost) pure noise at t=999; 0.5 starts at t=499.
    """
    start = max(1, min(train_steps, round(strength * train_steps)))
    ts = [max(0, round(start * (steps - i) / steps) - 1) for i in range(steps)]
    return sorted(set(ts), reverse=True)


def lcm_timesteps(ts: list[int], train_steps: int, solver_steps: int) -> list[int]:
    """`ts` moved to the grid a consistency model was distilled on: k-1, 2k-1, ... train_steps-1."""
    k = train_steps // solver_steps
    return sorted({min(solver_steps, max(1, round((t + 1) / k))) * k - 1 for t in ts}, reverse=True)


def guidance_embedding(w: float, dim: int, torch):
    """Sinusoidal embedding of the guidance weight, [1, dim] (LCM, arXiv 2310.04378)."""
    half = dim // 2
    freq = torch.exp(torch.arange(half, dtype=torch.float32) * (-math.log(10000.0) / (half - 1)))
    angle = 1000.0 * w * freq
    return torch.nn.functional.pad(torch.cat([angle.sin(), angle.cos()]), (0, dim % 2)).unsqueeze(0)


def alphas_cumprod(config: dict, torch):
    n = config.get("num_train_timesteps", 1000)
    lo, hi = config.get("beta_start", 0.00085), config.get("beta_end", 0.012)
    if config.get("beta_schedule", "scaled_linear") == "scaled_linear":
        betas = torch.linspace(lo**0.5, hi**0.5, n, dtype=torch.float64) ** 2
    else:
        betas = torch.linspace(lo, hi, n, dtype=torch.float64)
    return torch.cumprod(1.0 - betas, dim=0)


def _variant(folder: Path) -> str | None:
    return "fp16" if any(folder.glob("*.fp16.safetensors")) else None


def _pickle_refusal(file: Path) -> RpcError:
    return RpcError(
        MODEL_LOAD_FAILED,
        f"{file} is a pickle-format weight file, which can run code when it is loaded; "
        "this host loads only safetensors weights: convert it to .safetensors",
    )


def on_disk(target: Path, what: str) -> None:
    """Refuses a path that is not on this host's disk. The loaders would read such a string as a
    model hub repository and download it, outside the model manager and the egress gate."""
    if not target.exists():
        raise RpcError(
            MODEL_LOAD_FAILED,
            f"{what} {target} is not on this host's disk; the host loads only files already on its "
            "disk and never downloads from a model hub (get catalogue models with the model manager)",
        )


def safetensors_only(target: Path) -> None:
    """Refuses weights that would be unpickled: `target` must be a `.safetensors` file or a
    folder holding one (a `.bin` beside it is ignored, because every load passes
    `use_safetensors=True`). A path that does not exist is left to the loader to report.
    A shard index may name only `.safetensors` files of its own folder: the loaders follow it to
    whatever it names."""
    if target.is_file():
        if target.suffix.lower() != ".safetensors":
            raise _pickle_refusal(target)
    elif target.is_dir() and not any(target.glob("*.safetensors")):
        weights = sorted(p for p in target.iterdir() if p.suffix.lower() in PICKLE_SUFFIXES)
        if weights:
            raise _pickle_refusal(weights[0])
    if target.is_dir():
        no_adapter_config(target)
        for file in sorted(target.iterdir()):
            # `<weights>.safetensors.index.json`, with a variant's name before `.json`. The disk may
            # not tell upper from lower case, so neither does this.
            if ".safetensors.index." in file.name.lower():
                check_shard_index(file)


def check_shard_index(index: Path) -> None:
    try:
        shards = json.loads(index.read_text(encoding="utf-8"))["weight_map"].values()
        names = {str(name) for name in shards}
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as e:
        raise RpcError(MODEL_LOAD_FAILED, f"cannot read {index}: {type(e).__name__}: {e}") from None
    for name in sorted(names):
        if "/" in name or "\\" in name:
            raise RpcError(MODEL_LOAD_FAILED, f"{index} names {name!r}, which is not a file of its folder")
        if not name.lower().endswith(".safetensors"):
            raise _pickle_refusal(index.parent / name)


def no_adapter_config(folder: Path) -> None:
    """With peft installed, transformers follows this file to another model, on the hub too."""
    if (folder / "adapter_config.json").exists():
        raise RpcError(
            MODEL_LOAD_FAILED,
            f"{folder} holds an adapter_config.json, which would load another model in its place: "
            "remove the file, or load the adapter as a LoRA",
        )


def lora_file(target: Path) -> Path:
    """The one `.safetensors` file a `lora` path means."""
    on_disk(target, "lora")
    if target.is_file():
        safetensors_only(target)
        return target
    found = sorted(target.glob("*.safetensors"))
    if len(found) != 1:
        if not found:
            safetensors_only(target)
        what = "holds several files: name one" if found else "holds no .safetensors file"
        raise RpcError(MODEL_LOAD_FAILED, f"lora {target} {what}")
    return found[0]


def read_config(folder: Path) -> dict:
    try:
        config = json.loads((folder / "config.json").read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        raise RpcError(MODEL_LOAD_FAILED, f"cannot read {folder / 'config.json'}: {e}") from None
    if not isinstance(config, dict):
        raise RpcError(MODEL_LOAD_FAILED, f"{folder / 'config.json'} is not a JSON object")
    return config


def family_name(width: int) -> str:
    known = {768: "SD 1.x", 1024: "SD 2.x", 2048: "SDXL"}
    return f"{known.get(width, 'a model')} (cross-attention width {width})"


# What a ControlNet and its U-Net must share, with diffusers' defaults for absent fields.
FAMILY = {
    "cross_attention_dim": 1280,
    "block_out_channels": [320, 640, 1280, 1280],
    "layers_per_block": 2,
    "in_channels": 4,
    "addition_embed_type": None,
    "projection_class_embeddings_input_dim": None,
}


def check_controlnet(folder: Path, unet: dict) -> None:
    """Refuses, before anything is loaded, a ControlNet that cannot run with this U-Net config."""
    on_disk(folder, "controlnet")
    safetensors_only(folder)
    if not (folder / "config.json").is_file():
        raise RpcError(MODEL_LOAD_FAILED, f"controlnet {folder} is not a diffusers ControlNet folder (config.json)")
    config = read_config(folder)
    kind = config.get("_class_name", "ControlNetModel")
    if kind != "ControlNetModel" or config.get("conditioning_channels", 3) != 3:
        raise RpcError(
            MODEL_LOAD_FAILED, f"controlnet {folder} ({kind}) is not a ControlNet with one RGB control image"
        )
    ours, theirs = ({k: c.get(k, d) for k, d in FAMILY.items()} for c in (unet, config))
    if ours["cross_attention_dim"] != theirs["cross_attention_dim"]:
        raise RpcError(
            MODEL_LOAD_FAILED,
            f"controlnet {folder} is for {family_name(theirs['cross_attention_dim'])}, the model is "
            f"{family_name(ours['cross_attention_dim'])}: choose a ControlNet made for the model's family",
        )
    for k in FAMILY:
        if ours[k] != theirs[k]:
            raise RpcError(
                MODEL_LOAD_FAILED, f"controlnet {folder} does not fit the model: {k} is {theirs[k]}, not {ours[k]}"
            )


class Params:
    """Validated `FrameSubmit.params` for `diffusion.sd`."""

    def __init__(self, p: dict) -> None:
        prompts = p.get("prompts", [{"text": "", "weight": 1.0}])
        if isinstance(prompts, str):
            prompts = [{"text": prompts, "weight": 1.0}]
        if not isinstance(prompts, list) or not prompts:
            raise RpcError(INVALID_PARAMS, "prompts must be a non-empty list of {text, weight}")
        blend: dict[str, float] = {}
        for item in prompts:
            if not isinstance(item, dict) or not isinstance(item.get("text"), str):
                raise RpcError(INVALID_PARAMS, "each prompt needs a text")
            w = item.get("weight", 1.0)
            if not isinstance(w, (int, float)) or isinstance(w, bool) or not math.isfinite(w) or w < 0:
                raise RpcError(INVALID_PARAMS, "prompt weights must be finite and >= 0")
            blend[item["text"]] = blend.get(item["text"], 0.0) + float(w)
        total = sum(blend.values())
        if total <= 0:
            blend = dict.fromkeys(blend, 1.0)
            total = float(len(blend))
        self.blend = tuple((t, w / total) for t, w in blend.items() if w > 0)
        self.negative = self._get(p, "negative", str, "")
        self.seed = int(self._num(p, "seed", 0, 0, 2**63 - 1))
        self.strength = self._num(p, "strength", 0.5, 0.0, 1.0)
        self.steps = int(self._num(p, "steps", 1, 1, 4))
        self.guidance = self._num(p, "guidance", 1.0, 0.0, 30.0)
        self.rcfg = self._get(p, "rcfg", str, "none")
        if self.rcfg not in RCFG_MODES:
            raise RpcError(INVALID_PARAMS, f"rcfg must be one of {RCFG_MODES}")
        self.delta = self._num(p, "delta", 1.0, 0.0, 10.0)
        self.similarity = self._num(p, "similarity", 0.0, 0.0, 1.0)
        self.control_scale = self._num(p, "control_scale", 1.0, 0.0, 2.0)
        self.style_scale = self._num(p, "style_scale", 0.6, 0.0, 2.0)
        lora = p.get("lora") or []
        if not isinstance(lora, list) or not all(isinstance(x, dict) and isinstance(x.get("path"), str) for x in lora):
            raise RpcError(INVALID_PARAMS, "lora must be a list of {path, weight}")
        self.lora = tuple((x["path"], self._num(x, "weight", 1.0, -10.0, 10.0)) for x in lora)

    @staticmethod
    def _get(p: dict, name: str, kind: type, default: Any) -> Any:
        v = p.get(name, default)
        if not isinstance(v, kind):
            raise RpcError(INVALID_PARAMS, f"{name} must be {kind.__name__}")
        return v

    @staticmethod
    def _num(p: dict, name: str, default: float, lo: float, hi: float) -> float:
        v = p.get(name, default)
        if not isinstance(v, (int, float)) or isinstance(v, bool) or not lo <= v <= hi:
            raise RpcError(INVALID_PARAMS, f"{name} must be a number in [{lo}, {hi}]")
        return float(v)


@dataclass(frozen=True)
class Extras:
    """The extra conditioning of one element of the stream batch (None = not used)."""

    control: Any = None  # [1, 3, ph, pw] in [0, 1]
    control_scale: float = 0.0
    style: Any = None  # image tokens [1, T, D]
    style_scale: float = 0.0


class StreamState:
    """One session's stream: latents in flight, noise, similarity reference, buffers."""

    def __init__(self) -> None:
        self.layout: tuple | None = None
        self.size: tuple[int, int] = (0, 0)  # processing size (multiples of 64)
        self.seed: int | None = None
        self.rng = random.Random(0)
        self.noise = None  # eps0, [1, 4, h, w]
        self.pending = None  # latents in flight at steps 1..n-1, [n-1, 4, h, w]
        self.pending_ref = None  # their R-CFG references
        self.batch = None  # [n, 4, h, w]
        self.batch_ref = None
        self.extras: list[Extras] = []  # of the last batch, newest element first
        self.time_ids = None  # SDXL size and crop conditioning, [1, 6]
        self.step_noise = None  # LCM: the noise of steps 1..n-1
        self.c_skip = None  # LCM boundary scalings, [n, 1, 1, 1]
        self.c_out = None
        self.style_image: bytes | None = None  # the pixels `style_tokens` came from
        self.style_tokens = None
        self.timesteps = None  # [n] (or [2n] for full CFG)
        self.alpha = None  # [n, 1, 1, 1]
        self.beta = None
        self.host_in = None  # uint8 [H, W, 4] on the CPU
        self.dev_in = None  # uint8 [H, W, 4] on the device
        self.ssf_ref = None
        self.prev_look: tuple | None = None  # all but the input that made prev_out
        self.settle = 0  # frames until the last change of it has left the batch
        self.prev_out: Frame | None = None


class DiffusionAdapter(Adapter):
    kind = "diffusion.sd"
    weight_options = ("vae", "vae_path", "device", "dtype", "controlnet", "ip_adapter")

    @classmethod
    def available(cls) -> bool:
        return all(installed(m) for m in ("torch", "diffusers", "transformers"))

    def __init__(self, model_id: str, path: str | None, options: dict, progress: Progress) -> None:
        super().__init__(model_id, path, options, progress)
        if not path:
            raise RpcError(MODEL_LOAD_FAILED, "diffusion.sd needs path = the model folder")
        root = Path(path).expanduser()
        on_disk(root, "model")
        if root.is_file():
            safetensors_only(root)  # a pickle checkpoint gets the conversion advice
        if not (root / "unet").is_dir() or not (root / "text_encoder").is_dir():
            raise RpcError(MODEL_LOAD_FAILED, f"{root} is not a diffusers model folder (unet/, text_encoder/)")
        no_adapter_config(root)
        unet_config = read_config(root / "unet")
        self.xl = unet_config.get("addition_embed_type") == "text_time"
        if self.xl and not (root / "text_encoder_2").is_dir():
            raise RpcError(MODEL_LOAD_FAILED, f"{root} is an SDXL model without its second text encoder")
        for part in ("text_encoder", "text_encoder_2", "unet") if self.xl else ("text_encoder", "unet"):
            safetensors_only(root / part)
        controlnet, ip_path = self._extra_path(options, "controlnet"), self._extra_path(options, "ip_adapter")
        if controlnet is not None:
            check_controlnet(controlnet, unet_config)
        if ip_path is not None:
            from . import ip_adapter

            ip_files = ip_adapter.find(ip_path)
            ip_adapter.check_family(ip_files, unet_config.get("cross_attention_dim", 1280))

        import torch
        from diffusers import AutoencoderKL, AutoencoderTiny, UNet2DConditionModel
        from transformers import CLIPTextModel, CLIPTokenizer

        self.torch = torch
        self.device = options.get("device") or pick_device(torch)
        dtype_name = options.get("dtype") or ("float32" if self.device == "cpu" else "float16")
        self.dtype = {"float16": torch.float16, "bfloat16": torch.bfloat16, "float32": torch.float32}[dtype_name]

        progress("tokenizer", 0.05)
        self.tokenizer = CLIPTokenizer.from_pretrained(root, subfolder="tokenizer", local_files_only=True)
        progress("text_encoder", 0.15)
        self.text_encoder = (
            CLIPTextModel.from_pretrained(
                root,
                subfolder="text_encoder",
                dtype=self.dtype,
                variant=_variant(root / "text_encoder"),
                use_safetensors=True,
                local_files_only=True,
            )
            .to(self.device)
            .eval()
        )
        self.text_encoder_2 = None
        if self.xl:
            from transformers import CLIPTextModelWithProjection

            self.tokenizer_2 = CLIPTokenizer.from_pretrained(root, subfolder="tokenizer_2", local_files_only=True)
            self.text_encoder_2 = (
                CLIPTextModelWithProjection.from_pretrained(
                    root,
                    subfolder="text_encoder_2",
                    dtype=self.dtype,
                    variant=_variant(root / "text_encoder_2"),
                    use_safetensors=True,
                    local_files_only=True,
                )
                .to(self.device)
                .eval()
            )
        progress("unet", 0.35)
        self.unet = (
            UNet2DConditionModel.from_pretrained(
                root,
                subfolder="unet",
                torch_dtype=self.dtype,
                variant=_variant(root / "unet"),
                use_safetensors=True,
                local_files_only=True,
            )
            .to(self.device)
            .eval()
        )
        attention.speed_up(self.unet, self.device)
        self.guidance_dim = unet_config.get("time_cond_proj_dim")
        self.controlnet = self.ip_adapter = None
        if controlnet is not None:
            from diffusers import ControlNetModel

            progress("controlnet", 0.7)
            self.controlnet = (
                ControlNetModel.from_pretrained(
                    controlnet,
                    torch_dtype=self.dtype,
                    variant=_variant(controlnet),
                    use_safetensors=True,
                    local_files_only=True,
                )
                .to(self.device)
                .eval()
            )
            attention.speed_up(self.controlnet, self.device)
        if ip_path is not None:
            progress("ip_adapter", 0.8)
            self.ip_adapter = ip_adapter.IpAdapter(ip_files, self.unet, self.device, self.dtype)
        progress("vae", 0.85)
        self.vae_dtype = self.dtype
        tiny = "taesdxl" if self.xl else "taesd"
        vae_path = Path(options.get("vae_path") or root.parent / tiny).expanduser()
        if options.get("vae", "tiny") == "tiny" and (vae_path / "config.json").is_file():
            safetensors_only(vae_path)
            self.vae = (
                AutoencoderTiny.from_pretrained(
                    vae_path, torch_dtype=self.dtype, use_safetensors=True, local_files_only=True
                )
                .to(self.device)
                .eval()
            )
            self.tiny_vae = True
        else:
            if options.get("vae", "tiny") == "tiny":
                log.warning("no tiny VAE at %s; using the model's full VAE (slower)", vae_path)
            safetensors_only(root / "vae")
            if self.xl and self.dtype == torch.float16 and read_config(root / "vae").get("force_upcast", True):
                self.vae_dtype = torch.float32  # SDXL's own VAE overflows in float16
            self.vae = (
                AutoencoderKL.from_pretrained(
                    root,
                    subfolder="vae",
                    torch_dtype=self.vae_dtype,
                    variant=_variant(root / "vae"),
                    use_safetensors=True,
                    local_files_only=True,
                )
                .to(self.device)
                .eval()
            )
            self.tiny_vae = False
        self.vae_scale = float(self.vae.config.scaling_factor)
        with open(root / "scheduler" / "scheduler_config.json") as f:
            scheduler = json.load(f)
        self.abar = alphas_cumprod(scheduler, torch)
        prediction = scheduler.get("prediction_type", "epsilon")
        if prediction not in ("epsilon", "v_prediction"):
            raise RpcError(MODEL_LOAD_FAILED, f"{root}: prediction_type {prediction!r} is not supported")
        if scheduler.get("rescale_betas_zero_snr"):
            raise RpcError(
                MODEL_LOAD_FAILED,
                f"{root}: models with a zero-SNR noise schedule (rescale_betas_zero_snr) are not supported",
            )
        self.v_prediction = prediction == "v_prediction"
        self.lcm = scheduler.get("_class_name") == "LCMScheduler" or self.guidance_dim is not None
        self.lcm_scaling = float(scheduler.get("timestep_scaling", 10.0))
        self.lcm_solver_steps = int(scheduler.get("original_inference_steps", 50))
        self.zero_empty_negative = False
        if self.xl and (root / "model_index.json").is_file():
            with open(root / "model_index.json") as f:
                self.zero_empty_negative = bool(json.load(f).get("force_zeros_for_empty_prompt", False))
        self.embeds: OrderedDict[str, Any] = OrderedDict()
        self._lora_loaded: dict[str, str] = {}
        self._lora_active: tuple = ()
        progress("ready", 1.0)

    @staticmethod
    def _extra_path(options: dict, name: str) -> Path | None:
        """A load option naming extra weights: a path on this host, or a name in its models folder."""
        value = options.get(name)
        if value is None or value == "":
            return None
        if not isinstance(value, str):
            raise RpcError(INVALID_PARAMS, f"{name} must be a string")
        return resolve_model(value)

    def new_state(self) -> StreamState:
        return StreamState()

    def close(self) -> None:
        del self.unet, self.text_encoder, self.text_encoder_2, self.vae, self.controlnet, self.ip_adapter
        self.embeds.clear()
        if self.device == "cuda":
            self.torch.cuda.empty_cache()
        elif self.device == "mps":
            self.torch.mps.empty_cache()

    # ---- conditioning -----------------------------------------------------

    def _encode_text(self, text: str) -> tuple:
        """(token embeddings, pooled embedding or None), encoded once per distinct text (LRU cache
        shared by all sessions)."""
        hit = self.embeds.get(text)
        if hit is not None:
            self.embeds.move_to_end(text)
            return hit

        def ids(tokenizer):
            return tokenizer(
                text, padding="max_length", max_length=tokenizer.model_max_length, truncation=True, return_tensors="pt"
            ).input_ids.to(self.device)

        with self.torch.inference_mode():
            if self.xl:
                first = self.text_encoder(ids(self.tokenizer), output_hidden_states=True).hidden_states[-2]
                second = self.text_encoder_2(ids(self.tokenizer_2), output_hidden_states=True)
                emb = self.torch.cat([first, second.hidden_states[-2]], dim=-1), second.text_embeds
            else:
                emb = self.text_encoder(ids(self.tokenizer))[0], None
        self.embeds[text] = emb
        if len(self.embeds) > EMBED_CACHE:
            self.embeds.popitem(last=False)
        return emb

    def embed(self, text: str):
        return self._encode_text(text)[0]

    def condition(self, blend: tuple[tuple[str, float], ...]):
        """Prompt Blend: the weighted sum of the distinct prompts' embeddings (weights sum to 1)."""
        return self._blend(blend, 0)

    def _blend(self, blend: tuple[tuple[str, float], ...], part: int):
        if len(blend) == 1:
            return self._encode_text(blend[0][0])[part]
        acc = None
        for text, w in blend:
            term = self._encode_text(text)[part].float() * w
            acc = term if acc is None else acc.add_(term)
        return acc.to(self.dtype)

    def _positive(self, blend: tuple[tuple[str, float], ...]) -> tuple:
        return self.condition(blend), self._blend(blend, 1) if self.xl else None

    def _negative(self, text: str) -> tuple:
        tokens, pooled = self._encode_text(text)
        if text == "" and self.zero_empty_negative:
            return self.torch.zeros_like(tokens), self.torch.zeros_like(pooled)
        return tokens, pooled

    def _apply_lora(self, lora: tuple) -> None:
        if lora == self._lora_active:
            return
        if lora and not installed("peft"):
            raise RpcError(UNSUPPORTED, "lora needs the peft package on the host")
        files = {path: lora_file(Path(path).expanduser()) for path, _ in lora if path not in self._lora_loaded}
        try:
            for path, file in files.items():
                self._lora_loaded[path] = self._load_lora(file, f"lora{len(self._lora_loaded)}")
            if lora:
                self.unet.enable_lora()
                self.unet.set_adapters([self._lora_loaded[p] for p, _ in lora], [w for _, w in lora])
            elif self._lora_active:
                self.unet.disable_lora()
        except (OSError, ValueError, KeyError, RuntimeError) as e:
            raise RpcError(UNSUPPORTED, f"cannot apply lora: {type(e).__name__}: {e}") from None
        self._lora_active = lora

    def _load_lora(self, file: Path, name: str) -> str:
        """Loads the U-Net part of a LoRA file (diffusers' layout, or the kohya layout most files
        have) as adapter `name`. Its text encoder part, if any, is not used."""
        from diffusers.loaders import StableDiffusionLoraLoaderMixin, StableDiffusionXLLoraLoaderMixin
        from safetensors.torch import load_file

        loader = StableDiffusionXLLoraLoaderMixin if self.xl else StableDiffusionLoraLoaderMixin
        # A dictionary, never a path: the loader would look a path up on the hub.
        state, alphas = loader.lora_state_dict(load_file(file), unet_config=self.unet.config)
        try:
            self.unet.load_lora_adapter(state, prefix="unet", network_alphas=alphas, adapter_name=name)
        except Exception:
            if name in getattr(self.unet, "peft_config", {}):
                self.unet.delete_adapters(name)
            raise
        # Keys that match nothing are only logged by diffusers.
        if name not in getattr(self.unet, "peft_config", {}):
            raise ValueError(f"{file} holds no LoRA weights for this model's U-Net")
        return name

    # ---- frames -----------------------------------------------------------

    def _prepare(self, st: StreamState, p: Params, frame: Frame, guided: str) -> None:
        """(Re)allocates the stream's buffers when the size, schedule or seed changes."""
        torch = self.torch
        W, H = frame.width, frame.height
        pw, ph = max(64, round(W / 64) * 64), max(64, round(H / 64) * 64)
        layout = (W, H, pw, ph, p.steps, p.strength, guided)
        if st.layout == layout and st.seed == p.seed:
            return
        ts = turbo_timesteps(p.steps, p.strength)
        if self.lcm:
            ts = lcm_timesteps(ts, len(self.abar), self.lcm_solver_steps)
        n = len(ts)
        h, w = ph // 8, pw // 8
        gen = torch.Generator("cpu").manual_seed(p.seed)
        st.noise = torch.randn((1, 4, h, w), generator=gen, dtype=torch.float32).to(self.device, self.dtype)
        st.rng = random.Random(p.seed)
        abar = self.abar[ts]
        st.alpha = abar.sqrt().view(n, 1, 1, 1).to(self.device, self.dtype)
        st.beta = (1 - abar).sqrt().view(n, 1, 1, 1).to(self.device, self.dtype)
        t = torch.tensor(ts, device=self.device, dtype=torch.long)
        st.timesteps = torch.cat([t, t]) if guided == "full" else t
        st.batch = torch.empty((n, 4, h, w), device=self.device, dtype=self.dtype)
        st.batch_ref = torch.empty_like(st.batch)
        st.pending = st.pending_ref = None
        st.extras = []
        st.style_image = None  # its cached tokens were read with the old width and height
        if self.lcm:
            st.step_noise = torch.randn((n - 1, 4, h, w), generator=gen).to(self.device, self.dtype)
            scaled = torch.tensor(ts, dtype=torch.float64).view(n, 1, 1, 1) * self.lcm_scaling
            st.c_skip = (0.25 / (scaled**2 + 0.25)).to(self.device, self.dtype)
            st.c_out = (scaled / (scaled**2 + 0.25).sqrt()).to(self.device, self.dtype)
        if self.xl:  # original size, crop corner, target size (height first)
            st.time_ids = torch.tensor([[ph, pw, 0, 0, ph, pw]], device=self.device, dtype=self.dtype)
        st.host_in = torch.empty((H, W, 4), dtype=torch.uint8)
        st.dev_in = torch.empty((H, W, 4), dtype=torch.uint8, device=self.device)
        st.ssf_ref = None
        st.prev_out = st.prev_look = None
        st.settle = 0
        st.layout, st.seed = layout, p.seed
        st.size = (pw, ph)

    def _upload(self, st: StreamState, frame: Frame):
        """Input pixels as a [1, 3, ph, pw] tensor in [-1, 1]."""
        import numpy as np

        torch = self.torch
        st.host_in.numpy().reshape(-1)[:] = np.frombuffer(frame.data, dtype=np.uint8, count=frame.nbytes)
        st.dev_in.copy_(st.host_in, non_blocking=True)
        x = st.dev_in[..., :3].permute(2, 0, 1).unsqueeze(0).to(self.dtype).div_(127.5).sub_(1.0)
        pw, ph = st.size
        if (pw, ph) != (frame.width, frame.height):
            x = torch.nn.functional.interpolate(x, size=(ph, pw), mode="bilinear", align_corners=False)
        return x

    def _encode(self, x):
        if self.tiny_vae:
            return self.vae.encode(x).latents
        return (self.vae.encode(x.to(self.vae_dtype)).latent_dist.mean * self.vae_scale).to(self.dtype)

    def _decode(self, z):
        if self.tiny_vae:
            return self.vae.decode(z).sample
        return self.vae.decode((z / self.vae_scale).to(self.vae_dtype)).sample

    def _download(self, st: StreamState, img, frame: Frame) -> Frame:
        import numpy as np

        torch = self.torch
        if img.shape[-2:] != (frame.height, frame.width):
            img = torch.nn.functional.interpolate(
                img, size=(frame.height, frame.width), mode="bilinear", align_corners=False
            )
        rgb = img[0].add(1.0).mul_(127.5).clamp_(0, 255).round_().to(torch.uint8).permute(1, 2, 0).cpu().numpy()
        out = np.empty((frame.height, frame.width, 4), dtype=np.uint8)
        out[..., :3] = rgb
        out[..., 3] = st.host_in.numpy()[..., 3]  # alpha passes through
        return Frame(frame.width, frame.height, memoryview(out).cast("B"))

    def _similar(self, st: StreamState, x, eta: float, changed: bool) -> bool:
        """The stochastic similarity filter: True if this frame should be skipped. Never while
        something other than the input `changed` and is still on its way through the batch."""
        flat = x.reshape(-1).float()
        # At eta = 1 only the reference itself would do, and the formula divides by zero: never skip.
        if eta < 1.0 and not changed and st.ssf_ref is not None and st.prev_out is not None:
            s = self.torch.nn.functional.cosine_similarity(flat, st.ssf_ref, dim=0).item()
            if st.rng.random() < max(0.0, (s - eta) / (1.0 - eta)):
                return True
        if st.ssf_ref is None:
            st.ssf_ref = flat.clone()
        else:
            st.ssf_ref.copy_(flat)
        return False

    def _used_extras(self, frame: Frame, p: Params) -> tuple:
        """(control pixels, scale, style pixels, scale): None and 0 for what this frame does not use."""
        used = []
        for net, name, scale in (
            (self.controlnet, "control", p.control_scale),
            (self.ip_adapter, "style", p.style_scale),
        ):
            image = frame.aux.get(name)
            used += (None, 0.0) if net is None or image is None or scale == 0 else (bytes(image.data), scale)
        return tuple(used)

    def _extras(self, st: StreamState, frame: Frame, used: tuple) -> Extras:
        import numpy as np

        torch = self.torch
        control, control_scale, style, style_scale = used

        def rgb(data: bytes):
            return np.frombuffer(data, np.uint8).reshape(frame.height, frame.width, 4)[..., :3].copy()

        if control is not None:
            x = torch.from_numpy(rgb(control)).to(self.device).permute(2, 0, 1).unsqueeze(0).to(self.dtype).div_(255)
            pw, ph = st.size
            if (pw, ph) != (frame.width, frame.height):
                x = torch.nn.functional.interpolate(x, size=(ph, pw), mode="bilinear", align_corners=False)
            control = x
        if style is not None:
            if style != st.style_image:
                st.style_tokens = self.ip_adapter.tokens(rgb(style))
                st.style_image = style
            style = st.style_tokens
        return Extras(control, control_scale, style, style_scale)

    def process(self, st: StreamState, frame: Frame, params: dict) -> tuple[Frame, bool]:
        p = Params(params)
        torch = self.torch
        self._apply_lora(p.lora)
        guided = p.rcfg if p.guidance > 1.0 and self.guidance_dim is None else "off"
        if guided == "none":
            guided = "full"
        self._prepare(st, p, frame, guided)
        used = self._used_extras(frame, p)
        with torch.inference_mode():
            x = self._upload(st, frame)
            look = (used, p.blend, p.negative, p.guidance, p.delta, p.lora)
            if look != st.prev_look:
                st.settle = st.batch.shape[0]
            if p.similarity > 0 and self._similar(st, x, p.similarity, st.settle > 0):
                return st.prev_out, True
            x0 = self._encode(x)
            cond = self._positive(p.blend)
            uncond = self._negative(p.negative) if guided in ("full", "onetime") else None
            out_latent = self._stream_step(st, x0, cond, uncond, guided, p, self._extras(st, frame, used))
            img = self._decode(out_latent)
            out = self._download(st, img, frame)
        st.prev_out, st.prev_look = out, look
        st.settle = max(0, st.settle - 1)
        return out, False

    def _predict(self, st: StreamState, x, t, rows: list, extras: list[Extras], cond: tuple, uncond, p: Params):
        """One U-Net pass (after one ControlNet pass, if used). Row i of `x` belongs to the batch
        element `rows[i][0]` and is a negative row if `rows[i][1]`."""
        torch = self.torch
        m = len(rows)
        negatives = any(negative for _, negative in rows)

        def arrange(pos, neg):
            if not negatives:
                return pos.expand(m, *(-1,) * (pos.dim() - 1))
            return torch.cat([neg if negative else pos for _, negative in rows])

        def scales(values, dims):
            return torch.tensor(values, device=self.device, dtype=self.dtype).view(m, *(1,) * dims)

        hidden = arrange(cond[0], uncond and uncond[0])
        kwargs: dict[str, Any] = {}
        if self.xl:
            pooled = arrange(cond[1], uncond and uncond[1])
            kwargs["added_cond_kwargs"] = {"text_embeds": pooled, "time_ids": st.time_ids.expand(m, -1)}
        own = [extras[element] for element, _ in rows]
        control = next((e.control for e in own if e.control is not None), None)
        if control is not None:
            blank = torch.zeros_like(control)
            down, mid = self.controlnet(
                x,
                t,
                encoder_hidden_states=hidden,
                controlnet_cond=torch.cat([blank if e.control is None else e.control for e in own]),
                conditioning_scale=scales([e.control_scale for e in own], 3),
                return_dict=False,
                **kwargs,
            )
            kwargs["down_block_additional_residuals"] = down
            kwargs["mid_block_additional_residual"] = mid
        if any(e.style is not None for e in own):
            blank = self.ip_adapter.no_image
            tokens = [
                blank if negative or e.style is None else e.style for e, (_, negative) in zip(own, rows, strict=True)
            ]
            style = torch.cat(tokens), scales([e.style_scale for e in own], 2)
            kwargs["cross_attention_kwargs"] = {"ip_hidden_states": style}
        if self.guidance_dim is not None:
            w = guidance_embedding(max(0.0, p.guidance - 1.0), self.guidance_dim, torch)
            kwargs["timestep_cond"] = w.to(self.device, self.dtype).expand(m, -1)
        out = self.unet(x, t, encoder_hidden_states=hidden, **kwargs).sample
        if self.v_prediction:
            element = [i for i, _ in rows]
            out = st.alpha[element] * out + st.beta[element] * x
        return out

    def _stream_step(self, st: StreamState, x0, cond: tuple, uncond, guided: str, p: Params, newest: Extras):
        """One U-Net pass over the stream batch; returns the finished element's x0."""
        torch = self.torch
        n = st.batch.shape[0]
        a, b = st.alpha, st.beta
        x_t0 = a[0] * x0 + b[0] * st.noise  # SDEdit
        if st.pending is None and n > 1:
            # Fill the pipeline with the first frame at every later step.
            st.pending = a[1:] * x0 + b[1:] * (st.step_noise if self.lcm else st.noise)
            st.pending_ref = x0.expand(n - 1, -1, -1, -1).clone()
        extras = [newest, *st.extras[:-1]] if st.extras else [newest] * n
        st.batch[0:1] = x_t0
        st.batch_ref[0:1] = x0
        if n > 1:
            st.batch[1:] = st.pending
            st.batch_ref[1:] = st.pending_ref
        x = st.batch
        rows = [(i, False) for i in range(n)]
        if guided == "full":
            rows = [(i, True) for i in range(n)] + rows
            out = self._predict(st, torch.cat([x, x]), st.timesteps, rows, extras, cond, uncond, p)
            eps_u, eps_c = out.chunk(2)
            eps = eps_u + p.guidance * (eps_c - eps_u)
        elif guided == "onetime":
            t = torch.cat([st.timesteps, st.timesteps[:1]])
            out = self._predict(st, torch.cat([x, x_t0]), t, [*rows, (0, True)], extras, cond, uncond, p)
            eps_c, eps_u0 = out[:n], out[n:]
            st.batch_ref[0:1] = (x_t0 - b[0] * eps_u0) / a[0]  # x-hat_0 from the one real negative pass
            eps = self._rcfg(eps_c, x, st.batch_ref, a, b, p)
        else:
            eps_c = self._predict(st, x, st.timesteps, rows, extras, cond, uncond, p)
            eps = self._rcfg(eps_c, x, st.batch_ref, a, b, p) if guided == "self" else eps_c
        x0_pred = (x - b * eps) / a
        if self.lcm:
            x0_pred = st.c_out * x0_pred + st.c_skip * x
        if n > 1:
            st.pending = a[1:] * x0_pred[:-1] + b[1:] * (st.step_noise if self.lcm else eps[:-1])
            st.pending_ref = st.batch_ref[:-1].clone()
        st.extras = extras
        return x0_pred[-1:]

    @staticmethod
    def _rcfg(eps_c, x, ref, a, b, p: Params):
        virtual = (x - a * ref) / b  # residual noise against the reference
        return p.delta * virtual + p.guidance * (eps_c - p.delta * virtual)
