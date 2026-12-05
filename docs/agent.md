# Agents: MCP, the assistant and Show Lock

Lasair offers its patch to agents through **typed tools** (FR-G1). Any MCP client (Claude Code,
other editors and agents), the in-app assistant and the command line all use the same tools and
the same rules. There is no code-execution tool (CLAUDE.md rule 9): no tool runs Python on
request. The `python.exec` scope, which the user grants per session, lets an agent *write* Python
into the network (PRD A67): an expression outside the native subset (a Python-tier expression,
PRD A22: lists, strings, Python built-ins, …) or a Script node's `code`. Without it `set_param`, `create_node` and
`build_network` refuse them and say so, and `create_pack` refuses to promote a Script's `code`
(which would let the instance's parameter write Python); native expressions
(`0.5 + 0.5 * sin(time)`, `op('lfo1')['lfo']`) are always allowed. Even with the scope, Python an
agent writes runs only once it is on the allow-list ([`python-ops.md`](python-ops.md)): in the app
you allow it in the Allow dialog; headless, `serve --allow-python-ops` with a `python.exec`
session allows it as it is written (there is no dialog).

## Tools

| Tool | What it does | Scope |
|---|---|---|
| `list_ops`, `get_schema` | the operator catalogue and one operator's parameters, inputs, outputs, capability flags | – |
| `get_network`, `get_errors` | the network as the agent sees it (staged changes included), node errors after a cook | – |
| `create_node`, `delete_node`, `connect`, `disconnect`, `set_param` | stage graph changes (expressions and channel bindings included) | `edit` |
| `create_pack` | stage turning nodes into a new Pack (A40: promoted parameters, sockets from the boundary wires, semver, help) and swapping in one instance; accepted with the rest as one undo step | `edit` |
| `review_changes`, `discard_changes` | the staged changes as a list; drop them | – |
| `accept_changes` | apply the staged changes as **one undo step**, cook, return errors | `accept` |
| `screenshot_viewer`, `run_bench` | a PNG of an image node; per-node cook times against their budgets | – |
| `write_kernel` | stage `kernels/<name>.atk` (source at most 64 KiB); written on accept, then it is `kernel.<name>`; compile errors come back | `files` |
| `stage_list` | the Stage decks: layers with their clips, launch modes and levels, what each layer plays, groups, the crossfader and the master (the faders as stored, see below) | – |
| `stage_launch`, `stage_column`, `stage_stop` | launch a clip (slot -1 stops the layer); launch a column on every layer of a deck; stop a deck. One undo step each. A layer whose Target follows a channel or an expression is not launched: a column names it under `left_alone` | `stage` |
| `stage_crossfader`, `stage_level` | move a deck's crossfader; set the level of a layer, of a group (pass its Mixer) or of a deck (its Master). A fader that follows a channel or an expression cannot be set | `stage` |
| `panel_list` | the project's Panels and what is wired into each: widgets with kind, label, value (as stored) and range or items; inner Panels as groups; other sources as readouts | – |
| `panel_set` | set a Panel widget, at once: true/false for a Button (it stays as set, also a momentary one), a number for a Slider (kept in its range), `[x, y]` for an XY Pad, text for a Field, an item's index or text for a List. A widget that follows a channel or an expression cannot be set | `stage` |
| `cue` | an in-show cue: words to whitelisted parameter moves, quantised to the clock (see Cues) | `stage` |

**Staging (FR-G2).** Graph changes are made on a preview of the network. `review_changes` lists
them; nothing reaches the show until they are accepted, by a person in the app, or by the agent
itself only when the session has `accept` (`lasair serve --auto-accept`, `lasair agent`).
A staged `create_pack` also carries the new Pack: a host accepting by hand takes both with
`Agent::take_staged_with_packs` and applies them with `Workspace::apply_with_packs`, one undo step.
`write_kernel` is staged the same way: the file is written into `kernels/` only by
`Agent::accept` (before the graph edits, so they can use the new operator once it is
registered), `review_changes` lists each staged kernel with its file, operator, the text it
replaces and the new text, and `discard_changes` drops it. Because the operator does not exist
until then, create nodes of a new kernel after accepting. Under Show Lock `write_kernel` is
refused like any graph edit. A kernel file is judged like any file an operator writes (PRD
A75): its path is followed through links and `..` when it is staged and again when it is
accepted, and one that leads outside the project folder (a link at the file, or `kernels`
itself a link) is refused before anything is read or written; a link that stays inside the
project is written through (the file it leads to changes, the link stays). Only a regular
file's text is shown as what it replaces. Several kernels are written all or none (temporary
files beside them, then renamed). Under `serve --no-save` `write_kernel` is refused: kernels
are files, and the session keeps its changes in memory. The in-app assistant has no `files` scope, so it cannot stage
kernels.

