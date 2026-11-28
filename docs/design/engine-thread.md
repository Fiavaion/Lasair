# The engine on its own thread (PRD A78)

**Status:** approved by Mark on 2026-11-26 with the four recommended options under
"Decisions"; the build is in progress. Written for audit Phase C
(`docs/audit-2026-11-14.md`, findings R3, R4, R7).
**Covers:** what runs where, what crosses between the two threads, how undo, the agent's
staged edits and the viewer keep working, the order to build it in, and four decisions that
are Mark's.

## What happens today

- The whole show runs inside the editor window's frame. `LasairApp::ui`
  (`crates/lsr-app/src/app.rs`) draws every panel, then calls `cook_and_present`, which ticks
  the timeline, the Stage and the mappings, cooks the engine, and copies results into the
  viewer and the output windows.
- Output windows are egui viewports (`crates/lsr-app/src/outputs.rs`, `show_viewport_deferred`).
  They paint in their own pass, but on the same thread and event loop as the editor.
- The clock is sampled once per editor frame (`p.time = self.start.elapsed()`).
- Open and Save run on that thread, and so does recording (`record.frame`).
- The engine shares eframe's GPU device, so the viewer shows engine textures without a copy
  through the CPU.

What this costs a show:

| What the editor is doing | What stops |
|---|---|
| A save, an open, a file dialog, a slow panel | Every output, the timeline, Stage returns, DMX and OSC out |
| A window drag or resize (the OS runs its own loop meanwhile) | The same |
| The editor window is minimised or fully covered | The cook slows or stops: eframe 0.37 throttles repaints of an invisible window and, when the OS withholds a redraw for 250 ms, runs only `App::logic`, which Lasair does not use (`eframe/src/native/run.rs`) |

The last row is the most likely cause of the intermittent macOS stall (R4): a fullscreen
output covering the editor is the normal show layout. This fits the code but has not been
reproduced. A two-minute check is listed under "Decisions".

## Goal

While a show runs, the cook, the clock, the sinks and the output windows keep their rate
whatever the editor's thread is doing. Rule 1 of `CLAUDE.md` then holds in the full sense.

Not goals: a faster cook, multi-threaded cooking, or a second GPU device. Headless
(`lsr-cli render`, `run`, `serve`, `bench`) stays single-threaded and unchanged.

## Design

### Two owners

| | Editor thread (main) | Show thread (new) |
|---|---|---|
| Owns | The **document**: the network, the undo history, the operator registry (all `lsr-core` types, no GPU). The timeline and mappings documents. Every panel. | The **engine** as it is today, the clock, the timeline player, the Stage's running state, mapping input, recording, the output surfaces. |
| Never waits on | The show thread | The editor thread |

The split follows a line that already exists in the code. `Engine::edit` is two steps:
`History::commit(&mut net, &registry, …)` changes the network and returns the dirty nodes,
then `Engine::after_change(dirty)` tells the cook side. The first step needs no GPU. Moving it
to the editor keeps every edit synchronous for the panels: the 58 reads of
`engine.network()`, the 16 `engine.edit` call sites, `alloc_id`, undo and redo all keep their
shape and their return values.

The show thread keeps a whole `Engine`, including its own copy of the network. The editor
sends it each committed batch of edits, in order, and the engine applies the same batch with
`lsr_core::history::transact` (no history on that side). Both sides count revisions; a
mismatch, a load, or a registry reload sends a full copy of the network instead. Keeping
`Engine` whole is what leaves headless, the benches and the offline determinism tests alone.

### What crosses

Editor to show, over a channel drained at the start of each show frame:

- committed edits (with the revision they produce), or a whole network on load and resync;
- a new registry and operator library after a hot reload (kernels, Python operators, ISF);
- what to watch: the viewed node, the Outputs tab's selection, nodes whose values a panel shows;
- commands to the players: timeline play, stop and seek; Stage launches; learn on and off;
  record start and stop;
- settings: resolution, project folder, approvals.

Show to editor, as one report per cooked frame:

- time, frame number, cook count, frame time and dropped frames (this is also the data the
  performance readout in Phase F needs);
- per node: error, status, timing;
- for watched nodes only: channels, table data, driven parameter values;
- player state: playhead, what is launched on the Stage, the last control received (for learn);
- display textures (below).

