# 13. Command line reference

Lasair has two programs:

- `lasair-app` is the window you have been using.
- `lasair` is the command-line tool for work that needs no window: offline renders,
  checks, show export, servers and more.

On a Mac both are inside the app. To type just `lasair`, open the Terminal and run this once, then
open a new Terminal window:

```sh
echo 'alias lasair=/Applications/Lasair.app/Contents/MacOS/lasair' >> ~/.zshrc
```

If you build from source, write `cargo run -p lsr-cli -- <command>` where this manual writes
`lasair <command>`.

`lasair --help` and `lasair <command> --help` list every option; this chapter has the ones you are
likely to need.

A **project** is a folder ending in `.lasair`. A `git:<rev>` can stand in for a project in
`diff` and `merge` (chapter 11).

One option works with every command: `--allow-file-writes`. A File Out or Mesh File Out node
writes freely inside its project folder. A path anywhere else needs your approval: in the app
that is File > Allow File Writes…; on the command line nothing can ask, so the node reports an
error and writes nothing unless you pass this option. Use it only for projects you trust.

`--allow-project-ai` is the same idea for AI settings in `render`, `bake` and `batch`: a
project that turns Sovereign mode off, sets a spend cap or names a host on another machine gets
that only if you approved it in the app for that project folder, or pass this option
(chapter 8). Otherwise the command prints a warning and keeps Sovereign mode on.

## At a glance

