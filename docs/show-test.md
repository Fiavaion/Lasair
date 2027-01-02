# Show test (`lasair show-test`)

`lasair show-test` plays a scripted set in the app and counts the frames the show drops. It is
how the first acceptance criterion of milestone M3 is measured: a 60-minute set of 8 layers and
64 clips, with beat-synced effects, two mapped outputs and DMX, with no dropped frame.

```sh
lasair show-test examples/test-set.lasair --out show-test-60min
```

The test runs in the app, not headless. It opens the project as you would, with its output
windows, and plays the script on the same show that runs your performances. Run it on an idle
computer and leave the windows uncovered. Other work on the computer shows in the result: a
build, or a code editor that checks the code when a file is saved, drops frames for as long as
it lasts.

| Option | Meaning |
|---|---|
| `<project>` | Project folder (`*.lasair`). |
| `--script FILE` | The script. Without it, `show-test.toml` in the project folder. |
| `--minutes M`, `--seconds S` | How long to run; the two add up. Without either the run lasts 60 minutes. |
| `--warmup S` | Seconds at the start that are not judged (default 10): shaders compile, pools fill. |
| `--out DIR` | Folder for `show-test.md` and `frames.csv` (default `show-test`, created if missing). |
| `--allow-python-ops` | Run the project's Python without the app's Allow dialog (see [python-ops.md](python-ops.md)). |

The exit status is 0 when the test passes, 1 when it fails and 2 when it could not start (no
script, a script that does not fit the project, no app binary, no window or GPU). Closing the
app before the run ends fails the test: status 1, and no report is written.

The command starts the app: `lasair-app <project> --show-test [script]`, with `--minutes`,
`--seconds`, `--warmup` and `--out` as above. The app takes the script as the word after
`--show-test`, not as `--script`. `lasair-app` must be beside `lasair`, or `LSR_APP` must name
it.

## What passes

After the warm-up, all of these must hold:

- **No frame is dropped**, counted against 60 frames a second (see below).
- The show's thread is alive and no node has an error at the end.
- Every step that came due was carried out, none more than half a second late. OSC and MIDI
  sent by the script moved their parameters, and launches reached the Stage.
- Every enabled Window node has its window, and each window got pictures.
- With `timeline = true`: the timeline is playing at the end.
- With `dmx_port`: Art-Net arrived for at least one universe, and no universe was silent for
  more than 2.5 seconds. With `dmx_universes`: each universe named there arrived.

A run shorter than the script's `length` plays only the steps that come due in it. The report
lists how many steps of each kind were carried out.

### A dropped frame

The show times every frame where it runs, from one frame's start to the next. That gap is what
the audience sees between two pictures. A gap over 25 ms (one and a half frames at 60 a second)
drops frames: each 1/60 second it skipped counts one, so a gap of 50 ms counts 2. The time from
the last frame to the end of the run is a gap too, so a show that stops near the end is
counted. The menu bar's readout counts the same way, except that it takes a gap of a second
or more for a pause and leaves it out. The test leaves nothing out.

The show runs at the rate of the display its first output window is on. On a 120 Hz display it
makes 120 frames a second, and a single missed refresh (a gap of 16.7 ms) is not a drop.

## The script

A script is a TOML file, written by hand. The app never changes it.

```toml
format = 1
length = 128.0      # one pass, in seconds; the pass repeats until the run ends
timeline = true     # play the project's timeline
dmx_port = 16454    # listen here for the show's Art-Net
dmx_universes = [1, 2]  # these universes must arrive
midi_port = "Lasair show test"  # the name of the MIDI port the test makes (this is the default)

[[step]]
at = 0.0
column = 0

[[step]]
at = 2.0
press = { layer = "accents", clip = 1 }

[[step]]
at = 2.25
release = { layer = "accents", clip = 1 }

[[step]]
at = 4.0
osc = { address = "/set/crossfader", from = 0.0, value = 1.0, over = 3.0 }

[[step]]
at = 14.0
set = { node = "deck", param = "opacity5", value = 0.5, over = 1.5 }

[[step]]
at = 16.0
midi = { cc = 7, from = 0, value = 127, over = 2.0 }

[[step]]
at = 20.0
midi = { note = 36, velocity = 110, channel = 10 }
```

