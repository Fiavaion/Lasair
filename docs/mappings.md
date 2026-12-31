# MIDI and OSC mappings

Any number, toggle, menu, colour or vector parameter can follow a MIDI control or an OSC address (FR-S5). A mapping sets a **live value**: it wins over the parameter's binding, expression and stored value while the control moves, it is not an edit (no undo step), and the next frame shows it (PT-8: at most 2 frames, measured at 1 frame on an M5 Pro). Decision A54 in `PRD.md` explains the model.

## Learn a mapping

1. Right-click a parameter's name in the Parameters panel and choose **Learn MIDI/OSC**. For a colour or vector choose a component (x / red … w / alpha) or **Learn all components**.
2. Move a knob, fader or pad, or send an OSC message. The first control that arrives becomes the mapping, and the Mappings window opens.

A dot before the parameter name shows it is mapped (blue) or waiting for a control (amber; right-click to cancel). Learn picks defaults from the parameter: its range as the output range, **toggle** mode for toggles, **momentary** for pulses, a **step** curve with one level per option for menus. Note-offs are not learned (the note-on is).

## The Mappings window

**View → Mappings**. At the top: the project's OSC port and where OSC is received (address and port, "opening…", or why it cannot listen, such as a port in use), **Listen** and **This computer only** (see [Where OSC is received](#where-osc-is-received)), OSCQuery on/off with its HTTP port and address, and the MIDI inputs that are open (**rescan** opens devices plugged in since). Then one row per mapping:

| Setting | Meaning |
|---|---|
| source → target | The control and the parameter (`node.param`, `[n]` for a component). A red target means the node is no longer in the patch |
| in | The control's range (default: 0–127 for CC and notes, −8192–8191 for pitch bend, 0–1 for OSC). Values outside are clamped |
| out | The parameter values the input range maps to. Reverse it (1 → 0) to invert |
| curve | **linear**; **exponential** with an amount (above 0 starts slow, below 0 starts fast); **step** with a number of levels |
| mode | **absolute**: the control's position sets the value. **toggle**: each press (a note-on, or a CC rising past the middle of its input range) flips between the two ends of the output range. **momentary**: the high end while held, the low end when released. **relative**: an endless encoder; each message is a step added to the current value (MIDI two's complement: 1–63 up, 65–127 down; OSC: the signed step), scaled so the input range's width is one full sweep of the output range |
| pick-up | Soft takeover for absolute controls: after the parameter changed elsewhere (or on first use), the control does nothing until it reaches the parameter's value (within 2 % of the output range) or passes it |
| delete | Removes the mapping |

The **input monitor** lists the last 64 MIDI and OSC messages with their age, whether or not they are mapped.

## Where OSC is received

Nothing listens for OSC until something needs it. The OSC port opens while the project has an OSC mapping (so a project with OSC mappings receives as soon as it is opened), while a learn is waiting, while OSCQuery is on, or while **Listen** is on (to watch OSC in the input monitor without a mapping; for this session only, not saved). Opening the Mappings window alone opens nothing. The OSCQuery server runs only while OSCQuery is on.

