# Changelog

What changes in each release of Lasair, newest first. The release workflow takes a version's
notes from its section here (`.github/workflows/release.yml`).

## [Unreleased]

### Windows
The first work on the Windows version (Windows 10 and 11, DirectX 12). It is not released yet.
- **The installer** brings the example Packs and FFmpeg, as the Mac app does.
- **HDR output windows** on an HDR display, as bright as the rest of the screen.
- **The Ableton Link plugin** is built for Windows too.
- The show's thread goes before the computer's other work, for steadier frames.
- **Saving** stops before it changes anything when another program holds one of the project's
  files, or a folder is on another disk, and says so. A Pack's folder that is only open somewhere
  does not stop it.

### Everywhere
- A show without an output window no longer runs ahead of a graphics card that cannot keep up.
  The editor stayed behind, memory grew and quitting took long.
- When an AI Host stops, its picture is back in a moment every time. Now and then it took five
  seconds, or two minutes when a model was being loaded.

## [0.1.0]

The first release: Lasair for Macs with Apple silicon (macOS 13 or later). The Windows
version follows (PRD A89).

### Make
- **Patch**: a node canvas with 219 operators in eight families: images (IMG), signals (SIG),
  points (PNT), meshes (MSH), materials (MAT), text and tables (DAT), compositing and panels
  (CMP) and AI. Parameters take expressions and follow channels; undo covers every edit.
- **Your own operators**: a kernel language for points and images, WGSL shaders and compute,
  ISF shaders (all 327 of the public collection import), Python operators, and Packs:
  patches reused as operators, with their own parameters, one inside another as deep as you
  need. Compute shaders show the names you give their parameters, and the whole module Lasair
  makes from your code.
- **Expressions** follow time, channels and other parameters, and the pass of a loop
  (`iteration`).
- **Images at 8 or 16 bits** a channel (`depth = 16` in `project.toml`) for smooth gradients
  and values above white. 16-bit PNGs, 10-bit movies and HDR clips from phones and cameras
  come in at their depth.

### Perform
- **Stage**: decks of layers and clips with launch modes, quantised launches, transitions,
  groups, a crossfader, an autopilot, clip pictures, and the effects of each layer and group.
  Movie clips start on their beat on every deck. A **pad grid** plays the Stage from a
  controller's pads, lights them, and pages through a larger deck.
- **Timeline**: keyframes, markers and cues with conditions, timecode chase, and recording the
  Stage's launches and faders into tracks.
- **Panels**: build an interface for a patch from sliders, buttons, pads and fields, and play
  it full screen in perform mode, or in a window of its own on a second screen.
- **Clock**: tap tempo, MIDI clock in and out, following beats in sound, and **Ableton Link**
  through an optional plugin (a separate download, GPL; docs/link.md), with its start and
  stop if you want them.
- **Control**: MIDI and OSC learn, OSCQuery, DMX and pixel mapping (Art-Net, sACN), with 16-bit
  channels.
- **Outputs**: projector windows with slices, warps, masks and soft edges; 10-bit, and HDR on
  displays with headroom. Picture sharing with other apps through Syphon, and with other
  computers through **NDI®** (docs/ndi.md; needs the free NDI runtime. NDI® is a registered
  trademark of Vizrt NDI AB, https://ndi.video).
- **Record** the viewed picture to ProRes (10-bit from a 16-bit project), H.264, H.265 or HAP
  (HAP, HAP Alpha, HAP Q), or in HDR to ProRes or H.265, and render offline to PNG sequences or movies (`lasair render`).

### AI
- AI Hosts run models on this Mac or on other machines on your network; diffusion, vision,
  video models, speech to text and chat. Models are downloaded on request, never bundled,
  each with its licence shown. Sovereign mode keeps everything on your network.
- **Diffusion** follows the shapes of a picture (ControlNet) and borrows the look of another
  (IP-Adapter) on SD 1.5 models, blends up to four prompts, takes every prompt by wire,
  and applies a LoRA.
- ComfyUI workflows import as operators. Cloud models are opt-in with a spending cap.
- The **Assistant** builds and changes patches from a description, with in-show cues and Show
  Lock; agents such as Claude Code can drive Lasair over MCP.

### Work with others
- Projects are folders of text files: readable diffs, three-way merge with a conflict panel,
  and a Git merge driver. Batch Graph makes many variations at once into a media bin.

### Learn
- A **welcome** at the first start leads into a nine-minute lesson, one of ten Learn quests that
  tick themselves as you work. A 14-chapter manual, 74 example projects, and a reference page
  for every operator.

### Known limits
- Apple silicon only; no Intel build.
- Performance targets that name an NVIDIA RTX card, and Windows-only capabilities (real-time
  diffusion on NVIDIA, Kinect capture, Spout), wait for the Windows version.
- No automatic updates: download new releases from the project's release page.
