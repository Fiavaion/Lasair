# 7. Live input and output

This chapter is about connecting Lasair to the world: sound, controllers, other software,
lights, and projectors.

All of the input and output nodes do slow work on their own threads, so a busy device never
stops the picture.

## Audio

| Node | What it does |
|---|---|
| [Audio In](../operators/sig/audio_in.md) | Live sound from an input device (the default one, or `test-tone`) as audio channels |
| [Audio File In](../operators/sig/audio_file_in.md) | Plays a WAV file |
| [Audio Out](../operators/sig/audio_out.md) | Plays audio channels on an output device |
| [Spectrum](../operators/sig/spectrum.md) | Turns audio into frequency bands and a level |
| [Envelope](../operators/sig/envelope.md) | Follows the loudness of the sound |
| [Onset](../operators/sig/onset.md) | Detects hits |
| [Beat](../operators/sig/beat.md) | A tempo clock with `beat`, `bar` and pulse channels; tap tempo, nudge, resync, MIDI clock in and out, [Ableton Link](#ableton-link) |

To make a picture follow sound: add Audio File In (or Audio In), wire it into Spectrum, then
**bind** a parameter to one of Spectrum's bands (chapter 5). The Learn quest
[Make a picture follow sound](../../learn/quests/02-audio-reactive.toml) does exactly this and
builds a feedback loop on top. Finished examples:
[`audio-reactive-feedback`](../../examples/audio-reactive-feedback.lasair/),
[`beat-clock`](../../examples/beat-clock.lasair/).

## MIDI and OSC

Any number, toggle, menu, colour or vector parameter can follow a MIDI control or an OSC
address. A **mapping** sets a live value: it wins over the binding, expression and stored value
while the control moves, and it is not an edit (no undo step). Reference:
[`docs/mappings.md`](../mappings.md). The Learn quest
[Control it with MIDI or OSC](../../learn/quests/07-mapping.toml) takes about 12 minutes.

**Learn a mapping:**

1. Right-click a parameter's name in the Parameters panel and choose **Learn MIDI/OSC**. (For a
   colour or vector choose a component, or **Learn all components**.)
2. Move a knob, fader or pad, or send an OSC message. The first control that arrives becomes
   the mapping, and the Mappings window opens.

A dot before the parameter name shows it is mapped (blue) or waiting for a control (amber).

**View, Mappings** lists every mapping. For each one you can set the input range, the output
range (reverse it to invert), a curve (linear, exponential or stepped) and a mode:

- **absolute**: the control's position sets the value;
- **toggle**: each press flips between the two ends;
- **momentary**: the high end while held;
- **relative**: an endless encoder adds steps.

**Pick-up** (soft takeover) makes a control do nothing until it reaches the parameter's current
value, so a fader does not make the value jump. The **input monitor** shows the last 64 MIDI and
OSC messages.

**Where OSC is received.** Lasair listens for OSC only while the project has an OSC mapping, a
learn is waiting, OSCQuery is on, or you turn on **Listen** in the Mappings window (this session
only). The window shows the address and port it listens on. By default that is every network
interface, so a phone or controller on the network can send; tick **This computer only** to
listen on 127.0.0.1 instead. That choice is yours, not saved in the project.

Saving stores the value each mapping last wrote as the parameter's value, so the project
reopens looking the way your controls left it. Mappings are saved in `mappings.toml`.

If you change a mapped parameter yourself in the Parameters panel, your value wins. The control
has the parameter again as soon as you move it (with pick-up, once it reaches your value).

### A pad grid for the Stage

A controller with a grid of pads can launch the Stage's clips. Each row of pads is a layer of the
Stage tab, top first, and each column a clip.

1. Open **View, Mappings** and unfold **Pad grid (Stage)**.
2. Tick **Launch the Stage's clips from a controller's pads**.
3. In **Device** type part of your controller's name. (Left empty, any controller plays the grid,
   but its pads do not light up.) Set the number of **Layers** and **clips** your pads cover.
4. Press **Learn first pad**, then the pad for the top layer's first clip.
5. Press **Learn next row**, then the pad below it.

