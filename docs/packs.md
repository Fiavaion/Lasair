# Packs and nested networks

A **Pack** is a network saved as a reusable unit: a name, a semantic version, embedded help,
promoted parameters, and input and output sockets by wire type (FR-P4, PRD §5.5). A
project-local nested network is the same thing without a lock. In a network, a Pack instance
is an ordinary node of type `cmp.pack_<name>` (CMP family, PRD §6), and its parameters are the
promoted parameters. So wires, type checks, cycles, channel bindings, expressions, undo/redo and
the project file work as they do for built-in operators.

Code: `crates/lsr-core/src/pack.rs` (model, validation, flattening, lock, update, Make Pack),
`crates/lsr-format/src/pack.rs` (files, libraries), `crates/lsr-cli/src/project.rs` (`check`,
`fmt`). Shipped Packs: [`packs/`](../packs/README.md).

## The model

| Part | What it is |
|---|---|
| Network | The nodes inside the Pack, an ordinary network with stable IDs. |
| Promoted parameter | Name, label, default, optional `min`/`max`, help, and the inner parameters it drives (one or more, all of one kind). Its kind is the targets' kind; `min`/`max` may only narrow their range. Label and help fall back to the first target's. |
| Input | A name and the inner inputs it feeds (which must not be wired inside). Its wire type is theirs. |
| Output | A name and the inner output it shows. |
| Version | `MAJOR.MINOR.PATCH`. Requests: `1.2.3` (exactly), `^1.2` (compatible, as in Cargo), `*`. |
| Help | Markdown, shown in the app; `help.md` in the Pack folder. |
| Locked | A locked Pack cannot be edited inside, nor can a Pack it contains, wherever that one is opened. Library Packs are locked. |
| Derived from | For an unlocked copy: the Pack and version it was copied from. |

**Checks** (`PackSet::register`, which turns each Pack into an operator schema, in dependency
order): the inner network validates against the registry; every target and socket exists;
targets share a kind; ranges and defaults fit; names are unique; a Pack does not contain itself
(directly or through others); nesting is at most 16 deep; contained Packs are known. Errors name
the Pack and, from the CLI, the file (`packs/glow/pack.toml: Pack `glow`: parameter `amount`:
...`). Damaged files, cycles and very deep nesting are errors, never panics or stack overflows
(fuzz tests in both crates).

**Feedback.** A Pack input is a feedback input (a wire into it may close a loop) only if no path
from it reaches an output except through a feedback input inside. Otherwise a loop through the
Pack is rejected, like any cycle.

## Cooking: flattened before the cook

`PackSet::flatten` expands every instance, recursively, into the nodes inside it, and the engine
cooks that flat network. **Chosen over cooking a Pack as a unit** because the flat network uses
the existing scheduler unchanged: lazy pull, caching, feedback, bindings, expressions (native and
Python), SIG and IMG mixed, offline mode. A unit would have to re-implement all of it inside one
operator.

- Flattening runs when a network is loaded or edited, never per frame. Planning and cooking the
  flat network allocates nothing after warm-up (`crates/lsr-core/tests/pack_plan_alloc.rs`), and
  the cook order is the same every frame and every run.
- Nodes outside any Pack keep their IDs and names. A node inside instance `glow1` is named
  `glow1__blur1` (shown as `glow1/blur1`), with an ID derived from the instance path and its ID
  inside the Pack (bit 62 set). It is the same after any other edit, so operator state (feedback
  buffers, movie decoders) can survive re-flattening.
- A promoted parameter's value (a constant, a binding or an expression) replaces each inner
  parameter it drives. An unset promoted parameter takes the Pack's default.
- Inner wires and bindings are remapped. Wires across the boundary connect straight to the inner
  sockets. A binding to a Pack instance follows its first SIG output.
- In expressions, `op('name')` is renamed for the scope it was written in: inside a Pack,
  `op('red_shift')` becomes `op('aberration1__red_shift')`. At any level, `op('pulse1')['level']`
  naming a Pack instance becomes its first SIG output's node.

Known limits: `me` in a promoted expression is the inner node it drives (so `me.digits` reads
that node's number). `op('instance').par.<promoted>` does not resolve (use a binding, or read the
inner node). Renaming an instance changes its inner flat names, which resets their cook state.

## Lock, unlock, edit

- `PackSet::edit(name, edits)` applies edits inside an unlocked Pack as one undoable step; it is
  refused for a locked Pack, and rolled back if the Pack would become invalid (for example,
  removing a node a promoted parameter drives).
