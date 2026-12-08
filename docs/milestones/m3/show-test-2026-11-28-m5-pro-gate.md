# Show test: test-set.lasair

**FAIL** (no frame dropped after the warm-up, against 60 frames a second)

- 1397 frames dropped in 1202 gaps (the worst gap 85.3 ms at 0:58:17)

| | |
|---|---|
| Started | 2026-11-28 19:05 UTC |
| Ran | 1:00:00 (warm-up 0:00:10) |
| Platform | macos aarch64 |
| GPU | Apple M5 Pro (Metal) |
| Resolution | 1920 x 1080 |
| Stage deck | 8 layers, 64 clips |
| Show frames | 425992 (424793 after the warm-up) |
| Frames a second | 118.3 |
| **Frames dropped** | **1397** (FAIL) |

## Frame times after the warm-up

The gap is the time from one show frame's start to the next: what the audience sees between two pictures. A gap over 25 ms (one and a half frames at 60 a second) drops frames: each 1/60 s it skipped counts one. The cook is the engine's part of a frame.

| ms | Gap | Cook |
|---|---:|---:|
| Mean | 8.45 | 1.30 |
| Median | 8.33 | 1.16 |
| 99th percentile | 14.99 | 3.00 |
| Worst | 85.31 at 0:58:17 | 57.83 at 0:33:27 |

Frames that came late (after a gap of more than one and a half times the median): 4816. Those that dropped frames are among them.

## Dropped frames

