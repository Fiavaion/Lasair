//! NDI Out and NDI In (rule 7). Without NDI they pass through, say what is
//! missing and load nothing they do not need. The loopback through NDI's
//! own runtime announces a source on the local network, so it is ignored:
//!
//! ```sh
//! cargo build -p lsr-plugin-ndi
//! LASAIR_PLUGINS=target/debug cargo test -p lsr-ops-img --test ndi -- --ignored
//! ```

use std::time::{Duration, Instant};

use lsr_core::graph::{Edit, Endpoint, Node, NodeId, Param, Wire};
use lsr_core::registry::Registry;
use lsr_gpu::engine::{Engine, EngineConfig, OpLibrary};
use lsr_interop::readback::read_rgba8;
use serde_json::{Value, json};

const SIZE: (u32, u32) = (320, 180);

fn engine(format: wgpu::TextureFormat) -> Option<Engine> {
    let gpu = lsr_gpu::GpuContext::headless().ok();
    let required = std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0");
    assert!(gpu.is_some() || !required, "LSR_REQUIRE_GPU is set");
    let gpu = gpu?;
    let mut reg = Registry::default();
    lsr_ops_img::register(&mut reg);
    let mut lib = OpLibrary::default();
    lsr_ops_img::library(&mut lib);
    Some(Engine::new(
        gpu.device.clone(),
        gpu.queue.clone(),
        reg,
        lib,
        EngineConfig {
            width: SIZE.0,
            height: SIZE.1,
            format,
        },
    ))
}

fn add(e: &mut Engine, ty: &str, params: &[(&str, Value)]) -> NodeId {
    let id = e.alloc_id();
    let name = e.network().unique_name(ty.split('.').nth(1).unwrap());
    e.edit(
        "add",
        [Edit::AddNode {
            node: Node::new(id, ty, name),
        }],
    )
    .unwrap();
    for (name, value) in params {
        set(e, id, name, value.clone());
    }
    id
}

fn set(e: &mut Engine, node: NodeId, param: &str, value: Value) {
    e.edit(
        "set",
        [Edit::SetParam {
            node,
            param: param.into(),
            value: Some(Param::constant(value)),
        }],
    )
    .unwrap();
}

fn wire(e: &mut Engine, from: NodeId, to: NodeId) {
    e.edit(
        "wire",
        [Edit::Connect {
            wire: Wire {
                from: Endpoint::new(from, "out"),
                to: Endpoint::new(to, "in"),
            },
        }],
    )
    .unwrap();
}

/// The middle pixel of `node`'s result.
fn middle(e: &Engine, node: NodeId) -> [u8; 4] {
    let texture = e.result(node).expect("a result");
    let pixels = read_rgba8(e.device(), e.queue(), texture).unwrap();
    let at = ((texture.height() / 2 * texture.width() + texture.width() / 2) * 4) as usize;
    pixels[at..at + 4].try_into().unwrap()
}

