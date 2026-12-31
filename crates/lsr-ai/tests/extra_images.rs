//! Extra images (`control`, `style`) from the mailbox to the host, over
//! shared memory and on the socket: `builtin.extras` answers with rows of the
//! input, the control and the style image in turn, so a result proves which
//! pixels of which frame the host was given.

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use lsr_ai::link::{
    Extras, FrameInfo, FrameParams, Link, LinkConfig, LinkState, ModelSpec, NoResult, PVal,
};
use lsr_ai::protocol::{FrameSubmit, codes};
use lsr_ai::refhost::{RefHostOptions, serve};
use lsr_ai::router::Route;
use lsr_ai::supervisor::{HostKind, HostSpec, Supervisor};
use lsr_ai::{FramePath, HostClient, RingLayout};
use support::{fill, listen};

struct Counting;
thread_local! {
    /// Per thread: the worker's allocations do not count.
    static ALLOCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn count() {
    let _ = ALLOCS.try_with(|n| n.set(n.get() + 1));
}
// SAFETY: forwards to the system allocator; only counts calls.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
#[global_allocator]
static GLOBAL: Counting = Counting;

const W: u32 = 20;
const H: u32 = 12;
const LEN: usize = (W * H * 4) as usize;
const BOTH: Extras = Extras {
    control: true,
    style: true,
};

/// A link to one host running `builtin.extras`, set up for `extras`.
fn link(kind: HostKind, extras: Extras, in_flight: u32) -> Link {
    let sup: &'static Supervisor = Box::leak(Box::new(Supervisor::new()));
    sup.set(HostSpec {
        name: "local".into(),
        kind,
    });
    let config = LinkConfig {
        route: Route::parse("local").unwrap(),
        model: ModelSpec {
            model_id: "builtin.extras".into(),
            adapter: "builtin".into(),
            path: None,
            options: serde_json::Value::Null,
        },
        realtime_vendor: None,
        in_flight,
        budget_ms: 0.0,
        // Larger than the frames, as a ring may be.
        max_size: (32, 32),
        extras,
    };
    Link::new(sup, config)
}

fn remote(opts: RefHostOptions) -> HostKind {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || serve(listener, opts));
    HostKind::Remote { addr, token: None }
}

/// The input, control and style image of frame `n`: all bytes differ
/// between the images of a frame and between frames.
fn images(n: u64) -> [Vec<u8>; 3] {
    [0, 80, 160].map(|offset| {
        let mut px = vec![0; LEN];
        fill(&mut px, n * 7 + offset);
        px
    })
}

/// What `builtin.extras` answers for these images; `None` is black.
fn shown(images: [Option<&Vec<u8>>; 3]) -> Vec<u8> {
    let row = W as usize * 4;
    (0..H as usize)
        .flat_map(|y| match images[y % 3] {
            Some(px) => px[y * row..][..row].to_vec(),
            None => [0, 0, 0, 255].repeat(W as usize),
        })
        .collect()
}

/// Sends frame `n` with `extras` and waits for its result.
fn round_trip(link: &Link, n: u64, extras: Extras) -> Vec<u8> {
    let [input, control, style] = images(n);
    let info = FrameInfo {
        width: W,
        height: H,
        timestamp_us: n,
        extras,
    };
    let seq = link.offer_blocking(info, &FrameParams::default(), |px| {
        let mut parts = px.chunks_exact_mut(LEN);
        parts.next().unwrap().copy_from_slice(&input);
        if extras.control {
            parts.next().unwrap().copy_from_slice(&control);
        }
        if extras.style {
            parts.next().unwrap().copy_from_slice(&style);
        }
        assert!(parts.next().is_none());
    });
    let mut got = Vec::new();
    link.wait_result(seq, Duration::from_secs(20), |out| {
        assert_eq!(out.seq, seq);
        got = out.pixels.clone();
    })
    .unwrap();
    got
}