A press is a click on the clip, so launch modes and quantise apply. The pads light up for clips,
queued launches and what plays. Buttons round the pads can launch columns, stop layers and page
the pads to more layers and clips: press **Learn** beside **Column buttons**, **Stop buttons**,
**Stop all** or **Page up**, **down**, **left** or **right**, then the button. Details:
[`docs/mappings.md`](../mappings.md#a-pad-grid-for-the-stage).

### Other nodes and OSCQuery

**Other nodes:** [MIDI In](../operators/sig/midi_in.md) and
[MIDI Out](../operators/sig/midi_out.md); [OSC In](../operators/sig/osc_in.md) and
[OSC Out](../operators/sig/osc_out.md); [Input Devices](../operators/sig/input.md) (mouse over
the Viewer, keyboard, gamepads); [Timecode In](../operators/sig/timecode_in.md) (MIDI timecode
or LTC).

**OSCQuery.** Turn it on in the Mappings window (or start the app with `--oscquery`). Other
software on your network can then discover every parameter, read it and set it by OSC at
`/<node name>/<param>` on the project's OSC port (default 9000). Lasair announces itself over
mDNS (not with **This computer only**).

Notes: unless **This computer only** is on, the OSC socket and OSCQuery listen on every network
interface, so your firewall may ask about them. On
Windows a MIDI input can be open in only one place at a time.

## DMX and lights

Lasair sends DMX512 over Ethernet, as Art-Net or sACN. Two nodes do it:

- [DMX Out](../operators/sig/dmx_out.md) sends channels (0 to 1) to the slots of one universe.
- [Pixel Map](../operators/img/pixel_map.md) samples regions of a picture for fixtures and LED
  pixels through a **patch file**, and can send every universe itself.

The patch file is a short text file that says where each fixture lives on the picture, which
universe and address it uses, and what type of fixture it is. Built-in fixture types include `rgb`,
`rgbw`, `pixel-grb` (WS2812), `pixel-rgbw`, `moving-head` and `moving-head-16`. You can add your own
in the project's `fixtures/` folder. Full guide: [`docs/dmx.md`](../dmx.md). The Learn quest [Drive
lights over DMX](../../learn/quests/08-dmx.toml) takes about 20 minutes. Example:
[`pixel-map`](../../examples/pixel-map.lasair/).

DMX trails the picture by one or two frames. Values are 8-bit unless the fixture type lists fine
channels (such as `pan_fine`), which make them 16-bit; for smooth fades from a picture, use them in
a 16-bit project. **16-bit** on DMX Out does the same for channels. You can test without lights: any
Art-Net or sACN monitor on the network, or on your own computer with Host `127.0.0.1`, shows the
output.

## Sharing pictures with other software

[**Share Out**](../operators/img/share_out.md) publishes a picture to other programs on the same
computer. [**Share In**](../operators/img/share_in.md) receives one.

| System | Uses |
|---|---|
| macOS | Syphon (needs the Metal backend, the default) |
| Windows | Spout (needs the DirectX 12 backend, the default) |

Elsewhere the nodes report an error. Receivers get an 8-bit picture at the input's size. Name
a Share Out something unique so the right sender is picked. Example:
[`texture-sharing`](../../examples/texture-sharing.lasair/).

## Pictures over the network: NDI

