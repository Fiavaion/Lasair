# NDI Out (`img.ndi_out`)

IMG · version 1 · cook budget 250 µs

Sends its input over the local network as an NDI® source, for video mixers, recorders and other computers, and passes it through. Receivers get 8-bit pictures at the input's size, with its alpha unless Alpha is off. The panel shows the name the others see: this computer's, then Name in brackets. Needs the NDI runtime, a free download (docs/ndi.md). NDI® is a registered trademark of Vizrt NDI AB, https://ndi.video.

Sink: requested every frame even when nothing downstream is viewed, because it has external side effects. Like any node it cooks only when dirty: an input, a parameter or a bound channel changed, it is time-dependent, or it asked to cook again.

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
| `name` | Name | string | `"Lasair"` |  | The source's name on the network. Give each NDI Out of this computer its own. |
| `enabled` | Enabled | toggle | `true` |  | Send the input; off takes the source off the network. |
| `alpha` | Alpha | toggle | `true` |  | Send the alpha channel, for a mixer that lays the picture over another. Off sends less data and an opaque picture. |
| `fps` | Frame Rate | float | `60.0` | 1 – 240 | The frame rate receivers are told, and the most pictures sent in a second. |

## Platforms

All platforms.

## Examples

- [NDI](../../../examples/ndi.lasair/) — `ndi_out1`