fn the_images_of_the_same_frame_arrive(kind: HostKind) {
    let link = link(kind, BOTH, 2);
    for n in 1..=8 {
        let [i, c, s] = images(n);
        let got = round_trip(&link, n, BOTH);
        assert!(got == shown([Some(&i), Some(&c), Some(&s)]), "frame {n}");
        // One of them, or none, on the same session.
        let style = Extras {
            style: true,
            ..Default::default()
        };
        let got = round_trip(&link, n, style);
        assert!(got == shown([Some(&i), None, Some(&s)]), "frame {n}, style");
        let got = round_trip(&link, n, Extras::default());
        assert!(got == shown([Some(&i), None, None]), "frame {n}, input");
    }
    let s = link.status();
    assert!(!s.extras_left_out);
    assert_eq!((s.error, s.reconnects), (None, 0));
}

#[test]
fn extra_images_arrive_over_shared_memory() {
    the_images_of_the_same_frame_arrive(HostKind::Local(support::ref_host()));
}

#[test]
fn extra_images_arrive_on_the_socket() {
    the_images_of_the_same_frame_arrive(remote(RefHostOptions::default()));
}

/// An image the link was not set up for is not sent (its ring has no slot).
#[test]
fn an_image_the_node_does_not_use_stays_here() {
    let control = Extras {
        control: true,
        ..Default::default()
    };
    for kind in [
        HostKind::Local(support::ref_host()),
        remote(RefHostOptions::default()),
    ] {
        let link = link(kind, control, 1);
        let [i, c, _] = images(3);
        assert!(round_trip(&link, 3, BOTH) == shown([Some(&i), Some(&c), None]));
    }
}

/// A host from before `aux-inline` still gets frames, without the extra
/// images, and the status says so while frames have some.
#[test]
fn an_older_host_gets_the_frame_alone_and_the_status_says_so() {
    let old = RefHostOptions {
        no_aux_inline: true,
        ..Default::default()
    };
    older_host(remote(old));
    let mut old = support::ref_host();
    old.args.push("--no-aux-inline".into());
    older_host(HostKind::Local(old));
}