A gap is the frame it began with and the pause after it. The columns from "Frame" to "Rest" are that frame, in milliseconds: all of it, then its parts. "Before" is what comes before the cook (commands, controls, the timeline, the Stage, and waiting while the editor's window is resized). The two waits are for a picture to draw into, for the first output window and for the others; in step with a display, that wait lasts until the display has taken the picture before, and for a new or resized window it has the time to make its surface fit. "Draw" is the windows' pictures (their commands and the submit), "Hand-over" is giving them to the windows. "Rest" is the report, the editor's pictures and the recording. "Pause" is the time from that frame's end to the next one's start.

| At | Gap ms | Frames | Frame | Before | Cook | Wait, first | Wait, others | Draw | Hand-over | Rest | Pause | Last script step before |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| 0:01:56 (116.25 s) | 64.1 | 3 | 64.1 | 0.0 | 0.9 | 62.5 | 0.0 | 0.3 | 0.3 | 0.1 | 0.0 | `osc /set/crossfader`, 0.24 s before |
| 0:10:20 (620.27 s) | 25.1 | 1 | 25.1 | 0.0 | 7.2 | 17.4 | 0.0 | 0.3 | 0.1 | 0.2 | 0.0 | `osc /set/master`, 0.27 s before |
| 0:10:20 (620.36 s) | 33.6 | 1 | 33.6 | 0.0 | 1.3 | 31.9 | 0.0 | 0.3 | 0.0 | 0.1 | 0.0 | `osc /set/master`, 0.35 s before |
| 0:10:54 (654.43 s) | 25.2 | 1 | 25.2 | 0.2 | 1.5 | 3.0 | 0.0 | 0.3 | 20.1 | 0.1 | 0.0 | `set deck.opacity5`, 0.42 s before |
| 0:10:54 (654.46 s) | 32.0 | 1 | 32.0 | 0.0 | 31.7 | 0.0 | 0.0 | 0.1 | 0.0 | 0.1 | 0.0 | `set deck.opacity5`, 0.45 s before |
| 0:11:13 (672.95 s) | 25.2 | 1 | 25.2 | 0.0 | 5.9 | 18.8 | 0.0 | 0.3 | 0.0 | 0.2 | 0.0 | `column 2`, 0.94 s before |
| 0:11:13 (672.99 s) | 25.1 | 1 | 25.1 | 0.0 | 1.6 | 23.1 | 0.0 | 0.2 | 0.1 | 0.1 | 0.0 | `column 2`, 0.98 s before |
| 0:12:00 (720.08 s) | 28.5 | 1 | 28.5 | 0.0 | 1.8 | 6.0 | 0.0 | 0.5 | 20.1 | 0.1 | 0.0 | `column 5`, 0.08 s before |
| 0:12:37 (757.10 s) | 25.1 | 1 | 25.1 | 0.0 | 2.8 | 21.8 | 0.0 | 0.2 | 0.1 | 0.1 | 0.0 | `osc /set/crossfader`, 1.09 s before |
| 0:12:37 (757.14 s) | 33.6 | 1 | 33.6 | 0.0 | 0.9 | 32.3 | 0.0 | 0.2 | 0.0 | 0.1 | 0.0 | `osc /set/crossfader`, 1.13 s before |
| 0:12:37 (757.20 s) | 33.3 | 1 | 33.3 | 0.0 | 0.9 | 32.1 | 0.0 | 0.2 | 0.0 | 0.0 | 0.0 | `osc /set/crossfader`, 1.19 s before |
| 0:14:24 (864.09 s) | 25.2 | 1 | 25.2 | 0.0 | 5.6 | 19.2 | 0.0 | 0.3 | 0.1 | 0.1 | 0.0 | `column 6`, 0.08 s before |
| 0:14:24 (864.12 s) | 33.3 | 1 | 33.3 | 0.0 | 4.1 | 28.7 | 0.0 | 0.3 | 0.1 | 0.2 | 0.0 | `column 6`, 0.12 s before |
| 0:14:26 (865.67 s) | 28.0 | 1 | 28.0 | 0.0 | 13.2 | 0.0 | 0.0 | 14.4 | 0.2 | 0.1 | 0.0 | `column 6`, 1.67 s before |
| 0:15:00 (899.68 s) | 39.2 | 1 | 39.2 | 0.0 | 2.3 | 36.4 | 0.0 | 0.2 | 0.1 | 0.1 | 0.0 | `release accents 1`, 1.42 s before |
| 0:15:00 (899.73 s) | 41.5 | 1 | 41.5 | 0.0 | 1.1 | 40.1 | 0.0 | 0.2 | 0.1 | 0.1 | 0.0 | `release accents 1`, 1.47 s before |
| 0:15:00 (899.81 s) | 41.8 | 2 | 41.8 | 0.0 | 0.8 | 40.6 | 0.0 | 0.2 | 0.0 | 0.1 | 0.0 | `release accents 1`, 1.56 s before |
| 0:15:22 (921.84 s) | 41.9 | 2 | 41.9 | 0.0 | 1.1 | 40.0 | 0.0 | 0.6 | 0.1 | 0.1 | 0.0 | `osc /set/fx1`, 0.83 s before |
| 0:15:22 (922.27 s) | 49.8 | 2 | 49.8 | 0.0 | 1.5 | 39.9 | 7.8 | 0.6 | 0.1 | 0.1 | 0.0 | `press titles 2`, 0.27 s before |
| 0:15:22 (922.39 s) | 41.6 | 1 | 41.6 | 0.1 | 2.4 | 38.4 | 0.0 | 0.5 | 0.1 | 0.2 | 0.0 | `press titles 2`, 0.38 s before |
| 0:15:23 (922.52 s) | 49.8 | 2 | 49.8 | 0.0 | 1.1 | 48.4 | 0.0 | 0.2 | 0.0 | 0.1 | 0.0 | `press titles 2`, 0.52 s before |
| 0:15:23 (922.65 s) | 49.9 | 2 | 49.9 | 0.0 | 0.9 | 48.7 | 0.0 | 0.2 | 0.1 | 0.0 | 0.0 | `press titles 2`, 0.64 s before |
| 0:15:23 (922.77 s) | 41.2 | 1 | 41.2 | 0.0 | 1.0 | 31.9 | 8.1 | 0.2 | 0.0 | 0.1 | 0.0 | `press titles 2`, 0.77 s before |
| 0:15:23 (922.90 s) | 41.6 | 1 | 41.6 | 0.0 | 0.9 | 40.3 | 0.0 | 0.3 | 0.1 | 0.0 | 0.0 | `press titles 2`, 0.89 s before |
| 0:15:23 (922.99 s) | 33.4 | 1 | 33.4 | 0.0 | 0.9 | 32.0 | 0.0 | 0.2 | 0.1 | 0.1 | 0.0 | `press titles 2`, 0.98 s before |
| 0:15:23 (923.02 s) | 33.3 | 1 | 33.3 | 0.0 | 1.1 | 31.8 | 0.0 | 0.3 | 0.0 | 0.1 | 0.0 | `press titles 2`, 1.02 s before |
| 0:15:23 (923.14 s) | 41.6 | 1 | 41.6 | 0.0 | 0.8 | 40.4 | 0.0 | 0.2 | 0.0 | 0.0 | 0.0 | `press titles 2`, 1.13 s before |
| 0:15:23 (923.26 s) | 41.7 | 2 | 41.7 | 0.0 | 0.9 | 40.4 | 0.0 | 0.3 | 0.1 | 0.1 | 0.0 | `press titles 2`, 1.26 s before |
| 0:15:23 (923.43 s) | 25.1 | 1 | 25.1 | 0.0 | 0.9 | 23.8 | 0.0 | 0.3 | 0.1 | 0.1 | 0.0 | `press titles 2`, 1.42 s before |
| 0:15:24 (923.50 s) | 41.7 | 1 | 41.7 | 0.0 | 0.9 | 40.3 | 0.0 | 0.3 | 0.1 | 0.0 | 0.0 | `press titles 2`, 1.50 s before |
| 0:15:24 (923.63 s) | 42.3 | 2 | 42.3 | 0.0 | 1.0 | 40.8 | 0.0 | 0.4 | 0.1 | 0.1 | 0.0 | `press titles 2`, 1.62 s before |
| 0:15:24 (923.75 s) | 41.5 | 1 | 41.5 | 0.0 | 0.9 | 40.3 | 0.0 | 0.2 | 0.0 | 0.1 | 0.0 | `press titles 2`, 1.75 s before |
| 0:15:24 (923.88 s) | 49.7 | 2 | 49.7 | 0.0 | 1.0 | 40.3 | 8.1 | 0.3 | 0.1 | 0.1 | 0.0 | `press titles 2`, 1.87 s before |
| 0:15:24 (924.00 s) | 33.5 | 1 | 33.5 | 0.0 | 0.9 | 32.3 | 0.0 | 0.2 | 0.0 | 0.1 | 0.0 | `press titles 2`, 2.00 s before |
| 0:15:24 (924.11 s) | 33.4 | 1 | 33.4 | 0.0 | 1.0 | 32.1 | 0.0 | 0.2 | 0.0 | 0.1 | 0.0 | `osc /set/master`, 0.11 s before |
| 0:15:24 (924.25 s) | 41.8 | 2 | 41.8 | 0.0 | 1.1 | 40.3 | 0.0 | 0.3 | 0.1 | 0.1 | 0.0 | `osc /set/master`, 0.25 s before |
| 0:15:24 (924.37 s) | 41.6 | 1 | 41.6 | 0.0 | 1.2 | 40.0 | 0.0 | 0.3 | 0.1 | 0.1 | 0.0 | `osc /set/master`, 0.37 s before |
| 0:15:24 (924.48 s) | 33.2 | 1 | 33.2 | 0.0 | 1.0 | 31.8 | 0.0 | 0.2 | 0.1 | 0.1 | 0.0 | `osc /set/master`, 0.47 s before |
| 0:15:25 (924.61 s) | 25.1 | 1 | 25.1 | 0.0 | 1.0 | 23.7 | 0.0 | 0.3 | 0.1 | 0.1 | 0.0 | `press accents 0`, 0.11 s before |
| 0:15:25 (924.75 s) | 41.5 | 1 | 41.5 | 0.0 | 1.0 | 31.9 | 8.2 | 0.3 | 0.1 | 0.1 | 0.0 | `press accents 0`, 0.24 s before |
| 0:15:25 (924.90 s) | 25.2 | 1 | 25.2 | 0.0 | 1.0 | 23.6 | 0.0 | 0.3 | 0.1 | 0.2 | 0.0 | `press accents 0`, 0.39 s before |
| 0:15:25 (925.02 s) | 41.7 | 2 | 41.7 | 0.0 | 1.1 | 32.2 | 8.0 | 0.3 | 0.1 | 0.1 | 0.0 | `osc /set/master`, 0.01 s before |
| 0:15:25 (925.15 s) | 41.6 | 1 | 41.6 | 0.0 | 1.1 | 40.2 | 0.0 | 0.2 | 0.0 | 0.1 | 0.0 | `osc /set/master`, 0.13 s before |
| 0:15:25 (925.27 s) | 41.6 | 1 | 41.6 | 0.0 | 1.1 | 40.0 | 0.0 | 0.3 | 0.1 | 0.1 | 0.0 | `osc /set/master`, 0.26 s before |
| 0:15:25 (925.40 s) | 41.6 | 1 | 41.6 | 0.0 | 1.1 | 40.2 | 0.0 | 0.2 | 0.0 | 0.1 | 0.0 | `osc /set/master`, 0.38 s before |
| 0:15:26 (925.53 s) | 25.2 | 1 | 25.2 | 0.0 | 1.0 | 23.8 | 0.0 | 0.3 | 0.0 | 0.1 | 0.0 | `osc /set/master`, 0.52 s before |
| 0:15:26 (925.65 s) | 41.6 | 1 | 41.6 | 0.0 | 1.0 | 40.1 | 0.0 | 0.3 | 0.0 | 0.1 | 0.0 | `osc /set/master`, 0.63 s before |
| 0:15:26 (925.78 s) | 41.8 | 2 | 41.8 | 0.0 | 0.9 | 40.4 | 0.0 | 0.3 | 0.1 | 0.1 | 0.0 | `osc /set/master`, 0.77 s before |
| 0:15:26 (925.90 s) | 41.7 | 2 | 41.7 | 0.0 | 1.0 | 40.3 | 0.0 | 0.2 | 0.0 | 0.1 | 0.0 | `osc /set/master`, 0.88 s before |
| 0:15:26 (926.03 s) | 49.9 | 2 | 49.9 | 0.0 | 0.9 | 48.6 | 0.0 | 0.2 | 0.0 | 0.1 | 0.0 | `osc /set/master`, 1.02 s before |

The first 50 gaps are listed; frames.csv has them all.

## The script

Steps carried out: 225 `column`, 1125 `press`, 225 `release`, 1125 `osc`, 225 `set`, 28 `stop`, 28 `stop_all`. Passes of the script begun: 29. The longest a step waited for the editor's frame: 33 ms.

The timeline played.

## Output windows

2 open of 2 enabled Window nodes.

| Window | Size | Pictures after the warm-up |
|---|---|---:|
| left | 1280 x 720 | 424793 |
| right | 1280 x 720 | 424793 |

## DMX at the test fixture

Art-Net received on UDP port 16454 of this computer after the warm-up.

| Universe | Packets | Changed | Not arrived | Longest silence s | Slots (lit at the end) |
|---|---:|---:|---:|---:|---|
| 1 | 109446 | 109190 | 0 | 1.01 | 216 (188) |
| 2 | 119948 | 119743 | 0 | 0.34 | 96 (94) |

Every frame is in frames.csv (seconds into the run, phase, gap, cook, whole frame, frames dropped).
