# Panel (`cmp.panel`)

CMP · version 1 · cook budget 20 µs

An interface made of widgets. Wire Buttons, Sliders, XY Pads, Fields, Lists and other Panels into it: they are drawn in input order, in the Viewer and, with nothing else on the screen, in perform mode (View > Perform Mode). Another Panel is drawn as a group, and any other channel source as a readout of its channels. Its output has the channels of everything wired in.

## Inputs

| Name | Type | Notes |
|---|---|---|
| `in1` | Sig | optional |
| `in2` | Sig | optional |
| `in3` | Sig | optional |
| `in4` | Sig | optional |
| `in5` | Sig | optional |
| `in6` | Sig | optional |
| `in7` | Sig | optional |
| `in8` | Sig | optional |
| `in9` | Sig | optional |
| `in10` | Sig | optional |
| `in11` | Sig | optional |
| `in12` | Sig | optional |

## Outputs

| Name | Type | Notes |
|---|---|---|
| `out` | Sig |  |

## Parameters

| Name | Label | Type | Default | Range / options | Description |
|---|---|---|---|---|---|
| `title` | Title | string | `""` |  | A heading above the Panel's widgets. Empty: none. |
| `layout` | Layout | menu | `"column"` | `column`, `row`, `grid` | How its widgets are placed: `column` (one under the other), `row` (side by side) or `grid` (in rows of Columns). |
| `columns` | Columns | int | `4` | 1 – 12 | How many widgets a row of the `grid` layout has. |
| `perform` | Perform Panel | toggle | `false` |  | Perform mode shows this Panel. With none marked it shows the first Panel that is not inside another. |

## Platforms

All platforms.

## Examples

- [Live AI](../../../examples/ai-live.lasair/) — `prompt_panel`
- [Perform panel](../../../examples/perform-panel.lasair/) — `controls`, `look`
