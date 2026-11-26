//! SPIKE (Phase C, PRD A78): a plain window beside eframe, presented from its own thread
//! at vsync while the editor thread sleeps. Throwaway: delete once the result is recorded.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::UserEvent;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::{Window, WindowId};

#[derive(Clone)]
struct Gpu {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

#[derive(Default)]
struct Shared {
    gpu: Mutex<Option<Gpu>>,
    /// Set by the editor while it sleeps, read by the show thread for its statistics.
    blocked: AtomicBool,
    frames: AtomicU64,
    /// Times the editor's `ui` ran.
    editor_frames: AtomicU64,
    quit: AtomicBool,
}

struct Editor {
    shared: Arc<Shared>,
    start: Instant,
    slept: bool,
}

impl eframe::App for Editor {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let t = self.start.elapsed().as_secs_f32();
        self.shared.editor_frames.fetch_add(1, Ordering::Relaxed);
        ui.label(format!(
            "editor t={t:.1}s, show frames={}",
            self.shared.frames.load(Ordering::Relaxed)
        ));
        if !self.slept && t > 2.0 {
            self.slept = true;
            self.shared.blocked.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_secs(5));
            self.shared.blocked.store(false, Ordering::SeqCst);
        }
        if t > 9.0 {
            self.shared.quit.store(true, Ordering::SeqCst);
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ui.ctx().request_repaint();
    }
}

struct Shell<'a> {
    eframe: eframe::EframeWinitApplication<'a>,
    shared: Arc<Shared>,
    output: Option<Arc<Window>>,
    resize: Option<mpsc::Sender<(u32, u32)>>,
}

impl Shell<'_> {
    fn open_output(&mut self, event_loop: &ActiveEventLoop) {
        if self.output.is_some() {
            return;
        }
        let Some(gpu) = self.shared.gpu.lock().unwrap().clone() else {
            return;
        };
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("spike output")
                        .with_inner_size(winit::dpi::LogicalSize::new(640.0, 360.0))
                        // SPIKE_COVER=1 puts the output over the editor window.
                        .with_position(if std::env::var_os("SPIKE_COVER").is_some() {
                            winit::dpi::LogicalPosition::new(80.0, 80.0)
                        } else {
                            winit::dpi::LogicalPosition::new(700.0, 100.0)
                        }),
                )
                .expect("output window"),
        );
        // The surface is made on the main thread (Metal needs that), then handed over.
        let surface = gpu
            .instance
            .create_surface(Arc::clone(&window))
            .expect("surface");
        let size = window.inner_size();
        let (tx, rx) = mpsc::channel();
        self.resize = Some(tx);
        let shared = Arc::clone(&self.shared);
        std::thread::Builder::new()
            .name("show".into())
            .spawn(move || show(gpu, surface, (size.width, size.height), rx, shared))
            .expect("show thread");
        self.output = Some(window);
    }
}

