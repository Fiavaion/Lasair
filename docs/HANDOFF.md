# Handoff: continuing M1 locally

> **2027-01-02 (newest; read this first): the Windows port, first night.** Mark chose: phases 1 and 2, then what of 3 and 4 needs no hardware, certificate or decision; commit and push the branch `windows-port` only. Results, limits and flaky tests: `docs/milestones/M6.md`, "The Windows port: results of the night".
> - **Phase 1 (green on Windows): done.** Every CI job passes at `857847c` on Windows, macOS and Linux, and the full suite passes on the RTX 3080 (`c5669f6`: 1847 passed, 0 failed, 19 ignored). The Windows job took 5 h 47 min of the 6 h allowed: `c5669f6` shortens its example steps and another commit makes the Windows jobs required, but the Link plugin's. Look at their first CI run before merging.
> - **Phase 2 (show engine): built; tried on the RTX 3080, but not on HDR, a second display or with devices unplugged.** Two output windows go on while the editor is blocked. Open: the show test dropped 39 frames in ten minutes while the PC was busy and 1 when it was quieter; none is allowed (M6.md, Limits). Saving with files held open and other disks, both spellings of a path, HDR as scRGB (PRD A123, Proposed), the show's thread priority, a show without a window waits for a slow GPU (PRD A124, Proposed). One review, five findings, fixed (`5c308e7`).
> - **Two faults found that were on every system:** frames piling up without limit on a slow GPU, and an AI request nobody answered (5 s, or 120 s for a model).
> - **Phase 3 (plugins and AI): done but for Link's fault and NDI's runtime.** NDI and Link plugins are built and tested in CI. Open: one Link session in a quarter of the CI runs never met the others, and it did not happen in 53 runs on the PC (M6.md, Limits; a patch for the suspected cause is in `git stash`, not proven). AI on CUDA works with the four models Mark allowed (M6.md, "AI on CUDA"); it is slow (3 fps) without `taesd`, which needs his yes.
> - **Phase 4 (installer): written, not yet run.** The release workflow builds the Windows setup with FFmpeg and Packs, installs it, renders a movie and uninstalls it. Two dry runs stopped at flaky Mac tests (fixed since). Next: `gh workflow run release.yml --ref windows-port`.
> - **Next on the PC:** what the installer's dry run finds; `taesd`, and the MIDI steps of the show test, when Mark allows the download and the loopback driver.

