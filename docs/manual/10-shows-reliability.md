# 10. Shows and reliability

This chapter is about taking a patch from your laptop to a stage, a gallery or a degree show,
and keeping it running.

## Saving and project folders

Lasair saves a **project folder** that ends in `.lasair`. Everything in it is plain text
with stable IDs, written in a fixed order. That makes projects easy to keep in Git and to
compare ([chapter 11](11-collaboration.md)).

| File or folder | What it holds |
|---|---|
| `project.toml` | Name, description, resolution, [bit depth](07-live-io.md#16-bit-images-and-hdr), AI settings |
| `networks/main.toml` | The patch: nodes, wires, parameters |
| `timeline.toml` | The Timeline (only if you used it) |
| `mappings.toml` | MIDI and OSC mappings (only if you made any) |
| `agent.toml` | Show Lock settings (only if you made one) |
| `media/` | Movies, sounds and images the project uses |
| `kernels/`, `ops/`, `fixtures/`, `batch/`, `comfy/`, `packs/` | Your kernels, Python operators, DMX fixture types, batch wedges, imported ComfyUI workflows, and the Packs the project uses |

The Finder may show the folder as one file: right-click it and choose **Show Package Contents** to
look inside.

Use **File, Save** (Cmd/Ctrl+S), **Save As** (Cmd/Ctrl+Shift+S), **Open Project** (Cmd/Ctrl+O)
and **New Project** (Cmd/Ctrl+N). The app asks first before it replaces a project that has unsaved work.
**File, Open Recent** lists the last 10 project folders you opened or saved. If you choose one
that is no longer there, Lasair says it could not open it and drops it from the list. **Clear
Recent** at the end of the list empties it.

### Settings and the window layout

**File, Settings** (Cmd/Ctrl+,) holds what Lasair keeps for your user account, not in any
project: the interface scale (applied when you let go of the slider), wire type labels, whether a mouse
wheel pans the canvas instead of zooming it (for touchpads that scroll like a wheel), whether
OSC and OSCQuery listen on this computer only, the AI assist state (changed in the AI Hosts
window), and the recent projects (remove one, or clear them all). Each change applies at once.
They are kept in `ui.toml` in your Lasair settings folder, which the window names at the bottom.

The window layout is kept there too: which tabs are in which panel, the panel sizes, and the
main window's size, place and (on Windows and Linux) maximised state. It is written a second
after you stop moving things, and restored the next time Lasair starts. If the saved place is
on a screen that is no longer connected, the window opens on the main screen; if the saved
panels do not fit this version of Lasair, you get the default layout. **Reset window layout**
in Settings puts both back as a new user has them. Kiosk mode neither reads nor writes the layout.

### Help

**Help, Manual** opens this manual on the project's website in your browser (the installers do
not include it). **Help, Keyboard Shortcuts** lists the keys. **Help, About Lasair** shows the
version, the licence (MIT OR Apache-2.0), the GPU in use and where the third-party notices
file is (`THIRD-PARTY-NOTICES.txt`, beside the app on Windows, in `Lasair.app/Contents/Resources`
on macOS).

### Frame rate and dropped frames

The menu bar shows the frame rate and a count of dropped frames, for example `60 fps · 0
dropped` (`idle` when nothing is moving and Lasair draws only when needed). A frame is dropped
when Lasair is showing something that moves and a 1/60 s frame slot passes without a new
frame: a 50 ms gap counts 2. Pauses over a second (a hidden window, sleep) are not counted.
Click the readout to start the count again; point at it for the same explanation.

A node you add while a show runs does not hold the picture up while its shader compiles. For
a frame or two (longer on Windows, where compiling is slower) an effect on one picture shows
that picture unchanged, and then its own. An operator with no image input, or with several (a
mixer, a Stage layer, a Window), shows nothing until it is ready. The
operators of a project are compiled when it opens, so a Stage clip is ready before you launch
it for the first time.

Point and mesh operators are compiled the same way. One that is not ready yet keeps the
geometry it had (none, if it is new), and so does every point or mesh operator after it in the
chain: a simulation waits for its real starting points and does not begin from an empty or
half-made input. A 3D Render draws what is ready. Splats are the one thing compiled later:
the first time a Render draws them it shows the rest of the scene for a frame or two, then
the splats.

