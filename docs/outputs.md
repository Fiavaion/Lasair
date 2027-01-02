# Outputs: windows, slices, warps, soft edges (FR-S6)

An output is a **Window** node (`cmp.window`). Wire your composition into its `in` input; the
node maps it into an image at the output's resolution, and the app shows that image in a
native window, on a display of your choice. Add as many as you have projectors or screens.
Example: [`examples/two-outputs.lasair`](../examples/two-outputs.lasair/) (two projectors
side by side with an overlap). Reference: [`operators/cmp/window.md`](operators/cmp/window.md).

## The window

| Parameter | What it does |
|---|---|
| Enabled | Opens the window. Closing the window turns this off (undoable). The image is mapped either way. |
| Fullscreen, Display | Borderless fullscreen on display *n* (0 is the first, in the system's order). Off: a normal window at Position, Window Size. |
| Width, Height | The resolution of the mapped image, in pixels. Set it to the display's: the Outputs tab offers **Match display** once the window knows which display it is on. 0 uses the project resolution. |
| HDR | In a 16-bit project (below), values above 1 show brighter than white on a display with headroom. No effect in an 8-bit project. |
| Test Pattern | Replaces the input in every slice: `grid` (shows the warp), `bars` (75% colour bars), `gradient` (shows soft edges), `circles` (each slice in its own colour, with its number). |
| Slices | The mapping, as text (below). |

The image is stretched over the window. Projectors show colour only: alpha is ignored in the
window (areas no slice covers are black).

## Slices

Each slice takes a rectangle of the input and places it in the output through a warp. Slices
are drawn in order, later ones on top. With no slices the whole input fills the whole output.

The **Outputs** tab (next to Patch and Stage) edits them: pick an output and a slice, set the
source rectangle, the warp and its grid, and the soft edges, and drag the control points over
the preview. With **Edit mask** on, the preview edits the slice's mask instead: drag points,
click to add one, right-click to remove one. Every change is an undoable edit of the Slices
text, written in canonical form, so a dragged point changes one line of a diff.

The text is one `[slice name]` block per slice, then `key = values` lines. Coordinates are
fractions of the image, x to the right and y down; `#` starts a comment.

```toml
[slice left]
source = 0 0 0.55 1          # x y w h of the input
warp = perspective           # a corner pin
points = 0.02 0 1 0          # top-left x y, top-right x y
points = 0.06 1 0.97 0.98    # bottom-left, bottom-right
blend = 0 0.18 0 0           # soft edge on the right, 18% of the slice wide
```

| Key | Values | Default |
|---|---|---|
| `source` | `x y w h`: the part of the input this slice shows | `0 0 1 1` |
| `dst` | `x y w h`: where it goes in the output, when there are no `points` | `0 0 1 1` |
| `warp` | `bilinear`, `perspective`, `catmull_rom`, `bezier` | `bilinear` |
| `grid` | `cols rows`: control points per axis, 2 to 16 | `2 2` |
| `points` | `x y` pairs, row by row from the top left; one `points` line per row. Without them the grid spreads evenly over `dst` | — |
| `blend` | soft-edge widths `left right top bottom`, as fractions of the slice | `0 0 0 0` |
| `blend_power` | steepness of the blend curve: 1 linear, 2 the usual S-curve | `2` |
| `blend_gamma` | the display gamma the blend compensates; 2.2 for most projectors, 1 for a plain ramp | `2.2` |
| `mask` | a polygon of 3 to 32 `x y` points in the output; outside it the slice is black | none |
| `mask_invert` | `true`: black inside the polygon instead | `false` |
| `subdiv` | tessellation segments per axis, 1 to 64 (more for strong curves) | `32` |

**Warps.** `perspective` takes exactly four points (a 2×2 grid) and keeps straight lines
straight: use it for a keystoned projector. `bilinear` bends piecewise between the control
points of any grid; `catmull_rom` makes a smooth surface through all of them (for curved
screens); `bezier` takes 4, 7, 10, 13 or 16 points per axis and treats them as bicubic patches
(the patch corners lie on the surface, the others pull it). Changing the warp or the grid in
the Outputs tab resamples the points so the slice keeps its shape.

**Soft edges.** Where two projectors overlap, each fades its side of the overlap so the sum
stays even. Give both the same overlap width (here the overlap is 10% of the input and each
slice shows 55% of it, so `0.1 / 0.55 = 0.18`). The weight at distance *t* across the blend
zone is `f(t)^(1/gamma)` with `f(t) = 0.5 (2t)^p` below the middle and `1 - 0.5 (2 - 2t)^p`
above it, so two overlapping ramps add up to constant light on a display of that gamma.

**Masks.** Per slice, a polygon in output coordinates (even-odd rule). For a whole-output
mask, wire an image into the node's `mask` input: the output is multiplied by its luminance
times alpha.

## Bit depth and HDR

A project's images are 8 bits a channel unless its `project.toml` says `depth = 16` (PRD
A112). Then the engine's images are 16-bit float: gradients, slow fades and dark scenes
brightened afterwards stay smooth where 8 bits show steps, and values may go above 1. A
window shows a 16-bit project's picture with 10 bits a channel, clamped to 0 to 1 as in 8
bits. With the window's **HDR** on, its surface is 16-bit float in extended sRGB (macOS EDR):
up to 1 looks as in SDR, and above 1 is brighter than white on a display with headroom (an
HDR or XDR display); on another display it clips to white. Below 0 is black.