> **2026-12-30:** Mark, before signing: "make sure that everything is as developed as it possibly can be". He chose six phases and an NDI plugin, run as a chain, committed locally (PRD A116); Apple silicon only; the Link plugin a separate download. Then signing (his credentials and version), then the Windows port. **Nothing is pushed** since `cde0473`.
> - **Phase 1, release groundwork: done** (`docs/milestones/M6.md`): log file and crash reports, `CHANGELOG.md`, release workflow, M0's stale rows.
> - **Phase 2, AI: done** (`docs/milestones/M4.md`; PRD A117 and A118, Proposed). Every prompt by wire, Prompt Clips in renders; ControlNet and IP-Adapter on SD 1.5 models, LoRA (which had never worked from the node). Mark accepted the licences of four models on 2026-12-30 and they are on this Mac: all work in `lasair render` through the real host. SD 1.5 runs about three times faster on Apple GPUs with padded attention heads. Open: `sdxl-turbo` has not run with real weights.
> - **The time-outs of 9 December are explained:** `target/debug/deps` had 828,842 files, and macOS reads the whole folder a program runs from. Not a permission prompt, not a fault in Lasair. Mark approved `cargo clean`, done 2026-12-30 (`target/ffmpeg`, the build that ships, was kept). The four tests pass since. The clean build then needed `xcodebuild -downloadComponent MetalToolchain` (Xcode had moved to 27.3).
> - **Phase 3, robustness: done** (`docs/milestones/M6.md`, "Robustness"). Worth knowing: dropping an AI link no longer waits for its host.
> - **Phase 4, the performance layer: done** (`docs/milestones/M3.md`, "The performance layer"; PRD A119, Proposed): the Panel in its own window, effect chains in the Stage tab, Launched At hidden, movies on every deck, pad pages and CC buttons, Link start/stop and a clean leave. Four hand checks there need a second screen, a controller and another Link app.
> - **Phase 5, authoring polish: done** (`docs/milestones/M3.md`, "Authoring polish"; PRD A120, Proposed): Packs in Packs, `iteration`, 16-bit DMX, `$F` in `export-show`, compute names and generated WGSL, depth and HDR through Movie In, Python, Batch Graph and Record. Six hand checks there.
> - **Phase 6, first run and docs: done, review fixed** (`docs/milestones/M6.md`, "First run and docs"; PRD A121, Proposed): welcome, quest 1 in six steps, Parameters under the Viewer, readable help text, the manual brought up to December. Found on the way and fixed: Cmd+Q did not ask about unsaved changes; projects did not open from the Finder; examples inside the signed app would have been written to; Save As left a project's own operators behind.
> - **NDI® In and Out: done, review fixed** (`docs/milestones/M6.md`, "NDI"; PRD A122, Proposed; `docs/ndi.md`). The plugin is in the app; the user installs NDI's runtime. 8-bit pictures, no sound. Found on the way: `build-dmg.sh` could not build a DMG any more (header room, a licence missing in `about.toml`), fixed; and an operator's error froze its picture, so Share Out stopped the show's picture too, fixed in the engine. NDI® is a registered trademark of Vizrt NDI AB, https://ndi.video.
> - **All that was planned before signing is built.** Next: signing and notarisation (Mark's Apple credentials and a version number), then the Windows port.

> **2026-12-10:** Mark: "do the smaller gaps - no technical debt, I want this app released on mac first before we build the pc version". Four phases built, each with its gate, one review fixed in one pass, and a local commit. **Nothing is pushed**: local commits `ca99c49` (10-bit/HDR, the phase before) to `2796c65`.
> - `7706245`: **16-bit recording and renders** (A112 (5)). ProRes keeps 10 bits from a 16-bit project, and PNGs are 16-bit. FFmpeg 9's 256/255 gain on 16-bit RGB is measured and taken out, so white is legal white.
> - `a9f8065`: **HAP encoder** (A113). HAP, HAP Alpha and HAP Q are compressed on the GPU and muxed by FFmpeg. Record gets a codec menu. 1080p renders faster than ProRes; FFmpeg decodes our files at 44 to 49 dB PSNR.
> - `3692b24`: **Pad grid** (A114). A controller's pads launch, stop and light the Stage's clips (`[pad_grid]` in `mappings.toml`, Mappings window); `stage-deck` has one.
> - `2796c65`: **Ableton Link** (A115). It is a GPL run-time plugin (`crates/lsr-plugin-link`, `packaging/link/`), loaded by `lsr-io`, and drives Beat's `link` source. It is distributed on its own, with its source. CI builds and tests it.
> - **Gates:** last full run 1723 passed, 3 failed, 11 ignored. The 3 failures (two CoreAudio missing-device timeouts, one macOS certificate check) are this Mac's state: the same code passes in a fresh worktree, and they passed an hour earlier. They are flagged, not retried; a macOS permission prompt may be waiting.
> - **Also:** `serde_json` 1.0.157 and `serde` 1.0.230 (new advisories and a yanked release; `Cargo.lock` only).
> - **For Mark:** A112 to A115 are Proposed. Hand checks are in M3.md: HDR on the XDR screen, a pad controller, and Link with another app. Whether to push. Next after these: B1 (Mac release: version, signing, notarisation), then the Windows port.

> **2026-12-09 (newest; read this first):** Mark: "continue with the next phase as recommended". No phase had been recommended since R14; asked, he answered "you decide which one is the best for this project". Built: **10-bit and HDR output** (FR-S6, PRD A112, **Proposed**; `docs/milestones/M3.md`, "10-bit and HDR output (FR-S6): results").
> - **What it does:** `depth = 16` in `project.toml` gives 16-bit float images. An output window gets 10 bits, or HDR (EDR) with the Window node's new HDR switch, and the Outputs tab says which. Record, render, ComfyUI and Python IMG operators convert to 8 bits. `lasair check --depth 16` exists, and CI runs the examples at 16 bits. New bench case `img.chain_4k_16bit`; new example `deep-output`.
> - **Measured** (M5 Pro): the example's gradient has 123 levels at 16 bits against 21 at 8. PT-1's 4K chain takes 21.2 ms a frame against 20.6.
> - **Gate** (`cde0473` plus the phase, before the review fixes): `cargo test --workspace --no-fail-fast` 1707 passed, 0 failed, 11 ignored; clippy, fmt and `docs --check` clean; 73 of 73 examples pass at both depths. One review (0 high, 1 medium, 4 low), fixed in one pass; afterwards the six affected crates passed (677 tests, 0 failed) and the checks were clean again.
> - **For Mark:** A112 as built; two hand checks on the XDR screen (M3.md). **Committed locally, not pushed.**

> **2026-12-08, last (newest; read this first):** Mark: "push it, A111 accepted". `8e970d8` (the radix sort) and `e1e6d77` (A107) pushed to PR #1. **A111 is Accepted** in the PRD (the neighbour operators aim at 1M points inside a 60 fps frame, A29 kept); this record is committed locally, not pushed. Still open: the RTX 4070 measurement, and the items listed below.

> **2026-12-08, later:** Mark: "push it, then start the radix sort". `d7bec7c` (R14, A111) pushed to PR #1. **The radix sort is built** (PRD A111 (4); audit, "R14, 8 December"): `Sorter` in `lsr-ops-pnt/src/sort.rs` is a stable radix sort, 4 bits a pass, three dispatches a pass (count per tile, one scan, a stable scatter), positions from packed digit counts and workgroup scans, **no atomics (A29 kept)**, the same order as the bitonic sort it replaces (key, then index). The grid sorts only the bits its keys use (6 passes at 1M); Sort takes all 32 (8 passes); only the first `n` pairs are sorted.
> - **Measured** (`lasair bench --only pnt.normals`, M5 Pro): Normals at 1M points 18.2 → 12.8 ms a frame, at 250,000 2.5 → 2.1 ms; `N` hash unchanged (`50a716730b4670e3`). Not run on the RTX 4070 or Windows.
> - Gate (`e1e6d77` plus the phase, before the review fixes): `cargo test --workspace --no-fail-fast` 1702 passed, 0 failed, 11 ignored; fmt, `docs --check` clean; `check --gpu` 72/72. One review (0 high, 0 medium, 2 low: an allocation in `size()` when the count changes, and missing test cases for the grid's keys and a large scan), fixed in one pass; after the fixes `lsr-ops-pnt` sort and batch tests, clippy and the bench were run again, all clean, same hash.
> - **For Mark:** A111's rule (still Proposed); whether to push this commit; the 4070 measurement waits for the Windows port or a run on that machine.

> **2026-12-08:** Mark: "A107 accepted, go on with the next phase as recommended", in answer to the A107 report of 5 December. **A107's details are Accepted** in the PRD (the timeline keeps a parameter while paused; a controller's value over a track goes with the cue). The phase that report recommended, a Panel's input cap, was already built (A108), and its alternative too (A109), so no phase was started: Mark was asked which one he means. `d7bec7c` (R14, A111) is on PR #1; A111 is still Proposed.

> **2026-12-06, evening:** Mark: "push it, then start R14". `234e59b` (A110) pushed to PR #1. **R14 narrowed** (PRD A111, **Proposed**): audit document, "R14 again, 6 December".
> - **Built:** a bench case `pnt.normals_1m` and `lasair bench --only <prefix>`; Normals, Smooth and Connect take their points in grid order (`GRID_ORDER_MAIN`); the grid's table kernel writes each point's position and number in grid order (`GridPoint`), which every query reads (Transfer, Proximity, Find Neighbours and Flock too). Same bytes (bench `N` hash unchanged), no atomics, A29 unchanged.
> - **Measured** (M5 Pro): Normals at 1M points 62.1 → 18.2 ms a frame, at 250,000 4.0 → 2.5 ms. Left at 1M: about 7 ms of bitonic sort, 11 of search.
> - **For Mark:** A111's rule (1M points inside a 60 fps frame, A29 kept) and its next step, a radix sort that needs no atomics (about a day, one review, measured on the RTX 4070 too). Not run on Windows or the 4070.
> - Gate (`234e59b` plus the phase): `cargo test --workspace --no-fail-fast` 1700 passed, 0 failed, 11 ignored; clippy, fmt, `docs --check` clean; `check --gpu` 72/72. No review (same bytes out, no format or trust change). **Committed locally, not pushed.**

> **2026-12-06, later:** Mark: "make Windows non-blocking, then start save atomicity". **Windows:** the Rust, FFmpeg and App smoke jobs on Windows are `optional: true` until the port (comment at the top of `ci.yml`), pushed to PR #1 as `676e202`. **Save atomicity** built (PRD A110, Accepted as his direction; the details are mine): `lsr-format/src/swap.rs`.
> - **Built:** a save stages its changed files in `.cache/saving/files/`, writes a list `.cache/saving/ready` last (the commit point), renames them in, removes stale files, clears the staging folder. `load` and `save` first finish a save whose list exists; a staging folder without a list is left for the next save. Before the list: checks for a folder where a file goes, a locked file, a folder that cannot be written, a target on another disk. A list shipped in a project must name only files a save writes, inside the project with links followed. A swap that still stops part way names the list and says what to do. Manual: `10-shows-reliability.md`, "A save is all or nothing".
> - **Behaviour change:** a Pack or `networks/` folder linked to another disk now fails the save (renames need one disk); the old save wrote through it.
> - Gate (`676e202` plus the phase, uncommitted then): `cargo test --workspace --no-fail-fast` 1700 passed, 0 failed, 11 ignored; clippy, fmt, deny, `docs --check` clean; `check --gpu` 72/72. One review (0 blockers, 1 high, 2 medium, 3 low; high and one medium reproduced by the reviewer), fixed in one pass before the gate.
> - **Not pushed**: the phase is committed locally; PR #1 gets it on Mark's word. Windows: the disk check waits for the port.

> **2026-12-06:** Mark: "push it, then fix CI as recommended". `d60eda5` (A109) is pushed to PR #1. CI had failed in 17 of 24 checks, none from A108 or A109: it had not run since 1 November, and runners and upstream files had moved. Fixed in one commit:
> - **cargo deny:** `async-executor` 1.14.0 and `pin-project-lite` 0.2.17 were yanked; updated to 1.14.1 and 0.2.19 (`Cargo.lock` only). CI's "override toolchain not installed" line is noise: the action installs it next.
> - **Linux (Rust, FFmpeg):** `ubuntu-latest` became 26.04 with Mesa 26.2, and GPU test programs crash at random on lavapipe (SIGSEGV, a different test each run); every Linux job passed on 24.04. The three Linux jobs are pinned to `ubuntu-24.04` (comment at the top of `ci.yml`).
> - **macOS:** `the_show_keeps_its_rate_while_the_editor_is_blocked` asked for 60 frames in 2 s; the shared runner made 44 and 57. Floors now 30 frames and 20 messages; the 500 ms gap check is unchanged.
> - **AI Host:** CI took the newest uv (0.13.13), which writes the markers of `requirements/diffusion*.txt` differently from the 0.12.9 that made them; CI is pinned to 0.12.9. On Windows three tests expected `someone/repo` where the message says `someone\repo`: they now expect the system's own path form. (Locally the AI Host's `.venv` still pointed at the old folder name; `uv sync --reinstall` fixed it.)
> - **Windows:** `write_kernel.rs`'s `Outside` helper is Unix-only like its tests (dead code failed clippy); the FFmpeg download moved from BtbN's pruned 9.0 build to 9.1 (same library majors; what ships stays the 9.0.2 source build). **Not fixed, for the port:** the Windows app smoke ran 298 frames on WARP and never took its screenshot. Making the Windows jobs non-blocking until the port (A89) was blocked by the permission check and is Mark's decision.
> - **Second round** (CI on `e1037c6`: deny, Rust linux and both AI Host jobs green; four failures that the first had hidden, since `cargo test` stopped at the first failing program; the test steps now take `--no-fail-fast`):
>   - macOS: the seven geometry background tests of R7 (`lsr-gpu/tests/geo.rs`, never on CI before) need two build workers, and the pool had half the cores, so one on the 3-core runner. Reproduced here with the pool forced to one. **The pool has at least two workers now** (`build.rs`: one slow compile must not hold every other operator), and the gated tests take turns (`one_at_a_time`).
>   - Linux FFmpeg: `a_recording_cut_short_still_plays` skips before FFmpeg 7.1 (libavcodec 61.19), which brought `hybrid_fragmented`; Ubuntu 24.04 has 6.1. What ships is 9.0.2.
>   - Windows: `show_test`'s expected argument uses the system's separator (`.\-odd.toml`). **For the port:** `img.analyze` measures 0 on WARP (`lsr-ops-img/tests/analyze.rs:121`), and the app smoke above.
> - **Third round** (CI on `9450f7d`): every macOS and Linux job, cargo deny and both AI Host jobs green. Gate record: `cargo test --workspace --no-fail-fast` | `9450f7d` on CI macos-arm64 | 1689 passed, 0 failed, 11 ignored (linux: 1675 passed). Windows Rust: 1680 passed, 2 failed: `img.analyze` (port) and `a_request_with_a_key_does_not_follow_a_redirect`, whose test server closed with the request unread (Windows resets such a connection): it now reads to the end first. Left red, all three for the Windows port: Rust (windows) and FFmpeg (windows) on `img.analyze` under WARP, App smoke (windows) with no screenshot.

