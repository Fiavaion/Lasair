"""`diffusion.sd` with a ControlNet, an IP-Adapter, LCM and SDXL models: tiny random networks on the CPU.

Nothing is downloaded: every model folder is made here, with real configs' cross-attention widths
(768 SD 1.x, 1024 SD 2.x, 2048 SDXL) on U-Nets of two small blocks.
"""

import importlib.util
import json
import shutil

import pytest

torch = pytest.importorskip("torch")
pytest.importorskip("diffusers")
pytest.importorskip("transformers")
np = pytest.importorskip("numpy")

from diffusers import AutoencoderKL, AutoencoderTiny, ControlNetModel, LCMScheduler, UNet2DConditionModel
from diffusers.pipelines.latent_consistency_models.pipeline_latent_consistency_text2img import (
    LatentConsistencyModelPipeline,
)
from safetensors.torch import save_file
from transformers import (
    CLIPTextConfig,
    CLIPTextModel,
    CLIPTextModelWithProjection,
    CLIPVisionConfig,
    CLIPVisionModelWithProjection,
)

from lsr_ai_host.adapters.diffusion import DiffusionAdapter, Params, guidance_embedding, lcm_timesteps
from lsr_ai_host.errors import INVALID_PARAMS, MODEL_LOAD_FAILED, RpcError
from lsr_ai_host.frames import Frame

SIZE = 64
WIDTHS = {"sd15": 768, "lcm": 768, "sd21": 1024, "xl": 2048}
XL = {
    "addition_embed_type": "text_time",
    "addition_time_embed_dim": 8,
    "projection_class_embeddings_input_dim": 6 * 8 + 1280,
}
GUIDANCE = {
    "off": {},
    "self": {"guidance": 1.8, "rcfg": "self"},
    "onetime": {"guidance": 1.8, "rcfg": "onetime", "negative": "blur"},
    "full": {"guidance": 1.8, "rcfg": "none", "negative": "blur"},
}


def net_config(family):
    return {
        "block_out_channels": (32, 64),
        "layers_per_block": 1,
        "norm_num_groups": 8,
        "attention_head_dim": 8,
        "cross_attention_dim": WIDTHS[family],
        "down_block_types": ("CrossAttnDownBlock2D", "DownBlock2D"),
        **(XL if family == "xl" else {}),
    }


def save_tokenizer(folder):
    folder.mkdir(parents=True)
    letters = [chr(c) for c in range(33, 127)]
    vocab = [*letters, *(c + "</w>" for c in letters), "<|startoftext|>", "<|endoftext|>"]
    (folder / "vocab.json").write_text(json.dumps({t: i for i, t in enumerate(vocab)}))
    (folder / "merges.txt").write_text("#version: 0.2\n")
    (folder / "tokenizer_config.json").write_text('{"tokenizer_class": "CLIPTokenizer", "model_max_length": 77}')
    return len(vocab)


def text_config(vocab, width, projection):
    return CLIPTextConfig(
        vocab_size=vocab,
        hidden_size=width,
        intermediate_size=32,
        num_hidden_layers=2,
        num_attention_heads=4,
        projection_dim=projection,
        bos_token_id=vocab - 2,
        eos_token_id=vocab - 1,
        pad_token_id=vocab - 1,
    )


def save_model(root, family):
    vocab = save_tokenizer(root / "tokenizer")
    width = WIDTHS[family]
    if family == "xl":
        shutil.copytree(root / "tokenizer", root / "tokenizer_2")
        CLIPTextModelWithProjection(text_config(vocab, 1280, 1280)).save_pretrained(root / "text_encoder_2")
        width = 768
    CLIPTextModel(text_config(vocab, width, width)).save_pretrained(root / "text_encoder")
    UNet2DConditionModel(
        **net_config(family),
        up_block_types=("UpBlock2D", "CrossAttnUpBlock2D"),
        time_cond_proj_dim=16 if family == "lcm" else None,
    ).save_pretrained(root / "unet")
    scheduler = {"_class_name": "LCMScheduler" if family == "lcm" else "EulerDiscreteScheduler"}
    (root / "scheduler").mkdir()
    (root / "scheduler" / "scheduler_config.json").write_text(json.dumps(scheduler))
    (root / "model_index.json").write_text(json.dumps({"force_zeros_for_empty_prompt": family == "xl"}))


