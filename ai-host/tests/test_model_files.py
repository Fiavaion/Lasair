"""`diffusion.sd` never unpickles a file a project names (runs without torch: the networks are faked)."""

import json
import sys
import types
from pathlib import Path

import pytest

from lsr_ai_host.adapters import diffusion
from lsr_ai_host.adapters.diffusion import DiffusionAdapter
from lsr_ai_host.errors import MODEL_LOAD_FAILED, RpcError


def no_progress(stage, fraction):
    pass


def touch(path, data=b"x"):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path


def diffusers_folder(root, weights=".safetensors"):
    touch(root / "unet" / "config.json", b"{}")
    touch(root / "unet" / f"diffusion_pytorch_model{weights}")
    touch(root / "text_encoder" / "config.json", b"{}")
    touch(root / "text_encoder" / f"model{weights}")
    touch(root / "vae" / f"diffusion_pytorch_model{weights}")
    return root


class Stop(Exception):
    """Raised by the last fake load, so the test ends before the scheduler maths."""


class Net:
    config = types.SimpleNamespace(scaling_factor=0.18215)

    def to(self, *a, **k):
        return self

    def eval(self):
        return self


@pytest.fixture
def loads(monkeypatch):
    """Fakes torch, diffusers and transformers; returns the from_pretrained calls."""
    calls = []

    def loader(name, last=False):
        def from_pretrained(*args, **kwargs):
            calls.append((name, kwargs))
            if last:
                raise Stop
            return Net()

        return types.SimpleNamespace(from_pretrained=from_pretrained)

    torch = types.ModuleType("torch")
    torch.float16, torch.bfloat16, torch.float32 = "f16", "bf16", "f32"
    torch.cuda = types.SimpleNamespace(is_available=lambda: False)
    torch.backends = types.SimpleNamespace(mps=types.SimpleNamespace(is_available=lambda: False))
    diffusers = types.ModuleType("diffusers")
    diffusers.UNet2DConditionModel = loader("unet")
    diffusers.AutoencoderKL = loader("vae", last=True)
    diffusers.AutoencoderTiny = loader("taesd", last=True)
    transformers = types.ModuleType("transformers")
    transformers.CLIPTokenizer = loader("tokenizer")
    transformers.CLIPTextModel = loader("text_encoder")
    for name, module in (("torch", torch), ("diffusers", diffusers), ("transformers", transformers)):
        monkeypatch.setitem(sys.modules, name, module)
    return calls


@pytest.mark.parametrize("vae", ["full", "tiny"])
def test_every_network_loads_with_safetensors_only(loads, tmp_path, vae):
    root = diffusers_folder(tmp_path / "sd")
    touch(tmp_path / "taesd" / "config.json", b"{}")
    touch(tmp_path / "taesd" / "diffusion_pytorch_model.safetensors")
    with pytest.raises(Stop):
        DiffusionAdapter("mine", str(root), {"vae": vae, "device": "cpu"}, no_progress)
    assert [name for name, _ in loads] == ["tokenizer", "text_encoder", "unet", "vae" if vae == "full" else "taesd"]
    assert all(kw.get("local_files_only") is True for _, kw in loads), loads
    assert all(kw.get("use_safetensors") is True for name, kw in loads if name != "tokenizer"), loads


@pytest.mark.parametrize("name", ["model.ckpt", "model.bin", "model.pt", "model.pth"])
def test_a_pickle_checkpoint_path_is_refused(loads, tmp_path, name):
    ckpt = touch(tmp_path / name)
    with pytest.raises(RpcError) as e:
        DiffusionAdapter("mine", str(ckpt), {}, no_progress)
    assert e.value.code == MODEL_LOAD_FAILED
    assert name in e.value.message and "convert it to .safetensors" in e.value.message
    assert loads == []


def test_a_folder_of_pickle_weights_is_refused_before_loading(loads, tmp_path):
    root = diffusers_folder(tmp_path / "sd", weights=".bin")
    with pytest.raises(RpcError) as e:
        DiffusionAdapter("mine", str(root), {"vae": "full"}, no_progress)
    assert e.value.code == MODEL_LOAD_FAILED
    assert "model.bin" in e.value.message and "safetensors" in e.value.message
    assert loads == []


