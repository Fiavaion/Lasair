# List (`cmp.list`)

CMP · version 1 · cook budget 20 µs

A list for a Panel to choose one item from: puts the chosen item's number out as one channel (the first is 0) and its text on `text`. Wire `out` into a Panel to show it.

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
| `name` | Channel | string | `"list"` |  | The name of the channel it puts out. |
| `items` | Items | string | `"One\nTwo\nThree"` |  | The items, one on each line. Empty lines are left out. |
| `value` | Value | int | `0` | ≥ 0 | The number of the chosen item, the first being 0. Choosing in a Panel sets this as a live value: no undo step, and Save stores it. |

## Platforms

All platforms.

## Examples

- [Perform panel](../../../examples/perform-panel.lasair/) — `behind`
