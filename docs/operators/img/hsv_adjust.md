# HSV Adjust (`img.hsv_adjust`)

IMG · version 1 · cook budget 100 µs

Rotates hue and scales saturation and value.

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
| `hue` | Hue Offset | float | `0.0` |  | Hue rotation in degrees. |
| `saturation` | Saturation | float | `1.0` | ≥ 0 | Multiplies saturation. |
| `value` | Value | float | `1.0` | ≥ 0 | Multiplies value (brightness). |

## Platforms

All platforms.

## Examples

- [Beat clock](../../../examples/beat-clock.lasair/) — `colour`
- [Kaleidoscope tunnel](../../../examples/kaleidoscope-tunnel.lasair/) — `colour`
- [Movie deck](../../../examples/movie-deck.lasair/) — `hue`, `hue_b`
- [Pack: Audio Pulse](../../../examples/pack-audio-pulse.lasair/) — `colour`
- [Pack: LFO Bank](../../../examples/pack-lfo-bank.lasair/) — `hue`
- [Soak show](../../../examples/soak-show.lasair/) — `glow`
- [Stage deck](../../../examples/stage-deck.lasair/) — `glow`
- [Test set](../../../examples/test-set.lasair/) — `backs_glow_1`, `backs_horizon_1`, `backs_aurora_1`, `shapes_diamond_1`, `lines_wire_2`, `motion_pulse_2`, `heavy_fluid_1`, `titles_live_1`, `titles_finale_1`, `accents_sparks_2`, `motion_fx`, `master_hue`, `master_grade`
- [Texture sharing](../../../examples/texture-sharing.lasair/) — `tint`
