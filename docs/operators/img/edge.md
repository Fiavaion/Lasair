# Edge (`img.edge`)

IMG · version 1 · cook budget 120 µs

Outlines: the strength of luminance edges (Sobel).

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
| `strength` | Strength | float | `1.0` | ≥ 0 | Multiplies the edge strength. |
| `mode` | Mode | menu | `"magnitude"` | `magnitude`, `colour` | Grey edges, or the input colour masked by edges. |

## Platforms

All platforms.

## Examples

- [Image processing](../../../examples/image-processing.lasair/) — `edges`
- [Movie deck](../../../examples/movie-deck.lasair/) — `edges`
- [Soak show](../../../examples/soak-show.lasair/) — `grid`
- [Stage deck](../../../examples/stage-deck.lasair/) — `grid`
- [Test set](../../../examples/test-set.lasair/) — `backs_grid_1`, `textures_weave_2`, `textures_ridges_1`, `shapes_ring_1`, `lines_scan_1`, `lines_mesh_1`, `lines_radial_1`, `lines_rays_2`, `lines_wire_1`, `lines_scribble_1`, `lines_outline_1`, `lines_stripes_2`, `titles_two_1`
