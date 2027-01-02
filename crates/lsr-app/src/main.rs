//! Lasair application shell (PRD §5.2 `lsr-app`).

mod accessibility;
mod ai_assist;
mod ai_badges;
mod ai_hosts;
mod app;
mod assistant;
mod autosave;
mod backlog;
mod canvas;
mod channels;
mod clip_pictures;
mod control_run;
mod crash_log;
mod dat_view;
mod diff_view;
mod dock;
mod examples;
mod frame_stats;
mod generated;
mod heartbeat;
mod help;
mod icons;
mod layout;
mod learn;
mod make_pack;
mod mappings;
mod media_bin;
mod merge;
mod meta_undo;
mod models_panel;
mod output_windows;
mod outputs;
mod pad_grid;
mod palette;
mod panel;
mod panel_run;
mod panel_window;
mod params;
mod patch;
mod pictures;
mod present;
mod project;
mod quit_stop;
mod record;
mod session;
mod settings;
mod settings_window;
mod show;
mod show_test;
mod show_thread;
mod smoke;
mod stage;
mod stage_run;
mod storage_panel;
mod suggest;
mod textport;
mod theme;
mod timeline;
mod viewer;
mod wake;
mod welcome;
mod wires;

use std::process::ExitCode;

fn main() -> ExitCode {
    let launched = std::time::Instant::now();
    // The log (terminal and ~/Library/Logs/Lasair/lasair.log) and crash
    // reports, on this computer only. Test runs leave the user's log alone.
    crash_log::init(std::env::args().any(|a| a == "--smoke" || a == "--show-test"));
    // An optional project folder first, then smoke-mode flags.
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let open = (!args.is_empty() && !args[0].starts_with('-'))
        .then(|| std::path::PathBuf::from(args.remove(0)));
    let oscquery = args
        .iter()
        .position(|a| a == "--oscquery")
        .map(|i| args.remove(i))
        .is_some();
    let kiosk = args
        .iter()
        .position(|a| a == "--kiosk")
        .map(|i| args.remove(i))
        .is_some();
    // Start in perform mode: the project's Panel alone (FR-P6).
    let perform = args
        .iter()
        .position(|a| a == "--perform")
        .map(|i| args.remove(i))
        .is_some();
    // Open the project's Panel in a window of its own (FR-P6).
    let panel_window = args
        .iter()
        .position(|a| a == "--panel-window")
        .map(|i| args.remove(i))
        .is_some();
    // Run the opened project's Python without asking (unattended shows,
    // `lasair run --allow-python-ops`; docs/python-ops.md).
    let allow_python = args
        .iter()
        .position(|a| a == "--allow-python-ops")
        .map(|i| args.remove(i))
        .is_some();
    // Let the project's nodes write files outside its folder without asking
    // (unattended shows, `lasair run --allow-file-writes`; PRD A75).
    if args
        .iter()
        .position(|a| a == "--allow-file-writes")
        .map(|i| args.remove(i))
        .is_some()
    {
        lsr_core::writes::allow_all(true);
    }
    let heartbeat = match args.iter().position(|a| a == "--heartbeat") {
        Some(i) if i + 1 < args.len() => {
            args.remove(i);
            Some(std::path::PathBuf::from(args.remove(i)))
        }
        Some(_) => {
            eprintln!("error: --heartbeat needs a file path");
            return ExitCode::from(2);
        }
        None => None,
    };
    const USAGE: &str = "usage: lasair-app [project.lasair] [--oscquery] [--kiosk] [--perform] [--panel-window] [--allow-python-ops] [--allow-file-writes] [--heartbeat file] [--smoke [frames]] [--screenshot out.png] [--tab id] [--block ms] [--wait-gpu] [--show-test [script.toml]] [--minutes m] [--seconds s] [--warmup s] [--out dir]";
    // A show test (docs/show-test.md) takes its options out first.
    let show_test = match show_test::ShowTestArgs::take(&mut args) {
        Ok(test) if test.is_some() && open.is_none() => {
            eprintln!("error: --show-test needs the project folder first\n{USAGE}");
            return ExitCode::from(2);
        }
        Ok(test) => test,
        Err(e) => {
            eprintln!("error: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let smoke = match smoke::SmokeArgs::parse(args) {
        Ok(smoke) if smoke.is_some() && show_test.is_some() => {
            eprintln!("error: --smoke and --show-test do not go together\n{USAGE}");
            return ExitCode::from(2);
        }
        Ok(smoke) => smoke,
        Err(e) => {
            eprintln!("error: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    // The default egui device plus the optional features the engine uses.
    let mut setup = eframe::egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor = lsr_gpu::instance_descriptor();
    // Limits: the WebGPU defaults raised to what the adapter offers where
    // geometry needs it (storage buffers, buffer sizes, 8K textures).
    setup.device_descriptor = std::sync::Arc::new(|adapter| wgpu::DeviceDescriptor {
        label: Some("lasair device"),
        required_features: lsr_gpu::optional_features(adapter),
        required_limits: lsr_gpu::required_limits(adapter),
        ..Default::default()
    });
    let wgpu_options = eframe::egui_wgpu::WgpuConfiguration {
        wgpu_setup: eframe::egui_wgpu::WgpuSetup::CreateNew(setup),
        ..Default::default()
    };
    // Smoke runs and show tests use the defaults and leave the user's
    // settings alone.
    let settings = if smoke.is_some() || show_test.is_some() {
        settings::UiSettings::default()
    } else {
        settings::UiSettings::user()
    };
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        viewport: window_place(
            egui::ViewportBuilder::default()
                .with_title("Lasair")
                .with_inner_size(layout::DEFAULT_SIZE)
                .with_min_inner_size([800.0, 500.0])
                .with_fullscreen(kiosk || (perform && smoke.is_none()))
                .with_decorations(!kiosk)
                .with_icon(window_icon()),
            settings
                .window
                .filter(|_| !kiosk && smoke.is_none() && show_test.is_none()),
        ),
        ..Default::default()
    };
    let heartbeat = heartbeat.and_then(|path| {
        heartbeat::Heartbeat::start(path)
            .inspect_err(|e| eprintln!("warning: heartbeat: {e}"))
            .ok()
    });
    let outputs = output_windows::OutputHub::default();
    let shell = app::Shell {
        kiosk,
        perform,
        panel_window,
        heartbeat,
        allow_python,
        settings,
        launched,
        outputs: outputs.clone(),
    };
    // The event loop is ours, so that the output windows can live beside
    // eframe's (PRD A78): eframe's handler runs inside one that also
    // opens and closes them.
    let event_loop =
        match winit::event_loop::EventLoop::<eframe::UserEvent>::with_user_event().build() {
            Ok(event_loop) => event_loop,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        };
    // Other threads wake the editor through the event loop (`wake.rs`).
    wake::install(event_loop.create_proxy());
    // Not in smoke runs and show tests, which end as they always did.
    if smoke.is_none() && show_test.is_none() {
        lsr_interop::app_events::install(wake::again);
    }
    // eframe reports a window or GPU that would not start only to the log.
    let testing = show_test.is_some();
    let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let created = started.clone();
    let eframe = eframe::create_native(
        "Lasair",
        options,
        Box::new(move |cc| {
            // Started by a project double-clicked in the Finder.
            let open = open.or_else(lsr_interop::app_events::take_opened);
            let app = app::LasairApp::new(cc, smoke, show_test, open, oscquery, shell);
            created.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(Box::new(app))
        }),
        &event_loop,
    );
    let mut host = output_windows::WindowHost::new(eframe, outputs);
    let result = event_loop.run_app(&mut host);
    // The windows go here, on the main thread, after the app and the show.
    drop(host);
    // Share workers stop Syphon/Spout and release the GPU on their own
    // threads; exiting under them can trap on macOS, so give them a moment.
    lsr_ops_img::share_wait_for_workers(std::time::Duration::from_secs(2));
    // Again after `on_exit`: the show and the windows end after it.
    if result.is_ok() {
        crash_log::clean_exit();
    }
    match result {
        Ok(()) if started.load(std::sync::atomic::Ordering::SeqCst) => ExitCode::SUCCESS,
        // A show test that could not start ends with 2, not with the 1 of
        // a test that failed.
        Ok(()) => {
            eprintln!("error: the window or the GPU could not be started (see the log above)");
            if testing {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            if testing {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

/// The main window where it was left (`crate::layout`): its size, place and,
/// except on macOS (see `layout`), its maximised state. A place on no
/// screen is moved back when the app starts.
fn window_place(
    builder: egui::ViewportBuilder,
    kept: Option<settings::WindowGeometry>,
) -> egui::ViewportBuilder {
    let Some(w) = kept else {
        return builder;
    };
    let mut builder = builder.with_inner_size(w.size);
    if let Some(pos) = w.position {
        builder = builder.with_position(pos);
    }
    builder.with_maximized(w.maximized && !cfg!(target_os = "macos"))
}

/// The window's icon (title bar, taskbar, Alt-Tab; PRD A69): the 256 px
/// render of `packaging/icons/lasair.svg`, decoded once before the window
/// opens.
fn window_icon() -> egui::IconData {
    const PNG: &[u8] = include_bytes!("../../../packaging/icons/png/lasair-256.png");
    eframe::icon_data::from_png_bytes(PNG).expect("the embedded icon is a valid PNG")
}

#[cfg(test)]
mod tests {
    #[test]
    fn window_icon_decodes_at_256_px() {
        let icon = super::window_icon();
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
        // The tile's rounded corners are transparent, its centre opaque.
        assert_eq!(icon.rgba[3], 0);
        assert_eq!(icon.rgba[(128 * 256 + 128) * 4 + 3], 255);
    }
}
