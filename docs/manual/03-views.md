# 3. The three views

Lasair has three ways to work on one project: **Patch**, **Stage** and **Timeline**. They are
views of the same graph. There is no second copy of your work. Change a parameter in one view
and the others see it. A fourth tab, **Outputs**, sets up projectors and screens, and **perform
mode** shows an interface of your own in place of the editor.

Open any view from the **View** menu.

**Arranging the window.** Drag a tab to another panel to move it. The left and right sides can each
show two panels, one above the other: while you drag a tab, the free places say "Drop a tab
here". Drag the lines between panels to resize them. **File, Settings, Reset window layout** puts
everything back.

## Patch: the node canvas

The Patch is where you build. You added nodes, wired them and changed parameters in
[chapter 2](02-first-patch.md). A few more things you will use all the time:

- **Wire types.** A wire only joins sockets of the same type (IMG to IMG, SIG to SIG, and so
  on). Lasair refuses a mismatched wire, and refuses a wire that would make a loop, except
  into a socket made for loops such as the `loop` input of [Feedback](../operators/img/feedback.md).
  See [chapter 4](04-operator-families.md).
- **Parameters** can be a number you set, a **binding** to a signal, or an **expression**
  ([chapter 5](05-expressions-bindings.md)).
- **Comment boxes** keep a patch readable. Select nodes and press C.
- **Everything is undoable.** The Edit menu shows what Undo and Redo will do.
- **Node names** are stable. Renaming a node does not break the project file, but it does break
  any expression that names it (chapter 5).

## Stage: clip decks

The Stage is the performance view: a grid of **clips** you launch live. A clip is any IMG
node. The Stage reads a **deck** that you build in the Patch.

### Build a deck

1. Add a **Mixer** ([`img.mixer`](../operators/img/mixer.md)) from the IMG group. A Mixer is the
   deck. It composites up to 16 layers, from `layer0` at the bottom upwards.
2. Add a **Layer** ([`img.layer`](../operators/img/layer.md)) and wire its `out` into the
   Mixer's `layer0`. A layer plays one clip at a time.
3. Wire any IMG nodes into the layer's `clip0`, `clip1`, ... inputs. These are the clips. Slot 0
   is the first column of the Stage grid. A clip can be a Pack.

Effects can sit between a layer and the Mixer, a Pack among them. The deck finds the layer
through them as long as it is the only layer feeding that Mixer input.
4. Open the **Stage** tab. The grid shows one row per layer and one cell per clip.

The Learn quest [Your first clip deck](../../learn/quests/03-first-clip-deck.toml) walks
through exactly this. The example
[`stage-deck`](../../examples/stage-deck.lasair/) is a finished deck of four layers by four
columns, two of them in a group. If the Stage shows "No deck yet", there is no Mixer in the
project: press **Create a deck** there to add a Mixer with one Layer wired in (one undo step).
**Add layer** in the Stage toolbar adds a Layer wired into the deck's next free Mixer input
(one undo step).

### Groups of layers

A group is a second Mixer wired into one of the deck's layer inputs, with its own Layers wired
into it. **Add group** in the Stage toolbar adds one with a first Layer (one undo step). The
grid shows a group as a heading row above its layers, which are marked with a dot:

- **Stop** on the heading stops every layer of the group.
- **level** is the group Mixer's Master: it fades the group as a whole.
- The two menus under the heading are the group's **blend** and its **crossfader side** in the
  deck. The layers of a group have a blend of their own and are on a side with their group.
- **Add layer** on the heading adds a Layer to the group.
- Effects wired between the group's Mixer and the deck work on all of its layers at once. On
  the deck's Mixer the group has one opacity, one blend and one crossfader group, as a layer
  has.

Column buttons, **Stop all** and the autopilot reach the layers of a group as they reach any
other. A group inside a group is not shown as one: a Mixer wired into a group's input is looked
through as an effect is, so one layer above it shows as a layer of the group, and two layers
above it are not shown at all. An input fed by a layer and a Mixer together (a blend of the
two) shows the layer. A Mixer that is a group is not offered as a deck of its own unless you
turn on its **Stage Deck**.

