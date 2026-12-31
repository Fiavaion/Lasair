# Panels and perform mode (FR-P6, PRD A99)

A **Panel** is an interface you build in the patch: buttons, sliders and the like that work
your project. **Perform mode** shows one Panel alone on the screen, with no menu and no editor,
for a performance or an installation with a screen people use.

Try it with `examples/perform-panel.lasair`.

## Build a Panel

1. Add a **Panel** (CMP).
2. Add widgets (CMP): **Button**, **Slider**, **XY Pad**, **Field**, **List**.
3. Wire each widget's `out` into one of the Panel's inputs. The Panel draws them in input
   order: `in1` first.
4. Select the Panel. The Viewer shows the interface, and it works there.

A Panel takes up to 64 things. In the patch it shows the inputs you have wired and one free
one; wire into the free one and the next appears. Wire a Panel into a Panel to group widgets: the
inner Panel is drawn as a framed group with its own Title and Layout. Any other channel source
wired into a Panel (an LFO, a Beat) is drawn as a readout of its channels, which you cannot
move.

| Panel parameter | Meaning |
|---|---|
| Title | A heading above the widgets. |
| Layout | `column` (one under the other), `row` (side by side) or `grid` (rows of Columns). |
| Columns | How many widgets a row of the grid has. |
| Perform Panel | Perform mode shows this Panel. |

## What a widget does

A widget is a control. Its **Value** is what it is set to, and it puts that out as a channel.
Make any parameter follow it as it would follow any channel: drag the channel onto the
parameter, or write an expression such as `op('flash')['flash']`
([`docs/expressions.md`](expressions.md)).

| Widget | Channels | In a Panel |
|---|---|---|
| Button | one: 1 while on, 0 while off | `momentary`: on while held, and for at least one frame of the show. `toggle`: each press turns it on or off. |
| Slider | one: Value, kept between Minimum and Maximum | Drag it, or type in the box beside it. Step makes it move in steps. |
| XY Pad | two: X and Y, each 0 to 1 (x to the right, y upwards) | Drag in the square. With the keyboard: click it or reach it with Tab, then the arrow keys move it. |
| Field | one: the text as a number, 0 when it is not a number. The text itself is on the `text` output | Type and press Enter. Esc leaves it unchanged. |
| List | one: the number of the chosen item, the first being 0. The item's text is on the `text` output | Click an item. Items is one item on each line. |

Each widget has a **Label** (the node's name is used when it is empty) and a name for its
channel. The Panel's own output has the channels of everything wired into it, so one wire
carries a whole Panel. Give the widgets different channel names if you use that.

A vector follows an XY Pad when it is bound to the whole node: the first channel drives x and
the second y.

## Moving a widget is not an edit

Moving a widget sets its Value as a **live value**, as a mapped controller and a Stage launch
do. That means:

- It is no undo step, and it does not mark the project unsaved. Ctrl/Cmd+Z in a show does not
  undo a move.
- **Save stores where the widgets are**, in the same "Store mapped values" step that stores
  mapped values and what the Stage plays. A saved project reopens with its widgets where you
  left them. A momentary Button is stored off, also when it is held while you save. Undoing
  that step changes the stored values back and leaves the widgets where they
  are.
- Editing a widget's Value in the Parameters panel (or by undo, the agent or a cue) takes the
  widget back: it shows the edited value.
- A MIDI or OSC mapping to a widget's Value moves the widget on screen, and so does a timeline
  track on it. Whoever set it last holds it, and Save stores a widget you moved last as you
  left it.
- A widget whose Value follows a channel or an expression shows where that puts it and cannot
  be moved.

## Perform mode

**View > Perform Mode** (Ctrl/Cmd+Shift+P) makes the window full screen and shows the project's
Panel with nothing else: no menu, no tabs, no tool windows. The widgets are larger than in the
Viewer. **Esc** comes back to the editor; while you type in a Field, the first Esc leaves the
Field. Dialogs that need an answer (unsaved changes on quit, a project's Python) still appear.

The editor's keys do nothing in perform mode: Save, Open, New, Undo and Redo wait until you are
back in the editor. Save there to keep where the widgets are; moving a widget does not mark the
project unsaved, so quitting does not ask.

Which Panel: the first one marked **Perform Panel**; with none marked, the first that is not
wired into another Panel. A project with no Panel shows a line that says so.

The show goes on as in the editor: output windows stay open, mappings and the timeline keep
running.

To start in perform mode:

```sh
lasair run my-show.lasair --perform
lasair-app my-show.lasair --perform
```

With `--kiosk` as well, the Panel is shown in place of the Viewer, the cursor stays visible and
Esc does not leave ([`docs/run.md`](run.md)).

## The Panel in a window of its own

**View > Panel Window** opens the same Panel, in the same large widgets, in a window beside the
editor. Put it on a second screen and play there while the patch stays in front of you. Close it
with its close button or from the menu. Lasair opens it where you left it, or where the system
puts it if that screen is gone.

Open it before the show starts: opening a window can cost the picture a frame or two, once.

A widget is one control wherever it is drawn: move it in the window and it moves in the Viewer.
The editor's keys (Save, Undo) work in the editor's window only, and so does a node that reads
the keyboard ([Input Devices](operators/sig/input.md)).

To open it at the start of a show:

```sh
lasair run my-show.lasair --panel-window
lasair run my-show.lasair --kiosk --panel-window
```

With `--kiosk` the Viewer fills one screen and the Panel window holds the controls. It does not
close then, as nothing in a kiosk could open it again.

## Limits

- Screen readers do not read the Panel window; they read the same Panel in the Viewer and in
  perform mode.
- A Panel is drawn with the app's own look. There are no colours, fonts or sizes per widget,
  and widgets are placed by the layout, not freely.
- Widgets inside a Pack are not drawn by a Panel outside it.
- A Field's text reaches other nodes over its `text` output (a DAT wire): wire it into the
  prompt inputs of Diffusion or Video Model, or into the `prompt` input of a Prompt Clip or LLM
  Chat, to type a prompt in perform mode
  ([`ai-live`](../examples/ai-live.lasair/) has one). A text parameter cannot follow it, so
  text reaches only operators that have a text input.
- A widget wired into two Panels, or twice into one, is drawn twice, and each follows the
  other.
