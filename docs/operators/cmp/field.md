# Field (`cmp.field`)

CMP · version 1 · cook budget 20 µs

A text field for a Panel: puts its text out on `text` and, when the text is a number, that number as one channel (0 otherwise). Wire `out` into a Panel to show it; wire `text` to anything that takes text.

## Inputs

None.

## Outputs

| Name | Type | Notes |
|---|---|---|
| `out` | Sig |  |
| `text` | Dat |  |

## Parameters

| Name | Label | Type | Default | Range / options | Description |
|---|---|---|---|---|---|
| `label` | Label | string | `""` |  | The text shown with the widget in a Panel. Empty: the node's name. |
| `name` | Channel | string | `"field"` |  | The name of the channel it puts out. |
| `value` | Value | string | `""` |  | The text. Typing in a Panel and pressing Enter sets this as a live value: no undo step, and Save stores it. |

## Platforms

All platforms.

## Examples

- [Live AI](../../../examples/ai-live.lasair/) — `typed`, `typed2`, `typed_negative`, `typed_clip`
- [Perform panel](../../../examples/perform-panel.lasair/) — `sides`
