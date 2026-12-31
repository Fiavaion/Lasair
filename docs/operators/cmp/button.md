# Button (`cmp.button`)

CMP · version 1 · cook budget 20 µs

A button for a Panel: puts 1 out while it is on and 0 while it is off, as one channel. Wire it into a Panel to show it; bind any toggle or number to its channel.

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
| `name` | Channel | string | `"button"` |  | The name of the channel it puts out. |
| `mode` | Mode | menu | `"momentary"` | `momentary`, `toggle` | `momentary`: on while it is held. `toggle`: each press turns it on or off. |
| `value` | Value | toggle | `false` |  | Whether it is on. Pressing it in a Panel sets this as a live value: no undo step. Save stores a `toggle` Button as it is and a `momentary` one off. |

## Platforms

All platforms.

## Examples

- [Perform panel](../../../examples/perform-panel.lasair/) — `invert`, `flash`
