# Show test: test-set.lasair

**pass** (no frame dropped after the warm-up, against 60 frames a second)

| | |
|---|---|
| Started | 2026-11-28 22:23 UTC |
| Ran | 1:00:00 (warm-up 0:00:10) |
| Platform | macos aarch64 |
| GPU | Apple M5 Pro (Metal) |
| Resolution | 1920 x 1080 |
| Stage deck | 8 layers, 64 clips |
| Show frames | 431992 (430793 after the warm-up) |
| Frames a second | 120.0 |
| **Frames dropped** | **0** (pass) |

## Frame times after the warm-up

The gap is the time from one show frame's start to the next: what the audience sees between two pictures. A gap over 25 ms (one and a half frames at 60 a second) drops frames: each 1/60 s it skipped counts one. The cook is the engine's part of a frame.

| ms | Gap | Cook |
|---|---:|---:|
| Mean | 8.33 | 1.16 |
| Median | 8.33 | 1.09 |
| 99th percentile | 8.66 | 1.90 |
| Worst | 17.63 at 0:46:45 | 7.07 at 0:00:32 |

Frames that came late (after a gap of more than one and a half times the median): 8. Those that dropped frames are among them.

## The script

Steps carried out: 225 `column`, 1125 `press`, 225 `release`, 1125 `osc`, 225 `set`, 28 `stop`, 28 `stop_all`. Passes of the script begun: 29. The longest a step waited for the editor's frame: 10 ms.

The timeline played.

## Output windows

2 open of 2 enabled Window nodes.

| Window | Size | Pictures after the warm-up |
|---|---|---:|
| left | 1280 x 720 | 430793 |
| right | 1280 x 720 | 430793 |

## DMX at the test fixture

Art-Net received on UDP port 16454 of this computer after the warm-up.

| Universe | Packets | Changed | Not arrived | Longest silence s | Slots (lit at the end) |
|---|---:|---:|---:|---:|---|
| 1 | 108119 | 107817 | 0 | 1.01 | 216 (188) |
| 2 | 118340 | 118196 | 0 | 0.37 | 96 (93) |

Every frame is in frames.csv (seconds into the run, phase, gap, cook, whole frame, frames dropped).
