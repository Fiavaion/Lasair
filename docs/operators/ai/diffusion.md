# Diffusion (`ai.diffusion`)

AI · version 1 · cook budget 400 µs

Img2img diffusion of the input, live (StreamDiffusion-class: stream batch, residual CFG, similarity filter, tiny VAE), with a blend of up to four prompts. A `control` picture can steer its shapes (ControlNet) and a `style` picture its look (IP-Adapter). Runs asynchronously on an AI Host; the Output Governor keeps the output at the project frame rate.

Cooks every frame (time-dependent).

## Inputs

| Name | Type | Notes |
|---|---|---|
| `image` | Img |  |
| `control` | Img | optional |
| `prompt` | Dat | optional |
| `prompt2` | Dat | optional |
| `prompt3` | Dat | optional |
| `prompt4` | Dat | optional |
| `negative` | Dat | optional |
| `style` | Img | optional |

## Outputs

| Name | Type | Notes |
|---|---|---|
| `out` | Img |  |

## Parameters

| Name | Label | Type | Default | Range / options | Description |
|---|---|---|---|---|---|
| `route` | Route | string | `"local"` |  | Where the node runs, in order of preference: `local`, `lan:<name>` and `cloud:<name>` separated by `→`, `->` or commas. The first host that is ready and can run the model wins; a host that meets the node's real-time need is preferred. Cloud hosts are skipped in Sovereign mode and once the project's spend cap is reached. |
| `width` | Width | int | `512` | 8 – 2048 | Width of the frames sent to the model; the result is scaled to the output. |
| `height` | Height | int | `512` | 8 – 2048 | Height of the frames sent to the model. |
| `policy` | Governor | menu | `"blend"` | `hold`, `blend`, `flow`, `passthrough` | How the output fills the frames between AI results, at the project frame rate: `hold` shows the newest result; `blend` cross-fades from the previous result to the newest over one AI interval; `flow` interpolates along the motion between them; `passthrough` shows the input with the effect below whenever no result is fresh. |
| `effect` | Effect | float | `0.5` | 0 – 1 | Strength of the desaturate-and-tint effect on the input shown before the first result (and when stale under `passthrough`). |
| `in_flight` | In Flight | int | `1` | 1 – 4 | Frames sent to the host at once. More hides network latency; fewer keeps the result closer to the input. |
| `budget_ms` | Latency Budget | float | `0.0` | 0 – 5000 | When the round trip stays above this many milliseconds for 3 s, the node moves to the next host on its route; 0 turns it off. |
| `model` | Model | string | `"sd-turbo"` |  | Model id from the model manager (`sd-turbo`, `sdxl-turbo`), or a path to a diffusers folder with safetensors weights (pickle-format checkpoints are refused). The project's commercial-safe filter reports a model that is not commercial-safe in the Models panel; the node still runs it. |
| `prompts_from` | Prompts From | string | `""` |  | The name of a Stage deck's Mixer: the Prompt Clips playing on its crossfader sides A and B become prompts 1 and 2, blended by the crossfader, with the leading clip's seed, negative and LoRA (AI clips). A text wired into one of this node's own text inputs still wins over what the deck gives. Empty: the prompts below. |
| `prompt1` | Prompt 1 | string | `"a watercolour painting"` |  | A prompt of the Prompt Blend: the model sees the weighted mix of the prompts' embeddings. A text wired into the `prompt` input (a Panel's Field, Speech to Text, LLM Chat) takes this prompt's place while it is not blank, also that of the clip on side A with Prompts From; its share is still Weight 1. |
| `weight1` | Weight 1 | float | `1.0` | 0 – 1 | This prompt's share of the blend (weights are normalised). Bind it to a channel or the crossfader to morph between prompts. |
| `prompt2` | Prompt 2 | string | `""` |  | A prompt of the Prompt Blend: the model sees the weighted mix of the prompts' embeddings. A text wired into the `prompt2` input (a Panel's Field, Speech to Text, LLM Chat) takes this prompt's place while it is not blank, also that of the clip on side B with Prompts From; its share is still Weight 2. |
| `weight2` | Weight 2 | float | `0.0` | 0 – 1 | This prompt's share of the blend (weights are normalised). Bind it to a channel or the crossfader to morph between prompts. |
| `prompt3` | Prompt 3 | string | `""` |  | A prompt of the Prompt Blend: the model sees the weighted mix of the prompts' embeddings. A text wired into the `prompt3` input (a Panel's Field, Speech to Text, LLM Chat) takes this prompt's place while it is not blank; its share is still Weight 3. |
| `weight3` | Weight 3 | float | `0.0` | 0 – 1 | This prompt's share of the blend (weights are normalised). Bind it to a channel or the crossfader to morph between prompts. |
| `prompt4` | Prompt 4 | string | `""` |  | A prompt of the Prompt Blend: the model sees the weighted mix of the prompts' embeddings. A text wired into the `prompt4` input (a Panel's Field, Speech to Text, LLM Chat) takes this prompt's place while it is not blank; its share is still Weight 4. |
| `weight4` | Weight 4 | float | `0.0` | 0 – 1 | This prompt's share of the blend (weights are normalised). Bind it to a channel or the crossfader to morph between prompts. |
| `negative` | Negative | string | `""` |  | What to steer away from (used by residual CFG `onetime` and full guidance). A text wired into the `negative` input takes its place while it is not blank, also that of the leading clip with Prompts From. |
| `seed` | Seed | int | `1` | ≥ 0 | Noise seed; change it on a beat for a new look. |
| `strength` | Strength | float | `0.5` | 0 – 1 | How far the result departs from the input (img2img denoising strength). |
| `steps` | Steps | int | `1` | 1 – 4 | Denoising steps; each adds one stage to the stream batch. |
| `guidance` | Guidance | float | `1.0` | 0 – 10 | Classifier-free guidance scale; 1 needs no negative pass. |
| `rcfg` | Residual CFG | menu | `"self"` | `none`, `self`, `onetime` | Residual classifier-free guidance (StreamDiffusion): `self` derives the negative from the input at no extra cost; `onetime` runs one negative pass at the first step. |
| `delta` | Delta | float | `1.0` | 0 – 2 | Residual CFG's scale of the virtual residual noise. |
| `similarity` | Similarity Skip | float | `0.0` | 0 – 1 | Stochastic similarity filter threshold: when consecutive inputs are this similar the host may reuse its last result, saving GPU time on static scenes; 0 turns it off. |
| `lora` | LoRA | path | `""` |  | A LoRA weights file (`.safetensors`) applied on top of the model, for the family of the Model. A relative path starts at the project folder. |
| `lora_weight` | LoRA Weight | float | `1.0` | 0 – 2 | Strength of the LoRA. |
| `controlnet` | ControlNet | string | `""` |  | The ControlNet model that makes the result follow the picture wired into `control`: a model id from the model manager, or a path to a diffusers ControlNet folder with safetensors weights. It must be made for the family of the Model (a ControlNet for SD 1.5 needs an SD 1.5 model) and for the kind of picture wired in: edges from Control Prep, a depth map from Depth, a skeleton from Pose. Changing it reloads the model. Empty: `control` is not used. |
| `control_strength` | Control Strength | float | `1.0` | 0 – 2 | How closely the result follows the `control` picture; 0 turns the ControlNet off. |
| `style_model` | Style Model | string | `""` |  | The IP-Adapter model that gives the result the look of the picture wired into `style`: a model id from the model manager, or a path to a folder with safetensors weights. It must be made for the family of the Model. Changing it reloads the model. Empty: `style` is not used. |
| `style_strength` | Style Strength | float | `0.6` | 0 – 2 | How much of the `style` picture's look the result takes, beside the prompts; 0 turns it off. |

## Platforms

- Requires `win+nvidia`; elsewhere: Real-time diffusion runs locally on Windows with an NVIDIA GPU. Elsewhere the node routes to a LAN or cloud host on its route, or runs here at interactive rates.

## Examples

- [Live AI](../../../examples/ai-live.lasair/) — `diffusion1`, `diffusion2`
- [Batch Wedge](../../../examples/batch-wedge.lasair/) — `diffusion1`