### Playing the Stage

You can launch clips with the mouse, or from the pads of a MIDI controller
([chapter 7](07-live-io.md#a-pad-grid-for-the-stage)).

| Control | What it does |
|---|---|
| Click a cell | Launches that clip. The cell shows the clip's picture over its label, and `>` in the label while it plays and `...` while it waits for the next beat or bar. The colour helps, but the mark carries the meaning. |
| **Column N** buttons | Launch a whole column, on every layer at once |
| **Stop** (per layer), **Stop all** | Stop a layer, or the whole deck |
| **Crossfader A/B** | Fades between the layers on side A and the layers on side B: A shows at 0, B at 1, both in the middle. A layer on no side is left alone |
| **side** menu (per layer of the deck, per group) | Puts the layer on side A or B of the crossfader, or on no side. It is the Mixer's `group0`, `group1`, ... for the layer's input, so you do not have to count inputs. One undo step |
| **blend** menu (per layer, per group) | How the layer is combined with what is below it: `over`, `add`, `multiply`, `screen` and the Mixer's other blends (its `blend0`, `blend1`, ...). One undo step |
| **Master** | Fades the whole composite to black |
| **Effects** (per layer, per group, for the deck) | The nodes the picture passes on its way to the Mixer, in order; under the deck's faders, those after its Mixer. Click one to select it and set it in the **Parameters** panel. To add one, wire an image node or a Pack in between in the Patch tab |
| **level** (per layer, per group) | The layer's opacity in its Mixer; a group's is its Mixer's Master. Drag it, or double-click to type |
| Autopilot | Shows the Mixer's autopilot mode. Set it on the Mixer: it can launch the next or a random column by itself every N beats or when the longest clip ends |
| Beat | The deck's clock position |
| **Edit clips** | Turns each clip into its fields: label, launch mode, length and its own transition. Clips, columns and Stop do not launch while it is on |

Launching is live, not an edit: a launch, a stop, a one-shot or flash returning and an autopilot
step take no undo step and do not mark the project as having unsaved changes, so Undo in a show
never takes back a launch. What plays is the live value of each layer's `target` parameter.
**Save** stores what plays into `target` (as it stores mapped values), so the project reopens on
the same clips; during a held flash or a one-shot it stores the clip the layer returns to. If you
change a layer's `target` yourself (in Parameters, with Undo or Redo, or through the assistant
or a cue), your change plays and the Stage lets go of that layer, also when it sets the clip
that was already stored. Save's own step is listed in Undo as "Store mapped values"; undoing it
puts the stored values back and does not change what plays.

The crossfader and master sliders are ordinary edits of the Mixer: one undo step per drag. A
fader that follows a channel or an expression (the crossfader, the master or a level) shows
what it reads and cannot be moved in the Stage tab; change it in Parameters, where its binding
is.

### Clip pictures

Every clip's cell shows a small picture of the clip. A clip that plays is drawn as it plays.
A clip that does not play shows a still: what it last put out. When the Stage tab first shows
a deck, clips that do not play are cooked three times, half a second apart, for a still, one
clip in a frame, so a movie's first frame or a shader that was still compiling gets in. After
every edit of the patch they are cooked once more. Apart from that they do not cook until they
are launched. A clip with memory (a feedback loop, a simulation) moves on by one step at each
of these cooks. A clip that passes through an AI node
is never cooked for a still, because a request there costs time or money: its picture is what
it last showed. The pictures are made only while the Stage tab is on screen.

### Launch modes, transitions and timing

Set these on the Layer node:

- **Transition**: `cut`, `fade` or `wipe`, and **Transition Length** in beats or seconds.
- **Quantise**: `off`, `beat` or `bar`. With a clock wired into the layer's `clock` input (for
  example a [Beat](../operators/sig/beat.md) node), a launch waits for the next beat or bar.
  Without a clock the layer assumes 120 BPM for transition lengths and switches at once.
- **Slots**: one line per clip, `slot,mode,beats,label`. The modes are `trigger` (the default),
  `toggle` (launching again stops it), `flash` (plays while you hold the cell) and `one_shot`
  (plays for its length in beats, then returns). Example: `2,one_shot,4,Strobe hit`.