The report must not allocate once warm (rule 2). Three report buffers are allocated up front
and swapped; the show thread writes into the spare one, reusing its capacity, and the editor
takes the newest. The show calls `egui::Context::request_repaint` when a report is ready,
so the editor never has to ask for frames.

### Timeline, Stage and mappings

These are the show, so their running halves move to the show thread: `lsr_timeline::Player`
already drives the engine through `set_live` and moves as it is; the Stage's frame step and
the mappings' input-to-live-values step move with it. Their panels become views that send
commands and draw the report.

Anything that changes the saved project stays an edit on the editor thread. MIDI or OSC learn
is the one mixed case: the show reports the control it received, and the editor makes the
mapping edit (one undo step, as now).

This matches A80 (Stage launches are live state). Phase F builds A80 before this phase is
built, so it should put launches behind one small command type from the start; this phase
then moves the receiver, not the feature.

### Undo, the agent, Python

- **Undo** stays where the document is. The one undo order across nodes, timeline and
  mappings (A79) is unchanged.
- **Agent edits** (FR-G2) are staged, reviewed and accepted on the editor thread and commit
  to the document like any edit. Tools that read cook results read the report; a tool that
  needs pixels sends a request and gets the readback on a reply channel.
- **Python.** Expression and Script workers already run off the frame and stay engine-side.
  A hot reload builds the new registry on the editor thread and sends it over.
- **Textport** runs against the document for edits and the report for values.

### Textures in the editor

Today `TextureViewer::present` draws an engine texture into a display texture on the editor
thread. Across threads that would race with the texture pool: a result's texture can be
reused for another node while the editor still reads it. So the display pass moves to the
show thread, submitted with the frame that produced it. The report carries the display
texture handle and a generation number; the editor registers it with egui when the
generation changes and otherwise just draws it. Queue submissions are ordered, so the editor
always samples a complete frame.

### Output windows

Leaving the output windows as egui viewports would move the cook but not the picture: a
blocked editor thread would still freeze what the audience sees. So each output window
becomes a plain window with its own GPU surface, presented by the show thread.

- Windows must be created on the main thread. eframe 0.37 exposes its event-loop handler
  (`eframe::create_native` returns `EframeWinitApplication`, an `ApplicationHandler`), so a
  thin wrapper forwards everything to eframe and also creates and closes the output windows.
- The GPU instance has to be ours to make surfaces: `egui_wgpu::RenderState` exposes it.
- Position, size, fullscreen and display stay window calls on the main thread; resize sends
  the new size to the show thread, which reconfigures the surface.
- A side effect worth having: each surface can pick its own format, which removes the reason
  outputs are 8-bit today (`outputs.rs` header; FR-S6 asks for 10-bit and HDR where supported).

### The GPU device: the two threads take turns (PRD A94 and A95, 28 November 2026)

Both threads draw on one GPU device, and two things go wrong when both are at it in the same
moment. The show test found both.

**A configure fails.** wgpu 30 makes a surface configure wait until the device has finished
everything submitted, and fails it ("Failed to wait for GPU to come idle before reconfiguring
the Surface") if another thread submitted during that wait. It then also drops the `map_async`
callbacks it had collected, so a read-back waiting for one waits for ever. Seen as an output
window that stayed blank for seconds after it opened, and a Pixel Map whose DMX froze.

**A frame stalls.** wgpu keeps locks for the whole device: nearly every call takes one shared,
and `Queue::present` takes it alone. A thread that finds such a lock taken gives its time
slice away (`sched_yield`). On a computer with a free core that costs microseconds. When every
core is busy at that instant, macOS runs the thread again one time slice later, 10 ms, whatever
its priority. Two of those in a row are a dropped frame. egui's context lock behaves the same
way.

So the two threads take turns at a gate (`lsr_gpu::gate`), where waiting is sleeping until the
other is done:

- A thread that works on the device is in a **section**. Of the threads in sections one has
  the **turn**. The other waits for it, up to its patience, and then goes ahead beside it, as
  it would without a gate.
- A thread that waits for its display **steps aside**: it leaves its section for the wait.
- A thread that configures a surface takes the gate **alone**: it waits until no other thread
  is in a section, and no section starts until it is done.

| Who | In a section | Aside | Alone | Patience for the turn |
|---|---|---|---|---|
| The show | Every frame: the cook, and drawing and presenting the output windows | While it waits for a window's display | When it configures an output window's surface (a new window, a resize, a display with another rate). If the editor does not let go within 100 ms it tries again half a second later | 4 ms |
| The editor | From the end of the app's frame until eframe has uploaded it; and from eframe's first draw until its handler returns (it presents there) | While eframe waits for its display, between the two | From the window event eframe answers by configuring its surface (a resize, and the first other event after one) until the app's frame starts | 5 ms |

The patience keeps the two apart where it matters (PRD A78): a cook of 50 ms does not slow the
editor to the show's rate, and an editor frame that is slow to upload does not hold the show.
After its patience a thread works beside the other, and the faults above are possible again
for that frame.

eframe gives no hook between its uploads, its wait for the display and its drawing. The
editor's frame therefore starts with a paint callback that draws nothing (`Painting` in
`output_windows.rs`): eframe calls its `finish_prepare` after the uploads and its `paint` at
the start of the drawing, and those two calls leave and enter the section.

