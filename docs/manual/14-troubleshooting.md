# 14. Troubleshooting and FAQ

Where to look first:

- **A node has a message under it** on the canvas. Read it. Most problems are explained there.
- **The menu bar** shows messages from the last action, and a red **GPU error** if the graphics
  card reported a problem. Click either to dismiss it. Hover for the full text.
- **The Platform tab** shows your operating system, GPU and graphics backend.
- **`lasair check --gpu <project>`** loads a project and cooks every node outside the app.
  It names what fails.
- **The log** has the app's warnings: `lasair.log`, and the log before it, `lasair.previous.log`,
  in `~/Library/Logs/Lasair` on macOS (`%LOCALAPPDATA%\Lasair\Logs` on Windows,
  `~/.local/state/lasair/logs` on Linux).

## If Lasair quits unexpectedly

At the next start Lasair offers a report of what happened. Unsaved work is offered when you open the
project again ([chapter 10](10-shows-reliability.md#autosave-and-recovery)). **Show the report**
opens its folder. The report is a text file, `crash-<time>-<number>.txt`, in the log folder: the
error, where it happened, and the last lines of the log. **It stays on your computer. Lasair never
sends it.** To help fix the fault, read the report (it can contain file and folder names), then
attach it to an issue on the project's page and say what you were doing.

A crash in the graphics driver or in a camera or sensor library can end Lasair before it can write
a report. macOS keeps its own: open Console and look under **Crash Reports**.

## Installing and starting

**macOS refuses to open Lasair, or to load the Link plugin.** For the app see
[chapter 1](01-install.md#install-on-a-mac); for the plugin see
[`docs/link.md`](../link.md#the-plugin).

**The build fails mentioning Python.** (Building from source only: an installed app brings its
own Python and ignores the one on your machine.) The app embeds Python and needs to find it. Install
Python 3.13 and make sure it is on your `PATH`. On macOS also set
`PYO3_PYTHON=$(brew --prefix python@3.13)/bin/python3.13` ([chapter 1](01-install.md)).

**The build fails on macOS about Metal or Syphon.** Lasair builds the Syphon library from
source and needs Xcode with its Metal toolchain installed. Open Xcode once and let it finish.

**The first build is very slow.** That is normal. Later builds only rebuild what changed.

**Linux: the app does not start.** It needs a Vulkan driver and the X11 or Wayland libraries at
run time. See [chapter 1](01-install.md#linux).

**The window opens but the picture is black.** Select a node whose output is a picture. The
Viewer shows the selected node. If the node has an error, it is shown under the node.

## The patch

**I cannot connect two nodes.** A wire only joins sockets of the same type
([chapter 4](04-operator-families.md#wire-types)). Start the drag on an output (right side) and
end on an input (left side). A wire that would make a loop is refused: use a Feedback node
for loops.

**I made a mistake.** Press Cmd/Ctrl+Z. Edits are undoable, including merges and the assistant's
accepted changes. Playing is not an edit: Stage launches, widgets you move in a Panel, and live
values from the Timeline and MIDI/OSC are not in the undo history.

**A parameter will not change when I edit it.** It may be driven by something else: a binding, an
expression or a Timeline track wins over the stored value. **Stop** on the Timeline clears its
values. A MIDI or OSC mapping does not stop you: your change shows, until you next move the
control.

**I cannot change anything inside a Pack.** It is locked. Press **Unlock** in the bar above the
canvas ([chapter 6](06-kernels-python-packs.md#packs-reusable-patches)).

**An expression shows an error.** Read the message at the top of the Parameters panel. While it
fails, the parameter uses its stored value. Common causes: a typo in a node name inside
`op('...')`, a node that was renamed, or dividing by zero ([chapter 5](05-expressions-bindings.md)).

**The project says it has conflicts and will not open.** It was written by a merge with
unresolved conflicts. Open it with **View, Merge, Open conflicted**
([chapter 11](11-collaboration.md)).

**A node says "not available on this platform".** The operator needs a capability your computer
lacks (for example a Windows-only sensor SDK or an NVIDIA GPU). The node's page lists its
fallback under **Platforms**.

## Performance

**The picture is slow or stutters.** Try, in this order: lower the project resolution (`resolution`
in `project.toml`) or a node's size; turn off heavy effects such as Fluid, Bloom and large Blurs;
use HAP movies where several play at once; make a 16-bit project 8-bit again if you do not need the
depth; check the AI Hosts window for hosts that are restarting. If you built Lasair yourself, build
with `--release` (`cargo run --release -p lsr-app`). `lasair bench` measures the standard cases. The
frame rate and dropped-frame count in the menu bar show whether a change helped ([chapter
10](10-shows-reliability.md)).

**An AI node is slow or delayed.** Model results are asynchronous. The Governor fills the gaps
(`hold`, `blend`, `flow` or `passthrough`). Real-time diffusion runs well on a Windows PC with
an NVIDIA GPU. On other computers route the node to such a computer (`lan:<name>`)
([chapter 8](08-ai.md)).

**The picture in an output window stops or stays black.** In the **Outputs** tab untick **Window**
and tick it again: the window closes and opens afresh. If it happens again, please report it with
the log.

## Sound, control and lights

**No sound input.** Audio In uses the default input device. Pick your microphone with the **…** menu
beside its Device parameter. The `test-tone` source is a steady tone. Speech to Text will never hear
a pause in it. macOS may also be blocking the microphone: look in **System Settings, Privacy &
Security, Microphone**.

**MIDI controller does nothing.** Open **View, Mappings** and look at the input monitor to see
whether messages arrive. Use **rescan** if you plugged it in after starting. On Windows a MIDI
input can be open in only one place at a time, so a MIDI In node on the same device may fail
after a mapping opens it.

**My pads launch clips but do not light up.** Type part of the controller's name in **Device** under
**Pad grid (Stage)** in the Mappings window. The line below the lights says where they go.

**A Beat set to `link` shows an error.** The Ableton Link plugin is not installed. The message names
the folder it belongs in ([chapter 7](07-live-io.md#ableton-link)).

**OSC does not arrive.** The default OSC port is 9000. Check the Mappings window shows the port
you expect, that the sender uses the right computer address, and that your firewall allows it.

**DMX lights do not respond.** Check the node for an error (a patch file error empties the
channels). Test with an Art-Net or sACN monitor on the network, or send to Host `127.0.0.1`.
Remember the lights trail the picture by one or two frames.

**Share In shows black.** It is black while there is no sender. Check the sender's name. Syphon
needs the Metal backend and Spout needs DirectX 12 (the defaults).

**An NDI node shows an error.** NDI Out and NDI In need the NDI® runtime, a free download that
Lasair does not include; the message has the link. Install it and wait a few seconds ([chapter
7](07-live-io.md#pictures-over-the-network-ndi)). NDI® is a registered trademark of Vizrt NDI AB,
[ndi.video](https://ndi.video).

**No NDI sources in the list.** On macOS, check that Lasair is allowed under **System Settings,
Privacy & Security, Local Network**. Both computers must be on the same network, and the firewall
must let NDI through. Many venue and guest networks block such discovery between devices.

**HDR is greyed out, or an HDR recording is refused.** Both need a 16-bit project
([chapter 7](07-live-io.md#16-bit-images-and-hdr)).

## Python

**A node says "Python operators in this project are not allowed to run"** (or "Python
expressions"). That is the safety gate. Choose **File, Allow Python...** if you trust the project
([chapter 6](06-kernels-python-packs.md#trust-python-operators-are-programs)). On the
command line add `--allow-python-ops`.

## AI

**An AI node reports no host or a missing model.** Open **View, AI Hosts** to see whether a host
is ready and **View, Models** to see whether the model is downloaded. Install the host's extras
with **AI assist** in the AI Hosts window ([chapter 8](08-ai.md)).
`lasair ai-host check` starts the local host and prints the error if it cannot start;
`lasair ai-host status` shows which host command runs. An `LSR_AI_HOST_CMD` left set in your
environment replaces the bundled host: unset it.

**Diffusion ignores my `control` or `style` picture.** Set **ControlNet** or **Style Model** too, to a
model made for the same family as **Model**. The node's status line says what is missing
([chapter 8](08-ai.md#steering-shapes-the-control-input)).

**`ai-host install` fails.** Sovereign mode refuses the download without `--allow-internet`. Behind
a proxy or without internet, use `--wheelhouse <folder>`
([`docs/install.md`](../install.md#optional-ai-adapters)). A failed install leaves the extras you
had. `lasair ai-host remove` starts over.

**A model will not download.** Sovereign mode blocks the internet. Use **Download once
anyway** in the Models window, or `lasair models download <id> --allow-internet`. You must
also accept the model's licence first.

**The Assistant or LLM Chat says it cannot reach a model.** The default is Ollama on your
computer. Install Ollama, start it and run `ollama pull qwen2.5-coder:7b`.

**A cloud host is skipped.** Sovereign mode is on, or the spend cap is $0 or has been reached.
See the badge in the menu bar and the AI Hosts window.

**A ComfyUI node says the server is not reachable.** Start your ComfyUI server. The node still
loads and cooks without it. Check the `server` parameter (default `127.0.0.1:8188`).

## FAQ

**Do I need to know how to code?** No. Chapters 1 to 5 need no code. Kernels, WGSL and Python
(chapter 6) are optional.

**Is it free?** Yes. Lasair is open source under the MIT or Apache-2.0 licence, at your option.

**Does it collect data about me?** No. There is no telemetry, and crash reports stay on your
computer. AI features only connect to the internet if you turn Sovereign mode off or choose to
download a model.

**Does it work on Windows and on macOS?** The first release is for Macs with Apple silicon
(macOS 13 or later). The Windows version follows. A few features belong to one platform (Spout
on Windows, Syphon on macOS, real-time local diffusion on a Windows PC with an NVIDIA GPU) and
each has a fallback. Linux is best-effort.

**Where are AI models stored, and are they in my project?** In a per-user folder, never in the
project or in an exported show.

**Can I use my own shaders?** Yes: WGSL, Compute, the Kernel DSL and ISF shaders
([chapter 6](06-kernels-python-packs.md)).

**Can I make a movie?** Yes: **Record** in the Viewer ([chapter
7](07-live-io.md#movies-stills-and-recording)), or `lasair render ... --out clip.mov` for an exact
one ([chapter 13](13-command-line.md#render)).

**Will my project work in a later version?** Project files are text, with a version number in
them, and changes to the format are tested for round trips. Keep your projects in Git.

**Why does an expression that names a node stop working when I rename the node?** Expressions
use node names. See [chapter 5](05-expressions-bindings.md).

**Where do I get help?** Ask your lecturer first. When you report a problem, include the output of
`lasair check --gpu <project>` and the summary shown in the Platform tab.

**Is there a user manual in the app?** **Help, Manual** opens this one in your browser. Learn mode
(**View, Learn**) has step-by-step quests that check your progress ([`docs/learn.md`](../learn.md)).