- **A clip's own transition** goes after its mode in the same line: `2,one_shot/cut,4,Strobe
  hit` cuts to that clip on a layer that fades, and `3,trigger/fade/0.5,0,Clouds` fades it in
  over 0.5 (beats or seconds, the layer's Transition Unit). Without a length the layer's
  Transition Length is used. The layer uses a clip's own transition when that clip is launched.
  Stopping the layer, and clips without one, use the layer's Transition.

You can also set a clip's label, mode, length and transition in the Stage itself: turn on
**Edit clips** and each clip shows a label field (empty: the source node's name), a mode menu,
a length in beats and a transition menu (the layer's, or a cut, fade or wipe of its own, with
its length; 0 means the layer's Transition Length, in the field and in a line written by
hand).
Tab moves between the fields, so the keyboard reaches all of them. A label is stored when you
press Enter or leave the field (Escape cancels); each change is one undo step and edits the same
`slots` text, keeping its other lines and comments. A one-shot with length 0 plays 4 beats; the
autopilot's "after clip end" also reads the length.

Clips that are not showing do not cook, so a clip with memory (a feedback loop, a simulation)
pauses while hidden, but for the few cooks for its picture while the Stage tab is on screen
(see Clip pictures above).

### Movie clips and legato

A movie clip is a [Movie In](../operators/img/movie_in.md) node wired into a layer's slot,
directly or through effects. Its **On Launch** setting says what it does when its clip is
launched:

- `restart` (the default): the movie starts at its Cue. With Quantise it starts on the beat
  or bar the layer switches on; while the clip is queued the movie waits at Cue.
- `continue`: the movie goes on from where it was when it was last shown.
- `run_on`: the movie plays as if it had never been hidden.

**Legato** is a setting of the layer: a checkbox in the layer's row of the Stage tab, and the
Layer node's Legato parameter. With it on, a clip launched over a playing clip takes over its
place in time: a movie that restarts On Launch plays as if it had been launched together with
the clip before it. Several movies of the same length, or one movie with different effects,
then follow on from each other without a jump. The place in time counts from the first launch
of an unbroken run of clips on that layer, so it holds through a clip that is no movie. After a
stop the next clip starts afresh. [`examples/movie-deck.lasair`](../../examples/movie-deck.lasair/)
has a layer of each kind.

On Launch also works outside the Stage: a movie you view again restarts, continues or runs
on in the same way, once nothing has read it for more than a tenth of a second. A movie
behind a Switch is read all the time, so it runs on whatever its setting.

What to know:

- Legato moves movies only. A generator or a simulation keeps the show's time.
- All of this holds on every deck of the project and in its groups, not only on the deck the
  Stage shows, and showing another deck neither restarts nor moves a movie. A deck inside a
  Pack is left out: its movies only notice being hidden.
- A deck that nothing shows or reads does not run. When it is shown again, a movie that
  restarts On Launch is where it would have been since its clip was launched; if the clip was
  never launched (the project opened with it), the movie starts at its Cue.
- A movie wired into two clips, of one deck or of two, follows the clip launched last. While
  one of them is on screen the movie never waits for the other.
- A clip pressed again while it fades out restarts one frame after its launch.
- Pressing the clip that already plays does not restart it.
- On a layer whose Target follows a channel or an expression every clip is read all the
  time, so its movies do not notice being hidden; a movie that restarts does so one frame
  after its clip appears.
- These are the app's doing, like launch modes. In an offline render a movie's position
  follows the render's time ([chapter 13](13-command-line.md)).

Autopilot, one-shot returns and flash releases are app behaviour. They do not run in an offline
render ([chapter 13](13-command-line.md)).

### The media bin

Under the clip grid the Stage shows the **Media Bin**: images made by batch runs. Select one
and press **Use as clip**, or drag it onto an empty cell. See
[chapter 12](12-batch-media-bin.md).

## Timeline: keyframes and cues

The Timeline animates parameters over time and fires cues. It is a view over the same graph. It
owns no media. Full reference: [`docs/timeline.md`](../timeline.md). Try it with
[`timeline-show`](../../examples/timeline-show.lasair/).

### Keyframes

1. Select a node in the Patch.
2. In the Timeline, use **Key at playhead**, pick a parameter, and add a key. The key holds the
   parameter's current value, snapped to a frame.
3. Move the playhead (click or drag the ruler), change the parameter, and add another key.
4. Press **Play** (or Space over the tracks).

Right-click a key to choose how the curve leaves it: `step`, `linear` or `bezier`. Drag a key to
move it in time. Delete or Backspace removes it.

A track writes a **live value**. It wins over a binding, an expression and the stored value, but
it is not an edit: it takes no undo step and it is never saved into the parameter. **Stop**
clears every live value the timeline set.

### Cues and markers

- A **marker** is a named point in time.
- A **cue** fires actions when the playhead reaches its time: `set` (change a stored value, one
  undo step), `live` (hold a live value until Stop) and `launch` (play a Stage slot on layers).
- A **manual cue** has no time. It fires when you press **Go**.
- A cue can have a **condition**, written like an expression, for example
  `op('beat1')['beat'] > 0`.
- **Drive / Follow Stage**: in *Drive*, cues launch Stage clips. In *Follow*, launches on the
  Stage move the cue list.

### Recording a set

**Record Stage**, the disc in the Timeline's transport and in the top row of the Stage tab,
writes what you play on the Stage into the timeline. Click it, play, and click it again (or
press Stop). The take is one undo step: a track on each layer's Target with a key each time
the layer changed what it plays. Press Play and the timeline plays the set, in the app and in
`lasair render`. Recording again over the same stretch replaces what was there. The crossfader,
the master and the levels are recorded too, each from the moment you move it in the take: the
timeline leaves a fader you moved alone until the take ends (or the loop wraps, or the
playhead jumps), and a fader you did not move keeps its track. A take reads every deck in the
project, not only the one the Stage shows, and a layer whose Target follows a channel is
recorded as the clips it played: its track then has the layer while the timeline plays, and
Stop gives it back to its channel. The details are in
[`docs/timeline.md`](../timeline.md#recording-the-stage);
[`movie-deck`](../../examples/movie-deck.lasair/) has a recorded set with a fade.

### Clock and timecode

The Timeline can run on its own clock, or **Chase** a **Timecode In** node that reads MIDI
timecode (MTC) or LTC. It locks within a few frames, freewheels through short dropouts, and
takes an offset in seconds.

The timeline is saved as `timeline.toml` in the project folder when you save.

## Outputs: projectors and screens

The **Outputs** tab edits the slices, warps, masks and soft edges of **Window** nodes. It is
covered in [chapter 7](07-live-io.md#outputs-projectors-and-mapping).

## Perform mode: your own interface

You can build an interface for a patch out of nodes and show it alone on the screen.

1. Add a **Panel** (CMP) and some widgets: **Button**, **Slider**, **XY Pad**, **Field**,
   **List**. Wire each widget into the Panel. A Panel takes up to 64: each time you wire one in,
   the next free input appears.
2. Make parameters follow the widgets' channels, as they follow any channel
   ([chapter 5](05-expressions-bindings.md)).
3. Select the Panel: the Viewer shows the interface, and you can use it there.
4. Choose **View > Perform Mode** (Ctrl/Cmd+Shift+P). The window goes full screen and shows
   only the Panel. **Esc** comes back.
5. Or choose **View > Panel Window**: the Panel opens in a window of its own, for a second
   screen, and the editor stays. Open it before the show starts, as opening a window can cost
   the picture a frame or two.

Moving a widget is not an edit: there is no undo step, and **Save** stores where the widgets
are. A MIDI or OSC mapping to a widget's Value moves it on screen. Full reference:
[`docs/perform.md`](../perform.md). Try it with `examples/perform-panel.lasair`.

## Kiosk mode

For a show, run the app full screen with only the Viewer. See
[chapter 10](10-shows-reliability.md#kiosk-mode-and-the-supervisor).
