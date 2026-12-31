# Transform (`img.transform`)

IMG · version 1 · cook budget 80 µs

Translates, rotates and scales the input around a pivot.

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
| `translate` | Translate | vec2 | `[0.0,0.0]` |  | Offset as a fraction of the image; +y is up. |
| `rotate` | Rotate | float | `0.0` |  | Rotation in degrees, counter-clockwise. |
| `scale` | Scale | vec2 | `[1.0,1.0]` |  | Scale factors (must not be zero). |
| `pivot` | Pivot | vec2 | `[0.5,0.5]` |  | Centre of rotation and scale, as a fraction of the image from the bottom-left. |
| `extend` | Extend | menu | `"zero"` | `zero`, `hold`, `repeat`, `mirror` | What appears outside the input: transparent, edge pixels, repeats or mirrored repeats. |

## Platforms

All platforms.

## Examples

- [Audio-reactive feedback](../../../examples/audio-reactive-feedback.lasair/) — `transform1`
- [Compute Shaders](../../../examples/compute-shaders.lasair/) — `orbit`
- [NDI](../../../examples/ndi.lasair/) — `corner`
- [Neural Growth](../../../examples/neural-growth.lasair/) — `eraser`
- [Pack: Beat Flash](../../../examples/pack-beat-flash.lasair/) — `kick`
- [Pack: Feedback Trails](../../../examples/pack-feedback-trails.lasair/) — `orbit`
- [Simulations](../../../examples/simulations.lasair/) — `orbiting`
- [Soak show](../../../examples/soak-show.lasair/) — `swirl`
- [Test set](../../../examples/test-set.lasair/) — `backs_dusk_1`, `shapes_triangle_1`, `lines_radial_2`, `lines_outline_2`, `motion_spin_1`, `motion_zoom_1`, `motion_flow_1`, `heavy_feedback_2`, `heavy_timewarp_1`, `titles_lasair_1`, `titles_build_1`, `accents_burst_1`, `accents_cross_2`, `master_drift`
