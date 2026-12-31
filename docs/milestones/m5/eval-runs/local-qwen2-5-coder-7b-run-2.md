# Network-generation eval

**Model:** `ollama:qwen2.5-coder:7b` · **Prompts:** `docs/milestones/m5/eval-prompts.toml` · **Valid:** 19/20 (**95%**) · **Time:** 419 s · **Max turns:** 40

Valid = at least `min_nodes` nodes, every required type present, every node cooks without an error (judged on a fresh cook after the assistant stops), and for prompts marked animated something outside the channel nodes moves (an expression or a channel binding on it, or a SIG node wired into it).

| Prompt | Result | Nodes | Types | Refused calls / calls | Time | Why |
|---|---|---|---|---|---|---|
| noise-blur | valid | 2 | img.blur, img.noise | 0/1 | 7 s |  |
| gradient-colour | valid | 3 | img.hsv_adjust, img.ramp, sig.lfo | 0/1 | 11 s |  |
| feedback-trails | valid | 4 | img.composite, img.feedback, img.noise, img.transform | 1/2 | 17 s |  |
| kaleido | valid | 2 | img.kaleidoscope, img.noise | 0/1 | 5 s |  |
| lfo-brightness | valid | 3 | img.constant, img.level, sig.lfo | 2/3 | 12 s |  |
| edges | valid | 3 | img.edge, img.level, img.noise | 0/1 | 10 s |  |
| mirror-tile | valid | 3 | img.mirror, img.noise, img.tile | 1/2 | 9 s |  |
| two-sources-blend | valid | 4 | img.blend, img.noise, img.ramp, sig.lfo | 2/3 | 28 s |  |
| threshold | valid | 3 | img.blur, img.noise, img.threshold | 0/1 | 5 s |  |
| shape-spin | valid | 5 | img.shape, img.transform, pnt.attribute_noise, pnt.vortex, sig.lfo | 18/4 | 42 s |  |
| bloom-glow | valid | 6 | img.blend, img.bloom, img.composite, img.noise, img.ramp, img.shape | 6/4 | 52 s |  |
| displace | valid | 3 | img.displace, img.noise, img.ramp | 5/2 | 17 s |  |
| particles | valid | 5 | cmp.window, img.constant, img.noise, img.render_points, pnt.particles | 10/4 | 41 s |  |
| mesh-sphere | valid | 2 | img.render, msh.sphere | 0/1 | 8 s |  |
| math-channels | valid | 4 | img.noise, img.transform, sig.lfo, sig.math | 4/4 | 31 s |  |
| colour-grade | valid | 3 | img.hsv_adjust, img.level, img.noise | 0/1 | 8 s |  |
| lookup-recolour | valid | 3 | img.lookup, img.noise, img.ramp | 1/2 | 16 s |  |
| composite-layers | **invalid** | 5 | img.blend, img.noise | 6/4 | 50 s | missing img.composite |
| reaction-diffusion | valid | 4 | img.level, img.noise, img.reaction_diffusion | 28/4 | 39 s |  |
| text-overlay | valid | 2 | img.noise, img.text | 0/1 | 11 s |  |
