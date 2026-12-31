# Movie In (`img.movie_in`)

IMG · version 1 · cook budget 300 µs

Plays a movie or still image. HAP, HAP Alpha, HAP Q and HAP R are decoded natively and upload as GPU-compressed textures; PNG and JPEG stills load as one frame; other codecs (H.264, HEVC, ProRes, VP9 and more) decode through FFmpeg, with hardware decoding where the platform has it, in builds with FFmpeg. In a 16-bit project (`depth = 16`) files of more than 8 bits a channel keep them.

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
| `file` | File | path | `""` |  | Path to a movie (HAP family; H.264, HEVC, ProRes and more in builds with FFmpeg) or a PNG/JPEG still. |
| `play` | Play | toggle | `true` |  | Advance the playhead; off holds the frame at Cue. |
| `loop` | Loop | toggle | `true` |  | Restart at the end; off holds the last frame. |
| `speed` | Speed | float | `1.0` |  | Playback rate; negative plays backwards. |
| `cue` | Cue | float | `0.0` | ≥ 0 | Position in seconds while stopped; playback starts from here. |
| `size` | Size | menu | `"native"` | `native`, `project` | `native` outputs at the file's resolution; `project` at the project resolution. |
| `on_launch` | On Launch | menu | `"restart"` | `restart`, `continue`, `run_on` | What playback does when the movie is shown again after a time in which nothing read it (its clip is launched on a Stage layer, or it is viewed again): `restart` starts at Cue, `continue` goes on where it stopped, `run_on` plays as if it had never been hidden. Not in `lasair render`, where the position follows the render's time. |
| `hdr` | HDR Source | menu | `"convert"` | `convert`, `as_stored` | How an HDR movie (HLG, as phones record it, or PQ) is read: `convert` gives the project's colours, with HDR reference white (203 cd/m²) at 1 and highlights above 1, which an 8-bit project clips to white; `as_stored` shows the values in the file, which look flat and grey. Other movies are not affected. |
| `launched` | Launched At | float | `-1.0` |  | The Stage's, while the movie is a clip on a layer; leave it at −1. The show's time in seconds at which the clip was launched: a movie that restarts On Launch plays from Cue as of that time (with Legato on the layer, the time of the clip it took over from). A time still to come makes the movie wait: the clip is queued for its beat or bar. |

## Platforms

All platforms.

## Examples

- [Keying](../../../examples/keying.lasair/) — `footage`
- [Movie deck](../../../examples/movie-deck.lasair/) — `plain`, `hue_movie`, `keeps_place`, `plain_b`, `hue_movie_b`, `edges_movie`
- [Time effects](../../../examples/time-effects.lasair/) — `clip`
