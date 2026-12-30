# Threshold (`img.threshold`)

IMG · version 1 · cook budget 80 µs

White where a channel is above the threshold, black elsewhere.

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
| `threshold` | Threshold | float | `0.5` |  | Cut-off value. |
| `softness` | Softness | float | `0.0` | ≥ 0 | Width of the smooth transition around the threshold. |
| `channel` | Channel | menu | `"luminance"` | `luminance`, `red`, `green`, `blue`, `alpha` | Which value is compared. |

## Platforms

All platforms.

## Examples

- [Live AI](../../../examples/ai-live.lasair/) — `outlines`
- [Image processing](../../../examples/image-processing.lasair/) — `mask`
- [Test set](../../../examples/test-set.lasair/) — `textures_marble_1`, `textures_dust_1`, `accents_sweep_1`