### A save is all or nothing

A save first writes the files it changes into `.cache/saving/` inside the project folder, then
puts them all in place. If Lasair or the computer stops in the middle, the project holds
either what was there before the save or everything the save wrote, never a mix: a save cut
short before its files were all written leaves the project as it was, and one cut short while
putting them in place is finished the next time the project is opened. `.cache/` is left out of
Git, so this folder never shows in a commit.

### Autosave and recovery

While a project has unsaved changes, Lasair writes a copy of it every 30 seconds, in the
same text format as a saved project. It never replaces your saved project:

- a saved project's copy goes in `.cache/autosave/` inside the project folder (`.cache/` is
  left out of Git);
- an untitled project's copy goes in the `autosave` folder of your Lasair settings folder
  (`%APPDATA%\Lasair` on Windows, `~/Library/Application Support/Lasair` on macOS).

The copy is deleted when you save, when you choose **Discard changes**, and when you quit
normally. If Lasair crashes, it stays. The next time you open that project (or start Lasair
without a project, for untitled work), Lasair asks whether to recover the unsaved changes
and shows when they were written:

- **Recover** puts the changes back as unsaved changes in the same project. Check them, then
  save to keep them.
- **Discard** deletes the copy.

Until you answer, Lasair does not autosave that project, so the copy is never written over.

If the saved project changed after the copy was written (you pulled changes with Git, edited
it on another computer, or ran a command on it), the question says so: "The project on disk
has been changed since. Recover the older unsaved changes anyway?" Recovering and then saving
would replace the newer work, so choose Recover only if the copy holds work you need.

Recovered work is checked like any project you open: Python asks before it runs, files
outside the project folder ask before they are written, and changed AI settings ask for
approval in the AI Hosts window.

If a copy cannot be read, or cannot be recovered, Lasair moves it aside so it is kept and
nothing writes over it. The message names where it went, for example
`.cache/autosave-unreadable-1` in the project folder, or `autosave/<session>-unreadable-1` in
the settings folder. Look inside it or delete it yourself.

If you open the same project in a second Lasair window, only the first window autosaves it.
The second says that the project is open in another Lasair window and does not autosave.
Kiosk mode does not autosave either. After **Remove app
data** in the Storage window, untitled work is not autosaved until you restart Lasair.

Checks you can run on a project from a terminal
([chapter 13](13-command-line.md) says how to run `lasair`):

```sh
lasair check examples/stage-deck.lasair          # loads, validates, is in canonical form
lasair check --gpu examples/stage-deck.lasair    # also cooks every node for a second
lasair fmt myshow.lasair                         # rewrite in canonical form after editing by hand
```

## Exporting a show

A show that uses files from all over your disk will break when you move it to another
computer. **Show export** fixes that. It makes one portable folder with every file the show
needs copied inside, and every path rewritten to be relative.

```sh
lasair export-show shows/opening.lasair dist/ --zip
# dist/opening.lasair/       the bundle (a project folder)
# dist/opening.lasair.zip    the same, zipped

lasair verify-show dist/opening.lasair --gpu     # run this on the receiving computer
```

What it does:

- Loads and checks the project first. The original is never changed.
- Copies every file named by a node from outside the project into `media/`. For a numbered
  point sequence (`$F` in the file name) it copies every frame, and prints how many files and
  how large.
- **Stops and lists every missing file** (with its node and parameter) rather than making a
  broken bundle.
- Writes `bundle.toml` listing every file with a SHA-256 fingerprint and every node that
  needs a capability the other computer may not have (for example Spout or Syphon), with
  what stands in for it.
- **Model files are never put in a bundle.** The receiving computer downloads them through the
  Models window.

`verify-show` checks that every path is relative and exists with exactly the right capital
letters (Windows and macOS ignore case but some systems do not), that every fingerprint
matches, and that the project loads. Details: [`docs/show-export.md`](../show-export.md).

Not covered: file paths written *inside* shader or Python files. Keep those files in the
project folder.