- `PackSet::unlock(network, path, registry)` copies the locked Pack to `<name>_local<n>`
  (unlocked, `derived_from = "name@version"`) and switches that one instance to the copy. Other
  instances are unaffected. `path` leads to the instance through the instances around it. The
  instance is a node of the Pack around it, and a locked Pack must not change, so **the unlock
  starts at the outermost locked Pack on the path**: that one and every Pack inside it on the
  path get a copy. An unlocked Pack further out is changed where it is, like any edit inside it,
  so every instance of that Pack has the copy inside. Node IDs do not change: the same nodes cook
  under the same IDs and names, and mappings, timeline tracks and node state go on.
- An unlocked Pack that a locked one contains is locked too, in every instance, for as long as
  the project has the locked one, also when no instance of that is left. Unlock gives an
  instance its own copy.
- `PackSet::relock` returns an unlocked copy's instance to the Pack it came from, keeping its
  values by the update rule below.

## Update in place

`PackSet::update(new, base, networks)` replaces a Pack across the project: every instance in
every network and inside every other Pack. It returns a report:

```text
glow 1.0.0 → 1.1.0 (compatible)
  - parameter `seed`
  ~ parameter `amount`: float 0…5 → float 0…4
  + parameter `tint`
  main/glow2: `amount`: 4.5 clamped to 4.0
  main/glow2: `seed` = 3.0 dropped: the parameter was removed
```

The safe rule for each instance's values (`fit_instance`):

- a value the new parameter accepts is kept (a constant equal to the new default is dropped, so
  the instance follows the default);
- a number outside the new range is clamped;
- anything else is reset to the new default (the parameter disappeared or changed kind), and the
  old value is in the report so it can be restored;
- wires to sockets that disappeared or changed wire type are removed; bindings to the instance
  are removed if it has no SIG output any more.

If anything fails, nothing changes. A change of major version (or of minor for 0.x) is reported
as breaking. Undo is one project-level step: keep a copy of the Packs and networks before
updating.

## Make Pack

`make_pack(network, registry, selection, name, promote, instance)` turns selected nodes into a
new unlocked Pack (0.1.0) and the edits that replace them with one instance, as one undo step:

- wires from outside become inputs (one per outside source), wires to outside become outputs
  (one per inside source); with neither, the last selected node nothing inside reads becomes
  `out`;
- `promote` lists the parameters to promote; their current values become defaults;
- a selected parameter bound to a node outside, or with an expression naming one, is promoted
  automatically and the instance keeps the binding or expression;
- outside parameters bound to a selected SIG node follow the instance;
- outside expressions that named a selected node are reported as warnings.

Flattening the result gives the original graph back (a test checks this).

`PackSet::make_pack_inside(holder, …)` does the same with nodes inside an unlocked Pack: the new
Pack is nested in it. A socket or promoted parameter of `holder` that used a selected node uses
the instance instead (the parameters it drives are promoted by the new Pack too), so `holder`
looks the same from outside and every instance of it cooks as before. The limits on nesting and
on nodes hold: if the result would pass them, nothing changes.

## Files

In a project, each Pack the project uses has its own copy:

```text
myshow.lasair/
  networks/main.toml       … type = "cmp.pack_glow", params.amount = 0.5 …
  packs/glow/pack.toml     interface and metadata
  packs/glow/network.toml  the network inside (the same form as networks/*.toml)
  packs/glow/help.md       the help page (only when there is help)
```

`pack.toml`:

```toml
# Lasair Pack. Its network is network.toml; its help page is help.md.
format = 1
name = "glow"
version = "1.2.0"
label = "Glow"
summary = "A soft glow around bright areas."
locked = true

[[param]]
name = "amount"
label = "Amount"
default = 0.8
min = 0.0
max = 1.0
help = "How strong the glow is."
to = [{ node = 1, param = "opacity" }]

[[input]]
name = "in"
to = [{ node = 0, input = "in" }, { node = 1, input = "a" }]

[[output]]
name = "out"
from = { node = 1, output = "out" }
```

Keys are written in this order; empty optional keys (`label`, `summary`, `min`, `max`, `help`,
`derived_from`) are left out; node references are stable IDs into `network.toml`. Changing a
default, a range, the version or the lock is a one-line diff, and so is changing an instance's
value in `networks/main.toml`. Hand-written equivalents are accepted (`min = 0`, `to` as one
table) and `lasair fmt` rewrites them canonically. Unknown keys are errors. Folders under
`packs/` without a `pack.toml` are skipped. Saving removes the files of a Pack no longer in the
project and keeps any other file in its folder.

