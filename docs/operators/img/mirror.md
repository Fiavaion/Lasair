# Mirror (`img.mirror`)

IMG · version 1 · cook budget 60 µs

Reflects one half of the image onto the other.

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
| `axis` | Axis | menu | `"left_to_right"` | `left_to_right`, `top_to_bottom`, `both` | Which half is kept and reflected; `both` mirrors in both directions. |

## Platforms

All platforms.

## Examples

- [Kaleidoscope tunnel](../../../examples/kaleidoscope-tunnel.lasair/) — `mirror1`
- [Soak show](../../../examples/soak-show.lasair/) — `bars`
- [Stage deck](../../../examples/stage-deck.lasair/) — `bars`
- [Test set](../../../examples/test-set.lasair/) — `shapes_circle_1`, `shapes_bars_1`, `lines_scribble_2`, `motion_slide_1`, `titles_set_1`, `accents_cross_1`
