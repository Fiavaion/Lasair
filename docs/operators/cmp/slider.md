# Slider (`cmp.slider`)

CMP · version 1 · cook budget 20 µs

A slider for a Panel: puts its value out as one channel, kept between Minimum and Maximum. Wire it into a Panel to show it; bind any number to its channel.

## Inputs

None.

## Outputs

| Name | Type | Notes |
|---|---|---|
| `out` | Sig |  |

## Parameters

| Name | Label | Type | Default | Range / options | Description |
|---|---|---|---|---|---|
| `label` | Label | string | `""` |  | The text shown with the widget in a Panel. Empty: the node's name. |
| `name` | Channel | string | `"slider"` |  | The name of the channel it puts out. |
| `min` | Minimum | float | `0.0` |  | The lowest value. If it is above Maximum, the two change places. |
| `max` | Maximum | float | `1.0` |  | The highest value. |
| `step` | Step | float | `0.0` | ≥ 0 | The slider moves in steps of this size in a Panel. 0: smoothly. |
| `value` | Value | float | `0.0` |  | Where the slider is. Moving it in a Panel sets this as a live value: no undo step, and Save stores it. |

## Platforms

All platforms.

## Examples

- [Perform panel](../../../examples/perform-panel.lasair/) — `size`, `spin`