fn older_host(kind: HostKind) {
    let link = link(kind, BOTH, 1);
    for n in 1..=3 {
        let [i, ..] = images(n);
        assert!(round_trip(&link, n, BOTH) == shown([Some(&i), None, None]));
    }
    // Set after the frame is sent, so perhaps after its result was read.
    let says = |want: bool| {
        let t0 = Instant::now();
        while link.with_status(|s| s.extras_left_out) != want {
            assert!(t0.elapsed() < Duration::from_secs(5), "not {want}");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    says(true);
    assert_eq!(link.status().error, None);
    round_trip(&link, 4, Extras::default());
    says(false);
}

/// A render hears at once that the host refused its frame, and why.
#[test]
fn a_refused_frame_ends_the_wait() {
    let link = link(remote(RefHostOptions::default()), Extras::default(), 1);
    round_trip(&link, 1, Extras::default());
    let mut params = FrameParams::with_capacity(4);
    params.set("strength", PVal::F(2.0));
    let info = FrameInfo {
        width: W,
        height: H,
        timestamp_us: 0,
        extras: Extras::default(),
    };
    let seq = link.offer_blocking(info, &params, |px| px.fill(0));
    let t0 = Instant::now();
    match link.wait_result(seq, Duration::from_secs(20), |_| {}) {
        Err(NoResult::Refused(why)) => assert!(why.contains("strength"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(t0.elapsed() < Duration::from_secs(5));
}

/// A link that goes does not wait for its host (a node deleted while its
/// model works, on the render thread).
#[test]
fn dropping_a_link_waits_for_nothing() {
    let slow = RefHostOptions {
        delay: Duration::from_secs(3),
        ..Default::default()
    };
    let link = link(remote(slow), Extras::default(), 1);
    let info = FrameInfo {
        width: W,
        height: H,
        timestamp_us: 0,
        extras: Extras::default(),
    };
    link.offer_blocking(info, &FrameParams::with_capacity(0), |px| px.fill(0));
    let t0 = Instant::now();
    while link.with_status(|s| s.state != LinkState::Running) {
        assert!(t0.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
    // Let it send the frame.
    std::thread::sleep(Duration::from_millis(200));
    let t0 = Instant::now();
    drop(link);
    assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
}

/// Offering a frame with extra images and taking its result allocate
/// nothing once the buffers have their size (rule 2).
#[test]
fn steady_frames_with_extra_images_allocate_nothing() {
    let link = link(HostKind::Local(support::ref_host()), BOTH, 1);
    let mut params = FrameParams::with_capacity(4);
    params.set("control_scale", PVal::F(1.0));
    round_trip(&link, 1, BOTH);
    let info = FrameInfo {
        width: W,
        height: H,
        timestamp_us: 0,
        extras: BOTH,
    };
    let mut seen = link.result_seq();
    let (mut offered, mut taken, mut allocs) = (0, 0, 0);
    for frame in 0..200u32 {
        let before = ALLOCS.with(std::cell::Cell::get);
        offered += u32::from(
            link.offer(info, &params, |px| px.fill(frame as u8))
                .is_some(),
        );
        taken += u32::from(link.take(&mut seen, |out| assert_eq!(out.pixels.len(), LEN)));
        // The first frames bring the mailbox's parameters to their size.
        if frame >= 20 {
            allocs += ALLOCS.with(std::cell::Cell::get) - before;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        offered > 100 && taken > 20,
        "{offered} offered, {taken} taken"
    );
    assert_eq!(allocs, 0);
}

/// The reference host holds the engine to the protocol: a wrong length, a
/// repeated name and a stale slot are refused.
#[test]
fn malformed_extra_images_are_refused() {
    let host = listen(&support::ref_host(), &[]);
    let mut submit = FrameSubmit {
        seq: 5,
        timestamp_us: 0,
        model_id: "builtin.extras".into(),
        width: 4,
        height: 4,
        input_slot: None,
        output_slot: None,
        aux: Default::default(),
        aux_payload: vec!["control".into(), "style".into()],
        params: serde_json::Value::Null,
    };
    let inline = HostClient::connect(&host.addr, None, FramePath::Inline).unwrap();
    let caps = inline.capabilities().unwrap();
    assert_eq!(caps.features, ["aux-inline"]);
    inline.load_builtin("builtin.extras").unwrap();
    let code = |client: &HostClient, submit: &FrameSubmit, px: Option<&[u8]>| {
        let r = client.submit(submit, px).unwrap().wait();
        r.err().map(|e| e.code().unwrap())
    };
    assert_eq!(code(&inline, &submit, Some(&[0; 64 * 3])), None);
    assert_eq!(code(&inline, &submit, Some(&[0; 64 * 2])), Some(-32602));
    submit.aux_payload = vec!["style".into(), "style".into()];
    assert_eq!(code(&inline, &submit, Some(&[0; 64 * 3])), Some(-32602));

    let layout = RingLayout {
        slot_count: 3,
        width: 4,
        height: 4,
    };
    let mut shm = HostClient::connect(&host.addr, None, FramePath::Shm(layout)).unwrap();
    shm.load_builtin("builtin.extras").unwrap();
    let ring = shm.ring_mut().unwrap();
    ring.set_seq(0, 5);
    ring.set_seq(2, 4);
    submit.aux_payload.clear();
    (submit.input_slot, submit.output_slot) = (Some(0), Some(1));
    submit.aux.insert("control".into(), 2);
    assert_eq!(code(&shm, &submit, None), Some(codes::BAD_SLOT));
    shm.ring_mut().unwrap().set_seq(2, 5);
    assert_eq!(code(&shm, &submit, None), None);
    // Both sides have the ring mapped: its file is gone already.
    assert!(!cfg!(unix) || !shm.ring().unwrap().path().exists());
    submit.aux_payload = vec!["style".into()];
    assert_eq!(code(&shm, &submit, None), Some(-32602));
}