| Command | What it does |
|---|---|
| [`render`](#render) | Render a project offline to PNG frames or a movie |
| [`run`](#run) | Run the app under a supervisor that restarts it |
| [`serve`](#serve) | Run a project without a window and offer it over MCP, HTTP and OSC |
| [`bench`](#bench) | Run the performance suite |
| [`show-test`](#show-test) | Play a scripted set in the app and count dropped frames |
| [`soak`](#soak) | Run a project for hours and check for leaks and slow frames |
| [`check`](#check) | Check that projects load, are valid and are in canonical form |
| [`bake`](#bake) | Save one node's output: meshes or images |
| [`batch`](#batch) | Run batch wedges into the media bin |
| [`agent`](#agent) | Build a request into a project with the assistant, or run its evaluation |
| [`points`](#points) | Convert and inspect point caches |
| [`docs`](#docs) | Generate the operator reference pages |
| [`export-show`, `verify-show`](#export-show-and-verify-show) | Make and check a portable show bundle |
| [`diff`, `merge`, `merge-file`](#diff-merge-and-merge-file) | Compare and combine projects |
| [`fmt`](#fmt) | Rewrite projects in canonical form |
| [`models`](#models) | The AI model manager |
| [`ai-host`](#ai-host) | The bundled AI Host: status, start check, optional adapters |
| [`storage`](#storage) | See and remove what Lasair keeps on this computer |
| [`comfy`](#comfy) | Import a ComfyUI workflow |
| [`cloud`](#cloud) | Start and stop a Runpod AI Host |
| [`kernel`](#kernel) | Check a Kernel DSL file |
| [`isf-import`](#isf-import) | Translate ISF shaders to WGSL |
| [`registry`](#registry) | Print the operator registry as JSON |

## render

Deterministic offline render of a project to numbered PNG files or a movie. Frame *i* is cooked at
*i/fps* seconds, with a fixed step and no wall clock, so two renders of the same project on the same
computer are identical. Live inputs (audio devices, MIDI, OSC) open nothing and sit idle, and
outputs such as DMX, Share Out and NDI® Out send nothing. The render warns about each. Reference:
[`docs/render.md`](../render.md). NDI® is a registered trademark of Vizrt NDI AB,
[ndi.video](https://ndi.video).

```sh
lasair render <PROJECT> --out <OUT> [options]
lasair render examples/audio-reactive-feedback.lasair --out renders/arf --range 0-300
```

| Option | Meaning |
|---|---|
| `--out <OUT>` | A folder for `frame_000000.png`, ... (created if missing), or a `.mov` or `.mp4` file |
| `--range <A-B>` | Frames A (inclusive) to B (exclusive). Default `0-60` |
| `--fps <N>` | Frames per second. Default 60 |
| `--fixed-step` | Accepted for compatibility. The step is always fixed |
| `--node <NAME>` | The node to render. Default: the last IMG node nothing reads from |
| `--codec <C>` | For movies: `prores` (default for `.mov`), `prores-hq`, `prores-hq-hdr`, `prores4444` (with alpha), `h264` (default for `.mp4`), `h265`, `h265-hdr`, `hap`, `hap-alpha`, `hap-q` (`.mov`) |
| `--bitrate <BPS>` | H.264 and H.265 bit rate, bits per second |
| `--allow-python-ops` | Run the project's Python operators (they are code; chapter 6) |

Frames are 8-bit PNGs, or 16-bit in a [16-bit project](07-live-io.md#16-bit-images-and-hdr), which
the two HDR codecs need. Movie files need FFmpeg, which the Mac app includes.

The Timeline drives a render: cues and tracks are applied at each frame's time. The Prompt Clips of
a deck feed the AI nodes that follow it. Stage autopilot, one-shot returns and flash releases do
not run offline.

## run

The supervisor for shows (chapter 10). Starts `lasair-app`, restarts it after a crash or a
freeze, and stops it on Ctrl-C.

```sh
lasair run <PROJECT> [--kiosk] [--perform] [--panel-window] [options]
```

| Option | Meaning |
|---|---|
| `--kiosk` | Full screen, only the Viewer, no cursor |
| `--perform` | Start in perform mode: the project's Panel alone, full screen ([`docs/perform.md`](../perform.md)) |
| `--panel-window` | Open the project's Panel in a window of its own, beside the editor or a kiosk's Viewer |
| `--allow-python-ops` | Run the project's Python without asking, which an unattended show needs (chapter 6) |
| `--max-restarts <N>` | Restarts in a row before giving up. Default 10 (0 never restarts) |
| `--restart-delay <S>` | Seconds before the first restart, doubling to a limit of 60. Default 1 |
| `--heartbeat-timeout <S>` | Seconds without a heartbeat before a restart. Default 15 (0 turns it off) |
| `--startup-grace <S>` | Seconds allowed to the first heartbeat. Default 90 |

The app is looked up as `lasair-app` beside `lasair`, or at the path in the environment
variable `LSR_APP`. See [`docs/run.md`](../run.md).

## serve

Runs a project without a window at 60 frames a second and offers it to other programs
(chapter 9). The project folder is created empty if it does not exist.

```sh
lasair serve <PROJECT> [--mcp-stdio] [--http 127.0.0.1:7421] [--osc 9000] [options]
```

| Option | Meaning |
|---|---|
| `--mcp-stdio` | Speak MCP on stdin and stdout (log messages go to stderr) |
| `--http <ADDR>` | MCP (`POST /mcp`) and REST (`POST /api/tools/<tool>`) over HTTP, on a loopback address such as `127.0.0.1:7421`; requests from web pages are refused |
| `--http-token <TOKEN>` | Require `Authorization: Bearer <TOKEN>` on every HTTP request (default: the `LSR_SERVE_TOKEN` environment variable) |
| `--osc <PORT>` | Receive OSC on a UDP port, `/lsr/<node>/<param> <value>` |
| `--osc-bind <IP>` | The address OSC listens on (default `127.0.0.1`, this computer only; `0.0.0.0` takes OSC from the network, with a warning) |
| `--auto-accept` | Let the agent accept its own staged changes |
| `--scope <SCOPE>` | Extra scopes, for example `python.exec` |
| `--no-save` | Do not write accepted changes to the project folder |
| `--allow-python-ops` | Run the project's Python (chapter 6) |
| `--seconds <S>` | Stop after this many seconds (for tests) |

## bench

Runs the performance suite and writes JSON.

```sh
lasair bench [--out <FILE>] [--no-gpu] [--only <ID>]
```

`--out` writes the results to a file instead of the screen. `--no-gpu` skips cases that need a
GPU. `--only` runs the cases whose ID starts with the text you give. If you build from source, use
`--release` for meaningful numbers.

## show-test

Plays a project's scripted set in the app, with its output windows, and counts the frames the
show drops. Reference: [`docs/show-test.md`](../show-test.md).

```sh
lasair show-test <PROJECT> [--script <FILE>] [--minutes <M>] [--seconds <S>]
                           [--warmup <S>] [--out <DIR>]
```

The script is `show-test.toml` in the project folder unless `--script` names another. Without
`--minutes` or `--seconds` the run lasts 60 minutes. The report is `<DIR>/show-test.md`, with
every frame's times in `<DIR>/frames.csv` (default folder `show-test`). The command exits with
0 when the test passes, 1 when it fails and 2 when it could not start.

## soak

Runs a project without a window for hours and checks that memory does not grow and no frame is
slow (chapter 10). Reference: [`docs/soak.md`](../soak.md).

```sh
lasair soak <PROJECT> [--hours <H>] [--minutes <M>] [--cycle-seconds <S>] [--out <DIR>]
```

Without a length it runs for 24 hours. `--cycle-seconds` launches the next column of the Stage
deck every so many seconds.

## check

Loads each project, validates it against the operator registry, and checks it is in canonical
form. With `--gpu` it also cooks every node.

```sh
lasair check <PROJECTS>... [--gpu] [--frames <N>] [--allow-python-ops] [--depth 8|16]
lasair check examples/*.lasair
lasair check --gpu --frames 120 myshow.lasair
```

`--frames` is how many frames `--gpu` cooks (default 60). Python operators are listed as "not
run" unless `--allow-python-ops` is given. `--depth 16` cooks with 16-bit float images
whatever each project's own `depth` says. The command also checks Pack folders (`lasair check
packs/*/`) and batch wedges, and lists nodes that this platform cannot run.

## bake

Saves one node's output to disk with the offline engine. An IMG node gives PNG files. A mesh
(MSH) node gives mesh files.

```sh
lasair bake <PROJECT> [--node <NAME>] [--out <DIR>] [--range A-B] [--fps <N>] [--format <F>] [--sequence] [--allow-python-ops]
```

| Option | Meaning |
|---|---|
| `--node <NAME>` | Default: the last mesh node nothing reads from, else the last IMG node |
| `--out <DIR>` | Folder to write into. Default `bake` |
| `--range A-B` | Frames, end exclusive. Default `0-1` |
| `--format <F>` | Mesh format: `obj`, `ply` (default), `gltf` or `glb` |
| `--sequence` | One file per frame even if every frame is the same |

A static mesh gives one `mesh.ply`; an animated one gives `mesh_000012.ply` and so on. Only
meshes from the MSH family can be baked; point (PNT) nodes live on the GPU and give an error.

## batch

```sh
lasair batch run <PROJECT> <WEDGE> [--jobs <N>] [--force] [--allow-python-ops]
lasair batch status <PROJECT> [WEDGE]
```

`run` cooks every work item not already in the media bin. `status` shows each wedge's items, how
many are already in the bin, and where they would run. See chapter 12.

## agent

```sh
lasair agent ask <PROJECT> "<REQUEST>" [--provider ollama|openai|anthropic] [--model <M>] [--max-steps <N>] [--allow-internet]
lasair agent eval [--prompts <FILE>] [--out <FILE>] [--only <TEXT>] [--provider ...] [--model ...]
```

`ask` builds your request into the project and **accepts and saves** the changes. The default
provider is `ollama` (local) with model `qwen2.5-coder:7b`. `openai` is any server that speaks
OpenAI's protocol, at the address you give with `--base-url`. `anthropic` is opt-in, needs
`ANTHROPIC_API_KEY`, and is refused in Sovereign mode unless you add `--allow-internet`.
`--max-steps` is the number of model turns (default 40). `eval` runs the assistant's test
prompts and writes a report.

## points

```sh
lasair points convert <INPUT> <OUTPUT> [--range A-B] [--scale <X>]
lasair points info <FILE>
```

`convert` reads `.lsrpc`, `.ply`, `.csv`, `.xyz`, `.pts` or `.txt` and writes `.lsrpc`, `.ply`
or `.csv`, chosen by the output name. For a numbered sequence put `$F` or `$F4` in both names
and give `--range` (inclusive). `--scale` multiplies every position (use 0.01 to convert
centimetres to metres). `info` prints a file's point count and attributes. Reference:
[`docs/point-caches.md`](../point-caches.md).

## docs

Generates the operator reference pages in `docs/operators` from the registry.

```sh
lasair docs [--out <DIR>] [--examples <DIR>] [--check]
```

`--check` makes it fail if the saved pages differ from what the program would generate. Use it
to find out whether the pages are up to date. It does not look at this manual.

## export-show and verify-show

```sh
lasair export-show <PROJECT> <OUT> [--zip] [--no-gpu]
lasair verify-show <BUNDLE> [--gpu]
```

See chapter 10 and [`docs/show-export.md`](../show-export.md).

## diff, merge and merge-file

```sh
lasair diff <A> <B> [--project <PROJECT>]
lasair merge <BASE> <OURS> <THEIRS> [--out <DIR>] [--project <PROJECT>]
lasair merge-file <BASE> <OURS> <THEIRS> [PATH]
```

`merge` exits with 0 for a clean merge, 1 for conflicts and 2 for an error. `merge-file` is for
Git's merge driver. See chapter 11.

## fmt

```sh
lasair fmt <PROJECTS>...
```

Rewrites project folders in canonical form. Use it after editing project files by hand.

## models

```sh
lasair models list
lasair models accept <ID> [--yes]
lasair models download <ID> [--allow-internet]
lasair models verify <ID>
lasair models path [ID]
```

See chapter 8. `accept` shows the licence and asks you to type `accept`. `--yes` skips the
question for scripts.

## ai-host

```sh
lasair ai-host status
lasair ai-host check [--timeout <SECONDS>]
lasair ai-host install <EXTRA>... | --recommended [--cpu] [--allow-internet | --wheelhouse <FOLDER>]
lasair ai-host remove
```

`status` shows which local host runs (`LSR_AI_HOST_CMD`, the one bundled with the app, or a
development checkout), the extras offered, those installed and those recommended for this machine,
with the reason. `check` starts the local host and lists its adapters and built-in models.
`install` adds optional adapters' packages (`vision`, `stt`, `diffusion`, `diffusion-cuda`,
`cloud`) to the bundled host, in your user folder, from the hash-pinned versions shipped with the
app; Sovereign mode refuses the download without `--allow-internet`. `diffusion` becomes
`diffusion-cuda` (PyTorch's CUDA build) on a Windows or Linux machine with NVIDIA driver 580 or
later, unless `--cpu`; the two replace each other. `--recommended` installs `vision`, `stt` and the
diffusion build that suits the machine.
`remove` deletes every installed extra. See chapter 8 and
[`docs/install.md`](../install.md#optional-ai-adapters).

## storage

```sh
lasair storage                       # what Lasair keeps for you, with sizes
lasair storage remove <KIND>...      # packages, models, cache or settings
lasair storage uninstall             # everything; asks about the model files
```

The same as **View, Storage** in the app. Your projects are never touched. See
[`docs/install.md`](../install.md#uninstalling).

## comfy

```sh
lasair comfy import <WORKFLOW.json> --project <PROJECT> [--server host:port] [--name <NAME>]
```

Imports a ComfyUI workflow saved in API format as an operator `comfy.<name>`. Default server
`127.0.0.1:8188`. See chapter 8.

## cloud

```sh
lasair cloud runpod up --name <NAME> --image <IMAGE> [--gpu <TYPE>] [--cloud-type SECURE|COMMUNITY] [--disk-gb <N>] [--secrets <FILE>]
lasair cloud runpod status --name <NAME>
lasair cloud runpod down --name <NAME> [--terminate]
```

`up` creates (or resumes) a pod that runs the AI Host container and waits until it is
reachable. **The pod bills by the hour until you run `down`.** `down` stops it; `--terminate`
deletes the pod and its disk. Default GPU `NVIDIA GeForce RTX 4090`, default disk 50 GB. See
[`docs/cloud.md`](../cloud.md).

## kernel

```sh
lasair kernel <FILE.atk> [--target points|pixels] [--emit-wgsl]
```

Compiles a Kernel DSL file and prints its errors, bindings and parameters, or the generated
shader with `--emit-wgsl`. `--target` defaults to `pixels` for `*.pixels.atk` and `points` for
other files.

## isf-import

```sh
lasair isf-import <DIR> [--report] [--gpu] [--json <FILE>] [--out <DIR>] [--min-pass <PERCENT>] [--compile-timeout <S>] [--thumbs <PNG>]
```

Translates ISF shaders (`.fs` files, searched recursively) to WGSL. `--report` lists every
failure by kind. `--gpu` also builds each shader and cooks it for two frames.

## registry

```sh
lasair registry
```

Prints every operator's schema and capability flags as JSON.

## Exit codes and messages

Commands exit with 0 on success and non-zero on failure. Warnings go to the error stream. The
`render` command prints the graphics adapter and backend it used.
