# XY Pad (`cmp.xy`)

CMP · version 1 · cook budget 20 µs

A pad for a Panel that is moved in two directions at once: puts its position out as two channels, each from 0 to 1 (x to the right, y upwards). Wire it into a Panel to show it.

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
| `name_x` | X Channel | string | `"x"` |  | The name of the channel with the position across. |
| `name_y` | Y Channel | string | `"y"` |  | The name of the channel with the position upwards. |
| `value` | Value | vec2 | `[0.5,0.5]` |  | The position, each part from 0 to 1. Moving the pad in a Panel sets this as a live value: no undo step, and Save stores it. |

## Platforms

All platforms.

## Examples

- [Perform panel](../../../examples/perform-panel.lasair/) — `pad`