`at` is the step's time in the pass, in seconds. A step does one thing:

| Key | What it does |
|---|---|
| `column = 2` | Launches a column on every layer. |
| `press = { layer, clip }` | Presses a clip. Its launch mode decides what that does (trigger, toggle, flash, one-shot). |
| `release = { layer, clip }` | Lets go of a held flash clip. |
| `stop = "layer"` | Stops a layer. |
| `stop_all = true` | Stops every layer. |
| `set = { node, param, value, over }` | Moves a number, whole-number or toggle parameter to `value`, at once or over `over` seconds from what it is. This is an edit, as dragging the slider is: one undo step per move. |
| `osc = { address, value, from, over }` | Sends one number to the show's own OSC input. With `over`, a ramp from `from` (or from what the test sent there last) to `value`. One of the project's mappings must listen to the address. |
| `midi = { cc, value, from, over, channel }` | Sends a control change on the test's MIDI port, as a fader or knob does: controller `cc` (0 to 127) to `value` (0 to 127). With `over`, a ramp from `from` (or from what the test sent last), one message for each new value. One of the project's mappings must listen to the control. |
| `midi = { note, velocity, channel }` | Sends a note, as a pad or key does. `velocity = 0` lets the note go. One of the project's mappings must listen to the note. |

Layers and nodes go by name. Clips and columns count from 0, as in a layer's `clip0` to
`clip15` inputs. A step must end within the pass. Before anything plays, the script is checked
against the project: a layer, clip, node, parameter or OSC address that is not there stops the
test with exit status 2 and names the step. So does a `set` on a parameter that something
else writes (a mapping, a timeline track, an expression or a channel, or a layer's launch
target): the step would move nothing. A `midi` step is checked the same way: a control that
no mapping listens to stops the test.

The steps reach the show as your own actions do. A launch is the command the Stage tab sends.
An `osc` step is a real datagram on this computer's network, received by the show's OSC input
and turned into a value by the project's mappings. A `midi` step is real MIDI from a port on
this computer, which the show opens as it opens a controller.

### The test's MIDI port

With `midi` steps the test makes a MIDI input port on this computer, named `Lasair show test`
or what `midi_port` says, and takes it away when the run ends. The show finds it as the
Mappings window's **Rescan** finds a controller plugged in late, and the script starts once
the show has it open. `channel` is 1 to 16 and 1 when left out. The numbers are MIDI's own (0
to 127), so the mapping's input range, curve and mode apply as they do to a controller.

Which mappings hear a step is decided as for a controller: the control and its number, the
channel (a mapping with no channel hears all), and the device, which must be part of the
port's name or left out. So there are two ways to test a project's MIDI mappings:

- **Mappings made for the test** name the device `Lasair show test`, as the reference set's
  do. A real controller plugged in during the test cannot move them.
- **The project's own mappings**, learned from a controller, name that controller. Give the
  test's port a name that contains it (`midi_port = "nanoKONTROL2 test"`) and the script
  plays the controller's part. Unplug the controller for the test, or its faders play too.

A pad launches a clip through a mapping from its note to the layer's **Target**: in
**momentary** mode the layer plays the clip at the high end of the output range while the
pad is held and the one at the low end after, in **toggle** mode each press flips between
the two. The layer's **Quantise** holds for such a launch as for any change of Target: with
Quantise on the beat, a pad let go before the next beat launches nothing, so hold it in the
script for a beat or longer. The launch modes of the clips (flash, one-shot) are the Stage's
and do not apply.

While the test runs, other programs on this computer see the port and receive what the
script sends.

**On Windows** a program cannot make such a port, so the test uses one that is there. Install a
loopback MIDI driver once (loopMIDI by Tobias Erichsen is a free one), add a port named
`Lasair show test` or what `midi_port` says, and leave the driver running during the test. The
script is the same on both systems. Without the port, a script with `midi` steps stops with exit
status 2 and says what is missing.

### The test fixture

With `dmx_port` the test listens for Art-Net on that UDP port of this computer, as a lighting
node would. Point the project's DMX at it: set `host` to `127.0.0.1` and `port` to the same
number on the Pixel Map or DMX Out node. Use a port other than 6454 so that the test does not
take packets meant for other software. The report lists each universe: packets received, how
many differed from the one before, how many the show sent that did not arrive, and the longest
silence. Name the universes the project sends in `dmx_universes`, or a universe that never
arrives goes unnoticed as long as another one does.

