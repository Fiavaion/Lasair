# 1. Install and first launch

This chapter takes you from the download to a moving picture on your screen. If you want to build
Lasair from its source code instead, see [Building from source](#building-from-source) at the end.

## What you need

- A Mac with **Apple silicon** (an M1 or later). Choose **Apple menu, About This Mac**: the Chip
  line starts with "Apple". Macs with an Intel processor are not supported.
- **macOS 13 or later.** The same window shows your version.

That is all. The app brings its own Python, its video libraries and the AI Host with it. The
Windows version follows later.

You need more only for some AI features, and you can add it when you get there: packages and
models ([chapter 8](08-ai.md)), and Ollama for the Assistant
([chapter 9](09-assistant-agents.md)).

## Install on a Mac

1. On the project's GitHub page choose **Releases** and download the file whose name ends in
   `macos-arm64.dmg`.
2. Open it and drag **Lasair** onto **Applications**.
3. The disk image also has an **Examples** folder. The same projects are inside Lasair, so you do
   not need to copy it.
4. Eject the disk image and open Lasair from Applications.

**If macOS refuses to open it**, your copy has not been checked by Apple (a test build, for
example). Go on only if you trust the person you got it from: open **System Settings, Privacy &
Security**, scroll down and choose **Open Anyway**.

macOS may ask for permission the first time a project uses the microphone or looks for other
devices on your network. Allow it if you want sound input, OSC, lights or AI Hosts on other computers.
You can change your answer in **System Settings, Privacy & Security**.

## Starting the app

Lasair opens with a demo patch: noise, a kaleidoscope and a level node, animated by two
oscillators. You should see a moving picture in the **Viewer** straight away. If not, see
[chapter 14](14-troubleshooting.md).

The first time, a welcome window lies over it with three choices. **Help, Welcome** opens it again.

- **Start the lesson** opens a new project and guides you through your first patch, step by step.
- **Look at the examples** opens the Palette, which lists the example projects.
- **Look around** closes the window and leaves you with the demo patch.

## What you see

The window has a **menu bar** (File, Edit, View, Help) and dockable panels. The Patch tab (the
node canvas) is in the middle. The panels you use first are:

| Panel | What it does |
|---|---|
| **Operators** (left) | The list of node types, grouped by family. Click one to add a node. |
| **Palette** (left, a tab beside Operators) | Ready-made Packs, and the example projects. |
| **Patch** | The canvas where you place and wire nodes. |
| **Viewer** (right) | The picture of the selected node. |
| **Parameters** (right, under the Viewer) | The controls of the selected node. |
| **Platform** | What the app found: your operating system, GPU and graphics backend. The same summary is on the right of the menu bar. |

Use **View** in the menu bar to open the others, or to bring back a tab you closed: Stage,
Outputs, Timeline, Mappings, Models, AI Hosts, Storage, Learn, Diff, Merge, Assistant, Textport
and Accessibility (interface size, wire labels and keyboard keys). Tabs can be dragged to other
places.

**Opening an example.** Open the **Palette** tab, unfold **Examples** and click a name. Lasair
opens a copy, so change what you like: **File, Save** asks where to keep yours.

**Opening a project.** Use **File, Open Project...** or **File, Open Recent**, or double-click the
project in the Finder.

## Optional extras

**Shader packs.** To use ISF shaders, start Lasair from the Terminal with `LASAIR_ISF_PATH` set to
one or more folders of `.fs` files (`:` between folders; `;` on Windows). Each shader that
translates appears as an `img.isf_*` operator.

```sh
LASAIR_ISF_PATH=~/Shaders /Applications/Lasair.app/Contents/MacOS/lasair-app
```

**Command-line tools.** Offline renders, show export and the show supervisor are in a second
program called `lasair`, inside the app. [Chapter 13](13-command-line.md) says how to run it.

**Ableton Link** is a separate download: [chapter 7](07-live-io.md#ableton-link).

## Removing Lasair

First choose **View, Storage** and press **Remove app data...**. It removes the packages, settings
and keys Lasair keeps for you, and asks about the AI model files. Then drag Lasair from
Applications to the Trash. Your projects are not touched. Details:
[`docs/install.md`](../install.md#uninstalling).

## Building from source

You need this only to change Lasair itself, or to try it on a system that has no installer yet.
Everything else in this manual works the same either way.

| You need | Why | Notes |
|---|---|---|
| A computer with a recent GPU | Lasair draws on the GPU | macOS (Metal), Windows (DirectX 12). Linux needs a Vulkan driver and is best-effort. |
| **Rust** (through `rustup`) | To build the app | The exact version is pinned in `rust-toolchain.toml`; `rustup` installs it for you the first time you build. |
| **Python 3.13** (3.11 or newer works) | Lasair embeds Python for expressions, Python operators and the Textport | Must be on your `PATH`. |
| **uv** | Only for AI features | A Python package manager. See [uv](https://docs.astral.sh/uv/). |

### macOS

1. Install Xcode from the App Store, open it once, and let it finish installing its components.
   Lasair builds its Syphon picture-sharing library from source, which needs Xcode with the
   Metal toolchain.
2. Install the tools with Homebrew:

   ```sh
   brew install rustup python@3.13 pkgconf ffmpeg
   ```

   `ffmpeg` is only needed for recording and for video formats other than HAP (see below).
3. Tell the build where Python is:

   ```sh
   export PYO3_PYTHON=$(brew --prefix python@3.13)/bin/python3.13
   ```

   Add that line to your shell start-up file (for example `~/.zshrc`) so you do not have to type
   it again.
4. Get the Lasair source folder (from your lecturer, or by cloning the repository), open a
   terminal in it, and run:

   ```sh
   cargo run -p lsr-app
   ```

The first build takes several minutes. Later starts are quick.

### Windows

1. Install Rust with [rustup](https://rustup.rs). Its installer tells you if the Microsoft C++
   build tools are missing and how to add them.
2. Install Python 3.13 and tick **Add python.exe to PATH** in its installer.
3. Get the Lasair source folder, open a terminal in it, and run `cargo run -p lsr-app`.

### Linux

The app needs a Vulkan driver. On Debian or Ubuntu:
`apt install libxkbcommon-x11-0 mesa-vulkan-drivers libasound2-dev libudev-dev`.

### Running your build

```sh
cargo run -p lsr-app                                  # opens the built-in demo patch
cargo run -p lsr-app -- examples/stage-deck.lasair  # opens a project folder
cargo run --release -p lsr-app                        # same, built for speed
cargo run -p lsr-app --features ffmpeg                # with recording and more video formats
```

**Video.** Without `--features ffmpeg`, Movie In plays only HAP movies and stills, and Record is
off. The FFmpeg development files must be installed (the Homebrew `ffmpeg` and `pkgconf` above
provide them on macOS).

**AI features.** AI nodes run in a separate program, the AI Host. Set it up once:

```sh
cd ai-host
uv sync                                    # built-in test models only
uv sync --extra diffusion --extra vision   # picture diffusion and vision models
uv sync --extra stt                        # speech to text
```

**Check your build.** This loads an example and cooks every node on the GPU:

```sh
cargo run -p lsr-cli -- check --gpu examples/kaleidoscope-tunnel.lasair
```

A line starting `ok` means the project loaded and every node cooked.

Next: [your first patch](02-first-patch.md).
