//! Lasair application shell (PRD §5.2 `lsr-app`).

mod accessibility;
mod ai_assist;
mod ai_badges;
mod ai_hosts;
mod app;
mod assistant;
mod autosave;
mod canvas;
mod channels;
mod control_run;
mod dat_view;
mod diff_view;
mod dock;
mod frame_stats;
mod heartbeat;
mod help;
mod icons;
mod layout;
mod learn;
mod mappings;
mod media_bin;
mod merge;
mod meta_undo;
mod models_panel;
mod outputs;
mod params;
mod patch;
mod pictures;
mod project;
mod quit_stop;
mod record;
mod session;
mod settings;
mod settings_window;
mod show;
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
mod wires;

use std::process::ExitCode;

fn main() -> ExitCode {
    let launched = std::time::Instant::now();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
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
    let smoke = match smoke::SmokeArgs::parse(args) {
        Ok(smoke) => smoke,
        Err(e) => {
            eprintln!(
                "error: {e}\nusage: lasair-app [project.lasair] [--oscquery] [--kiosk] [--allow-python-ops] [--allow-file-writes] [--heartbeat file] [--smoke [frames]] [--screenshot out.png] [--tab id]"
            );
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
    // Smoke runs use the defaults and leave the user's settings alone.
    let settings = if smoke.is_some() {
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
                .with_fullscreen(kiosk)
                .with_decorations(!kiosk)
                .with_icon(window_icon()),
            settings.window.filter(|_| !kiosk && smoke.is_none()),
        ),
        ..Default::default()
    };
    let heartbeat = heartbeat.and_then(|path| {
        heartbeat::Heartbeat::start(path)
            .inspect_err(|e| eprintln!("warning: heartbeat: {e}"))
            .ok()
    });
    let shell = app::Shell {
        kiosk,
        heartbeat,
        allow_python,
        settings,
        launched,
    };
    let result = eframe::run_native(
        "Lasair",
        options,
        Box::new(|cc| {
            Ok(Box::new(app::LasairApp::new(
                cc, smoke, open, oscquery, shell,
            )))
        }),
    );
    // Share workers stop Syphon/Spout and release the GPU on their own
    // threads; exiting under them can trap on macOS, so give them a moment.
    lsr_ops_img::share_wait_for_workers(std::time::Duration::from_secs(2));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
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
