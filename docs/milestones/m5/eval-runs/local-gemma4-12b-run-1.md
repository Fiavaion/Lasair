# Network-generation eval

**Model:** `ollama:gemma4:12b` · **Prompts:** `docs/milestones/m5/eval-prompts.toml` · **Valid:** 16/20 (**80%**) · **Time:** 1939 s · **Max turns:** 40

Valid = at least `min_nodes` nodes, every required type present, every node cooks without an error (judged on a fresh cook after the assistant stops), and for prompts marked animated something outside the channel nodes moves (an expression or a channel binding on it, or a SIG node wired into it).

| Prompt | Result | Nodes | Types | Refused calls / calls | Time | Why |
|---|---|---|---|---|---|---|
| noise-blur | valid | 2 | img.blur, img.noise | 0/1 | 152 s |  |
| gradient-colour | valid | 3 | img.hsv_adjust, img.ramp, sig.lfo | 0/1 | 71 s |  |
| feedback-trails | **invalid** | 4 | img.composite, img.feedback, img.noise, img.transform | 1/1 | 304 s | model error: Ollama: not JSON (EOF while parsing a value at line 1 column 0): … |
| kaleido | valid | 2 | img.kaleidoscope, img.noise | 0/1 | 42 s |  |
| lfo-brightness | valid | 3 | img.constant, img.level, sig.lfo | 0/1 | 46 s |  |
| edges | valid | 4 | cmp.window, img.edge, img.level, img.noise | 0/1 | 74 s |  |
| mirror-tile | valid | 3 | img.mirror, img.ramp, img.tile | 0/1 | 51 s |  |
| two-sources-blend | **invalid** | 0 |  | 0/0 | 176 s | 0 nodes < 3; missing img.blend; nothing is animated; model error: Ollama: not JSON (EOF while parsing a value at line 1 column 419): … "params": [], "type": "img.ramp"}, {"name": "lfo1", "params": [{"name": "frequency", "value": 0.5}, {"name": "amplitude", "value": 0.5}, {"name": "offset", "value": 0.5}], "type": "sig.lfo"}, {"name": "blend1", "params": [], "type": "img.blend"}], "wires": [{"from": "noise1.out", "to": "blend1.a"}, |
| threshold | valid | 3 | img.blur, img.noise, img.threshold | 0/1 | 34 s |  |
| shape-spin | valid | 3 | img.shape, img.transform, sig.lfo | 0/1 | 67 s |  |
| bloom-glow | valid | 3 | img.bloom, img.shape, sig.lfo | 0/1 | 143 s |  |
| displace | valid | 4 | cmp.window, img.displace, img.noise, img.ramp | 1/2 | 98 s |  |
| particles | valid | 3 | cmp.window, img.render_points, pnt.particles | 0/1 | 47 s |  |
| mesh-sphere | valid | 2 | img.render, msh.sphere | 0/1 | 47 s |  |
| math-channels | valid | 4 | img.noise, img.transform, sig.lfo, sig.math | 0/1 | 168 s |  |
| colour-grade | valid | 3 | img.hsv_adjust, img.level, img.noise | 0/1 | 57 s |  |
| lookup-recolour | valid | 3 | img.lookup, img.noise, img.ramp | 0/1 | 41 s |  |
| composite-layers | **invalid** | 4 | img.constant, img.mixer, img.noise, img.ramp | 0/1 | 61 s | 4 nodes < 5; missing img.composite |
| reaction-diffusion | **invalid** | 0 |  | 0/0 | 196 s | 0 nodes < 2; missing img.; model error: Ollama: not JSON (EOF while parsing a value at line 1 column 0): … |
| text-overlay | valid | 2 | img.noise, img.text | 0/1 | 65 s |  |