## Kiosk mode and the supervisor

For an installation or a performance, you want the app full screen, with no menus, and
restarted automatically if anything goes wrong.

```sh
lasair run examples/audio-reactive-feedback.lasair --kiosk
```

**Kiosk mode** opens the app full screen, with no window frame and no cursor. It shows only the
Viewer, with no menu and no editor panels. Output windows from Window nodes open as usual.

If the installation has a screen people use, add `--perform`: the app shows the project's
Panel in place of the Viewer, with the cursor
([chapter 3](03-views.md#perform-mode-your-own-interface)). Or add `--panel-window`: the Viewer
fills one screen and the Panel opens in a window of its own, for the operator's screen.

Nobody can answer a question in a kiosk, so it quits without asking about unsaved changes. If the project has Python of its own, add
`--allow-python-ops`; if it writes files outside its folder, add `--allow-file-writes`. Do so only
for projects you trust.

`lasair run` is the **supervisor**. It starts the app and watches it. It restarts the app if:

- the app **crashes** (exits with an error or is killed), or
- the app **freezes**: it stops giving a heartbeat for 15 seconds (the first heartbeat is allowed
  90 seconds, for loading the project and compiling shaders).

If you quit the app normally, the supervisor does not restart it. If the app fails too many
times in a row (10 by default), the supervisor gives up. The wait between restarts doubles each
time, from 1 second up to 60. A run that lasts a minute counts as healthy. Every launch, failure
and restart is logged with a time in `<project>/.cache/restarts.log`.

More options: `--max-restarts`, `--restart-delay`, `--heartbeat-timeout` and `--startup-grace`
(chapter 13). Details and limits: [`docs/run.md`](../run.md). The supervisor cannot see a hang
inside a background worker (the picture keeps drawing and the heartbeat continues), or a window
the system has stopped drawing.

You can also start the app yourself: `lasair-app project.lasair --kiosk`.

## Crash isolation and the Output Governor

Two design rules keep a show alive:

- **Slow things run elsewhere.** AI models run in a separate AI Host program. Python, mesh
  building, file and network access run on worker threads. The picture is never made to wait
  for them. If a host crashes, the supervisor inside the app restarts it and the picture
  carries on.
- **The Output Governor** keeps AI nodes producing frames at the project's frame rate even when
  the model is slower (`hold`, `blend`, `flow` or `passthrough`; see
  [chapter 8](08-ai.md#the-output-governor)).

Python expression results arrive one frame late for the same reason.

## Soak testing

A **soak test** runs a show for hours to find memory leaks and slow-downs. The target is a 24
hour run with no leak over 100 MB and no frame spike over 50 ms. `lasair soak` runs it headless
and writes a report ([`docs/soak.md`](../soak.md)).

## Testing a set for dropped frames

A **show test** plays a scripted set in the app and counts the frames the show drops:

```sh
lasair show-test my-show.lasair --minutes 10
```

It opens your project with its output windows and plays a script you write
(`show-test.toml` in the project folder): column and clip launches, parameter moves and OSC
and MIDI messages at set times, repeated until the time is up. It can also listen for the show's
Art-Net, as a stand-in for your lights. The run passes when no frame was dropped, no node had
an error and the DMX kept arriving. The report names each dropped frame and the script step
before it. The script format and the report are in [`docs/show-test.md`](../show-test.md);
[`examples/test-set.lasair`](../../examples/test-set.lasair/) is a full set with its script.

Lasair also keeps its own checks on frame-time memory use: the work done on every frame is
tested to allocate nothing after warm-up.

## Before a show: a checklist

1. Export the show with `export-show` and run `verify-show --gpu` on the show computer.
2. Download any AI models there first (the venue may not have internet).
3. Decide Sovereign mode: leave it on unless you need the cloud, and set a spend cap if you do.
4. Make a Show Lock allow-list ([chapter 9](09-assistant-agents.md#show-lock)) if people other
   than you may touch the controls.
5. Map your controllers ([chapter 7](07-live-io.md#midi-and-osc)) and save.
6. Start with `lasair run ... --kiosk`.
7. Keep a copy of the working project.