On Windows the same picture goes out as scRGB (16-bit float, linear), and the display needs
**Use HDR** on in Windows' display settings. There, 1 is as bright as the white of other
windows, which the **SDR content brightness** slider sets.

Where a display or GPU does not offer a format, the window falls back: HDR to 10 bits, 10
bits to 8. The Outputs tab says what each open window got (`8-bit`, `10-bit` or `HDR`).

What 16 bits change elsewhere:

- **Cost.** Each image takes twice the memory. PT-1's 20-node chain at 3840×2160 took 21.2
  ms a frame against 20.6 at 8 bits on an Apple M5 Pro (bench cases `pt1.img_chain_4k` and `img.chain_4k_16bit`).
- **Recording and renders keep the depth.** Record and `lasair render` hand a movie encoder
  the 16-bit floats: ProRes keeps 10 bits (a brightened dark gradient decoded with 411 levels
  across a row against 109 from an 8-bit project); H.264 and H.265 are 8 bits. A PNG sequence
  is 16 bits a channel. Values are clamped to 0 to 1 in all of these; the two HDR codecs keep
  what is above (`prores-hq-hdr` and `h265-hdr`, [`docs/render.md`](render.md)).
- **Files come in at their depth.** Movie In reads a 16-bit PNG, and a movie of more than 8
  bits (ProRes, 10-bit HEVC), without rounding it to 8.
- **Python IMG operators** that return floats keep their precision, and values above 1
  ([`docs/python-ops.md`](python-ops.md)). **Batch Graph** results are 16-bit PNGs, clamped to
  0 to 1.
- **What stays 8-bit.** Sharing over Syphon and Spout sends 8 bits. So do the images that go to
  AI models and to ComfyUI, whose own Load Image node reads 8 bits, and the images that come
  back. The picture is converted, each channel clamped to 0 to 1.
- **Opening another project** with a different depth makes the operators again: a feedback
  picture starts afresh.

**What deep movies cost.** A movie of more than 8 bits in a 16-bit project, and an HDR one in
either, is held as half floats: a 3840×2160 frame is 66 MB, and Movie In keeps a few, so allow
330 to 400 MB for each 4K clip that plays. Sending one such frame to the GPU took 5.7 ms
against 3.2 at 8 bits (Apple M5 Pro). One or two at a time are fine; for more, use smaller
clips or HAP.

**HDR movies in.** Movie In reads HDR clips (HLG, as phones record them, and PQ) as the
project's colours, at either depth: HDR reference white (203 cd/m²) comes in at 1 and
highlights lie above it, up to about 2 for 1000 cd/m². An 8-bit project clips them to white.
Colours outside BT.709 are clipped to it. **HDR Source** set to `as_stored` gives the values as
they are in the file, which look flat and grey: what Lasair showed before it read HDR.

Example: [`deep-output`](../examples/deep-output.lasair/).

## Headless and offline

The mapping is the node's cook, so `lasair check --gpu`, `lasair render --node <window>`
and tests produce exactly the image a projector gets; nothing opens a window. Renders of the
same project and range are identical (`docs/render.md`: Window is *pure*).

## Limits

- **HDR on Windows** is built and its colours are tested, but nobody has looked at it on an
  HDR display yet. The white is read when the window opens, is resized or changes display: after
  moving Windows' SDR content brightness slider or switching Use HDR, close the window and
  open it again.
- **The editor's viewer** shows a 16-bit image clamped to 0 to 1.
- **Displays** are chosen by index; the app cannot list their names yet. An index past the
  last display leaves the window where it is (a warning is logged).
- **Frame rate.** The show cooks and presents on a thread of its own (PRD A78), so an
  output keeps moving while the editor is busy: a menu held open, a file dialog, an editor
  window covered by a fullscreen output. One output sets the pace: the show makes one frame
  for each refresh of that output's display. It is the output whose window opened first;
  when a project opens, that is the first enabled Window node in the project. Turning an
  output off and on again puts it last. The other outputs are given the same frames: one on
  a slower display takes the newest without holding the show up and so skips frames, one on
  a display as fast or faster shows every frame (and repeats some, on a faster display).
  Open the output that matters most first. With no output open the show runs at the main
  display's rate.
- An output window takes no keyboard or mouse input; closing it turns the node's Enabled off.