fn show(
    gpu: Gpu,
    surface: wgpu::Surface<'static>,
    mut size: (u32, u32),
    resize: mpsc::Receiver<(u32, u32)>,
    shared: Arc<Shared>,
) {
    let configure = |size: (u32, u32)| {
        let mut config = surface
            .get_default_config(&gpu.adapter, size.0.max(1), size.1.max(1))
            .expect("surface is supported");
        config.present_mode = wgpu::PresentMode::Fifo;
        surface.configure(&gpu.device, &config);
        config.format
    };
    let format = configure(size);
    eprintln!("show: surface {size:?} {format:?}");
    let start = Instant::now();
    let mut last = start;
    // Frame intervals in ms, split by whether the editor thread was asleep.
    let mut free: Vec<f32> = Vec::new();
    let mut blocked: Vec<f32> = Vec::new();
    let mut misses = 0u32;
    // The editor may never ask to quit (a covered editor stops running `ui`).
    while !shared.quit.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(12) {
        if let Some(new) = resize.try_iter().last() {
            size = new;
            configure(size);
        }
        let frame = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f)
            | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                misses += 1;
                eprintln!("show: reconfigure");
                configure(size);
                continue;
            }
            other => {
                // Occluded or timed out: no picture is wanted; keep the beat by timer.
                if misses == 0 {
                    eprintln!(
                        "show: no frame: {other:?} at {:.3}s",
                        start.elapsed().as_secs_f32()
                    );
                }
                misses += 1;
                std::thread::sleep(Duration::from_millis(8));
                last = Instant::now();
                continue;
            }
        };
        let view = frame.texture.create_view(&Default::default());
        let t = start.elapsed().as_secs_f64();
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.5 + 0.5 * (t * 2.0).sin(),
                        g: 0.5 + 0.5 * (t * 3.1).sin(),
                        b: 0.5 + 0.5 * (t * 4.3).sin(),
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        gpu.queue.submit([encoder.finish()]);
        gpu.queue.present(frame);
        shared.frames.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let dt = now.duration_since(last).as_secs_f32() * 1000.0;
        last = now;
        if shared.blocked.load(Ordering::SeqCst) {
            blocked.push(dt);
        } else {
            free.push(dt);
        }
    }
    let report = |name: &str, v: &mut Vec<f32>| {
        if v.is_empty() {
            println!("{name}: no frames");
            return;
        }
        v.sort_by(f32::total_cmp);
        let mean = v.iter().sum::<f32>() / v.len() as f32;
        println!(
            "{name}: {} frames, mean {mean:.2} ms, median {:.2} ms, p99 {:.2} ms, max {:.2} ms",
            v.len(),
            v[v.len() / 2],
            v[v.len() * 99 / 100],
            v[v.len() - 1]
        );
    };
    report("editor running", &mut free);
    report("editor asleep ", &mut blocked);
    println!("frames without a surface texture: {misses}");
    println!(
        "editor ui ran {} times in {:.1} s",
        shared.editor_frames.load(Ordering::Relaxed),
        start.elapsed().as_secs_f32()
    );
    if !shared.quit.load(Ordering::SeqCst) {
        println!("the editor never asked to quit: ending from the show thread");
        std::process::exit(0);
    }
}

impl ApplicationHandler<UserEvent> for Shell<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.eframe.resumed(event_loop);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.output.as_ref().is_some_and(|w| w.id() == id) {
            if let WindowEvent::Resized(size) = event
                && let Some(tx) = &self.resize
            {
                let _ = tx.send((size.width, size.height));
            }
            return;
        }
        self.eframe.window_event(event_loop, id, event);
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: winit::event::StartCause) {
        self.eframe.new_events(event_loop, cause);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        self.eframe.user_event(event_loop, event);
    }

    fn device_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        self.eframe.device_event(event_loop, id, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.open_output(event_loop);
        self.eframe.about_to_wait(event_loop);
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        self.eframe.suspended(event_loop);
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.shared.quit.store(true, Ordering::SeqCst);
        self.eframe.exiting(event_loop);
    }

    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        self.eframe.memory_warning(event_loop);
    }
}

fn main() {
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .expect("event loop");
    let shared = Arc::new(Shared::default());
    let for_app = Arc::clone(&shared);
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_title("spike editor")
            .with_inner_size([480.0, 200.0])
            .with_position([100.0, 100.0]),
        ..Default::default()
    };
    let eframe = eframe::create_native(
        "spike",
        options,
        Box::new(move |cc| {
            let rs = cc.wgpu_render_state.as_ref().expect("wgpu");
            *for_app.gpu.lock().unwrap() = Some(Gpu {
                instance: rs.instance.clone(),
                adapter: rs.adapter.clone(),
                device: rs.device.clone(),
                queue: rs.queue.clone(),
            });
            Ok(Box::new(Editor {
                shared: for_app,
                start: Instant::now(),
                slept: false,
            }))
        }),
        &event_loop,
    );
    let mut shell = Shell {
        eframe,
        shared,
        output: None,
        resize: None,
    };
    event_loop.run_app(&mut shell).expect("run");
}