**Libraries.** A folder of Pack folders (the repository's `packs/`, or your own) is a library:
`glow/`, plus `glow@1.0.0/` for an older version kept beside it. `Library::find("glow", ^1)`
returns the newest compatible version; a missing version is an error listing those available.

## Command line

```sh
lasair check examples/*.lasair      # projects: their Packs are checked, errors name the file
lasair check --gpu examples/*.lasair   # cooks the flattened network
lasair check packs/*/                 # Pack folders, checked with the rest of their library
lasair check --gpu packs/*/           # also cooks one instance of each with nothing connected
lasair fmt packs/glow my.lasair     # canonical form
lasair render my.lasair --out frames --node glow1        # a Pack instance's output
lasair render my.lasair --out frames --node glow1/blur1  # a node inside it
```

## In the app

Built 2026-11-27 (`docs/milestones/M2.md`, "Packs in the app"). The manual's chapter 6 is the
user's view; this is how it works.

- **One node.** The document keeps the network as written: a Pack instance is one node whose
  parameters are the promoted ones. The show's engine cooks a flattened copy that follows the
  document. After each change the document is flattened again and the show gets the edits
  between the two flat networks (`crates/lsr-app/src/session.rs`). The engine never sees a
  `cmp.pack_*` type.
- **Reading back.** The viewer shows the first output the Pack declares, a binding follows its
  first SIG output, and an error inside a Pack is reported on the instance, at any depth. A node
  inside a Pack is read back under its ID in the flat network (`pack::cooked_id`,
  `Session::cooked_id`).
- **Palette.** The Palette tab lists the newest version of each Pack in the library (the
  `packs` folder beside the program, and `packs` in the settings folder for your own) and the
  project's own Packs. Add puts an instance in the patch; the first instance of a Pack copies
  it into the project.
- **Undo.** A change to the project's Packs is one undo step that puts back the network and
  the Packs together (`Session::change_project`), in one order with the edit steps.
- **Make Pack.** Edit, Make Pack from Selection makes a Pack of the selected nodes
  (`make_pack`), with a window to name it and choose the parameters to promote. Inside an
  unlocked Pack the new one is nested in it; inside a locked one the menu item is off and says
  why.
- **Inside.** Double-clicking an instance, or Enter with it selected, enters it: the canvas
  shows and edits the Pack's network (`Session::canvas`, `edit_here`). U or Leave goes back
  up. A locked Pack is read-only; Unlock (`PackSet::unlock`) gives the instance its own copy.
  When Packs around it are copied too, the button says so and its tooltip names them. It is one
  undo step, and the canvas stays inside the same instance through it, its undo and its redo.
- **Unsaved changes.** A change inside a Pack is an unsaved change of the project, like a
  change to the network.
- **Python.** Python in a Pack, or in a promoted parameter, runs in the nodes inside each
  instance. File, Allow Python lists it by those nodes (`flash1/clock`).
- **Media paths.** A path inside a Pack is saved relative to the project folder and made
  absolute by Save As to another folder, as in the project's network. A locked Pack is left
  as it is; Save As names it if its paths are relative.
- **Installed builds.** Every installer carries the `packs` folder: in the macOS app
  (`Contents/Resources/packs`), the AppImage (`usr/share/lasair/packs`) and beside the program
  on Windows (`Lasair\packs`).
- **Updates.** A Pack the library has a newer version of is marked on its nodes and in the
  Palette, which shows the report of `PackSet::update` before applying it as one undo step.
- **Controls.** A MIDI or OSC mapping, a timeline track and a cue action can name a promoted
  parameter of an instance, as they name any parameter: right-click it for Learn, or select
  the instance and key it in the Timeline. The project's files name the instance and the
  promoted parameter. What cooks gets a copy that names the parameters inside that take its
  value (`lsr_format::cooked`, `Flat::targets`); the app's `Session` makes it on the way to
  the show and gives it again when a change to the project changes it (`Session::expansion`),
  and `lasair render` makes it when it loads the project. Save stores a mapped value on the
  instance. A cue's `launch` on an instance that promotes a layer's `target` launches on that
  layer, and `op('instance')` in a cue's condition reads the Pack's first SIG output. A track
  or action on a parameter the Pack does not promote is listed with the timeline's problems.
  Changing what a promoted parameter drives (or renaming an instance) while the timeline
  plays gives the show the timeline again, as an edit of the timeline does.
- **Stage.** A Pack can be a clip, and can sit between a layer and its Mixer as an effect:
  the deck finds the layer through it (`lsr_stage`), in the network as written and in the
  one that cooks. The Pack must use the input the layer is wired to: if nothing inside leads
  from it to the Pack's output, the tab shows the layer and a launch on it does nothing.

Not yet: a deck or a layer inside a Pack shown in the Stage tab (a cue can launch on it; a deck
inside a Pack is never the Stage's deck), Learn or a timeline key on a parameter inside a Pack
that is not promoted (promote it), OSCQuery addresses for promoted parameters (the nodes inside
are advertised under their own names, `glow1__blur1`), and a merge into an open project that uses
Packs is refused (merge the folders with `lasair merge`).