#[test]
fn off_or_without_a_source_nothing_is_loaded() {
    let Some(mut e) = engine(wgpu::TextureFormat::Rgba8Unorm) else {
        return;
    };
    let colour = add(
        &mut e,
        "img.constant",
        &[("colour", json!([1.0, 0.0, 0.0, 1.0]))],
    );
    let out = add(&mut e, "img.ndi_out", &[("enabled", json!(false))]);
    let inp = add(&mut e, "img.ndi_in", &[]);
    wire(&mut e, colour, out);
    for frame in 0..4 {
        e.cook_frame(Some(inp), f64::from(frame) / 60.0).unwrap();
        assert_eq!((e.error(out), e.error(inp)), (None, None));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(middle(&e, out), [255, 0, 0, 255]);
    assert_eq!(e.status(out), Some("Disabled: not sent"));
    assert_eq!(e.status(inp), Some("Choose a source"));
    drop(e);
    assert!(lsr_ops_img::share_wait_for_workers(Duration::from_secs(10)));
}

/// Without the plugin or NDI's runtime the picture goes on, and the nodes
/// say what is missing.
#[test]
fn without_ndi_the_picture_goes_on_and_the_node_says_why() {
    // Where NDI is installed this would announce a source.
    if lsr_io::ndi::Receiver::new("none", false).is_ok() {
        lsr_io::ndi::leave();
        return;
    }
    let Some(mut e) = engine(wgpu::TextureFormat::Rgba8Unorm) else {
        return;
    };
    let colour = add(
        &mut e,
        "img.constant",
        &[("colour", json!([0.0, 1.0, 0.0, 1.0]))],
    );
    let out = add(&mut e, "img.ndi_out", &[]);
    let inp = add(&mut e, "img.ndi_in", &[("source", json!("A (b)"))]);
    wire(&mut e, colour, out);
    let from = Instant::now();
    let mut frame = 0;
    while e.error(out).is_none() || e.error(inp).is_none() {
        assert!(from.elapsed() < Duration::from_secs(20), "no error");
        e.cook(&[out, inp], f64::from(frame) / 60.0).unwrap();
        frame += 1;
        std::thread::sleep(Duration::from_millis(5));
    }
    for node in [out, inp] {
        let why = e.error(node).unwrap();
        assert!(why.contains("NDI"), "{why}");
        eprintln!("{why}");
    }
    // Also a picture that changes after the error.
    for (value, want) in [
        ([1.0, 0.0, 0.0, 1.0], [255, 0, 0, 255]),
        ([0.0, 0.0, 1.0, 1.0], [0, 0, 255, 255]),
    ] {
        set(&mut e, colour, "colour", json!(value));
        e.cook(&[out, inp], f64::from(frame) / 60.0).unwrap();
        frame += 1;
        assert!(e.error(out).is_some());
        assert_eq!(middle(&e, out), want);
    }
}

/// Out to NDI and back in, in 8 and 16 bits: the colour, the alpha, a new
/// colour, a stopped source held and then black.
#[test]
#[ignore = "needs the NDI plugin and runtime, and announces a source on the network"]
fn a_picture_goes_out_and_comes_in() {
    for format in [
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Rgba16Float,
    ] {
        let mut e = engine(format).expect("a GPU");
        let name = format!("lsr-ops-{}-{format:?}", std::process::id());
        let colour = add(
            &mut e,
            "img.constant",
            &[("colour", json!([0.2, 0.6, 0.4, 0.5]))],
        );
        let out = add(&mut e, "img.ndi_out", &[("name", json!(name))]);
        wire(&mut e, colour, out);
        let started = Instant::now();
        let mut frame = 0;
        let mut until = |e: &mut Engine, view, what: &str, done: &dyn Fn(&Engine) -> bool| {
            let from = Instant::now();
            loop {
                e.cook_frame(Some(view), f64::from(frame) / 60.0).unwrap();
                frame += 1;
                if done(e) {
                    return;
                }
                assert!(
                    from.elapsed() < Duration::from_secs(20),
                    "{what}: {:?} {:?}",
                    e.status(view),
                    e.error(view)
                );
                std::thread::sleep(Duration::from_millis(8));
            }
        };
        until(&mut e, out, "sending", &|e| {
            e.status(out).is_some_and(|s| s.contains(&name))
        });
        let full = e.status(out).unwrap().split('"').nth(1).unwrap().to_owned();
        let inp = add(&mut e, "img.ndi_in", &[("source", json!(full))]);
        let is = |want: [u8; 4]| {
            move |e: &Engine| {
                e.result(inp).is_some()
                    && middle(e, inp)
                        .iter()
                        .zip(want)
                        .all(|(a, b)| a.abs_diff(b) <= 12)
            }
        };
        until(&mut e, inp, "the colour", &is([51, 153, 102, 128]));
        eprintln!("{format:?}: first picture after {:?}", started.elapsed());
        let size = e.result(inp).map(|t| (t.width(), t.height()));
        assert_eq!(size, Some(SIZE));
        assert!(e.status(inp).is_some_and(|s| s.contains("(320×180)")));
        set(&mut e, colour, "colour", json!([0.8, 0.3, 0.3, 1.0]));
        until(&mut e, inp, "the new colour", &is([204, 77, 77, 255]));
        set(&mut e, out, "alpha", json!(false));
        set(&mut e, colour, "colour", json!([0.3, 0.3, 0.8, 0.2]));
        until(&mut e, inp, "opaque", &is([77, 77, 204, 255]));
        set(&mut e, out, "enabled", json!(false));
        until(&mut e, inp, "gone", &|e| {
            e.status(inp).is_some_and(|s| s.starts_with("Waiting"))
        });
        assert!(is([77, 77, 204, 255])(&e), "held");
        // Another source, asked for while pictures arrive: none of the
        // old one's is left, though Hold is on.
        set(&mut e, out, "enabled", json!(true));
        until(&mut e, inp, "back", &|e| {
            e.status(inp).is_some_and(|s| s.starts_with("Receiving"))
        });
        for other in ["", "NOBODY (nothing)"] {
            set(&mut e, inp, "source", json!(other));
            let from = Instant::now();
            until(&mut e, inp, "the change", &|_| {
                from.elapsed() > Duration::from_millis(400)
            });
            assert!(is([0, 0, 0, 0])(&e), "{other:?}: {:?}", middle(&e, inp));
            assert!(!e.status(inp).unwrap().starts_with("Receiving"));
            set(&mut e, inp, "source", json!(full));
            until(&mut e, inp, "the source again", &is([77, 77, 204, 255]));
        }
        set(&mut e, out, "enabled", json!(false));
        until(&mut e, inp, "gone again", &|e| {
            e.status(inp).is_some_and(|s| s.starts_with("Waiting"))
        });
        set(&mut e, inp, "hold", json!(false));
        until(&mut e, inp, "black", &is([0, 0, 0, 0]));
        drop(e);
        assert!(lsr_ops_img::share_wait_for_workers(Duration::from_secs(10)));
    }
    lsr_io::ndi::leave();
}