Three more things belong to the same cure:

- **The display wait outside wgpu (macOS).** wgpu's acquire waits for the display and then
  works on the device, in one call, so it can be neither wholly inside a section nor wholly
  outside. The show waits for a free drawable itself (`lsr_interop::display::wait_for_picture`
  takes the layer's next drawable and gives it back), then takes its turn and acquires, which
  no longer waits. Windows has no such wait yet: there the show stays aside for the whole
  acquire.
- **Waking the editor through the event loop** (`wake.rs`). The show, the control listeners
  and the media loader used to call `egui::Context::request_repaint`, which takes the
  context's lock against the editor's own frame, and stalled the same way (the show between
  two frames, an OSC message on its way in, and the editor itself). They now send the event
  loop a message, and the main thread asks egui.
- **The show's thread has the priority of the app's main thread** (the user-interactive class
  on macOS). This did nothing while the waits were inside the libraries' locks, and matters
  now that they are sleeps: a thread that wakes is run at once.

What it costs: the show waits for the editor's turn, about a tenth of a millisecond in most
frames (`turn_ms` in the show test's `frames.csv`). Each wait is 4 ms at most, and a frame
waits once at its start and once after each output window's display wait. When an output
window opens or is resized, the show waits for the editor to let go (100 ms at most) and then
configures; when the editor's window is resized, the show's next frame waits for that
configure. A section is a lock taken and released twice, with nothing allocated.

The editor's first section is longer than its work on the device: it starts when the app's
frame ends, and egui lays out its shapes (no work on the device) before eframe uploads them.
The show's patience covers that. While the editor's window is covered whole, eframe gets no
picture and does not draw, so the editor stays in its first section until the handler returns.

What it does not cover: a configure eframe does while it paints (a surface it finds out of
date, which Metal does not report); the few calls eframe makes between its wait for the
display and its first draw; the submit that ends an editor frame whose wait for the display
failed (a timeout, a lost surface); a thread that works on the device outside a section (the
workers that compile shaders). Those can meet the other thread as before, so the show keeps its retry
and the read-backs keep their one-second recovery (`lsr_gpu::MAP_LOST`). And nothing here
helps when another program takes the GPU itself: the display then answers late, for as long
as that lasts.

Measured on the M5 Pro with the test set, the build before the turn (`3a50ee4`) and the one
with it, run in turn. The gate alone, over five 12-second runs: failed configures in three runs
(10 in all) before it, none after, and none in any run since.

| | Before the turn | With it |
|---|---|---|
| 60 s beside 18 CPU-bound processes, three runs each: dropped frames | 15, 39, 33 | 0, 0, 0 |
| late frames | 290, 328, 292 | 0, 2, 4 |
| stalls over 5 ms in the draw and the hand-over | 242, 262, 236 | 0, 0, 0 |
| 99th percentile of the gap between frames | 18.9, 22.0, 20.5 ms | 8.6, 8.5, 8.6 ms |
| 130 s on the Mac as it was, three runs each: dropped, late | 1 and 1, 0 and 0, 0 and 2 | 0 and 0, 0 and 0, 0 and 2 |

With the turn the show waited for the editor 0.07 ms a frame on average and 1 ms at most.

### Pacing

The show thread needs its own beat. With outputs open, one of them paces the loop by vsync
and the others present without waiting. With none, a timer at the display rate. When a
frame cooks nothing and nothing is animating, the thread sleeps until a message or a worker
result wakes it, as the app idles today.

### When it goes wrong

A panic on the show thread is caught at the loop. The document is on the other thread and is
intact, so autosave still runs and the editor can offer to restart the engine.

## Alternatives not taken

- **One engine behind a lock.** The editor would hold the lock for its whole frame, so a
  stalled editor still stalls the cook.
- **Everything on the show thread, the editor as a remote client.** Every edit and every
  network read becomes asynchronous; about 200 call sites change shape, and undo needs a
  round trip. Much more work for the same result.
- **Cook in `App::logic`.** Still the same thread; it helps a covered window and nothing else.

## Build order

Two spikes first, each a day or less, because the design depends on them:

1. **Surfaces beside eframe.** A wrapper handler with one extra window presented from another
   thread at vsync while the main thread sleeps for five seconds, and during a window drag,
   on macOS and on Windows. If this fails, output windows stay in egui and the phase delivers
   less (see decision 2).
2. **`Engine: Send`.** A compile-time assertion, and a fix for whatever fails it.

### Spike results, 26 November 2026

Both ran on the Mac (Apple silicon, 120 Hz built-in display). Neither has run on Windows.

1. **Surfaces beside eframe: works.** `crates/lsr-app/examples/spike_output_surface.rs` wraps
   eframe's handler, opens one plain window, makes its surface on the main thread from
   eframe's GPU instance and device, and presents it from a second thread.
   - With the editor thread asleep for five seconds the output presented 595 frames at a
     mean of 8.40 ms (p99 9.16 ms, one frame of 35.6 ms); with the editor running, 8.30 ms.
     Two screenshots taken 1.2 s apart during the sleep show different colours in the
     output window, so the compositor shows the frames and does not just accept them.
   - **The covered-editor stall is reproduced.** With the output window placed over the
     editor (`SPIKE_COVER=1`), the editor's `ui` ran 6 times in 12 seconds while the output
     kept 8.33 ms. Lasair cooks inside `ui`, so this is the mechanism behind R4. It was
     seen in the spike, not yet in Lasair itself.
   - A new window reports `Occluded` for its first few frames. The show thread must treat
     that as "no picture wanted" and keep its beat by timer, not reconfigure.
   - `Surface::configure` waits for the shared device to go idle and can time out
     ("Failed to wait for GPU to come idle") when called repeatedly while the editor is
     also presenting. Configure only when the size really changes, and catch the error in
     an error scope: wgpu's default is to panic.
   - Not tried: a window drag by hand, a second display, fullscreen, Windows. To try it on
     Windows: `cargo run -p lsr-app --example spike_output_surface`; it prints the frame
     times and ends by itself after 9 to 12 seconds. The example is deleted when slice 5
     replaces it.
2. **`Engine: Send`: already true.** A compile-time assertion at the end of
   `crates/lsr-gpu/src/engine.rs` keeps it so.

Then, each slice leaving the tree green:

| # | Slice | Proof |
|---|---|---|
| 1 | A document type in `lsr-app` and `Engine::apply(edits)`; panels edit the document, the engine follows. Still one thread. | Random edit, undo and redo sequences give the same network text on both sides |
| 2 | The report and the watch list; panels read the report. Still one thread. | Existing app tests; no allocation in the report path once warm |
| 3 | (reordered, see Progress) One `Show` value: the engine, the timeline player and the running halves of the Stage, mappings, recording and outputs, behind commands and the report. Still one thread. | Existing app tests; panels no longer reach the engine |
| 4 | The `Show` moves to the show thread, with the clock and the display pass | A test hook blocks the editor thread for two seconds: the frame counter, an OSC Out to loopback, a playing timeline and a Stage one-shot keep their rate |
| 5 | Output windows with their own surfaces | The same test counts presents; hand check with a real second display |
| 6 | Gate, soak run, docs, PRD row | Full suite, `--smoke`, a one-hour soak |

### Progress

- **Slice 1, built 26 November 2026.** `crates/lsr-app/src/session.rs`: a `Session` holds the
  document (network, undo history, revision counters) and the engine. Every panel takes the
  session where it took the engine, with the same method names. Edits, undo and redo change
  the document and are then sent to the engine with the new `Engine::apply` (no history on
  that side); undo and redo send the edits the history is about to apply
  (`History::undo_edits`, `redo_edits`). If the engine ever refuses a batch the session
  logs it and sends the whole network. Two things edited through the engine from outside
  the panels and were moved: a fired timeline cue (the player now hands its edits to the
  owner, `Player::hand_over_cue_edits`) and the textport (it edits through a small
  `Target` interface). Still open for later slices: the operator registry lives in the
  engine, and the timeline player reaches the engine directly through
  `Session::engine_mut`. Panel code still calls the session `engine` in parameter names.

- **Slice 2, built 26 November 2026.** `crates/lsr-gpu/src/report.rs`: after each cook the
  engine fills a `Report` (`Engine::report`): per node the error, status line and cook
  timing; every SIG node's channels and DAT node's value; every expression's value; the
  live values. It is refilled in place: 120 frames with channels, an expression and live
  values changing allocate nothing (test in `crates/lsr-timeline/tests/player.rs`). The
  session answers `error`, `status`, `stat`, `channels`, `dat`, `expression_value` and the
  parameter readers from the report, so panels show values as of the last cook.
  - **No watch list.** The design above had panels ask for the nodes they show. It was not
    needed: the values are small, tables are shared and not copied, and a parameter "as the
    node read it" is worked out on the editor's side from the document's network and the
    report (`Report::params`; `Params` now reads expression values through the
    `ExprValues` interface). To watch in the soak run: a show with many audio-rate SIG
    nodes copies their blocks every frame.
  - Left on the engine for now, read through the session: live values (the Stage, the
    mappings and the timeline set one and read it back in the same frame) and result
    textures (viewer, outputs, recording).
- **Order changed for what is left.** The note had the engine move first (slice 3) and the
  timeline player, Stage state and mapping input after it (slice 4). Moving the engine
  alone would leave those three setting live values across a thread and reading them back
  a frame late, and the player would need a second interface that slice 4 then throws
  away. So the split comes first, on one thread: slice 3 puts the engine, the player and
  the running halves of the Stage, the mappings, recording and the outputs behind one
  `Show` value that takes commands and returns the report; slice 4 moves that value to its
  own thread with the display pass; slice 5 is the output windows as before.

- **Slice 3, parts 1 and 2, built 26 November 2026.** `crates/lsr-app/src/show.rs`: a
  `Show` owns the engine. The session tells it things as `Command` values (committed edits,
  a whole network, operator types, project folder, resolution, the timeline document,
  transport commands) and reads back a `ShowReport` and a list of events (so far: a cue
  that fired and sets parameters, for the document to commit). The operator registry now
  lives with the document; the engine gets a copy and the newly registered implementations
  whenever it changes. The timeline player runs inside the show: the Timeline tab sends
  the document and transport commands and draws the playhead and cue states from the
  report, one frame behind. A cue's edit reaches the document one frame after it fires.
  Commands still run at once on the same thread. Still reaching the engine through the
  session: the Stage, the mappings (live values), the viewer, outputs and recording
  (textures).

- **Slice 3, what is left and how it is split.**
  - *Stage (part 3).* The show gets the launcher, the deck it belongs to, the timed
    returns, the AI clip feeds and the list of layers it launched on with the live value
    it set. The Stage tab sends `Press`, `Release`, `Stop`, `StopAll`, `Column` and
    `LetGo` (a layer whose `target` was really edited); they take effect at the show's
    next frame, at that frame's beat. The report lists each launched layer with its live
    value and the clip it returns to. The tab keeps what needs the document: the model
    read from the document's network with the report's live targets on it, the stored
    `target` each launch started from, and the undo stamps that tell a real edit from the
    Stage's own playing (A80). It learns of a launch one frame late, so an edit of
    `target` committed in that same frame is taken as made before the launch.
    **Built 26 November 2026** (`crates/lsr-app/src/stage_run.rs`, `stage.rs`). Two things
    the plan did not have: the report counts the Stage commands carried out and the session
    counts those sent, and the tab takes launches in only from a report that has them all,
    so a report older than a `LetGo` cannot bring the launch back; and a layer told to let
    go is marked in the tab until that report arrives, so a save in between does not store
    the launch over the edit. Both are for the two-thread case; on one thread the gap is
    the part of a frame between the tab's turn and the cook. A one-shot returns with no
    Stage tab frame at all (test `a_one_shot_returns_without_the_tab`).
  - *Mappings (part 4).* The show gets the OSC and MIDI input, the mapping runtime that
    turns it into live values, and the OSCQuery server. The Control window sends the
    mappings document and learn on or off; the report carries the last control received
    (for learn and the monitor) and the listening state. After this part live values are
    read from the report everywhere.
    **Built 26 November 2026** (`crates/lsr-app/src/control_run.rs`, `mappings.rs`). One
    change from the plan: learn and the input monitor are not reported. The inputs already
    deliver to a hub behind a lock (`lsr_io::mapping::ControlHub`) that their own threads
    share; the editor makes that hub, gives the show a clone, and arms a learn, collects
    what was learned and reads the monitor on it directly. A learned control becomes a
    mapping in the editor, where the mappings document and its undo history are, and
    reaches the show with the next send of the document. The report carries where OSC
    listens, the OSCQuery state, the MIDI inputs and what each mapping last wrote (which
    Save stores). The editor now sets no live value at all and reads them from the report.
    `Show` is checked to be `Send` at compile time, MIDI and OSC included.
    *Found on the way:* the mapping runtime builds a new list for every value it writes to
    a vector or colour parameter (`lsr_io::mapping::live_value`), one allocation per moved
    control per frame. It is older than this phase and against rule 2; the new allocation
    test measures a number parameter and says so. To fix with the audit follow-ups.
  - *Pictures (part 5).* The viewer's display pass, the output panel's present and
    recording move into the show; the report carries the display texture and a generation
    number. After this part the session has no way to the engine at all, and commands are
    queued and run at the start of the show's frame instead of at once.
    *Queued commands, built 26 November 2026, before the pictures.* A command now waits
    for the show's next frame and is carried out at its start, in the order sent. The
    report counts the commands carried out and the session numbers the ones it sends, so
    the editor can ask whether a report was made after a given command. Three things use
    that: the Stage tab (in place of its own count from part 3); a load, after which the
    session reads a blank report until the show has loaded the network, so the old
    network's results are never read as the results of nodes that share an ID; and the
    resend of the whole document if the engine ever refuses an edit, which happens once
    and not again while that resend is on its way. The app asks for another frame while a
    command waits. Tests that look at the engine between frames call `settle()`.
    *Pictures, built 26 November 2026* (`crates/lsr-app/src/pictures.rs`, `viewer.rs`,
    `record.rs`). After the cook the show draws the viewed node's image and each output's
    into display textures and reports the textures with a number that changes only when a
    texture is another one (a new size). The editor gives a texture to egui when that
    number changes and does nothing per frame after that: the show draws into the same
    texture. The viewer's mode and exposure are sent when they change. Recording runs in
    the show on every show frame; the Record button keeps the file dialog and sends Start
    and Stop. `Session` has no way to the engine left outside tests. **Slice 3 is
    complete:** everything that runs is behind `Show`, which is `Send`, takes queued
    commands and answers with one report and a list of events.

- **Slice 4, built 26 November 2026** (`crates/lsr-app/src/show_thread.rs`). The show runs
  on a thread of its own, started by the app once the project is open
  (`Session::on_thread`); tests, and a session whose thread could not be started, run it
  inline as before.
  - *What crosses.* Commands and events on channels. The report by swapping three buffers
    under a lock held only for the swap: the show fills its own, swaps it with the middle
    one, and the editor swaps the middle one with the one it reads at its next frame. What
    the show cooks every frame (the viewed node and the outputs) became a command, sent
    when it changes, and the show keeps its own counts, so any buffer can be filled.
  - *Pacing.* A timer at 60 Hz, from the same start instant as the editor's clock. This
    is less than the note's "timer at the display rate": the editor does not know the
    display's rate until slice 5 gives it the window, so on a 120 Hz display the show
    runs at half the rate it had until then. A frame that overruns is not made up with a
    burst.
  - *Idle.* A show with nothing to do (nothing cooked at the last frame, no timeline
    playing, no Stage return or autopilot waiting, no recording, no control server
    starting) sleeps. It wakes for a command, for an editor frame (the pointer and keys
    the editor publishes are input), for a control that arrives (the mapping hub's waker
    now wakes both threads), or after 250 ms to look at what nobody announces, such as a
    worker's result.
  - *Waking the editor.* The show asks egui for a repaint when a report has news (a
    command was carried out, something cooked, an event), and only once until the editor
    has taken a report: 120 reports while the editor sleeps are one wake.
  - *When it goes wrong.* Less than the note says. A panic on the show thread is not
    caught and the engine is not restarted in place: the thread ends, the editor says so
    in the status line and asks for a save and a restart, and the document is intact. The
    heartbeat for `lasair run` (FR-H2) now also stops when the show's thread has ended or
    has made no frame for two seconds (first built as "no report", which the review
    below found wrong), so the supervisor restarts a show that is stuck in a cook as it
    restarts a frozen editor.
  - *Proof.* `the_show_keeps_its_rate_while_the_editor_is_blocked`: the editor's thread
    sleeps for two seconds; the show makes 90 to 130 frames, an OSC Out sends to this
    computer with no gap of 200 ms, a playing timeline advances two seconds, a Stage
    one-shot of one second returns, and the editor is woken once. Removing the
    wake-once rule fails it (121 wakes). `an_idle_show_sleeps_until_it_is_told_something`:
    2 to 12 frames in an idle second, and a command sent in the middle of a sleep is
    done well before the sleep would end.
  - *Not checked:* anything on Windows or Linux; operators that may need the main
    thread on some platform (cameras, windows of other frameworks) now cook on the show
    thread, and only the four smoke examples ran here.

- **Slice 5, built 26 November 2026** (`crates/lsr-app/src/output_windows.rs`,
  `present.rs`). Output windows are plain windows with a surface each, presented by the
  show thread.
  - *Who does what.* The app now runs its own winit event loop: eframe's handler
    (`eframe::create_native`) runs inside `WindowHost`, which also opens, moves and closes
    the output windows on the main thread and makes each one's surface there. The
    Outputs panel says which windows it wants, from the nodes' parameters as before. The
    show takes each surface, cooks that window's node every frame and draws its image
    over the window. All three share an `OutputHub`; the surfaces do not travel as
    commands, because the main thread's handler is not the session. A window is hidden
    at once when it is no longer wanted and dropped on the main thread after the show
    has dropped its surface.
  - *Pacing, and a change to decision 3.* The first enabled window presents in step with
    its display and the show starts its next frame when that display has taken the
    picture. The note said the other windows present without waiting. Measured here
    (release build, two windows on the built-in 120 Hz display), that pulled the first
    window down to about 100 frames a second: its wait for the display rose from 7.3 ms
    to 8.7 ms on average, with single waits of two refreshes. With both windows in step,
    both held 120 and the second window's wait was 35 microseconds. So a window presents
    without waiting only when its display is slower than the first window's by more than
    1%; on a display as fast or faster it presents in step. With no window, or while the
    first is covered, the show runs by timer at the main display's rate (120 Hz here),
    which replaces slice 4's fixed 60 Hz.
  - *What the editor still draws.* The Outputs tab's preview of the selected output,
    from a picture in the report as before. The show no longer draws an editor picture
    for every enabled output.
  - *Starting and stopping.* With an event loop of our own, eframe reports a window or
    GPU that would not start only to the log, so `main` checks that the app was created
    and exits non-zero if not. On exit eframe drops the app (and with it the show and
    its surfaces) inside the loop, and the windows are dropped after it on the main
    thread.
  - *Format.* Each surface is given an 8-bit format without an sRGB transfer, as the
    editor's windows have, so a picture looks the same as before (checked by eye: both
    windows of `examples/two-outputs.lasair` beside the viewer). 10-bit and HDR are now a
    choice of surface format and no longer blocked by eframe; not done here.
  - *Proof.* `lasair-app examples/two-outputs.lasair --smoke 480 --block 2000` sleeps the
    editor's thread for two seconds half way through and fails if no picture reached an
    output window meanwhile. Release build on the Mac: 480 pictures during the sleep (240
    per window, 120 a second) in two runs; one window: 240; no window: the show made 721
    frames in 6 seconds by timer. The numbers are in the smoke run's JSON line
    (`show_frames`, `output_windows`, `presents`, `presents_while_blocked`).
  - *Not checked:* a second display, fullscreen, a window dragged by hand, a slower
    second display (the only case that presents without waiting), Windows, Linux. On
    Wayland a hidden window never gets a frame from the compositor, so a hidden first
    window would stop the show's thread there; the heartbeat would then stop too. The
    spike example is deleted.

- **Review, 26 November 2026.** One fresh-context review of the whole phase, findings
  fixed in one pass. No blocker; one high, six medium, eight low.
  - *High, fixed.* The heartbeat's new "is the show alive" check asked when the editor
    last took a report, which measures the editor's own frames: a covered editor with two
    seconds between frames would have stopped the beats of a healthy show and had
    `lasair run` restart it. The show's thread now counts its frames in a counter the
    editor reads directly, and the editor still asks for a frame twice a second when the
    show is not alive, so it notices when it is again.
  - *Medium, fixed.* (1) Commands of one editor frame reached the show one by one, so a
    show frame could cook a newly loaded project with the old project's timeline and
    mappings still in place. The session now keeps a frame's commands and sends them
    together from `run_frame`; a cue that fired before a load is dropped by the editor
    (its event carries the show's command count), and a save stores no mapped values
    while the report is about the project before. (2) After a load, a node that shared
    its ID with a node of the old project showed that node's cook timing until it
    cooked; the report now prunes timings by the scheduler's own list (a test fails
    without it). (3) The `--block` smoke check passed if a single picture was
    presented; it now wants ten a second for each window. (4) A smoke run passed with
    the show's thread dead; it now fails if the thread ends or makes no frame for 30
    seconds. (5) `docs/outputs.md` said the other outputs never wait and that the first
    Window node paces; corrected to what is built.
  - *Low, fixed.* A refused resend of the whole document is not repeated every frame;
    quitting wakes an idle show instead of waiting out its sleep; a misplaced doc
    comment; `docs/run.md`; wider bounds in the two-second test for a software GPU.
  - *Left as it is.* The test of the idle show does not prove that a hub (a control
    arriving, a window message) wakes the show, only that an editor frame does; the hub
    paths need a device or a window. After a load, a window stays open for the frames it
    takes the main thread to close it and shows the new project's node of the same ID.
    After a panic of the show's thread, closed output windows are hidden but not
    dropped. No allocation test covers a whole show frame, the presenter or the rotating
    reports (the parts are tested one by one).
- **Gate and soak, 26 November 2026.** The phase gate passed on macOS: 1497 tests, lint,
  format, docs check, 69 examples and the smoke runs. The one-hour soak with two output
  windows ran at 119.7 frames a second throughout with no growth in memory. The records
  are in `docs/audit-2026-11-14.md` under "Phase C", with the list of what is left open.
  Nothing was run on Windows or Linux.

Slices 1 and 2 are refactors with no change in behaviour and carry most of the diff. Size:
two sessions, the first ending after slice 4, the second for slices 5 and 6. Windows can be
compiled and unit-tested from CI but the window behaviour needs a hand check on a Windows
machine.

Shader and pipeline compiles on first cook (R7) still stall a show frame after this change.
They are a separate fix (compile on a worker, show the provisional result the engine already
supports) and are not in this phase.

## Decisions for Mark

1. **The two-owner design above.** Recommended. The alternative costs more for the same result.
2. **Output windows leave egui in this phase.** Recommended: without it a blocked editor
   still freezes the picture, which is the thing a show cannot have. Deferring it halves the
   phase and still fixes sinks, timing and the covered-window stall.
3. **What paces the show.** Recommended: the first enabled output paces by vsync, the others
   present without waiting (they can judder if their refresh rate differs). The alternative is
   a fixed project frame rate on a timer, which is even on every output but not locked to any.
4. **No interim repaint change.** The audit plan suggested always requesting a repaint while
   an output is open. Reading eframe shows that would not help a covered or minimised editor,
   because the OS withholds the redraw. Recommended: skip it and confirm the cause instead, by
   hand on the Mac: run a patch with a moving image to a fullscreen output that covers the
   editor, then minimise the editor, and watch whether the output slows or stops.