NDI® carries pictures between computers on the same network: to a video mixer, a recorder, a
media server, or another copy of Lasair. It works with every program and device that speaks NDI.
NDI® is a registered trademark of Vizrt NDI AB; see [ndi.video](https://ndi.video).

1. Install the **NDI runtime**, a free download from NDI:
   [macOS](https://ndi.link/NDIRedistV6Apple), [Windows](https://ndi.link/NDIRedistV6). Lasair
   does not include it. You need not start Lasair again.
2. To send, wire a picture into [**NDI Out**](../operators/img/ndi_out.md) and give it a
   **Name**. The panel shows the full name others see, for example `STUDIO-MAC (Lasair)`.
3. To receive, add [**NDI In**](../operators/img/ndi_in.md) and pick a **Source**. The list
   fills over the first few seconds.

macOS may ask whether Lasair may find devices on your local network. Allow it, or no sources
appear. Use a wired gigabit network for a show: a 1080p picture at 60 frames a second takes about
150 megabits a second. Pictures are 8-bit, and NDI's sound is neither sent nor received. More:
[`docs/ndi.md`](../ndi.md). Example: [`ndi`](../../examples/ndi.lasair/).

## Ableton Link

Ableton Link keeps programs on the same network in time: they share a tempo, beats and bars. It
is an optional plugin, a download of its own beside the app's.

1. In the Finder choose **Go, Go to Folder...** and open `~/Library/Application Support/Lasair`.
   Make a folder called `Plugins` there if there is none.
2. Copy `liblsr_plugin_link.dylib` from the download into it, and start Lasair again.
3. Add a [Beat](../operators/sig/beat.md) and set its **Source** to `link`. Wire it into your
   layers' `clock` inputs, or bind parameters to its channels.

Changing **BPM** or tapping **Tap** changes the tempo for everybody. Turn on **Start/Stop Sync** to
hold the beat while the others are stopped; Lasair follows, and does not start or stop them.
Renders run at the Beat's own BPM. What to do if macOS refuses the plugin, and the rest:
[`docs/link.md`](../link.md).

## Movies, stills and recording

- [Movie In](../operators/img/movie_in.md) plays HAP, HAP Alpha, HAP Q and HAP R `.mov` files
  (decoded on the GPU), PNG/JPEG stills, and other video such as H.264, H.265 and ProRes. HAP
  costs the least to play, so use it when many movies run at once.
- The Viewer has **Record**. Pick a codec in the menu beside it: ProRes (422, 422 HQ, 4444
  with alpha) for editing, HAP, HAP Alpha or HAP Q for playing back in Movie In or VJ
  software, H.264 or H.265 for small files. (The two HDR codecs are explained under
  [16-bit images and HDR](#16-bit-images-and-hdr).) Press **Record**, choose a file, and it records
  what the Viewer shows at 60 frames a second until you press **Stop**. View the Mixer to
  record a whole composition. If the computer cannot keep up, frames
  are dropped and counted in the status.
  A recording cut short by a crash or a power cut is not lost: the file plays up to about its
  last second. Some editing programs do not open a file in that state; `ffmpeg -i cut.mov -c
  copy whole.mov` turns it into an ordinary one. A recording you stop yourself is an ordinary
  file already.
- For exact, repeatable movies use an offline render ([chapter 13](13-command-line.md#render)).
- If you build Lasair from source, other video and Record need FFmpeg
  ([chapter 1](01-install.md#running-your-build)).

## Outputs: projectors and mapping

An output is a [**Window**](../operators/cmp/window.md) node. Wire your finished picture into
its `in`. It shows that picture in a window on the display you choose. Add as many Window
nodes as you have projectors or screens. Guide: [`docs/outputs.md`](../outputs.md). There is
no Learn quest for projectors yet. Example: [`two-outputs`](../../examples/two-outputs.lasair/).

Main Window parameters:

| Parameter | What it does |
|---|---|
| Enabled | Opens the window. Closing the window turns this off |
| Fullscreen, Display | Borderless fullscreen on display *n* (0 is the first) |
| Width, Height | The resolution of the mapped image. Match the display |
| HDR | Shows values above 1 brighter than white on an HDR display ([16-bit projects](#16-bit-images-and-hdr) only) |
| Test Pattern | Grid, bars, gradient or circles, to line up projectors |
| Slices | The mapping, as text |

The **Outputs** tab (next to Patch and Stage) edits the slices with your mouse. Each **slice**
takes a rectangle of your picture and places it in the output through a **warp**:

- `perspective`: a corner pin, for a keystoned projector;
- `bilinear`, `catmull_rom` (smooth, for curved screens) and `bezier` for bent surfaces;
- **soft edges** fade the overlap between two projectors so the sum stays even;
- **masks** black out areas outside a polygon.

Drag the control points over the preview. Every drag is an undoable edit. **Match display** sets
the resolution to the display's.

Limits: displays are chosen by number, not name. The show runs at the refresh rate of the display
whose window opened first, so open the output that matters most first.

## 16-bit images and HDR

A project's images are 8 bits a channel. That is enough for most work, but slow gradients and
fades can show steps. A 16-bit project has none, and can hold values above 1: light brighter than
white. Its images take twice the memory.

To make a project 16-bit:

1. Save the project and open another, or quit Lasair.
2. Open the file `project.toml` in the project folder with a text editor. (If the Finder shows the
   project as one file, right-click it and choose **Show Package Contents**.)
3. Add the line `depth = 16` under the `resolution` line, save, and open the project again.

What changes:

- **Outputs.** Each output window shows 10 bits a channel. With **HDR** ticked in the Outputs tab,
  values above 1 are brighter than white on an HDR or XDR display. The tab says what each window
  got: `8-bit`, `10-bit` or `HDR`.
- **Recording and rendering.** ProRes keeps 10 bits and PNG sequences 16, with values above 1 cut
  to white. To keep them, record with **ProRes 422 HQ HDR** or **H.265 HDR**. These two work only in
  a 16-bit project. HAP, H.264 and H.265 are 8 bits.
- **Movies and stills.** Movie In keeps the depth of 16-bit PNGs and 10-bit movies.
- **What stays 8-bit:** Syphon, and the pictures sent to and from AI models.

HDR clips from phones and cameras play in any project. An 8-bit one cuts their highlights to
white. If you want a clip's values as they are in the file, set Movie In's **HDR Source** to
`as_stored`.

Details and the cost: [`docs/outputs.md`](../outputs.md#bit-depth-and-hdr). Example:
[`deep-output`](../../examples/deep-output.lasair/).
