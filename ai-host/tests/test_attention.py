"""The faster attention for Apple's GPUs gives what PyTorch's own does."""

import pytest

torch = pytest.importorskip("torch")
pytest.importorskip("diffusers")

from diffusers import UNet2DConditionModel

from lsr_ai_host.adapters.attention import SmallHeads, attend, speed_up


def test_the_processor_changes_nothing():
    torch.manual_seed(1)
    net = UNet2DConditionModel(
        block_out_channels=(32, 64),
        layers_per_block=1,
        norm_num_groups=8,
        attention_head_dim=(8, 1),  # heads of 4 and of 64
        cross_attention_dim=48,
        down_block_types=("CrossAttnDownBlock2D", "CrossAttnDownBlock2D"),
        up_block_types=("CrossAttnUpBlock2D", "CrossAttnUpBlock2D"),
    ).eval()
    x, t, text = torch.randn(2, 4, 16, 16), torch.tensor([10, 500]), torch.randn(2, 7, 48)
    with torch.inference_mode():
        before = net(x, t, encoder_hidden_states=text).sample
        assert speed_up(net, "cuda") == 0
        assert speed_up(net, "mps") > 0
        kinds = {type(p) for p in net.attn_processors.values()}
        assert SmallHeads in kinds and len(kinds) == 2  # heads of 64 keep PyTorch's
        assert torch.equal(net(x, t, encoder_hidden_states=text).sample, before)


@pytest.mark.skipif(not torch.backends.mps.is_available(), reason="needs an Apple GPU")
@pytest.mark.parametrize("size", [40, 64, 80])
def test_padded_heads_give_the_same_result(size):
    q, k, v = (torch.randn(2, 8, n, size, device="mps", dtype=torch.float16) for n in (256, 77, 77))
    want = torch.nn.functional.scaled_dot_product_attention(q.cpu().float(), k.cpu().float(), v.cpu().float())
    got = attend(q, k, v)
    assert got.shape == want.shape
    assert (got.cpu().float() - want).abs().max() < 5e-3
