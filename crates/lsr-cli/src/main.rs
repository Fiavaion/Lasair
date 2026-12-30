//! `lasair` — headless entry points (PRD §7.10).

mod agent;
mod agent_check;
mod ai_host;
mod bake;
mod batch;
mod bench;
mod cloud;
mod docs;
mod export;
mod isf_import;
mod kernel;
mod merge;
mod models;
mod points;
mod project;
mod pt8;
mod render;
mod serve;
mod show_test;
mod soak;
mod storage;
mod supervise;

/// The mock ComfyUI server of `lsr-ops-ai`'s tests, for the render test.
#[cfg(test)]
#[path = "../../lsr-ops-ai/tests/mock_comfy/mod.rs"]
mod mock_comfy;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "lasair", version = lsr_core::VERSION, about = "Lasair headless tools")]
struct Cli {
    /// Let the project's nodes (File Out, Mesh File Out) write files outside
    /// the project folder. Without it such a node reports an error and
    /// writes nothing: no command here can ask. With `run`, it is passed to
    /// the app on every launch. Files inside the project folder never need it.
    #[arg(long, global = true)]
    allow_file_writes: bool,
    /// Apply the project's own AI settings (Sovereign mode off, a cloud
    /// spend cap, hosts on other machines) in `render`, `bake` and `batch`
    /// although you have not approved them for this project in the app.
    /// Without it Sovereign mode stays on and those hosts are not used.
    #[arg(long, global = true)]
    allow_project_ai: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the performance suite and write JSON (FR-H4).
    Bench {
        /// Write results here instead of stdout.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Skip cases that need a GPU.
        #[arg(long)]
        no_gpu: bool,
        /// Run only the cases whose ID starts with this (`pnt.normals`,
        /// `pt12`); start-up cases always run.
        #[arg(long)]
        only: Option<String>,
    },
    /// Deterministic offline render of a project to a numbered PNG sequence
    /// (FR-H1).
    ///
    /// Frame i is cooked at i/fps seconds, every frame one fixed step after
    /// the last, with no wall clock: operators that work on worker threads
    /// (movies, audio files, shader compiles, text, Python expressions and
    /// operators, Analyze) are waited for, live inputs (audio, MIDI, OSC, input
    /// devices, timecode, Share In) output their idle value and are named
    /// in a warning, and sinks (OSC, DMX, MIDI and audio out, Share Out)
    /// do not emit. Two renders on the same machine (same GPU adapter and
    /// backend) give byte-identical frames; other machines may differ.
    ///
    /// Writes <OUT>/frame_000000.png, frame_000001.png, ... (numbered by
    /// frame), or, when built with FFmpeg (`--features lsr-io/ffmpeg`), a
    /// movie: --out clip.mov (ProRes) or clip.mp4 (H.264), see --codec.
    /// Only LGPL encoders are used. See docs/render.md.
    Render {
        /// Project folder (`*.lasair`).
        project: PathBuf,
        /// Folder to write the PNG frames into (created if missing), or a
        /// .mov / .mp4 file.
        #[arg(long)]
        out: PathBuf,
        /// Frames START-END: START inclusive, END exclusive (0-300 is
        /// frames 0 to 299, five seconds at 60 fps).
        #[arg(long, default_value = "0-60", value_parser = render::parse_range)]
        range: std::ops::Range<u64>,
        /// Frames per second: frame i is at i/fps seconds. Project files
        /// have no frame rate yet.
        #[arg(long, default_value_t = render::DEFAULT_FPS, value_parser = render::parse_fps)]
        fps: f64,
        /// Has no effect: a render always uses a fixed time step (frame i
        /// at i/fps seconds). Accepted so existing scripts and the PRD's
        /// command line keep working.
        #[arg(long)]
        fixed_step: bool,
        /// The node to render, by name; default: the output node the app's
        /// viewer shows first (the last IMG node nothing reads from).
        #[arg(long)]
        node: Option<String>,
        /// Run the project's Python: operators (ops/*.py), Script nodes and
        /// Python parameter expressions. They are code with your user's
        /// privileges; without this flag a render that needs one fails. See
        /// docs/python-ops.md.
        #[arg(long)]
        allow_python_ops: bool,
        /// Movie codec for --out *.mov / *.mp4: prores (422, default for
        /// .mov), prores-hq, prores4444 (with alpha), h264 (default for
        /// .mp4), h265, prores-hq-hdr and h265-hdr (HDR, from a 16-bit
        /// project), hap, hap-alpha, hap-q (.mov). H.264/H.265 use the
        /// platform's hardware encoder; HAP is compressed on the GPU.
        #[arg(long)]
        codec: Option<String>,
        /// H.264/H.265 bit rate in bit/s (default about 0.15 bit per pixel
        /// per frame).
        #[arg(long)]
        bitrate: Option<u64>,
    },
    /// Export a project as one portable show bundle (FR-S9): the project
    /// folder with every file its nodes use from outside it copied into
    /// media/, parameters rewritten as relative paths, and bundle.toml
    /// listing every file's SHA-256 and the platform capabilities nodes
    /// need. The copy is verified as `verify-show` does. See
    /// docs/show-export.md.
    ExportShow {
        /// Project folder (`*.lasair`).
        project: PathBuf,
        /// Folder to write the bundle into, as <OUT>/<project folder name>.
        out: PathBuf,
        /// Also write <OUT>/<project folder name>.zip.
        #[arg(long)]
        zip: bool,
        /// Verify without a GPU (structure, paths and hashes only).
        #[arg(long)]
        no_gpu: bool,
    },
    /// Verify a show bundle on this machine: path parameters are relative
    /// and exist with their exact case, every file matches its SHA-256 in
    /// bundle.toml, and `check` passes (with --gpu, every node cooks).
    VerifyShow {
        /// The bundle folder.
        bundle: PathBuf,
        /// Also cook every node on a GPU.
        #[arg(long)]
        gpu: bool,
    },
    /// Run a project under a supervisor (FR-H2): launches the app (`lasair-app`
    /// beside this executable, or $LSR_APP), restarts it when it exits abnormally or
    /// stops heartbeating (with back-off, logged to <PROJECT>/.cache/restarts.log) and
    /// stops it on Ctrl-C. An app that exits normally (the operator quit) is not
    /// restarted. See docs/run.md.
    Run {
        /// Project folder (`*.lasair`).
        project: PathBuf,
        /// Full-screen show mode: only the viewer, no editor, no cursor.
        #[arg(long)]
        kiosk: bool,
        /// Start in perform mode: the project's Panel alone, full screen. With
        /// --kiosk the Panel is shown in place of the viewer and Esc does not leave it.
        #[arg(long)]
        perform: bool,
        /// Open the project's Panel in a window of its own, beside the viewer or the
        /// editor. With --kiosk it does not close.
        #[arg(long)]
        panel_window: bool,
        /// Restarts in a row before giving up (a run of a minute resets the count).
        #[arg(long, default_value_t = 10)]
        max_restarts: u32,
        /// Seconds before the first restart; doubles for each one in a row (up to 60).
        #[arg(long, default_value_t = 1.0)]
        restart_delay: f64,
        /// Seconds without a heartbeat before the app is killed and restarted
        /// (0: do not watch).
        #[arg(long, default_value_t = 15.0)]
        heartbeat_timeout: f64,
        /// Seconds the app gets from launch to its first heartbeat.
        #[arg(long, default_value_t = 90.0)]
        startup_grace: f64,
        /// Run the project's Python (ops/*.py operators, Script nodes, Python
        /// expressions) without the app's Allow dialog, which an unattended
        /// show cannot answer. They are code with your user's privileges.
        /// See docs/python-ops.md.
        #[arg(long)]
        allow_python_ops: bool,
    },
    /// Bake one node's output to disk with the offline render engine: a GEO/MSH node
    /// to mesh files (mesh.ply once if every frame is the same, else
    /// mesh_000000.ply, ...), an IMG node to a PNG sequence. See docs/render.md.
    Bake {
        /// Project folder (`*.lasair`).
        project: PathBuf,
        /// The node to bake, by name; default: the last GEO node nothing reads
        /// from, else the last IMG node.
        #[arg(long)]
        node: Option<String>,
        /// Folder to write into (created if missing).
        #[arg(long, default_value = "bake")]
        out: PathBuf,
        /// Frames START-END (end exclusive).
        #[arg(long, default_value = "0-1", value_parser = render::parse_range)]
        range: std::ops::Range<u64>,
        /// Frames per second: frame i is at i/fps seconds.
        #[arg(long, default_value_t = render::DEFAULT_FPS, value_parser = render::parse_fps)]
        fps: f64,
        /// Mesh format: obj, ply, gltf or glb.
        #[arg(long, default_value = "ply", value_parser = parse_mesh_format)]
        format: lsr_ops_msh::io::Format,
        /// Write one file per frame even when every frame is the same.
        #[arg(long)]
        sequence: bool,
        /// Run the project's Python (ops/*.py operators, Script nodes, Python
        /// expressions); see docs/python-ops.md.
        #[arg(long)]
        allow_python_ops: bool,
    },
    /// Expose MCP + OSC/REST without UI (FR-H3, M5).
    Serve(serve::ServeArgs),
    /// Run a project headless for hours and check PT-10: resident memory
    /// grows by at most 100 MB and no frame takes over 50 ms after the
    /// warm-up. Writes <OUT>/soak.md and <OUT>/soak.csv; exits non-zero on
    /// a failure. See docs/soak.md.
    Soak(soak::SoakArgs),
    /// Play a project's scripted set in the app and count the frames the
    /// show drops (M3): launches, parameter moves and OSC from
    /// <PROJECT>/show-test.toml, the project's output windows open, its
    /// DMX received by a listener on this computer. Writes
    /// <OUT>/show-test.md and <OUT>/frames.csv; exits 0 when no frame was
    /// dropped after the warm-up, 1 when the test failed, 2 when it could
    /// not start. See docs/show-test.md.
    ShowTest(show_test::ShowTestArgs),
    /// The assistant: build a request into a project, or run the eval (FR-G4, M5).
    #[command(subcommand)]
    Agent(agent::AgentCommand),
    /// Check project folders: they load, validate against the operator
    /// registry and are in canonical form; with --gpu, every node cooks
    /// without errors.
    Check {
        /// Project folders (`*.lasair`).
        #[arg(required = true)]
        projects: Vec<PathBuf>,
        /// Also cook every node on a GPU.
        #[arg(long)]
        gpu: bool,
        /// Frames to cook with --gpu, at 60 per second.
        #[arg(long, default_value_t = 60)]
        frames: u32,
        /// With --gpu, also run the projects' Python: operators (ops/*.py),
        /// Script nodes and Python parameter expressions. They are code with
        /// your user's privileges; without this flag they are listed as not
        /// run. See docs/python-ops.md.
        #[arg(long)]
        allow_python_ops: bool,
        /// With --gpu, cook at this bit depth (8 or 16) instead of each
        /// project's own `depth`.
        #[arg(long, value_parser = ["8", "16"])]
        depth: Option<String>,
    },
    /// What changed between two states of a project (FR-F2): nodes added,
    /// removed, renamed, moved and retyped, parameter and wire changes, and
    /// project sections. Each side is a project folder or `git:<rev>`
    /// (the project folder at a Git revision). See docs/merge.md.
    Diff {
        /// The old state.
        a: String,
        /// The new state.
        b: String,
        /// The project folder `git:<rev>` sides are read from (default:
        /// the folder side, else the current folder).
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Three-way merge of project states by stable ID (FR-F3). Each side is
    /// a project folder or `git:<rev>`. Prints conflicts; exits 0 when the
    /// merge is clean, 1 with conflicts, 2 on errors. See docs/merge.md.
    Merge {
        base: String,
        ours: String,
        theirs: String,
        /// Write the merged project here. With conflicts it is written with
        /// `# lasair-conflict` blocks for the app's Merge panel, unless a
        /// conflict is outside the networks (then nothing is written).
        #[arg(long)]
        out: Option<PathBuf>,
        /// The project folder `git:<rev>` sides are read from.
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Git merge driver for one network file: `lasair merge-file %O %A
    /// %B %P`. Writes the merge over OURS; exits 0 when clean, 1 with
    /// conflicts (recorded in a `# lasair-conflict` block). See
    /// docs/merge.md.
    MergeFile {
        base: PathBuf,
        ours: PathBuf,
        theirs: PathBuf,
        /// The file's path in the repository, for messages.
        path: Option<String>,
    },
    /// Rewrite project folders in canonical form (after editing by hand).
    Fmt {
        #[arg(required = true)]
        projects: Vec<PathBuf>,
    },
    /// Print the operator registry as JSON (schemas + capability flags).
    Registry,
    /// Generate operator reference pages from the registry.
    Docs {
        /// Output directory.
        #[arg(long, default_value = "docs/operators")]
        out: PathBuf,
        /// Example projects to link from each page.
        #[arg(long, default_value = "examples")]
        examples: PathBuf,
        /// Fail if the committed pages differ from the generated ones.
        #[arg(long)]
        check: bool,
    },
    /// Translate ISF shaders (GLSL + JSON header) to WGSL operators (FR-K6).
    IsfImport {
        /// Directory searched recursively for `.fs` files (`.vs` alongside).
        dir: PathBuf,
        /// List every failure and group failures by kind.
        #[arg(long)]
        report: bool,
        /// Also build every shader on a GPU and cook it for two frames.
        #[arg(long)]
        gpu: bool,
        /// Write per-shader results as JSON.
        #[arg(long)]
        json: Option<PathBuf>,
        /// Write the generated WGSL here.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Fail unless at least this percentage of shaders pass.
        #[arg(long)]
        min_pass: Option<f64>,
        /// With --gpu, seconds one shader may take to compile.
        #[arg(long, default_value_t = 60)]
        compile_timeout: u64,
        /// With --gpu, write a contact sheet of every output to this PNG.
        #[arg(long, requires = "gpu")]
        thumbs: Option<PathBuf>,
    },
    /// ComfyUI workflows as project operators (FR-A10). See docs/comfy.md.
    Comfy {
        #[command(subcommand)]
        command: ComfyCommand,
    },
    /// Compile a Kernel DSL file (experimental, PRD A12) and print its errors,
    /// bindings and parameters, or the generated WGSL. See docs/kernel-dsl.md.
    Kernel {
        /// The kernel source (`*.atk`).
        file: PathBuf,
        /// `points` or `pixels`; default: pixels for `*.pixels.atk`, else points.
        #[arg(long)]
        target: Option<String>,
        /// Print the generated WGSL instead of the summary.
        #[arg(long)]
        emit_wgsl: bool,
    },
    /// The local AI Host an installed app ships (PRD A68): status, a start
    /// check, and installing optional adapters' packages on request.
    AiHost {
        #[command(subcommand)]
        action: ai_host::AiHostCommand,
    },
    /// The AI model manager: catalogue, licence acceptance, downloads and
    /// checks (FR-A12, docs/models.md).
    Models {
        #[command(subcommand)]
        action: models::ModelsCommand,
    },
    /// What Lasair keeps for this user (AI Host packages, models,
    /// settings), with sizes, and removing it; `uninstall` is what the
    /// Windows uninstaller runs (PRD A70, docs/install.md).
    Storage {
        #[command(subcommand)]
        action: Option<storage::StorageCommand>,
    },
    /// Batch wedges (FR-B1–B3, docs/batch.md): cook work items over
    /// parameters (prompts, seeds, any parameter) across AI Hosts into the
    /// Stage media bin (media/bin), skipping items already there.
    Batch {
        #[command(subcommand)]
        action: batch::BatchCommand,
    },
    /// Cloud AI hosts (A59, docs/cloud.md): bring a Runpod pod running the
    /// AI Host container up, check it, and stop it.
    Cloud {
        #[command(subcommand)]
        action: cloud::CloudCommand,
    },
    /// Point caches (docs/point-caches.md): convert PLY, CSV, XYZ/PTS and
    /// sequences of them to Lasair's `.lsrpc` (or PLY/CSV), and inspect
    /// them.
    Points {
        #[command(subcommand)]
        action: points::PointsCommand,
    },
}

#[derive(Debug, Subcommand)]
enum ComfyCommand {
    /// Import an API-format workflow (ComfyUI: Workflow > Export (API)) into
    /// a project as operator comfy.<name>: reads the server's object_info
    /// and writes comfy/<name>.json and comfy/<name>.info.json, so the
    /// project opens without the server. The server must be on this machine
    /// or the LAN (Sovereign mode).
    Import {
        /// The workflow file (`*.json`, API format).
        workflow: PathBuf,
        /// Project folder (`*.lasair`).
        #[arg(long)]
        project: PathBuf,
        /// The ComfyUI server, host:port.
        #[arg(long, default_value = lsr_ops_ai::comfy::DEFAULT_SERVER)]
        server: String,
        /// Operator name (lower-case letters, digits, _); default: from the
        /// file name.
        #[arg(long)]
        name: Option<String>,
    },
}

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,naga=off"))
        .init();
    let cli = Cli::parse();
    let allow_file_writes = cli.allow_file_writes;
    lsr_core::writes::allow_all(allow_file_writes);
    project::allow_project_ai(cli.allow_project_ai);
    let result = match cli.command {
        Command::Bench { out, no_gpu, only } => {
            bench::run(out.as_deref(), !no_gpu, only.as_deref())
        }
        Command::Registry => {
            println!(
                "{}",
                serde_json::to_string_pretty(&builtin_registry().export_json()).expect("json")
            );
            Ok(())
        }
        Command::Docs {
            out,
            examples,
            check,
        } => docs::run(&builtin_registry(), &out, &examples, check),
        Command::Check {
            projects,
            gpu,
            frames,
            allow_python_ops,
            depth,
        } => project::check(
            &projects,
            project::CheckOptions {
                gpu,
                frames,
                allow_python_ops,
                depth: depth
                    .and_then(|d| d.parse().ok())
                    .and_then(lsr_format::Depth::from_bits),
            },
        ),
        Command::Diff { a, b, project } => return merge::diff(&a, &b, project.as_deref()),
        Command::Merge {
            base,
            ours,
            theirs,
            out,
            project,
        } => return merge::merge(&base, &ours, &theirs, out.as_deref(), project.as_deref()),
        Command::MergeFile {
            base,
            ours,
            theirs,
            path,
        } => return merge::merge_file(&base, &ours, &theirs, path.as_deref()),
        Command::Fmt { projects } => project::fmt(&projects),
        Command::IsfImport {
            dir,
            report,
            gpu,
            json,
            out,
            thumbs,
            min_pass,
            compile_timeout,
        } => isf_import::run(
            &dir,
            &isf_import::Options {
                report,
                gpu,
                json: json.as_deref(),
                out: out.as_deref(),
                thumbs: thumbs.as_deref(),
                min_pass,
                compile_timeout: std::time::Duration::from_secs(compile_timeout),
            },
        ),
        cmd @ Command::Render { .. } => run_render(cmd),
        Command::Kernel {
            file,
            target,
            emit_wgsl,
        } => kernel::run(&file, target.as_deref(), emit_wgsl),
        Command::Comfy {
            command:
                ComfyCommand::Import {
                    workflow,
                    project,
                    server,
                    name,
                },
        } => lsr_ops_ai::comfy::import(&workflow, &project, &server, name.as_deref())
            .map(|i| {
                println!(
                    "imported {}: wrote {} and {}; {} parameters, {} image inputs{}",
                    i.type_id,
                    i.files[0],
                    i.files[1],
                    i.params,
                    i.images,
                    if i.has_output {
                        ""
                    } else {
                        " (no SaveImage or PreviewImage node: the output stays empty)"
                    }
                );
            })
            .map_err(anyhow::Error::msg),
        Command::ExportShow {
            project,
            out,
            zip,
            no_gpu,
        } => export::run(&project, &out, export::ExportOptions { zip, gpu: !no_gpu }),
        Command::VerifyShow { bundle, gpu } => export::verify(&bundle, gpu),
        Command::AiHost { action } => ai_host::run(action),
        Command::Models { action } => models::run(action),
        Command::Storage { action } => storage::run(action),
        Command::Cloud { action } => cloud::run(action),
        Command::Points { action } => points::run(action),
        Command::Run {
            project,
            kiosk,
            perform,
            panel_window,
            max_restarts,
            restart_delay,
            heartbeat_timeout,
            startup_grace,
            allow_python_ops,
        } => supervise::run(
            &project,
            &supervise::RunOptions {
                kiosk,
                perform,
                panel_window,
                max_restarts,
                restart_delay,
                heartbeat_timeout,
                startup_grace,
                allow_python_ops,
                allow_file_writes,
            },
        ),
        Command::Bake {
            project,
            node,
            out,
            range,
            fps,
            format,
            sequence,
            allow_python_ops,
        } => bake::run(
            &project,
            &out,
            &bake::BakeOptions {
                range,
                fps,
                node,
                format,
                sequence,
                allow_python_ops,
            },
        ),
        Command::Serve(args) => serve::run(args),
        Command::Soak(args) => soak::run(&args),
        Command::ShowTest(args) => return show_test::run(&args, allow_file_writes),
        Command::Agent(cmd) => agent::run(cmd),
        Command::Batch { action } => batch::run(action),
    };
    // Share workers stop Syphon/Spout and release the GPU on their own
    // threads; exiting under them can trap on macOS, so give them a moment.
    lsr_ops_img::share_wait_for_workers(std::time::Duration::from_secs(2));
    lsr_io::link::leave();
    lsr_io::ndi::leave();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

/// `lasair render`. `--fixed-step` is not passed on: every render already
/// cooks frame i at i/fps seconds, one fixed step after the last.
fn run_render(cmd: Command) -> anyhow::Result<()> {
    let Command::Render {
        project,
        out,
        range,
        fps,
        fixed_step: _,
        node,
        allow_python_ops,
        codec,
        bitrate,
    } = cmd
    else {
        unreachable!("run_render is called with a render command");
    };
    render::run(
        &project,
        &out,
        &render::RenderOptions {
            range,
            fps,
            node,
            size: None,
            allow_python_ops,
        },
        &render::MovieOptions { codec, bitrate },
    )
}

fn parse_mesh_format(s: &str) -> Result<lsr_ops_msh::io::Format, String> {
    lsr_ops_msh::io::Format::from_name(s).ok_or_else(|| "use obj, ply, gltf or glb".to_owned())
}

/// The registry with every built-in operator family registered.
pub(crate) fn builtin_registry() -> lsr_core::Registry {
    let mut registry = lsr_core::Registry::default();
    lsr_ops_img::register(&mut registry);
    lsr_ops_sig::register(&mut registry);
    lsr_ops_pnt::register(&mut registry);
    lsr_ops_msh::register(&mut registry);
    lsr_ops_mat::register(&mut registry);
    lsr_ops_dat::register(&mut registry);
    lsr_ops_cmp::register(&mut registry);
    lsr_ops_ai::register(&mut registry);
    registry
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `--fixed-step` is accepted and changes nothing: the same render with
    /// and without it writes byte-identical frames.
    #[test]
    fn render_with_and_without_fixed_step_is_identical() {
        if lsr_gpu::GpuContext::headless().is_err() {
            let required =
                std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0");
            assert!(
                !required,
                "LSR_REQUIRE_GPU is set but there is no GPU adapter"
            );
            return;
        }
        let project = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/audio-reactive-feedback.lasair");
        let root = std::env::temp_dir().join(format!("lsr-fixed-step-{}", std::process::id()));
        let mut frames = Vec::new();
        for (dir, extra) in [("plain", None), ("fixed", Some("--fixed-step"))] {
            let out = root.join(dir);
            let mut args = vec![
                "lasair".into(),
                "render".into(),
                project.clone().into_os_string(),
                "--out".into(),
                out.clone().into_os_string(),
                "--range".into(),
                "0-3".into(),
            ];
            args.extend(extra.map(Into::into));
            let cli = Cli::try_parse_from(args).unwrap();
            run_render(cli.command).unwrap_or_else(|e| panic!("{e:#}"));
            frames.push(
                (0..3)
                    .map(|i| std::fs::read(out.join(render::frame_name(i))).unwrap())
                    .collect::<Vec<_>>(),
            );
        }
        std::fs::remove_dir_all(&root).ok();
        assert!(frames[0] == frames[1], "--fixed-step changed the frames");
    }
}