def save_controlnet(folder, family):
    net = ControlNetModel(**net_config(family), conditioning_embedding_out_channels=(8, 8, 16, 16))
    for layer in (*net.controlnet_down_blocks, net.controlnet_mid_block, net.controlnet_cond_embedding.conv_out):
        torch.nn.init.normal_(layer.weight, std=0.3)  # zero before training
    net.save_pretrained(folder)


def save_ip_adapter(folder, family, unet):
    """The layout of the h94/IP-Adapter repository: `models/<adapter>.safetensors`, `models/image_encoder/`."""
    width = WIDTHS[family]
    state = {
        "image_proj.proj.weight": torch.randn(4 * width, 24) * 0.3,
        "image_proj.proj.bias": torch.randn(4 * width),
        "image_proj.norm.weight": torch.ones(width),
        "image_proj.norm.bias": torch.zeros(width),
    }
    modules = dict(unet.named_modules())
    for i, name in enumerate(unet.attn_processors):
        if name.endswith("attn2.processor"):
            out = modules[name.removesuffix(".processor")].to_k.out_features
            state[f"ip_adapter.{i}.to_k_ip.weight"] = torch.randn(out, width) * 0.3
            state[f"ip_adapter.{i}.to_v_ip.weight"] = torch.randn(out, width) * 0.3
    (folder / "models").mkdir(parents=True)
    save_file(state, folder / "models" / "ip-adapter.safetensors")
    vision = CLIPVisionConfig(
        hidden_size=32,
        intermediate_size=32,
        projection_dim=24,
        num_hidden_layers=1,
        num_attention_heads=2,
        image_size=32,
        patch_size=16,
    )
    CLIPVisionModelWithProjection(vision).save_pretrained(folder / "models" / "image_encoder")


@pytest.fixture(scope="module")
def zoo(tmp_path_factory):
    """A models folder: `<family>`, `control-<family>`, `ip-<family>` and the tiny VAEs."""
    root = tmp_path_factory.mktemp("models")
    torch.manual_seed(0)
    for family in WIDTHS:
        save_model(root / family, family)
        save_controlnet(root / f"control-{family}", family)
        save_ip_adapter(root / f"ip-{family}", family, UNet2DConditionModel.from_pretrained(root / family / "unet"))
    for vae in ("taesd", "taesdxl"):
        AutoencoderTiny().save_pretrained(root / vae)
    old = pytest.MonkeyPatch()
    old.setenv("LSR_MODELS_DIR", str(root))
    yield root
    old.undo()


def load(zoo, family, **options):
    return DiffusionAdapter(family, str(zoo / family), {"device": "cpu", **options}, lambda stage, fraction: None)


@pytest.fixture(scope="module")
def models(zoo):
    """Each family with its ControlNet and IP-Adapter, named like catalogue ids; loaded on first use."""
    cache = {}

    def get(family):
        if family not in cache:
            cache[family] = load(zoo, family, controlnet=f"control-{family}", ip_adapter=f"ip-{family}")
        return cache[family]

    return get


