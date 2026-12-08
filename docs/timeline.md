# Timeline

The Timeline animates parameters over time and fires cues: keyframe tracks, markers, a cue list,
a transport, and chasing external timecode (PRD FR-T1–T3, decision A54). It is a view over the
same graph as the Patch: it owns no media and no second model. Try it with
[`examples/timeline-show.lasair`](../examples/timeline-show.lasair/).

## How it drives the patch

- **Tracks write live values** (`Engine::set_live`). A live value wins over a parameter's
  binding, expression and stored value. It is not an edit: no undo step, and it is never saved. The
  Parameters panel still shows the stored value. **Stop** clears every value the timeline set.
- **Cue actions:** `set` changes a stored value (an edit: one undo step per cue, saved with the
  project). `live` holds a live value until Stop. `launch` plays a slot on layers: it sets their
  `target` parameter, as an edit.
- **Offline** (`lasair render`), every action is held as a live value, so a frame depends only on
  the cues before its time ([`render.md`](render.md)).

## The panel

| Area | What it does |
|---|---|
| Transport | Buttons drawn as shapes, each named when you point at it and to screen readers: **Stop** (square: back to the start, or the loop start; clears values), **Play/Pause** (triangle while stopped or paused, two bars while playing; also Space over the tracks), **Go** (triangle against a bar: fires the next manual cue), timecode `hh:mm:ss:ff` at the timeline's frame rate, then seconds |
| Record Stage | The disc: records what the layers of every deck play as keys, from the playhead on, and each fader of a deck from the moment you move it, until you click it again or press Stop. See [Recording the Stage](#recording-the-stage). The same button is in the Stage tab |
| Loop, Length | **Loop** (two arrows in a circle; a bar under it while it is on) turns the loop region on and sets its start and end; the timeline's length (playback pauses there) |
| Drive / Follow Stage | *Drive*: cues launch clips and columns. *Follow*: launches on the Stage move the cue list. The next cue that launches what the Stage just launched fires (its other actions run, its launch is not repeated), and the playhead jumps to it |
| Clock | *Internal clock*, or *Chase* a Timecode In node (`sig.timecode_in`, MTC or LTC). Shows the chase state (no code, locking, locked, freewheel) and an offset: timeline time = timecode + offset |
| Key at playhead | With a node selected in the Patch: pick a parameter (or one component of a colour or vector) and add a key with its current value, snapped to a frame. A key already at that time takes the new value |
| Marker, Cue, Manual cue | Add at the playhead (a manual cue has no time) |
| Ruler | Click or drag to scrub. Scrubbing fires no cue |
| Tracks | One row per (node, parameter, component), with its curve. Click a key to select it; drag it in time; Delete or Backspace removes it; right-click for interpolation (step, linear, bezier) or delete; right-click a track name to delete the track. Scroll to pan, Cmd/Ctrl + scroll to zoom |
| Key | The selected key's time, value and interpolation; Bezier handles `[seconds, value]` relative to the key |
| Cues | Name, time (or manual), condition, status (`>` current, `done` fired, `armed` waiting for its condition) and actions. `+ set` and `+ live` add the selected node's picked parameter at its current value; `+ launch` adds the selected layer (a node with `target`) to the cue's launch of a slot, so a column is one action over several layers |
| Markers | Name, time, Go to, delete |

Timeline edits mark the project as unsaved; **Save** writes `timeline.toml`, including the Stage
mode and the chased clock with its offset. Offline renders (`lasair render`) always drive the
Stage from cues.

## Curves

`interp` on a key shapes the segment to the next key:

- `step` holds the key's value until the next key;
- `linear` (the default) ramps;
- `bezier` is a cubic through the key's `out` handle and the next key's `in` handle. With no
  handles it eases in and out (smoothstep). Handle times are kept inside the segment, so the curve
  stays a function of time; values may overshoot.

Before the first key a track holds the first value; after the last, the last. Integer parameters
round the value. Toggles are on at 0.5 and above. A track can animate a number, an integer, a
toggle, or one component of a colour or vector; the components without a track follow the
parameter's binding or expression if it has one, else keep their stored value (or one held by a
cue); see [Vectors and colours](expressions.md#vectors-and-colours-prd-a66). Text, menus and paths
change through cues only.

## Cues

- A **timed** cue fires once when the playhead crosses its time while playing, whatever the frame
  rate. Playing on after a pause or a scrub fires a cue right at the playhead. A loop fires the
  cues inside it again on every pass. Scrubbing fires nothing.
- A **manual** cue (no `t`) fires with **Go**, in cue-list order.
- A **condition** (`when`) uses the native expression subset ([`expressions.md`](expressions.md)):
  numbers, `time` (timeline seconds), `frame`, `op('name')['channel']` for a SIG channel,
  `op('name').par.param` (or `.par.param[i]` for a component) for a parameter's value as its
  binding or expression drives it, else its stored value (live values are left out; see
  [Vectors and colours](expressions.md#vectors-and-colours-prd-a66)), comparisons, `and`, `or`.
  For example `op('beat1')['beat'] > 0`. A timed cue with a condition is *armed* at its time and fires on the
  first frame its condition holds. A manual cue with a condition fires whenever it first holds
  while playing, or with Go. The nodes a condition names are cooked every frame, even when nothing
  is wired to them. Conditions read the channels of the previous frame. A condition outside the
  native subset is reported, and its cue never fires.
- When several cues hold a live value on the same parameter, the last fired wins. A track on that
  parameter wins over all of them.

## Recording the Stage

**Record Stage** (the disc in the transport, and in the top row of the Stage tab) writes a set
you play on the Stage into the timeline.

1. Put the playhead where the take should begin and click the disc. The timeline starts
   playing if it was not. "recording" and a count of clip changes (and of faders moved) show
   beside the button, and a red line on the ruler marks the stretch recorded so far.
2. Play the Stage as usual: launch clips, move the faders.
3. Click the disc again, or press Stop. The take is written into the timeline as one undo step.

What a take writes is a track on each layer's **Target**, with step keys: the clip each layer
played when the take began, at its start, then a key each time a layer changed what it plays.
The value is the clip's slot, and -1 for a stopped layer. A press, a flash let go, a one-shot's
return, Stop, a column and the autopilot all change what a layer plays, so all are recorded.
The take reads every layer of every deck in the project, whoever chose its clip.

Playing the timeline then plays the set. A track sets the layer's Target as a live value, which
is what a launch is: no undo step and nothing to save into the layer. `lasair render` plays the
same launches (a movie clip does not restart on a launch there, as in any offline render). A
scrub shows the clips of that time.

- **Quantise still applies.** A key is at the time of the press, not of the switch. When the
  take plays, a layer with Quantise waits for its beat again, so launches stay on the beat
  whatever the clock does.
- **Recording over keys.** In the stretch the playhead ran over, the old keys on those tracks
  go and the take's come. Keys that were there play while you record, and what they launched is
  part of the take unless you launch over it.
- **After the stretch** a track plays what it played there before the take: one frame after the
  take's end a key puts the layer back on that clip. So a take in the middle of a set leaves the
  rest of the set alone, and a take that goes on from the end of an earlier one hands back to
  that one's last clips when it ends; record on to the end of the timeline, or delete that last
  key, if they should stay. A layer that had no track before the take stays on the take's last
  clip.
- **Before the first key** a track holds that key's value. A first take that begins later than
  the start of the timeline has the layers on its first clips from the start on.
- **Every deck is in the take**, not only the one the Stage shows. A layer of another deck
  changes when the timeline, the agent, a mapped controller or the Parameters panel sets its
  Target, or when the channel its Target follows moves on, and the take keeps that as a track
  on that layer. A layer of another deck that played the same clip all through the take gets
  no track and keeps the one it has, so the cues and tracks of a deck you did not play go on
  working. The layers of the deck the Stage shows always get their tracks. A deck inside a
  Pack is not recorded.
- **A track has its layer for the whole timeline.** Tracks win over cues: a cue that launches
  on a recorded layer, or sets its Target, does nothing while the layer has a track. Delete the
  track (right-click its name) to give the layer back to its cues.
- **A layer whose Target follows a channel or an expression** is recorded as the clip it
  played: a key each time the value reaches another slot (it is rounded, as the layer rounds
  it), at the frame the layer followed. So a set where a beat counter, a Panel's Slider or a
  controller's channel picks the clips renders as it was played. The track then has the layer
  while the timeline plays or is paused, whatever the channel says by then, and after the
  take's stretch it holds the take's last clip: a track cannot hand a parameter back to its
  channel part of the way. Press Stop and the layer follows its channel again; delete the
  track (right-click its name) and it does so while the timeline plays too. A second take
  over the stretch records the track that plays, not the channel: delete the track first to
  record the channel anew.
- **Paused**, a launch is recorded at the time the playhead stands at.
- **With Loop on**, each pass replaces the pass before over the stretch it covers. An earlier
  pass of the same take is not played back while you record.
- **The timeline grows** when a take runs past its end.
- **You can launch over a playing track.** Your clip plays until the track's next key.
- **Stop** takes the timeline's values away: a layer the timeline set last goes back to the
  clip stored in the project.
- **Autopilot** launches during playback too if it is on; turn it off to see the take alone.
- With **Follow Stage**, a launch that fires a cue moves the playhead; the take goes on from
  there as a new stretch.
- **New, Open and Quit** end a take that runs before they do anything, so the take is among the
  unsaved changes you are asked about.

### Faders in a take

A take also records the faders of every deck, the one the Stage shows and the others: the
**Crossfader**, the **Master**, each group's **level** and crossfader, and each layer's
**level** (the layer's opacity in the Mixer it is wired into). They are recorded differently
from launches, because a fader may already have a track you want to keep.

- **A fader is recorded from the moment you move it**, and not before. Moving it means: you
  drag it in the Stage tab, you edit the value anywhere else (the Parameters panel, Undo), or a
  mapped controller sends a new value. A fader nobody moves is not recorded: if it has a track,
  the track plays on during the take and stays as it is. What the timeline does itself is not
  a move: its tracks, and a cue that sets a fader.
- **From that moment to the end of the pass the fader is yours.** The timeline stops setting
  it, so it stays where you put it, also when you let go. A pass ends when the take ends, when
  the loop wraps or when the playhead jumps; after a wrap you have to move the fader again to
  record it again. A second pass over a stretch goes on from what the first recorded there,
  although you did not see that while recording (a take plays back when it has ended).
- **What is written** is a track on the fader's parameter with linear keys: one at the frame
  before your move with the value the fader had there, so the track up to your move plays as
  it did; then your moves; then, one frame after the stretch, the value the track has there, so
  the rest of the track plays as it did. A fader with no track before keeps the take's last
  value. The old keys inside the stretch go.
- **As few keys as it takes.** Keys are left out where a straight line between their neighbours
  is within half a percent of the fader's travel of what you played: a steady fade is two
  keys. A controller sends a fade in steps; steps of up to 1/64 of the travel that follow each
  other within a quarter of a second are written as one ramp, so a recorded MIDI fade is smooth
  and may be up to one step off what the controller sent.
- **Outside a take the track has the fader.** A drag in the Stage tab changes the stored
  value, which does not show while the timeline has a value on the fader. A controller's value
  shows until the track's next change: at once on a ramp, until the next key on a flat stretch
  or while paused. Record a take, or stop the timeline, to change a fader for good. The Stage
  tab's faders show what plays.
- **Paused**, a move is a jump at the time the playhead stands at.
- **A Bezier key** next to a recorded stretch keeps its handles, but the curve from it to the
  take's first key, or from the take's last key to it, is not the curve it was.
- A drag in the Stage tab is also an undo step of its own, as always: it changes the stored
  value, which is what the fader shows when the timeline is stopped. Undoing the take leaves
  it.

Not recorded: a fader that follows a channel or an expression, decks inside a Pack, and
parameters that are neither a layer's Target nor a fader of a deck.

Try it with [`movie-deck`](../examples/movie-deck.lasair/), which has a recorded set: press
Play.

## Timecode chase

Choose *Chase \<node\>* with a Timecode In node in the patch (it reads MTC from a MIDI port, or LTC
from an audio input, on its own thread). While the code runs:

| Behaviour | Value |
|---|---|
| Lock | After 2 consistent readings: MTC locks within 3.75 frames of the first quarter frame (24, 25 and 30 fps), LTC within 2.1–2.5 frames (48 kHz and 44.1 kHz audio in 60 Hz blocks); then tracks within one frame (tests in `crates/lsr-timeline/src/chase.rs`) |
| Dropout | A gap of more than 3 frames switches to freewheel: the playhead runs on the local clock for 12 more frames, then waits |
| Re-lock | Code that resumes where the freewheel expects it re-locks on its first reading; code that jumped (the source seeked) re-locks at the new place after 2 readings, and the playhead jumps there without firing the cues in between |
| Offset | Seconds added to the timecode (for example −3600 to start an `01:00:00:00` show at 0) |

`lsr_timeline::MtcInput` and `LtcInput` feed the same chase from raw quarter-frame bytes or audio
blocks, for hosts that read the devices themselves.

## `timeline.toml`

A project without the file has no timeline and loads unchanged. Saving writes it in canonical
form: tracks sorted by (node, parameter, component), keys by time, markers by time, cues by time
with manual cues last. Each key and each cue action is one line, so a change is a one-line diff.
`lasair check` verifies the form and that every track and cue binds to the network.

```toml
# Lasair timeline. Times are in seconds; tracks and cues refer to node IDs.
format = 1
length = 32.0          # seconds
fps = 60.0             # display, snapping and timecode
loop = [8.0, 16.0]     # optional loop region
stage = "follow"       # "drive" (default, not written) or "follow"

[clock]                # optional: chase timecode instead of the internal clock
node = 12              # the Timecode In node
offset = -3600.0       # timeline time = timecode + offset (default 0)

[[track]]
node = 2               # stable node ID
param = "rotation"
keys = [
    { t = 0.0, v = 0.0, interp = "bezier" },
    { t = 8.0, v = 90.0, interp = "bezier", out = [2.0, 40.0] },
    { t = 16.0, v = 360.0, in = [-1.0, 0.0] },
]

[[track]]
node = 3
param = "colour"
component = 0          # one channel of a colour or vector
keys = [
    { t = 0.0, v = 0.9 },
]

[[marker]]
id = 1                 # marker and cue IDs share one sequence
t = 8.0
name = "Build"

[[cue]]
id = 2
name = "Chorus"
t = 16.0               # leave out for a manual cue
when = "op('beat1')['beat'] > 0"
actions = [
    { launch = 1, layers = [7, 8] },
    { node = 4, param = "opacity", live = 0.5 },
    { node = 4, param = "operation", set = "add" },
]
```

Tracks and actions on nodes that no longer exist stay in the file. The panel shows them in red
and lists why they are skipped.

A track or a cue action can name a promoted parameter of a Pack instance: it plays on the
parameters inside the Pack that take its value, in the app and in `lasair render`. A cue's `set`
is an edit of the instance. One that names a parameter the Pack does not promote is skipped and
listed. Inside a Pack the Timeline keys nothing: promote the parameter and key it on the
instance ([`packs.md`](packs.md)).