## The report

`show-test.md` has the verdict and every reason for a failure, the computer and GPU, the frame
counts, and the mean, median, 99th percentile and worst of the gap and of the engine's cook. It
counts the frames that came late: after a gap of more than one and a half times the median,
or one that dropped frames. It lists the first 50 gaps that dropped frames, each with
where the time of the frame it began with went and the script step carried out last before
it. It also has the steps carried out, the output windows with their picture counts, the DMX
table and any node errors.

`frames.csv` has one row per show frame:

```
t_s,phase,gap_ms,before_ms,cook_ms,acquire_first_ms,acquire_rest_ms,draw_ms,present_ms,turn_ms,frame_ms,dropped
```

| Column | Meaning |
|---|---|
| `t_s` | When the frame started, in seconds into the run. |
| `phase` | `warmup` or `measured`. Frames in the warm-up drop nothing. |
| `gap_ms` | The time since the frame before started. A long gap is the frame before and the pause after it, so look at the row above for where the time went. |
| `before_ms` | From the frame's start to the cook: commands, controls, the timeline, the Stage. |
| `cook_ms` | The engine's cook. |
| `acquire_first_ms` | The wait for a picture to draw into, for the first output window. In step with a display, this wait lasts until the display has taken the picture before: it is what paces the show. For a new or resized window it includes making the surface fit. |
| `acquire_rest_ms` | The same wait for the other output windows together. |
| `draw_ms` | Drawing the windows' pictures: their commands and the submit. |
| `present_ms` | Handing the pictures over to the windows. |
| `turn_ms` | Waiting for the editor's window. The show and the editor take turns on the GPU, so the show waits while the editor draws its own picture: a tenth of a millisecond in most frames, and at most 4 ms each time (once at the frame's start, once after each output window's wait). While the editor's window is resized it waits until the window has its new size, and before an output window gets a new size it waits for the editor, 100 ms at most. Not part of the other columns. |
| `frame_ms` | The whole frame. What the parts leave is the report, the editor's pictures and the recording. |
| `dropped` | Frames dropped in this row's gap. |

## The test set

[`examples/test-set.lasair`](../examples/test-set.lasair/) is the reference set: a Stage deck
of 8 layers with 8 clips each at 1920 x 1080 on a 120 BPM clock, beat-synced effects (one layer
passes through a Pack), a master chain, two output windows with slices, warps, soft edges and
masks, a pixel map that sends two universes of Art-Net to this computer, four OSC and two
MIDI mappings and a looping timeline. Its script launches a column every 16 seconds, so a
pass of 128 seconds shows all 64 clips. Between two columns it flashes a strobe, crossfades,
presses a heavy clip and a title, fires a one-shot, dips the master and moves two effect
amounts. A MIDI controller plays as well: a fader (CC 7) takes one layer's level down and
back, and a pad (note 36 on channel 10), held for a beat, plays the last clip of another
layer, which goes to its first clip when the pad is let go.

## Notes

- **The frame times are the show's, not the glass's.** A frame is timed where the show hands
  its pictures to the windows. What the display and the system's compositor do after that is
  not measured.
- **Keep the output windows visible and the display awake.** A covered or hidden window is not
  presented to, and the script's steps are sent from the app's main window, which the system
  slows down when it cannot be seen. The report notes a window that got fewer pictures than the
  show made frames. A step carried out more than half a second late fails the test, because
  the script was not played as written. On macOS, `caffeinate -d lasair show-test ...` keeps
  the display on for a long run.
- **Movie clips are not in the reference set.** Its clips are generators, so that the set needs
  no media files. Decoding is measured by the bench cases `pt7.*`.
- **MIDI In nodes are not checked.** The test's port is a port like any other, so a MIDI In
  node whose Device names it receives the script's MIDI. But a `midi` step is accepted, and
  its effect checked, only through a mapping.
- **A mapping that names no device hears every port**, so a real controller that sends the
  same control during the test moves the parameter too.
- The 60-minute criterion is judged on the reference PC (RTX 4070). Runs on other computers
  are indicative; `docs/milestones/M3.md` keeps their results.
- A short run is a quick check after a change: `--seconds 60`.