def image(seed, w=SIZE, h=SIZE):
    """Smooth random colours, so that images with different seeds differ in every channel."""
    coarse = np.random.default_rng(seed).integers(0, 256, (4, 4, 4), dtype=np.uint8)
    coarse[..., 3] = 255  # the output takes the newest frame's alpha, which is no concern here
    return coarse.repeat(h // 4, 0).repeat(w // 4, 1).tobytes()


def frame(seed, control=None, style=None, w=SIZE, h=SIZE):
    aux = {"control": control, "style": style}
    return Frame(w, h, image(seed, w, h), {k: Frame(w, h, image(s, w, h)) for k, s in aux.items() if s is not None})


def run(sd, frames, **params):
    st = sd.new_state()
    params = {"prompts": [{"text": "a harbour", "weight": 1.0}], "seed": 5, "strength": 0.9, **params}
    return [np.frombuffer(sd.process(st, f, params)[0].data, np.uint8).astype(int) for f in frames]


def apart(a, b):
    return np.abs(a - b).max()


@pytest.mark.parametrize("mode", GUIDANCE)
@pytest.mark.parametrize("family", WIDTHS)
def test_control_and_style_change_the_output_and_scale_0_does_not(models, zoo, family, mode):
    sd = models(family)
    p = {"steps": 2, **GUIDANCE[mode]}
    plain = run(sd, [frame(1)] * 2, **p)[-1]
    for name, scale in (("control", "control_scale"), ("style", "style_scale")):
        one = run(sd, [frame(1, **{name: 11})] * 2, **p)[-1]
        assert apart(one, plain) > 3
        assert apart(run(sd, [frame(1, **{name: 12})] * 2, **p)[-1], one) > 0
        assert apart(run(sd, [frame(1, **{name: 11})] * 2, **p, **{scale: 2.0})[-1], one) > 0
        assert apart(run(sd, [frame(1, **{name: 11})] * 2, **p, **{scale: 0.0})[-1], plain) == 0
    both = run(sd, [frame(1, 11, 11)] * 2, **p)[-1]
    assert apart(both, run(sd, [frame(1, 11)] * 2, **p)[-1]) > 0


@pytest.mark.parametrize("mode", GUIDANCE)
@pytest.mark.parametrize("steps", [2, 3, 4])
@pytest.mark.parametrize("family", ["sd15", "lcm"])
def test_each_element_keeps_its_own_images_across_the_stream_batch(models, family, steps, mode):
    sd = models(family)
    p = {"steps": steps, "strength": 1.0, **GUIDANCE[mode]}
    # The images change on every frame, and one frame has none.
    images = [(20, 30), (21, 31), (None, None), (23, 33), (24, 34), (25, 35), (26, 36)]
    moving = run(sd, [frame(i, *pair) for i, pair in enumerate(images)], **p)
    for i in range(1, len(images) - steps + 1):
        # What frame i gives when it is the whole stream: its last element started as frame i.
        alone = run(sd, [frame(i, *images[i])] * steps, **p)[-1]
        assert apart(moving[i + steps - 1], alone) <= 1
        other = run(sd, [frame(i, *images[i - 1])] * steps, **p)[-1]
        assert apart(other, alone) > 1


def test_the_rows_of_every_guidance_pass(models, monkeypatch):
    sd = models("sd15")
    seen = {}
    controlnet, unet = sd.controlnet.forward, sd.unet.forward

    def spy_control(x, t, **kw):
        seen["control"] = kw["controlnet_cond"][:, 0, 0, 0].tolist(), kw["conditioning_scale"].flatten().tolist()
        return controlnet(x, t, **kw)

    def spy_unet(x, t, **kw):
        tokens, scale = kw["cross_attention_kwargs"]["ip_hidden_states"]
        seen["zero"] = [torch.equal(row, sd.ip_adapter.no_image[0]) for row in tokens]
        seen["style"] = scale.flatten().tolist()
        return unet(x, t, **kw)

    monkeypatch.setattr(sd.controlnet, "forward", spy_control)
    monkeypatch.setattr(sd.unet, "forward", spy_unet)
    frames = [frame(0, 20, 30), frame(1, 21, 31)]
    old, new = (f.aux["control"].data[0] / 255 for f in frames)
    for mode, elements, zero in (
        ("off", [new, old], [False, False]),
        ("self", [new, old], [False, False]),
        ("onetime", [new, old, new], [False, False, True]),
        ("full", [new, old, new, old], [True, True, False, False]),
    ):
        run(sd, frames, steps=2, control_scale=0.5, style_scale=0.25, **GUIDANCE[mode])
        assert seen["control"][0] == pytest.approx(elements)
        assert seen["control"][1] == [0.5] * len(elements)
        assert seen["zero"] == zero and seen["style"] == [0.25] * len(elements)


def test_images_without_their_network_are_ignored(models, zoo):
    bare = load(zoo, "sd15")
    want = run(bare, [frame(1)] * 2, steps=2)
    assert all(map(np.array_equal, run(bare, [frame(1, 11, 11)] * 2, steps=2), want))
    # Loading the networks alone changes nothing either.
    assert all(map(np.array_equal, run(models("sd15"), [frame(1)] * 2, steps=2), want))


@pytest.mark.parametrize("family", ["sd15", "xl"])
def test_prompt_blend_with_extra_images_and_an_odd_size(models, family):
    sd = models(family)
    f = frame(1, 11, 12, w=100, h=140)
    prompts = [{"text": "a harbour", "weight": 1}, {"text": "a forest", "weight": 1}]
    mixed = run(sd, [f] * 2, steps=2, prompts=prompts)[-1]
    assert mixed.size == 100 * 140 * 4
    assert apart(mixed, run(sd, [f] * 2, steps=2)[-1]) > 0


def test_the_style_embedding_is_computed_once_per_image(models, monkeypatch):
    sd = models("sd15")
    calls = []
    tokens = sd.ip_adapter.tokens
    monkeypatch.setattr(sd.ip_adapter, "tokens", lambda rgb: calls.append(1) or tokens(rgb))
    run(sd, [frame(i, style=s) for i, s in enumerate((5, 5, 5, 6, 6))])
    assert len(calls) == 2


def test_the_similarity_filter_never_skips_changed_images_or_scales(models):
    sd = models("sd15")
    st = sd.new_state()

    def skipped(f, **params):
        return sd.process(st, f, {"similarity": 0.5, **params})[1]

    assert not skipped(frame(1, 11, 21))
    assert skipped(frame(1, 11, 21))
    assert not skipped(frame(1, 12, 21))
    assert not skipped(frame(1, 12, 22))
    assert not skipped(frame(1, 12, 22), control_scale=0.9)
    assert not skipped(frame(1, 12, 22), control_scale=0.9, style_scale=0.9)
    assert skipped(frame(1, 12, 22), control_scale=0.9, style_scale=0.9)
    assert not skipped(frame(1), control_scale=0.9, style_scale=0.9)
    assert skipped(frame(1, 13), control_scale=0.0)  # an image that is not used does not count


@pytest.mark.parametrize("change", [{"prompts": [{"text": "a red moon", "weight": 1.0}]}, {"guidance": 2.5}])
def test_the_similarity_filter_waits_until_a_change_has_left_the_batch(models, change):
    """On a still input a new prompt or guidance shows, and shows in full, before frames are skipped again."""
    sd, st = models("sd21"), None
    params = {"prompts": [{"text": "a harbour", "weight": 1.0}], "steps": 3, "seed": 5, "rcfg": "self", "guidance": 1.8}

    def skipped(**now):
        return sd.process(st, frame(1), {"similarity": 0.01, **params, **now})[1]

    st = sd.new_state()
    assert [skipped() for _ in range(5)] == [False] * 3 + [True] * 2
    assert [skipped(**change) for _ in range(5)] == [False] * 3 + [True] * 2


def test_similarity_skip_at_its_maximum_never_skips(models):
    sd = models("sd15")
    st = sd.new_state()
    assert [sd.process(st, frame(1), {"similarity": 1.0})[1] for _ in range(3)] == [False] * 3


def test_a_zero_snr_schedule_is_refused(zoo, tmp_path):
    shutil.copytree(zoo / "sd21", tmp_path / "v")
    config = {"prediction_type": "v_prediction", "rescale_betas_zero_snr": True}
    (tmp_path / "v" / "scheduler" / "scheduler_config.json").write_text(json.dumps(config))
    with pytest.raises(RpcError, match="zero-SNR"):
        load(tmp_path, "v", vae_path=str(zoo / "taesd"))


@pytest.mark.parametrize("weight", ["x", float("nan"), float("inf"), True])
def test_a_lora_weight_is_a_number(weight):
    with pytest.raises(RpcError) as e:
        Params({"lora": [{"path": "a.safetensors", "weight": weight}]})
    assert e.value.code == INVALID_PARAMS


def test_a_kohya_lora_applies_and_one_that_fits_nothing_is_refused(zoo, tmp_path):
    sd = load(zoo, "sd15")
    plain = run(sd, [frame(1)])[0]
    state = {}
    for name, m in sd.unet.named_modules():
        if name.endswith("attn2.to_k"):
            key = "lora_unet_" + name.replace(".", "_")
            state[f"{key}.lora_down.weight"] = torch.randn(4, m.in_features)
            state[f"{key}.lora_up.weight"] = torch.randn(m.out_features, 4)
            state[f"{key}.alpha"] = torch.tensor(4.0)
    save_file(state, tmp_path / "kohya.safetensors")
    lora = {"lora": [{"path": str(tmp_path / "kohya.safetensors"), "weight": 1.0}]}
    assert apart(run(sd, [frame(1)], **lora)[0], plain) > 0
    assert apart(run(sd, [frame(1)])[0], plain) == 0  # and off again

    save_file({"something.weight": torch.zeros(2)}, tmp_path / "other.safetensors")
    for _ in range(2):  # a second try says the same
        with pytest.raises(RpcError, match="cannot apply lora"):
            run(sd, [frame(1)], lora=[{"path": str(tmp_path / "other.safetensors")}])
    assert apart(run(sd, [frame(1)])[0], plain) == 0


def test_v_prediction_is_read_from_the_config(models, zoo, tmp_path, monkeypatch):
    """A network that predicts v gives the same pictures as one that predicts the same noise."""
    root = tmp_path / "v"
    shutil.copytree(zoo / "sd21", root)
    config = root / "scheduler" / "scheduler_config.json"
    config.write_text(json.dumps({"prediction_type": "v_prediction"}))
    noise = models("sd21")
    v = DiffusionAdapter("v", str(root), {"device": "cpu", "vae_path": str(zoo / "taesd")}, lambda *_: None)
    params = {"steps": 2, "guidance": 1.8, "rcfg": "onetime"}
    want = run(noise, [frame(s) for s in (1, 2, 3)], **params)
    assert apart(run(v, [frame(s) for s in (1, 2, 3)], **params)[-1], want[-1]) > 0  # the config is what differs

    predict = v.unet.forward

    def as_v(x, t, *args, **kwargs):
        out = predict(x, t, *args, **kwargs)
        abar = v.abar[t].view(-1, 1, 1, 1).to(x.dtype)
        out.sample = (out.sample - (1 - abar).sqrt() * x) / abar.sqrt()
        return out

    monkeypatch.setattr(v.unet, "forward", as_v)
    got = run(v, [frame(s) for s in (1, 2, 3)], **params)
    assert all(np.abs(g - w).max() <= 1 for g, w in zip(got, want, strict=True))

    config.write_text(json.dumps({"prediction_type": "sample"}))
    with pytest.raises(RpcError, match="prediction_type") as e:
        DiffusionAdapter("v", str(root), {"device": "cpu", "vae_path": str(zoo / "taesd")}, lambda *_: None)
    assert e.value.code == MODEL_LOAD_FAILED


def test_ip_adapter_matches_diffusers_own_loader(models, zoo):
    sd = models("sd15")
    from safetensors.torch import load_file

    state = load_file(zoo / "ip-sd15" / "models" / "ip-adapter.safetensors")
    parts = {
        p: {k.removeprefix(p + "."): v for k, v in state.items() if k.startswith(p + ".")}
        for p in ("image_proj", "ip_adapter")
    }
    theirs = UNet2DConditionModel.from_pretrained(zoo / "sd15" / "unet")
    theirs._load_ip_adapter_weights([parts])
    x, t, text, clip = torch.randn(1, 4, 8, 8), torch.tensor([499]), torch.randn(1, 77, 768), torch.randn(1, 24)
    with torch.inference_mode():
        want = theirs(x, t, encoder_hidden_states=text, added_cond_kwargs={"image_embeds": [clip[:, None]]}).sample
        style = sd.ip_adapter.proj(clip), torch.ones(1, 1, 1)
        got = sd.unet(x, t, encoder_hidden_states=text, cross_attention_kwargs={"ip_hidden_states": style}).sample
        plain = sd.unet(x, t, encoder_hidden_states=text).sample
    assert torch.allclose(got, want, atol=1e-5)
    assert not torch.allclose(plain, want, atol=1e-2)


# ---- model classes --------------------------------------------------------


def test_lcm_is_read_from_the_config_and_follows_the_paper(models):
    sd = models("lcm")
    assert sd.lcm and sd.guidance_dim == 16
    assert not models("sd21").lcm
    assert lcm_timesteps([999, 749, 499, 249], 1000, 50) == [999, 759, 499, 239]
    assert lcm_timesteps([3], 1000, 50) == [19]
    st = sd.new_state()
    sd._prepare(st, Params({"steps": 4, "strength": 1.0}), frame(1), "off")
    reference = LCMScheduler()
    for t, skip, out in zip(st.timesteps.tolist(), st.c_skip.flatten(), st.c_out.flatten(), strict=True):
        want = reference.get_scalings_for_boundary_condition_discrete(t)
        assert (skip.item(), out.item()) == pytest.approx(want, rel=1e-5)
    want = LatentConsistencyModelPipeline.get_guidance_scale_embedding(None, torch.tensor([7.5]), 16)
    assert torch.allclose(guidance_embedding(7.5, 16, torch), want, atol=1e-3)


def test_lcm_takes_guidance_as_an_input_in_one_pass(models):
    sd = models("lcm")
    low, high = (run(sd, [frame(1)] * 2, steps=2, guidance=g)[-1] for g in (2.0, 9.0))
    assert apart(low, high) > 0
    for mode in ("self", "onetime"):
        assert apart(run(sd, [frame(1)] * 2, steps=2, guidance=9.0, rcfg=mode, negative="blur")[-1], high) == 0


def test_an_lcm_scheduler_without_guidance_input_keeps_real_guidance(zoo, tmp_path):
    shutil.copytree(zoo / "sd15", tmp_path / "merged")
    (tmp_path / "merged" / "scheduler" / "scheduler_config.json").write_text('{"_class_name": "LCMScheduler"}')
    sd = load(tmp_path, "merged", vae_path=str(zoo / "taesd"))
    assert sd.lcm and sd.guidance_dim is None
    outs = [run(sd, [frame(1)] * 2, steps=2, **g)[-1] for g in GUIDANCE.values()]
    assert all(apart(o, outs[0]) > 0 for o in outs[1:])


def test_sdxl_conditioning(models, zoo, monkeypatch):
    sd = models("xl")
    seen = {}
    unet = sd.unet.forward
    monkeypatch.setattr(sd.unet, "forward", lambda x, t, **kw: seen.update(kw) or unet(x, t, **kw))
    run(sd, [frame(1, w=128)], **{**GUIDANCE["full"], "negative": ""})
    assert seen["encoder_hidden_states"].shape == (2, 77, 2048)
    assert not seen["encoder_hidden_states"][0].any()  # force_zeros_for_empty_prompt
    assert seen["added_cond_kwargs"]["text_embeds"].shape == (2, 1280)
    assert seen["added_cond_kwargs"]["time_ids"].tolist() == [[64, 128, 0, 0, 64, 128]] * 2
    own = AutoencoderTiny.from_pretrained(zoo / "taesdxl").encoder.layers[0].weight
    assert torch.equal(sd.vae.encoder.layers[0].weight, own)


def test_sdxl_full_vae_runs_in_float32_beside_a_float16_model(zoo, tmp_path):
    shutil.copytree(zoo / "xl", tmp_path / "xl")
    blocks = {"down_block_types": ("DownEncoderBlock2D",) * 4, "up_block_types": ("UpDecoderBlock2D",) * 4}
    AutoencoderKL(block_out_channels=(8,) * 4, norm_num_groups=4, layers_per_block=1, **blocks).save_pretrained(
        tmp_path / "xl" / "vae"
    )
    sd = load(tmp_path, "xl", dtype="float16")
    assert not sd.tiny_vae and sd.vae.dtype == torch.float32 and sd.unet.dtype == torch.float16
    assert run(sd, [frame(1)])[0].size == SIZE * SIZE * 4


@pytest.mark.skipif(importlib.util.find_spec("peft") is None, reason="needs peft")
def test_lora_with_extra_images(zoo, tmp_path):
    sd = load(zoo, "sd15", controlnet="control-sd15", ip_adapter="ip-sd15")
    state = {}
    for name, m in sd.unet.named_modules():
        if name.endswith(("attn2.to_k", "attn2.to_q")):
            state[f"unet.{name}.lora_A.weight"] = torch.randn(4, m.in_features)
            state[f"unet.{name}.lora_B.weight"] = torch.randn(m.out_features, 4)
    path = tmp_path / "l.safetensors"
    save_file(state, path)
    lora = {"lora": [{"path": str(path), "weight": 0.5}]}
    plain = run(sd, [frame(1, 11, 12)])[0]
    with_lora = run(sd, [frame(1, 11, 12)], **lora)[0]
    assert apart(with_lora, plain) > 0
    assert apart(with_lora, run(sd, [frame(1)], **lora)[0]) > 0
    assert apart(run(sd, [frame(1, 11, 12)])[0], plain) == 0


# ---- refusals -------------------------------------------------------------


def refused(zoo, family="sd15", **options):
    with pytest.raises(RpcError) as e:
        load(zoo, family, **options)
    assert e.value.code == MODEL_LOAD_FAILED
    return e.value.message


@pytest.mark.parametrize("option,prefix", [("controlnet", "control"), ("ip_adapter", "ip")])
@pytest.mark.parametrize("model,other", [("sd21", "sd15"), ("xl", "sd15"), ("sd15", "xl"), ("sd15", "sd21")])
def test_a_network_for_another_family_is_refused(zoo, option, prefix, model, other):
    message = refused(zoo, model, **{option: f"{prefix}-{other}"})
    assert str(WIDTHS[model]) in message and str(WIDTHS[other]) in message and "family" in message


def test_networks_of_the_right_width_but_another_shape_are_refused(zoo, tmp_path):
    ControlNetModel(**{**net_config("sd15"), "layers_per_block": 2}).save_pretrained(tmp_path / "deep")
    assert "layers_per_block is 2, not 1" in refused(zoo, controlnet=str(tmp_path / "deep"))
    from safetensors.torch import load_file

    shutil.copytree(zoo / "ip-sd15" / "models", tmp_path / "ip")
    file = tmp_path / "ip" / "ip-adapter.safetensors"
    state = load_file(file)
    block = next(k for k in state if k.endswith("to_v_ip.weight"))
    save_file({**state, block: state[block][:-1].clone()}, file)
    assert "does not fit this U-Net" in refused(zoo, ip_adapter=str(file))
    save_file({k: v for k, v in state.items() if "norm" not in k}, file)
    assert "not a base IP-Adapter" in refused(zoo, ip_adapter=str(file))
    (tmp_path / "ip" / "second.safetensors").write_bytes(b"x")
    assert "name one file" in refused(zoo, ip_adapter=str(tmp_path / "ip"))


def test_pickle_files_and_hub_names_are_refused(zoo, tmp_path):
    shutil.copytree(zoo / "control-sd15", tmp_path / "control")
    (tmp_path / "control" / "diffusion_pytorch_model.safetensors").rename(tmp_path / "control" / "model.bin")
    shutil.copytree(zoo / "ip-sd15" / "models", tmp_path / "ip")
    (tmp_path / "ip" / "image_encoder" / "model.safetensors").rename(tmp_path / "ip" / "image_encoder" / "model.bin")
    (tmp_path / "ip.bin").write_bytes(b"x")
    (tmp_path / "ip-pickle").mkdir()
    (tmp_path / "ip-pickle" / "ip-adapter_sd15.bin").write_bytes(b"x")
    for options in (
        {"controlnet": str(tmp_path / "control")},
        {"controlnet": str(tmp_path / "control" / "model.bin")},
        {"ip_adapter": str(tmp_path / "ip")},
        {"ip_adapter": str(tmp_path / "ip.bin")},
        {"ip_adapter": str(tmp_path / "ip-pickle")},
    ):
        assert "convert it to .safetensors" in refused(zoo, **options)
    for option in ("controlnet", "ip_adapter"):
        assert "never downloads" in refused(zoo, **{option: "someone/repo"})


def test_option_and_param_types(zoo):
    with pytest.raises(RpcError) as e:
        load(zoo, "sd15", controlnet=3)
    assert e.value.code == INVALID_PARAMS
    p = Params({})
    assert (p.control_scale, p.style_scale) == (1.0, 0.6)
    for bad in ({"control_scale": 2.1}, {"style_scale": -1}, {"style_scale": "1"}):
        with pytest.raises(RpcError) as e:
            Params(bad)
        assert e.value.code == INVALID_PARAMS