By default both listen on every network interface, so a phone or a controller on the network can send to them; the window shows the port they listen on. **This computer only** makes them listen on 127.0.0.1: only programs on this computer can reach them, and OSCQuery is not announced over mDNS. It is your setting (kept in `ui.toml` in the app's config folder), not part of the project.

Ports are opened on a background thread, so the show never waits for them. If a port cannot be opened (another program uses it), the reason shows in red; Lasair tries again when you change the port or **This computer only** (or press **retry** for OSCQuery), not on every frame.

## Saving

Mappings are part of the project (`mappings.toml`, below) and count as unsaved changes. Live values themselves are never saved, but **saving stores the value each mapping last wrote as its parameter's value**, only in the components mappings drive (one undo step, "Store mapped values"; bindings and expressions stay), so a project reopens looking the way the controls left it. Live values from the timeline or OSCQuery are not stored. An in-show cue that sets a mapped parameter takes it from the control (`docs/agent.md`, Cues), and so do the agent's `set_param` and a change made by hand in the Parameters panel (PRD A109; not inside a Pack's definition): the live value goes, saving keeps the cue's value, and the control has the parameter again with its next move. The edit is made only after the project files were written: a save that fails changes nothing. Opening another project clears all live values.

Deleting or retargeting a mapping releases its parameter: the live value goes, unless another mapping still drives the parameter or another writer (the timeline, OSCQuery) has set it since. The timeline likewise clears on Stop only the values it still owns.

## OSCQuery

Turn on **OSCQuery** in the Mappings window (saved with the project), or start the app with `--oscquery`. Lasair then:

- answers HTTP on the OSCQuery port (default 9001) with the [OSCQuery](https://github.com/Vidvox/OSCQueryProposal) namespace: `GET /` gives one container per node and one entry per parameter with `FULL_PATH`, `TYPE`, `VALUE`, `RANGE`, `ACCESS` and `DESCRIPTION`; `GET /node/param` one entry; `?VALUE` (or another attribute) just that attribute; `GET /?HOST_INFO` the project name and OSC port;
- announces `_oscjson._tcp` (the HTTP server) and `_osc._udp` (the OSC port) over mDNS, so controller apps find it on the network;
- sets a parameter when OSC arrives at its address, `/<node name>/<param>` (all arguments for a colour or vector), on the project's OSC port (default 9000).

Text and file parameters are advertised read-only. Values are current when asked: a request makes the app publish them on its next frame. `LISTEN` (WebSocket streaming) is not offered. Each connection is served on its own thread (at most 16 at once; more are answered 503) and gets 5 seconds in all, and a request head over 16 KiB is refused (431), so a slow or broken client delays no other client and never holds up closing the project.

A value set over OSCQuery is a live value too: it holds until another writer changes the parameter or another project is opened, and it is not written back on save. Messages to one address between two frames give one write, the latest. A colour or vector sent fewer numbers than it has components holds those, and its other components keep following their binding or expression on every frame until the next message.

## `mappings.toml`

A project without mappings has no file, and opens as before. The file is text with stable IDs, written in one order, so it diffs line by line:

```toml
# Lasair mappings: MIDI and OSC controls to parameters (docs/mappings.md).
# Targets refer to node IDs in networks/main.toml.
format = 1
next_id = 2

[osc]
port = 9000
oscquery = true
oscquery_port = 9001

[[mapping]]
id = 0
source = { midi = "cc", number = 7, channel = 1, device = "nanoKONTROL" }
target = { node = 3, param = "colour", component = 0 }
input = [0.0, 127.0]
output = [0.0, 1.0]
curve = "linear"
mode = "absolute"
pickup = false

[[mapping]]
id = 1
source = { osc = "/fader/1", arg = 0 }
target = { node = 4, param = "gamma" }
input = [0.0, 1.0]
output = [0.5, 2.0]
curve = { exp = 2.0 }
mode = "relative"
pickup = true
```

- `source`: `midi = "cc" | "note" | "bend"`, `number` (0–127, for CC and notes), `channel` (1–16; leave it out for any channel), `device` (case-insensitive part of the input's name; leave it out for any device). Or `osc = "/address"` with `arg`, the argument index among the numeric arguments (0 = first).
- `target`: `node` is the node's ID in `networks/main.toml` (renaming a node changes nothing here), `param` its parameter, `component` for colours and vectors.
- `curve`: `"linear"`, `{ exp = <amount> }` or `{ step = <levels ≥ 2> }`.
- Hand-written files may leave out `input` (the source's range), `output` (0–1), `curve` (linear), `mode` (absolute), `pickup` (false), `next_id` and `[osc]` (port 9000, OSCQuery off on 9001). Unknown keys are errors.

## A pad grid for the Stage

A controller with a grid of pads can play the Stage (PRD A114). Turn on **Pad grid (Stage)** in
the Mappings window. Each row of pads is one of the Stage tab's layers, top first; each column a
clip. A press is a click on the clip in the Stage tab: its launch mode (trigger, toggle, flash,
one-shot) and the deck's quantise apply, and letting go of a held flash ends it.

- **Device** is part of the controller's name. Its notes are heard on any input whose name
  contains it, and its pads are lit through the output of that name. Leave it empty to hear
  any input, with no lights. **Channel** 0 is any channel.
- **Layers × clips** is the size of the grid (up to 16 × 16). **From layer** and **and clip** start
  it further into the deck, for a deck larger than the grid.
- The pad for layer *r* and clip *c* (counting from 0) sends note **first + r × next row + c**.
  Press **Learn first pad**, then the pad for the top layer's first clip. Press **Learn next
  row**, then the pad below it. A grid numbered from the bottom left, as many controllers are,
  has a negative next row: 16 pads sending 36 to 51 are first 48, next row −4 (the default).
- **Column buttons** launch a column, one button per column. **Stop buttons** stop a layer, one
  button per layer. **Stop all** stops every layer. Each is optional.
- **Page up** and **Page down** move the pads to the layers above or below, a whole grid at a time.
  **Page left** and **Page right** move them along the clips. They stop at the first layer or clip
  and at the last page that holds one. The column and stop buttons move with the pads. While the
  pads are on another page, the Mappings window and the Stage tab say which layers and clips they
  show. The page is not saved: it goes back to **from layer** and **and clip** when a project opens
  or a setting of the pad grid changes. A held flash ends when you let its pad go, even if you
  changed the page meanwhile.
- These buttons can send notes or CCs (the pads themselves send notes). Type a note as its number
  and a CC as `cc` and its number, such as `cc104`, or press **Learn** and then the button. In a
  list, Learn adds the button to the end. A CC button counts as pressed when its value rises from 0,
  and as let go at 0. The buttons must be on the pads' device and channel.
- **Lights** are the velocities sent for an empty slot, a clip, a queued launch and the clip
  playing. A page button is lit as a clip while there is a page that way. A CC button is lit with a
  CC. Most controllers show a velocity as brightness; some pick a colour from a palette, so
  set them to taste. Only changes are sent, and every pad is lit again when the controller is
  plugged back in.

In `mappings.toml`:

```toml
[pad_grid]
device = "pads"
channel = 10
rows = 4
columns = 4
first = 48
row_step = -4
layer_offset = 0
column_offset = 0
column_notes = [60, 61, 62, 63]
stop_notes = [64, 65, 66, 67]
stop_all = 68
page_up = "cc104"
page_down = "cc105"
page_left = "cc106"
page_right = "cc107"
lights = { empty = 0, clip = 32, queued = 64, playing = 127 }
```

Everything but `[pad_grid]` itself may be left out (the defaults above, without the optional
buttons). In `column_notes`, `stop_notes`, `stop_all` and the page buttons, a number is a note and
`"cc104"` is CC 104. A note that is a pad's is that pad, whatever the other lists say.

## Notes

- MIDI inputs open when the project has a MIDI mapping or a pad grid, a learn starts or the Mappings window opens, and stay open. On Windows a MIDI input can be open in only one place at a time, so a MIDI In operator on the same device may fail after that.
- Unless **This computer only** is on, the OSC socket and OSCQuery listen on every network interface; your firewall may ask about them the first time.
- Mappings target the main network (`networks/main.toml`). A promoted parameter of a Pack instance is a parameter of that network: Learn works on it, the control moves the parameters inside the Pack that take its value, and saving stores what it wrote on the instance. A parameter inside a Pack that is not promoted cannot be mapped ([`packs.md`](packs.md)). OSCQuery advertises the nodes inside a Pack under their own names, not the promoted parameters.
