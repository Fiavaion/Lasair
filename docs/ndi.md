# NDI

NDI® carries pictures between computers and devices on a local network: video mixers, recorders,
media servers, cameras, other copies of Lasair. NDI® is a registered trademark of Vizrt NDI AB.
Learn about it at [ndi.video](https://ndi.video).

- [NDI Out](operators/img/ndi_out.md) sends a picture as an NDI source.
- [NDI In](operators/img/ndi_in.md) receives one.

Example: [`examples/ndi.lasair`](../examples/ndi.lasair/).

## Install the NDI runtime

Lasair does not contain NDI. It uses the NDI runtime, a free download from NDI under NDI's own
licence:

| System | Download |
|---|---|
| macOS | [ndi.link/NDIRedistV6Apple](https://ndi.link/NDIRedistV6Apple) |
| Windows | [ndi.link/NDIRedistV6](https://ndi.link/NDIRedistV6) |
| Linux | the NDI SDK from [ndi.video](https://ndi.video/tools), which has `libndi.so.6` |

Until it is installed the two nodes show an error with the link; NDI Out passes its picture
through. A few seconds after the installation they start to work, without starting Lasair again.

Where it is looked for: the folder in the environment variable `NDI_RUNTIME_DIR_V6` (NDI's
Windows installer sets it), then where NDI's installers put it (`/usr/local/lib/libndi.dylib` on
macOS, `Program Files\NDI\NDI 6 Runtime` on Windows).

## Sending

- The panel shows the name others see: the computer's name, then **Name** in brackets. Give each
  NDI Out of one computer its own Name.
- Receivers get the picture at the input's size, with its alpha. Turn
  **Alpha** off for an opaque picture and less data.
- **Frame Rate** is the rate receivers are told and the most Lasair sends. A picture that does
  not change is not sent again and again, only once a second.
- A slow network or a busy computer costs pictures at the receiver, never frames of your show.
- Offline renders (`lasair render`) send nothing.

## Receiving

- Pick a **Source** from the list. It fills over the first few seconds. You can also type the full
  name, `COMPUTER (name)`; the node waits until that source appears, and finds it again when it
  comes back.
- The picture has the source's size.
- **Hold Last Picture** keeps the last one while the source is gone. Off, the node goes black.
- **Preview Stream** takes the source's small preview stream, for many sources at once.

## Limits

- 8 bits a channel both ways, also in a 16-bit project.
- No sound, no timecode or metadata, no remote control of cameras.
- NDI compresses the picture, and colours can differ by a few steps of 255. Use Share Out
  between programs on one computer.
- NDI at full quality needs about 150 megabits a second for 1080p at 60 frames a second: use a
  wired gigabit network for a show.
- Discovery uses Bonjour. Networks that block it (many venue and guest networks) hide the sources.
  macOS asks once whether Lasair may find devices on the local network.
- Tried on macOS with NDI 6.4. On Windows the plugin is built and loaded in Lasair's automatic
  tests, but has not been tried with NDI's runtime yet. On Linux it has not been run.

## How it is built

`crates/lsr-plugin-ndi` is a library of its own (MIT or Apache-2.0, as Lasair) with a small
interface that Lasair defines (PRD A14, A122). The app loads it the first time an NDI node cooks,
from the folder `LASAIR_PLUGINS` names, `Contents/PlugIns` of the app, beside the program, or the
`Plugins` folder of Lasair's settings. It opens NDI's runtime. No file of the NDI SDK is in the
repository or in what Lasair ships, and the installers never put this plugin together with the GPL
[Ableton Link plugin](link.md).

```sh
cargo build -p lsr-plugin-ndi      # from source: beside lasair-app in target/debug
```

The tests that announce a source on your network run only when asked, with NDI's runtime installed:

```sh
cargo test -p lsr-plugin-ndi -- --ignored
cargo test -p lsr-ops-img --test ndi -- --ignored
```
