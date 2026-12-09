# Level (`img.level`)

IMG · version 1 · cook budget 100 µs

Brightness, contrast, gamma, opacity and invert.

## Inputs

| Name | Type | Notes |
|---|---|---|
| `in` | Img | optional |

## Outputs

| Name | Type | Notes |
|---|---|---|
| `out` | Img |  |

## Parameters

| Name | Label | Type | Default | Range / options | Description |
|---|---|---|---|---|---|
| `brightness` | Brightness | float | `1.0` | ≥ 0 | Multiplies RGB. |
| `contrast` | Contrast | float | `1.0` | ≥ 0 | Scales RGB around mid-grey (0.5). |
| `gamma` | Gamma | float | `1.0` | ≥ 0.01 | Applies RGB^(1/gamma). |
| `opacity` | Opacity | float | `1.0` | 0 – 1 | Multiplies alpha. |
| `invert` | Invert | toggle | `false` |  | Inverts RGB before the other adjustments. |

## Platforms

All platforms.

## Examples

- [Audio-reactive feedback](../../../examples/audio-reactive-feedback.lasair/) — `level1`
- [Beat clock](../../../examples/beat-clock.lasair/) — `beat_flash`
- [Beat switcher](../../../examples/beat-switcher.lasair/) — `level1`
- [Deep output](../../../examples/deep-output.lasair/) — `lift`, `glow`
- [Live control](../../../examples/live-control.lasair/) — `level1`
- [Neural Growth](../../../examples/neural-growth.lasair/) — `dim`
- [Perform panel](../../../examples/perform-panel.lasair/) — `out`
- [Python operators](../../../examples/python-ops.lasair/) — `level1`
- [Signal scope](../../../examples/signal-scope.lasair/) — `meter`
- [Soak show](../../../examples/soak-show.lasair/) — `trail`
- [Stage deck](../../../examples/stage-deck.lasair/) — `overlay_level`
- [Test set](../../../examples/test-set.lasair/) — `backs_haze_1`, `textures_grain_1`, `textures_clouds_1`, `heavy_feedback_4`, `heavy_blurs_3`, `titles_one_1`, `accents_flare_1`, `shapes_fx`, `master_pulse`
- [Timeline show](../../../examples/timeline-show.lasair/) — `level1`
