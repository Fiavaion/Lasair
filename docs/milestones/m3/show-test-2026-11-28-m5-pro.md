# Show test: test-set.lasair

**FAIL** (no frame dropped after the warm-up, against 60 frames a second)

- 5 frames dropped in 5 gaps (the worst gap 29.1 ms at 0:55:56)

| | |
|---|---|
| Started | 2026-11-28 14:24 UTC |
| Ran | 1:00:00 (warm-up 0:00:10) |
| Platform | macos aarch64 |
| GPU | Apple M5 Pro (Metal) |
| Resolution | 1920 x 1080 |
| Stage deck | 8 layers, 64 clips |
| Show frames | 431965 (430766 after the warm-up) |
| Frames a second | 120.0 |
| **Frames dropped** | **5** (FAIL) |

## Frame times after the warm-up

The gap is the time from one show frame's start to the next: what the audience sees between two pictures. A gap over 25 ms (one and a half frames at 60 a second) drops frames: each 1/60 s it skipped counts one. The cook is the engine's part of a frame.

| ms | Gap | Cook |
|---|---:|---:|
| Mean | 8.33 | 1.24 |
| Median | 8.33 | 1.17 |
| 99th percentile | 8.79 | 2.09 |
| Worst | 29.10 at 0:55:56 | 12.11 at 0:01:56 |

## Dropped frames

| At | Gap ms | Cook ms | Frames | Last script step before |
|---|---:|---:|---:|---|
| 0:01:13 (72.98 s) | 25.2 | 2.1 | 1 | `press accents 2`, 0.98 s before |
| 0:41:56 (2515.57 s) | 29.0 | 2.2 | 1 | `release accents 1`, 1.31 s before |
| 0:45:47 (2747.17 s) | 25.6 | 2.9 | 1 | `press titles 4`, 1.17 s before |
| 0:55:56 (3355.57 s) | 29.1 | 2.3 | 1 | `press titles 2`, 1.57 s before |
| 0:56:15 (3374.93 s) | 25.3 | 2.1 | 1 | `set deck.opacity5`, 0.92 s before |

## The script

Steps carried out: 225 `column`, 1125 `press`, 225 `release`, 1125 `osc`, 225 `set`, 28 `stop`, 28 `stop_all`. Passes of the script begun: 29. The longest a step waited for the editor's frame: 9 ms.

The timeline played.

## Output windows

2 open of 2 enabled Window nodes.

| Window | Size | Pictures after the warm-up |
|---|---|---:|
| left | 1280 x 720 | 430767 |
| right | 1280 x 720 | 430767 |

## DMX at the test fixture

Art-Net received on UDP port 16454 of this computer after the warm-up.

| Universe | Packets | Changed | Not arrived | Longest silence s | Slots (lit at the end) |
|---|---:|---:|---:|---:|---|
| 1 | 105669 | 105351 | 0 | 1.01 | 216 (188) |
| 2 | 115693 | 115576 | 0 | 0.38 | 96 (93) |

Every frame is in frames.csv (seconds into the run, phase, gap, cook, whole frame, frames dropped).