> **2026-12-05, late night:** Mark: "A108 accepted, continue as recommended", then four answers: **A94 accepted** as built; **push**: merge `origin/main`, push the branch, open a PR (done: PR #1, his to merge); **`set_param` and the Parameters panel take a mapped parameter** (built: PRD A109, below); **save atomicity by a staging folder and a swap** (decided, not built). Parked: R14, B1, the pad grid.
> - **Built (PRD A109, Accepted as his direction; details mine):** `set_param` under Show Lock takes the parameter; an accepted change (the agent's and the app's Accept) takes each parameter whose value it changes (`tools::changed_params`: before and after, stored or default, numbers as numbers); a hand in the Parameters panel takes it at the project's level (`Session::take_here`). `docs/milestones/M5.md`, "set_param and the Parameters panel take the parameter: results".
> - Gate (`ff46f62` plus the phase): `cargo test --workspace --no-fail-fast` 1689 passed, 0 failed, 11 ignored; clippy, fmt, deny, `docs --check` clean; `check --gpu` 72/72. One review (0 blockers, 0 high, 1 medium, 3 low), fixed in one pass before the gate.
> - **Committed locally after the PR was opened**: not on PR #1 until Mark says to push it. The next phase (save atomicity, decided) waits for his word.

> **2026-12-05, night:** Mark: "continue with the dev", to the recommended phase. One phase was built: **a Panel's inputs grow** (FR-P6, PRD A108, **Proposed**; amends A99). `docs/milestones/M3.md`, "A Panel's inputs grow: results", has what was built, the gate, the limits and the hand check.
> - **Built:** `cmp.panel` takes 64 inputs (twelve before); a schema field `grows`; the patch draws a growing node's wired inputs and the first free one and sizes it to them (`patch::shown_inputs`, `input_row`, `node_size`); a dropped wire and the keyboard are offered only those; the docs page and the model's operator lists write the inputs as one range (`registry::grown`).
> - Gate (`073c7d5` plus the phase): `cargo test --workspace --no-fail-fast` 1687 passed, 0 failed, 11 ignored; clippy, fmt, deny, `docs --check` clean; `check --gpu` 72/72. No review (drawing and text; no change to the engine, the file format or cooking). Seen in the app by a smoke screenshot of `perform-panel`.
> - For Mark: **A108** (64, and the patch showing only what is in use); one hand check in M3.md; still open from before: A107's details, whether `set_param` and the Parameters panel take a mapped parameter, a pad grid on the Stage, the hand checks in M5.md and M3.md, A94 and A95 as built, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed.** The next phase waits for Mark's word.

> **2026-12-05, evening:** Mark: "A106 accepted, option 1 as recommended, go on". A106 is Accepted in the PRD. One phase was built: **a cue takes its parameter** (M5, FR-G5, PRD A107, **Accepted** as the option he chose; the details as built are for him). `docs/milestones/M5.md`, "A cue takes its parameter: results", has what was built, the gate, the review, the limits and the hand checks.
> - **Built:** `Workspace::take` and `Workspace::track`; `apply_move` takes the parameter after the edit; in the app `Session::take` sends the show `Command::Take`, and `Show::take` tells the mapping runtime (`MappingRuntime::let_go`), a Panel and the Stage, then clears the live value, or puts the timeline's value back where the player has one (`Player::holds`, `TimelineReport::holds`). A save keeps the cue's value; the control has the parameter again with its next move (pick-up starts again).
> - **Not changed:** `set_param`, the Stage tools, `panel_set` and the Parameters panel take nothing from a controller.
> - Gate (`c55bb80` plus the phase): `cargo test --workspace --no-fail-fast` 1685 passed, 0 failed, 11 ignored; clippy, fmt, deny, `docs --check` clean; `check --gpu` 72/72. One review (0 blockers, 1 high, 2 medium, 1 low), fixed in one pass before the gate. Not tried in the app with a real controller.
> - For Mark: **A107**'s details as built; whether a hand in the Parameters panel or `set_param` should take a mapped parameter too; whether a pad grid on the Stage's launcher belongs in M3; the hand checks (M5.md: three new, two older; M3.md four, the first of those a 60-second show test on a quiet Mac); still open from before: A94 and A95 as built, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed.** The next phase waits for Mark's word.

> **2026-12-05, later:** Mark: "A104, A105 accepted, continue as recommended". Both rows are Accepted in the PRD. One phase was built, in half: **a cue plans from what plays** (M5, FR-G5, PRD A106, **Proposed**; it changes A105 (4)). `docs/milestones/M5.md`, "A cue plans from what plays: results", has what was built, the gate, the limits, the choice for Mark and the hand check.
> - **Built:** `cues::control` and `CueContext::capture` take the workspace; a control's `current` is the live value where one is held (`Workspace::live`) and the control is `held`; a plan has a note for each move on a held parameter, the model that plans a cue is told, and the app's note when the move fires says what goes on playing (`cues::held_at`); a relative step starts from inside the whitelist's range.
> - **Not built: a cue that sets what plays.** A cue still sets the stored value. Each way to do more changes an accepted decision (A78, A80): three ways are set out in M5.md and in A106's row, with a recommendation (the cue takes the parameter from its holder; about three hours with one review).
> - Gate (`dde5a47` plus the phase): `cargo test --workspace --no-fail-fast` 1683 passed, 0 failed, 11 ignored; clippy, fmt, deny, `docs --check` clean; `check --gpu` 72/72. No review (the checks a move goes through are unchanged). Not tried with a real model.
> - For Mark: **A106** as built, and the choice for the setting half; whether a pad grid on the Stage's launcher belongs in M3; the hand checks (M5.md three, M3.md four, the first of those a 60-second show test on a quiet Mac); still open from before: A94 and A95 as built, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed.** The next phase waits for Mark's word.

> **2026-12-05:** Mark: "continue as recommended". One phase was built: **live values in the agent's lists** (M5, FR-G1, FR-G3, PRD A105, **Proposed**; it changes A101 (4)). A104 is still Proposed: Mark has not spoken on it. `docs/milestones/M5.md`, "Live values in the agent's lists: results", has what was built, the gate, the limits and the hand checks.
> - **Built:** `Workspace::live(node, param)`; `get_network`, `stage_list` and `panel_list` give a value held by a controller, the timeline, a launch or a hand as `live`, by name, beside the stored one; `playing` falls back to the live Target; in the app the Assistant's Build gets a copy of the show's live values as of the request (`live_copy`) and Explain lists them.
> - **Not changed:** setting. A tool or a cue sets the stored value and a cue plans from it; a live value over it goes on playing. `lasair serve` has no live values, so an agent over MCP sees none.
> - Gate (`af4f81d` plus the phase): `cargo test --workspace --no-fail-fast` 1681 passed, 0 failed, 11 ignored; clippy, fmt, deny, `docs --check` clean; `check --gpu` 72/72. No review (read-only fields in three lists). Not tried with a real model.
> - For Mark: **A105** and **A104** as built (both Proposed); whether a cue should plan from, and set, what plays; whether a pad grid on the Stage's launcher belongs in M3; the hand checks (M5.md two, M3.md four, the first of those a 60-second show test on a quiet Mac); still open from before: A94 and A95 as built, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed.** The next phase waits for Mark's word.

> **2026-12-02:** Mark: "A103 accepted, go on with the next phase as recommended". A103 is Accepted in the PRD. One phase was built: **a MIDI step in the show test** (M3 AC1, FR-S5, PRD A104, **Proposed**). `docs/milestones/M3.md`, "A MIDI step in the show test (AC1, FR-S5): results", has what was built, the gate, the runs in the app, the review, the limits and the hand checks.
> - **Built:** `midi` steps in `show-test.toml` (a control change, at once or as a ramp; a note) and `midi_port`; `lsr_io::midi::MidiOut::virtual_port` (a MIDI source of the test's own; CoreMIDI, ALSA; Windows reports that it has none); the performer looks a step up against the project's mappings by the hub's rule, asks the show to rescan, waits until the show has had the port open for 250 ms, and fails a run whose control moved nothing; the reference set has a fader (CC 7) and a pad (note 36, channel 10).
> - **Not built, against the plan:** a MIDI In node as a listener (nothing tells from outside whether it heard). The gap "a real controller's channel on a Target, by test" stays.
> - **Found:** a pad can launch only through a mapping on a layer's Target (Quantise holds; launch modes, columns and Stop are out of a controller's reach). A mapping with no device hears every MIDI port.
> - Gate before the review fixes (`0d53055` plus the phase): `cargo test --workspace --no-fail-fast` 1679 passed, 0 failed, 11 ignored; clippy, fmt, deny, `docs --check` clean; `check --gpu` 72/72. After them: `cargo test -p lsr-io -p lsr-format -p lsr-app` 469 passed; clippy and fmt clean. One review (0 blockers, 1 high, 6 medium, 4 low), fixed in one pass.
> - **In the app: five 60-second runs, all failed on dropped frames (one gap each, in the wait for the display), the run without MIDI steps too.** The Mac was in use (a browser at 70 % of a core, load 4 to 9). Everything else in the reports passed. No verdict on frames with the new script; the 60-minute pass of 2026-11-28 was on the script before.
> - For Mark: **A104** as built (Proposed; alternatives in its row); whether a pad grid on the Stage's own launcher belongs in M3; four hand checks in M3.md (the first: a 60-second run on a quiet Mac); still open from before: the hand checks of the earlier phases, A94 and A95 as built, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed.** The next phase waits for Mark's word.

> **2026-12-01:** Mark: "A100, A101, A102 accepted, go on with the next phase as recommended". The three rows are Accepted in the PRD. One phase was built: **a take reads every deck, and a layer that follows a channel** (FR-T, PRD A103, **Proposed**). `docs/milestones/M3.md`, "A take reads every deck, and a layer that follows a channel (FR-T): results", has what was built, the gate, the review, the limits and the hand checks.
> - **Built:** Record Stage reads the layers and faders of every deck of the project's own network (`Stage::own_decks`), a group's once; a Target that follows a channel or an expression is recorded as the slot the layer played (`lsr_stage::played`), read after the frame's cook; a layer of a deck the Stage does not show gets a track only if it changed in the take (`record::write_except`, `Take::steady`); the take's buffers are sized for the layers read (`Recorder::arm_for`).
> - **Changed after the review:** as first built every layer of every deck got a track, which would have taken other decks' layers from their cues (tracks win over cues).
> - Gate before the review fixes (the tree of `8ef648e` plus the phase): `cargo test --workspace --no-fail-fast` 1676 passed, 0 failed, 11 ignored; clippy, fmt, deny, `docs --check` clean; `check --gpu` 72/72. After them: `cargo test -p lsr-timeline -p lsr-stage -p lsr-app` 365 passed; clippy and fmt clean. The whole suite was not run again after the fixes. One review (0 blockers, 0 high, 2 medium, 3 low), fixed in one pass.
> - For Mark: **A103** as built (Proposed; alternatives in its row), and within it whether the Stage's own deck should follow the same rule (a layer nobody changed gets no track: a change to A98); three hand checks in M3.md; still open from before: the hand checks of the earlier phases, A94 and A95 as built, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed.** The next phase waits for Mark's word.

> **2026-11-29, the night's run:** Mark, going to sleep: "can you do as much work as you can tonight". His answers: after recording faders, **my pick of what M3 to M6 still lack and can be built on the Mac, one phase after another**; **A96 to A99 accepted**; a new decision is built as recommended and marked **Proposed**; **nothing is pushed**. Each phase has its plan, gate, one review where the change is risky, and its record.
> - **Phase 1, recording faders and levels (FR-T, PRD A100, Proposed).** A take also records the crossfader, the master, the groups' and the layers' levels, each from the moment a hand moves it to the end of the pass, as a few linear keys that leave the rest of the track as it was (`lsr_timeline::moves`, `Player::hold`/`release`/`applied`, `show.rs` `touch_faders`/`record_faders`). A level for each layer in the Stage tab. Commits `f5a8ce2`, fixes `8dfcf89`. Gate with the fixes: 1663 passed, 0 failed; clippy, fmt, deny, `docs --check` clean; 72/72 examples. One review (0 blockers, 4 high, 3 medium, 1 low), fixed in one pass. Record: `docs/milestones/M3.md`, "Recording faders and levels (FR-T): results". No take with a fader was made by hand.
> - **Phase 2, the agent plays the Stage and the Panel (FR-G1, FR-P6, PRD A101, Proposed).** `stage_column`, `stage_stop`, `stage_level`, `panel_list`, `panel_set`. Commit `9199e74`. Gate: 1665 passed, 0 failed; the rest clean; tried over REST against `lasair serve`. One review (1 blocker, 2 high, 4 medium, 2 low), fixed in one pass. **The blocker was older than the phase:** a tool of the `stage` scope set a constant over a binding, also under Show Lock (`stage_crossfader` and `stage_launch` since October); all of them now refuse a driven parameter. Record: `docs/milestones/M5.md`, "The agent plays the Stage and the Panel".
> - **Phase 3, perform mode's keys under test (FR-P6).** `panel::perform_keys` and three tests drawn in a headless egui context: Esc in a Field, a kiosk, the shortcut, the XY Pad's arrow keys. No change to what the keys do. Commit `c546dae`. `cargo test -p lsr-app` 284 passed; the whole suite ran with phase 4's gate. No review. Record: M3.md, "The keys of perform mode, under test".
> - **Phase 4, the Stage tab's strips (FR-S1, FR-S3).** A blend menu for each layer and group, a crossfader side for each layer of the deck and each group; a fader that follows a channel is shown and no longer overwritten by a drag. Commit `daac77c`. Gate: 1670 passed, 0 failed; the rest clean; a smoke screenshot. No review (a view over existing parameters). Record: M3.md, "The Stage tab's strips".
> - **Phase 5, a prompt by wire (FR-A, FR-P6, PRD A102, Proposed).** An image operator's cook reads DAT inputs (`CookCtx::dat_inputs`); `ai.diffusion` and `ai.video_model` have a `prompt` input whose text is Prompt 1, so a Panel's Field is a prompt typed in perform mode. `examples/ai-live.lasair` has one. Commit `de1c7d8`. Gate: 1672 passed, 0 failed; the rest clean. One review (0 blockers, 0 high, 2 medium, 2 low), fixed in one pass. Not tried with a real model. Record: `docs/milestones/M4.md`, "A prompt by wire".
> - **The run ended here** with a report to Mark. Not built, from the list of gaps: recording a layer whose Target is driven and decks the Stage does not show; a MIDI step in the scripted show test; a Panel's twelve-input cap; live values in the agent's lists.
> - For Mark: **A100**, **A101** and **A102** as built (all Proposed, alternatives in the PRD rows); the hand checks in the records; still open from before: the hand checks of the earlier phases, A94 and A95 as built, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed.**

> **2026-11-29, night:** Mark asked for the next phase "as recommended": **perform mode and the Panel** (FR-P6, PRD A99). `docs/milestones/M3.md`, "Perform mode and the Panel (FR-P6): results", has what was built, the gate, the review, the limits and the hand checks.
> - **Built:** `cmp.panel` and five widgets (`cmp.button`, `cmp.slider`, `cmp.xy`, `cmp.field`, `cmp.list`) in `lsr-ops-cmp`: a widget is a channel operator whose `value` goes out as a channel, a Panel draws what is wired into it. Moving a widget is a live value set in the show (`panel_run.rs`, `Command::Panel`), stored by Save, taken back by a real edit. `PanelView` (`crates/lsr-app/src/panel.rs`) draws a Panel in the Viewer and in perform mode: View > Perform Mode, Cmd+Shift+P, `--perform`, `lasair run --perform`; full screen, the Panel alone, Esc comes back except with `--kiosk`. `examples/perform-panel.lasair`, `docs/perform.md`.
> - **Changed alongside:** an edit undone after a save now shows over a Stage launch (`stage::moved_step`); it did not before.
> - **Not built:** styling and free placement, a Panel on a second screen, widgets of a Pack drawn from outside, agent tools for widgets.
> - Commits `4327b2c`, review fixes `8d9f648`, then the records. Gate with the review fixes (the tree of `8d9f648`): `cargo test --workspace --no-fail-fast` 1646 passed, 0 failed; clippy, fmt, deny, `docs --check` clean; `check --gpu` 72/72. One review (1 blocker, 2 high, 7 medium, 5 low), fixed in one pass. Not covered by a test: the app's part of perform mode (full screen, Esc, the shortcut, `--kiosk`) and the XY Pad's arrow keys.
> - For Mark: A99 as built (widgets as operators wired into a Panel; a move is a live value; the editor's keys are off in perform mode; perform mode takes the editor's window); five hand checks in M3.md; still open from before: A98 as built, A97 as built, **A96 still Proposed**, the hand checks of the three phases before, A94 and A95 as built, the hand checks of 27 and 28 November, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed**, as before. The next phase waits for Mark's word.

> **2026-11-29, evening:** Mark asked for the next phase "as recommended": **recording the Stage to the Timeline** (FR-T, PRD A98). `docs/milestones/M3.md`, "Recording the Stage to the Timeline (FR-T): results", has what was built, the gate, the review, the limits and the hand checks.
> - **Built:** Record Stage (a disc in the Timeline tab's transport and in the Stage tab) keeps what each layer of the Stage's deck plays while the playhead moves; the take is written as step keys on the layers' `target`, one undo step, and the timeline plays the set in the app and in `lasair render`. `lsr_timeline::record` (`Recorder`, `write`), `TransportCommand::RecordStage`, `Event::Take`. New, Open and Quit end a running take first. `examples/movie-deck.lasair` has a recorded set.
> - **Not recorded:** the crossfader, the levels and other parameters (a phase of its own); decks other than the one the Stage shows.
> - Commits `61dddc3`, review fixes `b7e4906`, then the records. Gate on `61dddc3`: `cargo test --workspace --no-fail-fast` 1621 passed, 0 failed; clippy, fmt, deny, `docs --check` clean; `check --gpu` 71/71. One review (1 blocker, 1 high, 5 medium, 4 low), fixed in one pass; after it lsr-app 270 and lsr-timeline 39 pass. The whole suite was not run again after the fixes.
> - For Mark: A98 as built, above all what a track does after a take's stretch (it goes back to what it played before the take); four hand checks in M3.md; still open from before: A97 as built, **A96 still Proposed**, the hand checks of the two phases before, A94 and A95 as built, the hand checks of 27 and 28 November, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed**, as before. The next phase waits for Mark's word.

> **2026-11-29, later:** Mark answered the legato question "as recommended": the Movie In way. One phase was built: **legato and a movie's launch** (FR-S1, PRD A97). `docs/milestones/M3.md`, "Legato and a movie's launch (FR-S1): results", has what was built, the gate, the review, the limits and the hand checks.
> - **Built:** Movie In has On Launch (`restart` default, `continue`, `run_on`) and restarts by itself after being hidden; the show's `lsr_stage::handover::Handover` tells a clip's movies of the launch through one live value (`launched`), so a queued movie waits at Cue and starts on its beat; a Layer's Legato toggle (a checkbox in the Stage tab) hands the layer's origin in time to a clip launched over another. The layer's status line names the clip fading out. `examples/movie-deck.lasair`.
> - **Existing projects change:** a movie clip that ran on while hidden now restarts on launch (`run_on` is the old behaviour).
> - Commits `1cc59e8`, review fixes `96d4b9c`, then the records. Gate on `1cc59e8`: `cargo test --workspace --no-fail-fast` 1611 passed, 0 failed; clippy, fmt, deny, `docs --check` clean; `check --gpu` 71/71. One review (1 blocker, 1 high, 3 medium, 1 low), fixed in one pass; after it the touched crates pass (lsr-app 266, lsr-stage 25, lsr-ops-img 123, lsr-timeline 31, lsr-cli 148). The whole suite was not run again after the fixes.
> - For Mark: A97 as built (the default `restart`, Launched At showing in Parameters); **A96 is still Proposed** (not answered); four hand checks in M3.md; still open from before: the hand checks of the phase before, A94 and A95 as built, the hand checks of 27 and 28 November, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed**, as before. The next phase waits for Mark's word.

> **2026-11-29:** Mark asked for the next open M3 criterion "as recommended". One phase was built: **the Stage's clips and groups** (FR-S1 to FR-S3, PRD A96, **Proposed**). `docs/milestones/M3.md`, "The Stage's clips and groups (FR-S1 to FR-S3): results", has what was built, the gate, the review, the limits, the legato decision and the hand checks.
> - **Built:** a picture of every clip in the Stage's grid, drawn on the show's thread and only while the Stage tab is on screen (`crates/lsr-app/src/clip_pictures.rs`); a clip's own transition, written after the mode in its slot's line (`3,trigger/fade/0.5,0,Clouds`; one reader, `lsr_stage::slot_line`); layer groups: a Mixer wired into a deck's layer input is a group, shown as a heading row with Stop, level and Add layer. `examples/stage-deck.lasair` has a group and two such clips.
> - **Legato is not built: it needs Mark's decision** between two ways (M3.md, "For Mark: legato"). Recommended: Movie In gets an "On Launch" setting and the Stage hands the outgoing movie's position to the incoming one.
> - **Found:** a movie clip does not pause while hidden, as the help said: Movie In runs on by the time it was hidden. The texts are corrected; the behaviour belongs to the legato decision.
> - **Not measured:** the cost of the clip pictures in a show test with the Stage tab in front (hand check 4).
> - Commits `c24da72`, `0114938`, `474ed42`, `b6b6b48`, review fixes `40f7076`, then the records. Gate on `474ed42`: `cargo test --workspace --no-fail-fast` 1595 passed, 2 failed (two tests that had the example's old size written in them, corrected in `b6b6b48`); clippy, fmt, deny clean; `check --gpu` 70/70. One review (1 blocker, 0 high, 6 medium, 4 low), fixed in one pass; after it the touched crates pass (lsr-app 263, lsr-stage 18, lsr-ops-img stage 16, lsr-timeline 31). The whole suite was not run again after the fixes.
> - For Mark: A96; legato, way 1 or 2; four hand checks in M3.md; still open from before: A94 and A95 as built, the hand checks of 27 and 28 November, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed**, as before. The next phase waits for Mark's word.

> **2026-11-28, night:** Mark, after the hand-over phase: "go, do what you need to to get this working perfectly, if we can't get this improved to a high level at a minimum, i'd prefer to drop it". One phase was built: **the turn on the device** (PRD A95). `docs/milestones/M3.md`, "The turn on the device (AC1): results", has what was built, the measurements, the review, the limits and the hand checks.
> - **The stalls are cured on the Mac, and the 60-minute run passed: no dropped frame in 430,793** (`docs/milestones/m3/show-test-2026-11-28-m5-pro-turn.md`). Beside 18 CPU-bound processes the build before dropped 87 frames in three minutes; this one none.
> - **Built:** the editor's thread and the show's take turns on the GPU device (`lsr_gpu::gate`, with 4 and 5 ms of patience); the show waits for its display outside wgpu (`lsr_interop::display`, macOS); other threads wake the editor through the event loop (`wake.rs`), never through `egui::Context::request_repaint`; the show's thread has the main thread's priority; `turn_ms` in the show test.
> - **Rule for new code:** a thread other than the main one must not call egui's context (use `crate::wake::editor`), and work on the GPU device from the editor's thread belongs inside the gate's sections. Both stall 10 ms at a time on a busy Mac otherwise.
> - **The display answering late had a cause outside the app:** an Unreal Engine job on this Mac that takes the GPU every few minutes. A show test run while it runs fails, whatever the build. `pgrep -x UnrealEditor-Cmd` tells.
> - AC1 is still open: it names the RTX 4070, and on Windows the display wait outside wgpu and the thread priority have no version yet (for the port).
> - Commits `fae8f15`, `ab87702` and the records. Gate on `fae8f15`: `cargo test --workspace --no-fail-fast` 1586 passed, 0 failed; clippy, fmt, deny, `docs --check` clean. One review (0 blockers, 0 high, 2 medium, 7 low), fixed in one pass.
> - For Mark: A94 and A95 (the design as built); five hand checks in M3.md; still open from before: the hand checks of 27 and 28 November, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed**, as before. The next phase waits for Mark's word.

> **2026-11-28, evening:** Mark accepted PRD A93 and asked for the next phase as recommended. One phase was built: **the hand-over to the output windows** (M3 AC1). `docs/milestones/M3.md`, "The hand-over to the output windows (AC1): results", has the runs, the causes, the proposed cure, the review, the limits and the hand checks.
> - **The dropped frames are measured, not cured, and AC1 is still not met.** Cause 1: the show and the editor present at the same refresh and wait for each other at wgpu's device-wide lock, which gives the CPU away while it waits; on a busy computer that costs 10 ms a time. Cause 2: the display sometimes gives a picture back one or more refreshes late.
> - **Built and kept:** `lsr_gpu::gate` (PRD A94, **Proposed**): a surface configure and the other thread's submits take turns. Failed configures: three runs of five before, none after. The show test times the parts of every frame (`frames.csv`, the report's table of dropped frames).
> - **Tried and not kept:** a user-interactive priority for the show's thread, and waking the editor at every second show frame. Neither changed the numbers under load.
> - **Both 60-minute runs were spoiled:** the first by Claude saving Rust files during it (the editor's code checker rebuilds), the second by other work on the Mac (1,397 dropped). The last clean figure is 52 quiet minutes with 2 dropped. **Do not edit `.rs` files or build during a show test.**
> - Commits `ecf8296`, `886e867`, `3a50ee4` and the records. Gate on `886e867`: `cargo test --workspace --no-fail-fast` 1579 passed, 0 failed; clippy, fmt, `docs --check` clean. One review (0 blockers, 1 high, 2 medium, 4 low), fixed in one pass.
> - For Mark: A94; whether to build the proposed cure (the two threads take turns on the device by our own lock); a clean hour needs the Mac to itself; the three hand checks in M3.md; still open from before: the hand checks of 27 and 28 November, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed**, as before. The next phase waits for Mark's word.

> **2026-11-28, later:** Mark accepted PRD A92 and asked for the next phase as recommended. One phase was built: **the scripted set and its runner** (M3 AC1). `docs/milestones/M3.md`, "The scripted set and its runner (AC1): results", has the results, the review, the limits and the hand checks; `docs/show-test.md` is the reference.
> - `lasair show-test <project>` plays a script (`show-test.toml`) in the app, on the app's own show with its output windows, and counts dropped frames. `examples/test-set.lasair` is the reference set (8 layers, 64 clips, two mapped outputs, Art-Net, OSC, a timeline).
> - **The 60-minute run on the M5 Pro failed: 5 frames dropped in 430,766.** Each was a frame of 25 to 29 ms with a cook of 1 to 2 ms: the time went in the hand-over to the output windows, not in the engine. Cause not established. AC1 itself names the RTX 4070 and waits for the Windows port.
> - A wgpu defect was found: a surface configure that fails (two threads on one device) loses `map_async` callbacks. Worked around for the Pixel Map, Analyze and the points read-back (`ca10ee0`); open for recording, the mesh read-back and three more, and the configure still fails and is retried. Three cures are set out in M3.md, for Mark.
> - Design: PRD A93 (accepted by Mark the same day, after the phase). A92 is recorded as accepted.
> - Commits `303728a`, `ca10ee0`, `4af54ee`, `2498b71`, review fixes `11b73b4`. Gate on `2498b71`: `cargo test --workspace --no-fail-fast` 1571 passed, 0 failed; clippy, fmt, `docs --check`, `cargo deny` clean; `check --gpu` 70/70. One review (1 blocker, 1 high, 6 medium, 7 low), fixed in one pass; after it the three touched crates: 478 passed.
> - For Mark: A93; the cure for the configure defect; the four hand checks in M3.md; still open from before: the hand checks of 27 and 28 November, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed**, as before. The next phase waits for Mark's word.

> **2026-11-28:** Mark accepted PRD A91 and asked for the next phase as recommended. One phase was built: **Packs driven by controls** (M2). `docs/milestones/M2.md`, "Packs driven by controls", has the plan, the results, the limits and the hand checks.
> - A MIDI or OSC mapping, a timeline track and a cue action on a Pack's promoted parameter now drive it, in the app and (tracks, cues) in `lasair render`. The files name the instance; what cooks gets a translated copy (`lsr_format::cooked`).
> - A bug was found and fixed: with a Pack between a Stage layer and its Mixer the tab showed the layer and a press did nothing.
> - Design (PRD A92, **Proposed**, for Mark), including a change to how a deck finds its layers.
> - Commits `04fda71`, `64195a6`, `acbad1d`, then the review fixes. Gate on `acbad1d`: `cargo test --workspace --no-fail-fast` 1549 passed, 0 failed; clippy, fmt, `docs --check`, `cargo deny` clean; `check --gpu` 69/69; release smoke ok. One review (no blocker, no high, 3 medium, 7 low), fixed in one pass; after the fixes the seven crates touched or depending on the change: 681 passed. The full suite was not run again after the fixes.
> - For Mark: the three hand checks in M2.md; A92; still open from before: the hand checks of 27 November, R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed**, as before. The next phase waits for Mark's word.

> **2026-11-27, night:** Mark set the Boolean limit (PRD A90, `de72dc2`) and asked for milestone work. One phase was built: **Packs in the app** (M2, FR-P4, FR-P7). `docs/milestones/M2.md`, "Packs in the app", has the plan, the results, the limits and the hand checks.
> - A Pack instance is one node in the app. Projects with Packs open, edit, save and autosave. New: the Palette tab, Edit > Make Pack from Selection, going inside a Pack (double-click or Enter; Unlock; U or Leave), the "update" mark and Update with its report.
> - Design (PRD A91, **Proposed**, for Mark): the document keeps the network as written and the Packs; the show cooks a flattened copy and gets the edits between two flat networks. The engine is not changed.
> - Commits `de4edab`, `a37a9e4`, `ebb24a0`, `f775d0d`, `180e85c`, review fixes `b4d9f02`. Gate on `180e85c`: `cargo test --workspace --no-fail-fast` 1539 passed, 0 failed; clippy, fmt, `docs --check`, `cargo deny` clean; `check --gpu` 69/69; release smoke ok. One review (1 blocker, 3 high, 6 medium, 2 low), fixed in one pass; after the fixes the four crates touched: 523 passed, clippy and fmt clean. The full suite was not run again after the fixes.
> - For Mark: the hand checks in M2.md; A91; where the Pack library lives in an installed build (now `Contents/Resources/packs`, and `packs` in the settings folder for your own); still open from before: R14, multi-file save, B1, and whether to push.
> - **Nothing is pushed**, as before. The next phase waits for Mark's word.

> **2026-11-27, evening:** Mark accepted the holding rule (A88 point 6) and asked for the audit's remaining findings. `docs/audit-2026-11-14.md`, section "27 November, evening".
> - The code merged from main on 26 November was scanned (assistant providers; Boolean, PolyReduce, Fracture). Fixed: a panic cutting a long tool answer inside a character, a key following a redirect, Fracture's unbounded seed search and uncancellable Booleans, missing finite-position checks.
> - Also closed: the mapping runtime's per-frame allocation (rule 2), D9 (conflict marker inside a text), the conflicted-merge exit code; the kernel write gap is narrowed; R13 checked with AVFoundation.
> - One review, no blocker, its three findings fixed. Gate on `f8f763e`: `cargo test --workspace --no-fail-fast` 1525 passed, 0 failed; clippy, fmt, `docs --check`, `cargo deny` clean; `check --gpu` 69/69; FFmpeg tests 226 passed; release smoke ok. Review fixes after it (`4484a59`): the two crates' tests, 163 passed.
> - For Mark: a size limit for the Boolean (or none), R14, multi-file save, B1, and whether to push. See "Open after this phase".
> - **Nothing is pushed**, as before.

> **2026-11-27:** Mark accepted PRD A88 and set the order of work: the application is finished on macOS first and ported to Windows afterwards (PRD A89; Windows checks hold nothing until the port).
> - R7 is done for every operator that compiles (points, meshes, operators that read into channels, the 3D render and its splats): `docs/audit-2026-11-14.md`, section "27 November". Commits `cdebcf7` (code) and `3669de8` (PRD). One review; its blocker is fixed and is a test.
> - Gate on `cdebcf7`: `cargo test --workspace --no-fail-fast` 1517 passed, 0 failed; clippy, fmt, `docs --check` clean; `check --gpu` 69/69; FFmpeg tests 225 passed; release smoke runs ok.
> - For Mark: the holding rule in A88 point 6, and "Hand checks for Mark, on the Mac" at the end of the audit document. Open: R14, and the audit's other open findings.
> - **Nothing is pushed**, as before.

> **2026-11-26:** the audit of 14 November and its fixes. Everything is in [`docs/audit-2026-11-14.md`](audit-2026-11-14.md): the findings, what each phase changed, the gates, what is open.
> - Phases A, B, D, E, F and C are built on this branch, with main merged in. Phase C (PRD A78) moved the cook and the output windows to a show thread, so nothing the editor does holds an output. Built and gated on macOS only.
> - Night of 26 November: R7 for image operators (PRD A88, **Proposed**, for Mark), R10 to R13 and R16 fixed, R9 found already fixed, R14 measured and left open. One review, findings fixed. Gate on `01c43db`: `cargo test --workspace --no-fail-fast` 1509 passed, 0 failed; clippy, fmt, `docs --check` clean; `check --gpu` 69/69; FFmpeg tests 225 passed; release smoke runs ok.
> - **Start with "Hand checks for Mark" at the end of the audit document.** The first is the whole of Phase C on Windows, where nothing has been run.
> - **Nothing is pushed**, on purpose: the audit document lists open security findings and the repository is public. A push or a pull request is Mark's decision.

> **2026-10-31:** M5 finished and M6 built on the M5 Pro Mac, overnight.
> - **M5:** AC1 eval met: 19/20, 18/20, 19/20 over three runs, strict criteria, qwen2.5-coder 7B (plan-then-build with Ollama structured output); cloud-model row: Haiku, Sonnet and Opus 5.5 each 20/20 on three runs (2026-11-01). In-app Assistant panel, in-show cues (A62), `create_pack`, Speech to Text and LLM Chat. See `docs/milestones/M5.md`.
> - **M6:** registry at 211 operators (MSH modelling and construction, VAT In, PNT capture/attributes/neighbours, Sensor In, point caches, Splat In + Splat MAT with GPU sort, DAT routing and 13 DAT ops, To Channels / Pixel Out / Resample); `lasair soak` (60-min PT-10 pass here); accessibility pass; installer scripts (DMG built unsigned; MSI never built); user manual. See `docs/milestones/M6.md`.
> - Later the same night: vector and colour parameters can be animated (A66); this lifted AC1 to 95/90/95% over three runs. Python-tier expressions and Script code now run only from a content allow-list (A67), which closes the "opening an untrusted project runs its Python" gap. It passed three security review rounds.
> - Proposed decisions for Mark: A62 (cues), A63 (point caches, Sensor In), A64 (DAT values, Script gating), A65 (GEO→SIG readback), A66 (animated vectors), A67 (network Python trust), and the eval-criteria changes in the M5 log.
> - Gate at `11fdb55`: `cargo test --workspace --no-fail-fast` 1085 passed, 0 failed; clippy, fmt, `docs --check`, `cargo deny` clean; `check --gpu` 69/69 examples.
> - This Mac after a restart: Homebrew's rustup puts no `cargo` on PATH; use `export PATH="$HOME/.rustup/toolchains/1.97.0-aarch64-apple-darwin/bin:$PATH"` and `PYO3_PYTHON=$(brew --prefix python@3.13)/bin/python3.13`, or the binary links the system Python 3.9 and fails to start.

> **2026-10-30:** a day on an Apple M5 Pro Mac (macOS 26.6, Metal). Mark ratified A9, A12, A24, A25 and the M2 proposals (A26–A52); A53–A56 were decided while building and are marked for review in `PRD.md` §0.
> - **M1:** Syphon Share In/Out works on macOS (official framework, A55); VideoToolbox decode checked on real Apple hardware. Open: the hand checks in `docs/milestones/M1.md` (AC1 in the app on Windows and Mac, PT-1 on the RTX 4070, Spout/Syphon with real apps).
> - **M2:** the Kernel DSL runs in the engine (`pnt.kernel`, project `kernels/*.atk` operators with `ch()` controls, `img.kernel`); AC2 (ten-line kernel = node chain) and AC3 (hot reload keeps state) have tests. Solver sub-steps, For-Each blocks and deformer fusion (5.7–6.7× on 30 transforms) are built. All 43+ examples render byte-identically on Metal; Boolean → UV → glTF opens in Blender. Open: PT-2/PT-12 on the RTX 4070. See `docs/milestones/M2.md` (pre-work log).
> - **M3:** every FR-S and FR-T requirement has a first implementation; see the "At a glance" table in `docs/milestones/M3.md`. PT-8 met here. Open: AC1 (scripted 60-minute set on the RTX 4070, runner not built), AC2 (show export Windows → Mac by hand), PT-7 numbers, the macOS multi-window repaint stall.
> - Gate at `6405b5a`: `cargo test --workspace` 723 passed, 0 failed (twice), clippy, fmt, `docs --check`, `check --gpu examples/*.lasair`, `cargo deny check`, app smoke runs. Two fresh-context reviews ran (kernel/live values; merged M3); their findings are fixed with regression tests.
> - Local set-up on a Mac: `brew install rustup python@3.13 pkgconf ffmpeg`; export `PYO3_PYTHON=$(brew --prefix python@3.13)/bin/python3.13`; Xcode with its Metal toolchain (Syphon builds from source).

> **2026-10-19:** the M2 foundations (geometry, PNT/MSH/MAT operators, 3D render, Packs, Python operators, NCA and compute, a Kernel DSL compiler, offline render) were built overnight and are on this branch, CI green. Start with [`docs/milestones/m2/REVIEW.md`](milestones/m2/REVIEW.md): what exists, what to try, the decisions needed and the caveats. M1 is still open on hardware checks (see `docs/milestones/M1.md`, "Hand checks for Mark"). The rest of this file describes the state on 2026-10-16.

Written 2026-10-16 when work moved from a cloud session to local VS Code + Claude Code.
Branch: `claude/compassionate-franklin-c9opw6` (no pull request opened yet).

## Where things stand

Read `docs/milestones/M1.md` first: the "At a glance" table, the decisions of 2026-10-16
(A11, A21–A23 in `PRD.md` §0), and the dated log at the bottom (newest first) with the
evidence for each change.

Done on this branch:

- **Project folders (A11, FR-F1)**: `crates/lsr-format` (TOML, canonical form, round-trip and
  diff tests); File → New/Open/Save/Save As in the app (`crates/lsr-app/src/project.rs`);
  `lasair check [--gpu]` and `lasair fmt` (`crates/lsr-cli/src/project.rs`).
- **Ten example projects** in `examples/` covering every IMG and SIG operator (a test enforces
  it). CI checks them on all OSes and cooks them on Windows and macOS.
- **AC1** test now loads the real example project; **AC2** met (327 shaders, A21);
  **AC4** met (one-line diffs).
- **Expressions (A22)**: native subset in `crates/lsr-core/src/expr.rs`, engine side in
  `crates/lsr-gpu/src/expr.rs`, Python worker in `crates/lsr-py/src/expr.rs`, `=` button in
  `crates/lsr-app/src/params.rs`. Reference: `docs/expressions.md`.
- **Offline render (M2 pre-work, FR-H1 first slice)**: `lasair render` writes a deterministic
  PNG sequence (`crates/lsr-cli/src/render.rs`). Reference: `docs/render.md`; evidence in the
  pre-work log of `docs/milestones/M2.md`.

## FFmpeg video (A23): done except packaging

- `crates/lsr-io/src/video/ffmpeg_shim.c` (C shim over FFmpeg: open, frame times, frame by
  index with keyframe seeking, RGBA via swscale, hardware decode with software fallback),
  `crates/lsr-io/build.rs` (pkg-config, or `FFMPEG_DIR` with `include/` and `lib/`),
  `crates/lsr-io/src/video/ffmpeg.rs` (Rust FFI) and `run_other` in `video/mod.rs`. Feature
  chain: `lsr-app`/`lsr-cli` `ffmpeg` → `lsr-ops-img/ffmpeg` → `lsr-io/ffmpeg`. Off by default.
- CI job `FFmpeg` builds, lints and tests it on Windows (BtbN LGPL shared 9.0), macOS
  (Homebrew) and Linux (apt). Hardware decode was checked on 2026-10-16: `d3d11va` on the
  RTX 5070 Ti PC, `videotoolbox` on the macOS runner, and on 2026-10-30 `videotoolbox` for
  H.264, VP9 and ProRes on a real Mac (Apple M5 Pro; see the M1 log).
- **Left: packaging (M6)**: ship FFmpeg's LGPL DLLs/dylibs beside the app, replaceable (A23).

To run it locally on Windows: download BtbN's `ffmpeg-n9.0-latest-win64-lgpl-shared-9.0.zip`
(into the ignored `.scratch/`), then set `FFMPEG_DIR` to the unpacked folder, add its `bin\` to
`PATH`, and run `cargo test -p lsr-io --features ffmpeg --test ffmpeg -- --nocapture`.

## Other open M1 items

- **AC1 by hand**: build the audio-reactive feedback patch in the app on a Windows and a Mac
  machine, save, reload, compare (record in M1.md).
- **AC3 / PT-1**: `cargo run -p lsr-cli --release -- bench` on the RTX 4070 PC.
- **Share In/Out**: Spout is done on Windows (operators, example, verified against the official SDK; Windows runs on DX12, A24). Still open: Syphon on a Mac, and trying real apps (Resolume, TouchDesigner, OBS). Known: four or more WARP devices in parallel crash in WARP while D3D11 devices are created, so the Spout GPU tests run one at a time.
- Check CI for the newest push; the test fixes of 2026-10-16 are described in `M1.md`.
- **Mostly fixed 2026-10-17/18**: parallel GPU tests used to hang on NVIDIA/Windows when Vulkan and
  GL were both enabled; tests now use `lsr_gpu::primary_instance()` (DX12 on Windows, A24), and
  `.cargo/config.toml` caps test threads at 4 because 16 threads still stalled about 1 run in 20.
  Cause unknown. Unfixed:
  `midi::opening_without_devices_...` missed its deadline twice after long idle periods (not
  reproducible; see the M1 log). Re-run it before suspecting a real regression.

## Local set-up

- Rust 1.97 (`rust-toolchain` is pinned in CI), Python **3.13** on `PATH` (the app, CLI and
  `lsr-py` embed it through PyO3), and for the AI Host `uv`.
- Linux only: `libasound2-dev libudev-dev`.
- FFmpeg development files only for `--features lsr-io/ffmpeg`.

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
cargo deny check
cargo run -p lsr-cli -- docs --check
cargo run -p lsr-cli -- check --gpu examples/*.lasair
cargo run -p lsr-app -- examples/audio-reactive-feedback.lasair
cargo test -p lsr-io --features ffmpeg --test ffmpeg -- --nocapture
```

Follow `CLAUDE.md` (binding rules) and keep logging changes with evidence in `M1.md`.