## Show Lock (FR-G3)

`agent.toml` in the project:

```toml
[show_lock]
engaged = true
stage = false          # launches, columns, Stop, the crossfader and the levels

[[show_lock.allow]]
node = "level1"
param = "brightness"
min = 0.2
max = 1.0

[[show_lock.allow]]
pack = "colour-grade"  # any promoted parameter of its instances
```

While engaged, every graph edit is refused, expressions and bindings cannot be set, and only
whitelisted parameters move, within their ranges, at once (each move one undo step). The red-team
test is `crates/lsr-agent/tests/show_lock.rs`.

The Stage tools (`stage_launch`, `stage_column`, `stage_stop`, `stage_crossfader`,
`stage_level`) need `stage = true` while the lock is engaged. If the whitelist also names a
fader (a Mixer's `crossfader`, `master` or `opacity3`) with a range, the range holds for the
Stage tools too. A Panel widget is a parameter like any other: `panel_set` needs the widget's
`value` on the whitelist, and its numbers have to be inside the range given there: a Slider's
number, both parts of an XY Pad, a Button as 0 or 1, a List as its index. A Field's text has no
range.

```toml
[[show_lock.allow]]
node = "speed"         # a Slider wired into the show's Panel
param = "value"
min = 0.5
max = 2.0
```

The test is `crates/lsr-agent/tests/stage_tools.rs`.

**The `stage` scope plays the show** (PRD A101). Its tools apply at once, each as one undo
step, and are not staged for review: a launch, a fader and a Panel widget are moves of a
performance, and a move that waits for Accept is no use to one. With the default scopes an
agent can therefore move, unreviewed, what a Panel's widgets drive; a session that should not
is started without `stage` (`--scopes edit,files`). None of these tools takes a binding or an
expression off a parameter: a fader, a Target or a widget that follows a channel or an
expression is refused.

**What the lists read.** `get_network`, `stage_list` and `panel_list` give parameters, faders
and widgets' values as the project stores them. In the app a value moved by a mapped controller,
by the timeline, by a launch on the Stage or by hand in a Panel is a live value over the stored
one, and it is what the show uses. Where there is one, the lists give it beside the stored
value, by name, as `live`:

```json
{"mixer": "deck", "crossfader": 0.5, "master": 1.0, "live": {"master": 0.2}, "layers": [...]}
```

A layer and a group have `live.level`, a widget `live.value`, a node in `get_network` its
parameters. `playing` in `stage_list` is what plays: read from the layer's cook where there is
one, else from the live Target, else the stored one.

- **In the app's Assistant** a Build works on a copy of the patch, so its lists have the live
  values as they were when the request was sent. **Explain** is told them under the network's
  text.
- **In `lasair serve`** nothing sets a live value: no list has `live`, and the stored value
  plays.
- **Setting is still the stored value.** `set_param`, the Stage tools and `panel_set` change
  what the project stores. The Stage tools and `panel_set` leave a live value over it, which
  the show uses for as long as it is held, so `live` on a parameter tells a model that setting
  it may not show.
- **`set_param` takes the parameter (PRD A109)**, as a cue does (see Cues): under Show Lock
  when the move is applied, otherwise when the change is accepted. An accepted change takes
  each parameter whose stored value it changes, not one it sets again to the value it had, so
  a network stated again leaves the controllers be. The timeline keeps what it plays. A hand
  in the app's Parameters panel takes the parameter too.

## Cues (FR-G5)

`cue` turns a performer's words into parameter moves: `darker, slower on the next drop`, `a bit
bigger now`, `set brightness to 0.4`, `level1.opacity at 50%`. Code: `crates/lsr-agent/src/cues.rs`.

- **Only the whitelist moves.** A cue moves numeric parameters on the Show Lock allow-list
  (`[[show_lock.allow]]`), whether the lock is engaged or not, clamped to the narrower of the
  parameter's declared range and the entry's `min`/`max`. Parameters driven by an expression or
  a binding are left alone. A move is a node, a parameter and a number, so a cue can never be a
  graph edit. With no allow-list, cues do nothing and say so.
- **From what plays.** A control's `current` is the live value where one is held over the
  stored one (`Workspace::live`), else the stored one, so `a bit darker` under a fader at 0.5 is
  a bit darker than 0.5. A step starts from inside the range: where what plays is outside it
  (a controller's own range), `darker` below the floor is "already at its limit" and never a
  move up to the floor.
- **A cue takes the parameter (PRD A107).** A move sets the stored value as one undo step and
  then takes the parameter from what holds a live value on it (`Workspace::take`): a mapped
  controller, a Stage launch, a hand in a Panel. The live value goes, so the cue's value plays
  at once and a save keeps it (the mapping has nothing left to store for that parameter). The
  controller is not unmapped: its next move sets the parameter again, a pick-up mapping once
  the control reaches the new value, so until then a fader sits elsewhere than the picture.
  The plan has a note for each such move (`level1.brightness is held at 0.5 (by a controller, a
  launch or a hand in a Panel): the cue takes it and sets 0.42; …`), in the `cue` tool's answer
  and under the cue in the app.
- **The timeline keeps what it plays.** A parameter the timeline has a value on (a track, a
  live cue action; `Workspace::track`) is not taken: the control is `held`, the cue sets
  the stored value, and that shows when the timeline stops or the track is removed. The plan's
  note says so (`… is held at 0.5 by the timeline: the cue sets the stored value to 0.42, which
  shows when the timeline lets go`), and the app's note when the move fires says what goes on
  playing (`cues::held_at`). A value a controller had set over the track's goes with the cue,
  and the track's value plays again, so a held control's `current` is the track's value. In `lasair serve` nothing is held.
- **Lexicon first.** darker/brighter (brightness, exposure, gain, intensity, level, opacity),
  slower/faster (speed, rate, tempo, frequency), calmer/wilder (amount, strength, intensity,
  speed …), warmer/cooler (warmth, temperature), bigger/smaller (scale, size, radius, zoom),
  `more`/`less <param>`, `set <param> to <n>` and `<node>.<param> at <n>%`. A relative step is a
  quarter of the range (`a bit`: a tenth, `much`: a half). Naming a node limits the words to it.
  Anything else (`delete everything`, unknown parameters) plans nothing and returns a note.
- **A model, optionally.** When the lexicon finds nothing, `CueContext::plan_with` asks an `Llm`
  for moves through one typed tool, `propose_moves`. The model is given each control's `current`
  and whether it is `held` (by the timeline, so a move will not show yet). Every proposal goes through the same check; the rest are dropped
  with a note. The `cue` tool itself uses the lexicon only, so it never waits
  on a model. A host that wants a model captures a `CueContext` (owned data), plans on a worker
  thread and pushes the moves onto `Agent::cues`.
- **On the clock.** In `lsr_stage::beat_position` beats, a cue fires on the next boundary strictly
  after now: `now` the next beat, by default the next bar (4), `next drop` 16, `next phrase` 32
  (beat 5.3 → 8.0 for a bar). `quantum` overrides the words. A host calls
  `Agent::fire_cues(ws, beat)` as the clock advances; each due move is checked again against the
  show and the lock as they are then, and applied as one undo step (`Cue: level1.brightness =
  0.6`). A newer cue for the same parameter replaces a pending one. `lasair serve` fires cues
  every frame from the first deck's clock (seconds at 120 BPM without one).

**Why the `stage` scope.** Cues are performance moves, like launching a clip. Their own scope
would add a permission with nothing new to protect, because the allow-list already bounds them.
They are not refused by `stage = false` in `agent.toml`, which is about launches and the
crossfader. The red-team test is `crates/lsr-agent/tests/cues.rs`.

## `lasair serve` (FR-H3)

```sh
lasair serve show.lasair --mcp-stdio                 # MCP on stdin/stdout
lasair serve show.lasair --http 127.0.0.1:7421       # POST /mcp, REST POST /api/tools/<tool>
lasair serve show.lasair --osc 9000                  # /lsr/<node>/<param> <value>
```

The project is cooked headless at 60 fps (outputs, sharing and DMX run as in the app).
`--auto-accept` lets the agent accept its own changes (kernel files included); `--scope
python.exec` lets it write Python expressions and Script code;
`--no-save` keeps changes in memory. A missing project folder is created empty. Ctrl-C stops
the server and exits 0 (accepted changes are already saved).

**HTTP** (`--http <addr>`) listens on loopback only: the address is checked before any socket
opens, and `0.0.0.0` or a LAN address is refused. MCP clients `POST /mcp`; the REST route
`POST /api/tools/<tool>` takes the tool's arguments as a JSON object and calls the same tool on
the same session (scopes, staging, Show Lock), answering the `tools/call` result: 200, or 400
for bad JSON or a tool error (missing arguments, a refusal), 404 for an unknown tool.

```sh
curl -s http://127.0.0.1:7421/api/tools/create_node -d '{"type": "img.noise", "name": "noise1"}'
```

Web pages cannot reach it: a request with an `Origin` header, or whose `Host` is not
`localhost:<port>` or a loopback address (`127.0.0.1:<port>`, `[::1]:<port>`) with the
listening port, is refused with 403 (this stops cross-site requests and DNS rebinding; MCP clients and curl send no
Origin). `--http-token <token>` (or the `LSR_SERVE_TOKEN` environment variable) requires
`Authorization: Bearer <token>` on every request (401 without it). Limits: 8 KiB per header
line and 100 headers (431), a 16 MiB body (413), a `Content-Length` on every POST and no
chunked bodies (411), 10 s idle per connection, 32 connections at once (503 beyond). Combining
`--http` with `--auto-accept` or `--scope python.exec` prints a warning: any program on this
machine that reaches the port gets those powers, so consider a token.

**OSC** (`--osc <port>`, UDP, unauthenticated) listens on loopback unless `--osc-bind <ip>`
names another address (`--osc-bind 0.0.0.0` for controllers on the LAN). A non-loopback bind
prints a warning that any host on that network can set parameters; with `--auto-accept` the
warning adds that those changes are applied and saved. OSC is a session of its own with the
`edit` scope only (plus `accept` with `--auto-accept`, which then applies each message at once;
under Show Lock whitelisted moves apply at once anyway): it never has `python.exec`, whatever
`--scope` grants the MCP session, so it cannot write Python.

### Claude Code

```json
{"mcpServers": {"lasair": {"type": "stdio", "command": "lasair",
  "args": ["serve", "/path/to/show.lasair", "--mcp-stdio", "--auto-accept"]}}}
```

`claude mcp add lasair -- lasair serve /path/to/show.lasair --mcp-stdio --auto-accept` does
the same. Evidence that it works: `docs/milestones/m5/claude-code-mcp.md`.

## The assistant (FR-G4)

Prompt to network: the model reads the operator catalogue (generated from the registry, the same
corpus as `docs/operators`), calls the tools, accepts, reads the errors and repairs. Default model:
**qwen2.5-coder 7B through Ollama** on this machine (A8). Anthropic is opt-in and goes through the
egress gate, so Sovereign mode refuses it.

```sh
ollama pull qwen2.5-coder:7b
lasair agent ask show.lasair "a kaleidoscope of moving noise"
lasair agent eval --out docs/milestones/m5/eval.md      # M5 AC1
lasair agent eval --provider anthropic --model claude-sonnet-5-5 --allow-internet
lasair agent eval --keep kept/ --out run.md                # keep every network built
lasair agent judge --prompts <toml> --kept kept/ --report run.md --out rescored.md   # re-score kept networks, no model
```

### OpenAI-compatible servers

`--provider openai --base-url <api root>` runs the assistant against any OpenAI-compatible Chat
Completions server (vLLM, SGLang, llama.cpp server, LM Studio), for example a DGX Spark on the
Tailscale network (PRD A73). The key, if the server wants one, comes from `OPENAI_API_KEY` and is
sent as `Authorization: Bearer`; it is never printed or written to a report. Requests go through
the egress gate, which classes loopback, private, link-local and Tailscale (100.64.0.0/10)
addresses as local or LAN, so Sovereign mode allows them without `--allow-internet`. Thinking is
turned off (`chat_template_kwargs.enable_thinking: false`, and any `<think>` block is stripped),
and the planned mode asks for `response_format: json_object`. The report header names the model
as `openai:<model>`.

```sh
OPENAI_API_KEY=... lasair agent eval --provider openai --base-url http://100.81.126.89:8000/v1 \
  --model <served-model-name> --assist standard --out spark.md
```

### Assist levels

`--assist bare|standard|full` (on `ask` and `eval`) sets how much help the model gets, so a local
model can be compared with and without the harness (PRD A72). The eval report header says which
(`**Assist:** full`).

| Level | What the model gets |
|---|---|
| `bare` | The plain tool loop only. Short rules (what a patch is, use the tools, accept and fix errors); no operator list, no retrieved docs, no planned mode, no nudge or repair prompts. It finds operators with `list_ops` and `get_schema`. Same tools and `--max-steps`. |
| `standard` (default) | What the app does: the operator list, lexical retrieval of operator docs, planned mode (a schema-constrained JSON plan, restaged each round, up to 4 rounds repaired from staging and cook errors) for models that support it, the tool loop otherwise. On a project that already has nodes the planned prompt shows the whole network as JSON and asks to keep node names, and so does the tool-loop prompt; on an empty project the prompts are the same as before levels existed. A plan is the WHOLE network: each plan round replaces it, so nodes the plan omits are deleted and a kept node has exactly the wires and channel bindings the plan lists (node IDs stay stable for nodes kept by name). |
| `full` | Standard plus: **semantic retrieval** (one chunk per operator, the corpus of `docs/operators`, embedded with Ollama `/api/embed`; the 8 nearest are merged with the lexical hits and written as full schemas); **worked examples** (the shipped `examples/*.lasair` that fit a prompt, the 2 nearest as compact network JSON); **plan validation** before staging (unknown types, unknown parameters, values outside the schema, wires to nothing or to a missing socket, wire type mismatches, required inputs with no wire), answered with a message naming the node and the valid options; **up to 6 repair rounds**; and one **self-review** after a clean accept: the model gets the request and a plain description of the network and says what is missing or wrong, and a plan round follows if it names something. The review sees neither the eval nor its checks. A model without structured output gets the retrieval and examples in the tool loop. |

`full` needs the embedding model (`ollama pull qwen3-embedding:0.6b`; change it with
`--embed-model`). The index (vectors, with a hash of the corpus and the model name) is cached in
`assistant-index/` in the app's Cache storage kind (`lasair storage list`; removed by
`lasair storage remove cache` and by uninstalling), so only the first run, or a changed corpus,
embeds the operators. If Ollama or the model is missing, it says so once on stderr and retrieval
stays lexical. The embedding requests go through the egress gate (localhost is allowed in
Sovereign mode). `--examples <dir>` (default `examples`) is where worked examples come from;
nothing under `docs/milestones/m5/hard/` (eval seeds and solutions) is ever indexed.

```sh
lasair agent eval --prompts docs/milestones/m5/eval-prompts-hard.toml --assist bare     --model qwen2.5-coder:7b --out bare.md
lasair agent eval --prompts docs/milestones/m5/eval-prompts-hard.toml --assist standard --model qwen2.5-coder:7b --out standard.md
lasair agent eval --prompts docs/milestones/m5/eval-prompts-hard.toml --assist full     --model qwen2.5-coder:7b --out full.md
```
