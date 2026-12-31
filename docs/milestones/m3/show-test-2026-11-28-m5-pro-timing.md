# Show test: test-set.lasair

**FAIL** (no frame dropped after the warm-up, against 60 frames a second)

- 30 frames dropped in 21 gaps (the worst gap 141.3 ms at 0:07:12)

| | |
|---|---|
| Started | 2026-11-28 17:06 UTC |
| Ran | 1:00:00 (warm-up 0:00:10) |
| Platform | macos aarch64 |
| GPU | Apple M5 Pro (Metal) |
| Resolution | 1920 x 1080 |
| Stage deck | 8 layers, 64 clips |
| Show frames | 431796 (430599 after the warm-up) |
| Frames a second | 119.9 |
| **Frames dropped** | **30** (FAIL) |

## Frame times after the warm-up

The gap is the time from one show frame's start to the next: what the audience sees between two pictures. A gap over 25 ms (one and a half frames at 60 a second) drops frames: each 1/60 s it skipped counts one. The cook is the engine's part of a frame.

| ms | Gap | Cook |
|---|---:|---:|
| Mean | 8.34 | 1.30 |
| Median | 8.33 | 1.21 |
| 99th percentile | 8.94 | 2.39 |
| Worst | 141.26 at 0:07:12 | 49.26 at 0:07:12 |

Frames that came late (after a gap of more than one and a half times the median): 374. Those that dropped frames are among them.

## Dropped frames

A gap is the frame it began with and the pause after it. The columns from "Frame" to "Rest" are that frame, in milliseconds: all of it, then its parts. "Before" is what comes before the cook (commands, controls, the timeline, the Stage). The two waits are for a picture to draw into, for the first output window and for the others; in step with a display, that wait lasts until the display has taken the picture before. "Hand-over" is drawing the windows' pictures and handing them over. "Rest" is the report, the editor's pictures and the recording. "Pause" is the time from that frame's end to the next one's start.