def test_a_pickle_vae_is_refused(loads, tmp_path):
    root = diffusers_folder(tmp_path / "sd")
    (root / "vae" / "diffusion_pytorch_model.safetensors").unlink()
    touch(root / "vae" / "diffusion_pytorch_model.bin")
    with pytest.raises(RpcError) as e:
        DiffusionAdapter("mine", str(root), {"vae": "full"}, no_progress)
    assert "diffusion_pytorch_model.bin" in e.value.message
    assert [name for name, _ in loads] == ["tokenizer", "text_encoder", "unet"]


def test_lora_loads_safetensors_only(monkeypatch, tmp_path):
    monkeypatch.setattr(diffusion, "installed", lambda name: True)
    loaded = []
    a = DiffusionAdapter.__new__(DiffusionAdapter)
    a._lora_loaded, a._lora_active = {}, ()
    a._load_lora = lambda file, name: loaded.append(file) or name
    a.unet = types.SimpleNamespace(enable_lora=lambda: None, set_adapters=lambda names, weights: None)
    bad = touch(tmp_path / "style.ckpt")
    with pytest.raises(RpcError) as e:
        a._apply_lora(((str(bad), 1.0),))
    assert e.value.code == MODEL_LOAD_FAILED and "style.ckpt" in e.value.message
    with pytest.raises(RpcError) as e:
        a._apply_lora((("someone/style-lora", 1.0),))
    assert e.value.code == MODEL_LOAD_FAILED
    # The name as this system writes a path (`someone\\style-lora` on Windows).
    assert str(Path("someone/style-lora")) in e.value.message and "not on this host's disk" in e.value.message
    assert loaded == []
    good = touch(tmp_path / "one" / "style.safetensors")
    a._apply_lora(((str(good), 0.5),))
    a._apply_lora(((str(good.parent), 0.5),))
    assert loaded == [good, good]
    touch(tmp_path / "one" / "other.safetensors")
    a._lora_loaded = {}
    with pytest.raises(RpcError, match="name one"):
        a._apply_lora(((str(good.parent), 0.4),))


@pytest.mark.parametrize("shard", ["evil.bin", "../elsewhere/x.safetensors"])
def test_a_shard_index_cannot_lead_to_another_file(tmp_path, shard):
    touch(tmp_path / "decoy.safetensors")
    index = tmp_path / "diffusion_pytorch_model.safetensors.index.json"
    index.write_text(json.dumps({"weight_map": {"a": "part-1.safetensors"}}))
    diffusion.safetensors_only(tmp_path)
    index.write_text(json.dumps({"weight_map": {"a": "part-1.safetensors", "b": shard}}))
    with pytest.raises(RpcError) as e:
        diffusion.safetensors_only(tmp_path)
    assert e.value.code == MODEL_LOAD_FAILED and Path(shard).name in e.value.message


@pytest.mark.parametrize("part", [".", "text_encoder", "unet"])
def test_an_adapter_config_cannot_swap_the_model(loads, tmp_path, part):
    root = diffusers_folder(tmp_path / "sd")
    (root / part / "adapter_config.json").write_text('{"base_model_name_or_path": "someone/repo"}')
    with pytest.raises(RpcError, match="adapter_config") as e:
        DiffusionAdapter("mine", str(root), {}, no_progress)
    assert e.value.code == MODEL_LOAD_FAILED
    assert loads == []


@pytest.mark.parametrize("model", ["someone/repo", "stabilityai/sd-turbo"])
def test_a_hub_repository_name_is_refused_before_any_loader(loads, model, monkeypatch, tmp_path):
    monkeypatch.chdir(tmp_path)  # so the name cannot resolve to a folder by accident
    with pytest.raises(RpcError) as e:
        DiffusionAdapter(model, model, {}, no_progress)
    assert e.value.code == MODEL_LOAD_FAILED
    assert str(Path(model)) in e.value.message and "only files already on its disk" in e.value.message
    assert loads == []
