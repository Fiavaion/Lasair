# NDI In (`img.ndi_in`)

IMG · version 1 · cook budget 250 µs

Receives an NDI® source from the local network: a camera, a video mixer or another computer. The output takes the source's size and follows it when it changes; before the first picture it is black. It connects again by itself when a source comes back. Needs the NDI runtime, a free download (docs/ndi.md). NDI® is a registered trademark of Vizrt NDI AB, https://ndi.video.

Cooks every frame (time-dependent).

## Inputs

None.

## Outputs

| Name | Type | Notes |
|---|---|---|
| `out` | Img |  |

## Parameters

| Name | Label | Type | Default | Range / options | Description |
|---|---|---|---|---|---|
| `source` | Source | string | `""` |  | The source's full name, "COMPUTER (name)". The list fills a few seconds after it is first opened. |
| `preview` | Preview Stream | toggle | `false` |  | Receive the source's small preview picture, which takes far less of the network. |
| `hold` | Hold Last Picture | toggle | `true` |  | Keep showing the last picture while the source is gone; off goes black. |

## Platforms

All platforms.

## Examples

- [NDI](../../../examples/ndi.lasair/) — `ndi_in1`