| At | Gap ms | Frames | Frame | Before | Cook | Wait, first | Wait, others | Hand-over | Rest | Pause | Last script step before |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| 0:01:14 (73.75 s) | 28.2 | 1 | 28.2 | 0.0 | 0.8 | 27.0 | 0.0 | 0.3 | 0.0 | 0.1 | `osc /set/fx1`, 0.74 s before |
| 0:01:59 (118.52 s) | 33.6 | 1 | 33.6 | 0.0 | 0.9 | 32.0 | 0.1 | 0.6 | 0.1 | 0.0 | `press heavy 3`, 0.52 s before |
| 0:03:12 (192.08 s) | 44.3 | 2 | 44.3 | 0.0 | 20.1 | 21.6 | 0.0 | 0.3 | 2.3 | 0.0 | `column 4`, 0.08 s before |
| 0:03:12 (192.13 s) | 53.4 | 2 | 53.4 | 0.0 | 15.0 | 32.0 | 0.0 | 0.5 | 5.8 | 0.0 | `column 4`, 0.13 s before |
| 0:03:15 (195.07 s) | 31.2 | 1 | 31.2 | 0.0 | 30.7 | 0.1 | 0.0 | 0.2 | 0.3 | 0.0 | `release accents 1`, 0.82 s before |
| 0:03:15 (195.16 s) | 28.3 | 1 | 28.3 | 0.0 | 2.4 | 5.1 | 0.1 | 20.7 | 0.1 | 0.0 | `release accents 1`, 0.91 s before |
| 0:03:15 (195.27 s) | 42.8 | 2 | 42.8 | 0.0 | 31.6 | 0.0 | 0.0 | 10.8 | 0.3 | 0.0 | `release accents 1`, 1.02 s before |
| 0:03:20 (200.43 s) | 29.1 | 1 | 29.1 | 0.0 | 3.0 | 5.1 | 0.1 | 20.6 | 0.3 | 0.0 | `press accents 2`, 0.42 s before |
| 0:03:21 (200.54 s) | 27.7 | 1 | 27.7 | 0.0 | 2.4 | 4.4 | 0.1 | 20.6 | 0.3 | 0.0 | `press accents 2`, 0.54 s before |
| 0:03:21 (200.79 s) | 28.7 | 1 | 28.7 | 0.0 | 2.4 | 5.0 | 0.0 | 20.9 | 0.4 | 0.0 | `press accents 2`, 0.79 s before |
| 0:04:32 (272.37 s) | 25.1 | 1 | 25.1 | 0.0 | 8.1 | 16.2 | 0.0 | 0.5 | 0.4 | 0.0 | `column 1`, 0.36 s before |
| 0:04:45 (285.43 s) | 26.4 | 1 | 26.4 | 0.0 | 12.0 | 3.8 | 0.0 | 10.5 | 0.1 | 0.0 | `osc /set/master`, 0.43 s before |
| 0:07:04 (424.01 s) | 27.3 | 1 | 27.3 | 0.0 | 23.8 | 0.0 | 0.0 | 3.1 | 0.2 | 0.0 | `press accents 2`, 0.01 s before |
| 0:07:04 (424.23 s) | 28.7 | 1 | 28.7 | 0.0 | 26.5 | 0.1 | 0.0 | 0.3 | 1.7 | 0.0 | `press accents 2`, 0.23 s before |
| 0:07:11 (430.54 s) | 32.2 | 1 | 32.2 | 0.2 | 1.8 | 5.7 | 0.1 | 24.2 | 0.3 | 0.0 | `set deck.opacity5`, 0.53 s before |
| 0:07:12 (432.06 s) | 27.2 | 1 | 27.2 | 0.0 | 24.1 | 0.0 | 0.0 | 2.3 | 0.7 | 0.0 | `column 3`, 0.05 s before |
| 0:07:12 (432.20 s) | 141.3 | 7 | 141.3 | 0.0 | 49.3 | 84.8 | 0.0 | 1.9 | 5.2 | 0.0 | `column 3`, 0.19 s before |
| 0:07:16 (436.10 s) | 28.2 | 1 | 28.0 | 0.0 | 27.5 | 0.1 | 0.0 | 0.2 | 0.2 | 0.2 | `osc /set/crossfader`, 0.09 s before |
| 0:07:19 (438.58 s) | 31.1 | 1 | 4.4 | 0.0 | 2.5 | 0.9 | 0.0 | 0.6 | 0.3 | 26.7 | `press heavy 7`, 0.58 s before |
| 0:13:45 (825.35 s) | 28.9 | 1 | 28.8 | 0.0 | 1.0 | 7.0 | 0.1 | 20.7 | 0.1 | 0.0 | `osc /set/fx1`, 0.35 s before |
| 0:36:41 (2201.39 s) | 35.0 | 1 | 35.0 | 0.0 | 1.3 | 33.4 | 0.0 | 0.2 | 0.1 | 0.0 | `osc /set/fx1`, 0.38 s before |

## The script

Steps carried out: 225 `column`, 1125 `press`, 225 `release`, 1125 `osc`, 225 `set`, 28 `stop`, 28 `stop_all`. Passes of the script begun: 29. The longest a step waited for the editor's frame: 16 ms.

The timeline played.

## Output windows

2 open of 2 enabled Window nodes.

| Window | Size | Pictures after the warm-up |
|---|---|---:|
| left | 1280 x 720 | 430600 |
| right | 1280 x 720 | 430600 |

## DMX at the test fixture

Art-Net received on UDP port 16454 of this computer after the warm-up.

| Universe | Packets | Changed | Not arrived | Longest silence s | Slots (lit at the end) |
|---|---:|---:|---:|---:|---|
| 1 | 107910 | 107641 | 0 | 1.01 | 216 (188) |
| 2 | 117876 | 117779 | 0 | 0.50 | 96 (94) |

Every frame is in frames.csv (seconds into the run, phase, gap, cook, whole frame, frames dropped).
