//! Telling a clip's movies that the clip was launched (PRD A97).
//!
//! A layer switches clips inside its own cook, with Quantise some time
//! after the press, and its clips are never told. A Movie In restarts by
//! itself when it is shown after a time in which nothing read it; that is
//! not enough on the Stage, where a queued clip is read (it prerolls)
//! before it is shown, and where legato wants the place in time of the clip
//! before. So the show runs a [`Handover`] every frame, for every deck of
//! the project's own network ([`Stage::own_decks`]), groups included. It
//! reads each layer's status line and target, and tells the Movie In nodes
//! upstream of a clip one number, their `launched` parameter, as a live
//! value:
//!
//! - [`Tell::Wait`] while the clip is queued: the movie waits at Cue;
//! - [`Tell::At`] when the layer has switched to it: the time the movie's
//!   position counts from. That is the launch, or with legato the layer's
//!   origin, the launch of the first clip in an unbroken run of clips;
//! - [`Tell::Forget`] when the layer no longer shows the clip nor heads for
//!   it: the value is taken away, so a time told once is no launch later.
//!
//! The layer's switch is seen a frame late, in its status line, so a launch
//! is told with the time of the frame before; the movie counts from that
//! time and is in step from its second frame, having shown Cue in its
//! first. A legato launch is told at the press instead: the origin is
//! known then, and the movie prerolls in step.
//!
//! A movie that a layer shows (in the clip that plays or in the one fading
//! out) is told of no launch until a layer has switched to it, whatever
//! other clip it is also part of: a queued clip neither stops it nor moves
//! it. A movie in several clips, of one deck or of two, follows the clip
//! launched last.
//!
//! A deck that nothing reads does not cook, and its layers' status lines
//! stand still. What they show is not on screen, so their movies wait for a
//! queued clip elsewhere; but they keep the time they count from for when
//! the deck is read again.

use lsr_core::graph::{Network, NodeId};

use crate::{LAYER, LayerStatus, MAX_UPSTREAM, Stage};

/// The operator whose nodes are told.
pub const MOVIE: &str = "img.movie_in";

/// Its parameter the Stage sets.
pub const LAUNCHED: &str = "launched";

/// The `launched` value of a movie whose clip is queued: a time that does
/// not come.
pub const WAIT: f64 = 1e18;

/// What a movie is told.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tell {
    /// Its clip was launched: its position counts from this time.
    At(f64),
    /// Its clip is queued.
    Wait,
    /// Its clip is neither shown nor queued any more: nothing is told.
    Forget,
}

/// The Movie In nodes upstream of the clip `source`, not looking above
/// another layer (its clips are told by that layer) nor further than
/// [`MAX_UPSTREAM`] nodes.
pub fn clip_movies(net: &Network, source: NodeId, mut found: impl FnMut(NodeId)) {
    let mut seen = std::collections::BTreeSet::from([source]);
    let mut todo = vec![source];
    while let Some(id) = todo.pop() {
        let Some(node) = net.node(id) else { continue };
        if node.type_id == MOVIE {
            found(id);
        }
        if node.type_id == LAYER || seen.len() > MAX_UPSTREAM {
            continue;
        }
        for (_, from) in net.inputs_of(id) {
            if seen.insert(from.node) {
                todo.push(from.node);
            }
        }
    }
}

/// What is remembered of a layer.
#[derive(Debug)]
struct Track {
    layer: NodeId,
    /// The [`Handover::frames`] it was last read in: a group's layer is in
    /// two decks.
    frame: u64,
    /// The layer's cooks, as last read.
    cooks: u64,
    /// It cooked in the frame before: what it shows is on screen.
    cooking: bool,
    /// What plays, by the layer's status line as last read.
    playing: Option<usize>,
    /// What fades out, by the same.
    from: Option<usize>,
    /// The time the layer's position counts from: its last launch that
    /// was not legato.
    origin: f64,
    /// The clip the layer is heading for, and what its movies are told
    /// meanwhile.
    pending: Option<(usize, Tell)>,
}

/// What is remembered of a movie in a clip.
#[derive(Debug)]
struct Movie {
    node: NodeId,
    /// The time its position counts from, by the last launch of a clip it
    /// is part of, while a layer shows it.
    place: Option<f64>,
    /// What it was told last.
    told: Tell,
}

/// See the module docs.
#[derive(Debug, Default)]
pub struct Handover {
    /// (layer, slot, movie) for every Movie In upstream of a clip, sorted.
    clips: Vec<(NodeId, usize, NodeId)>,
    /// Those movies, each once, sorted.
    movies: Vec<Movie>,
    tracks: Vec<Track>,
    /// Frames so far.
    frames: u64,
    /// The time of the frame before: a switch seen now happened then.
    before: Option<f64>,
    /// The clips were read again since the last frame.
    read: bool,
}

/// Whether `movie` is part of `layer`'s clip in `slot`.
fn part_of(
    clips: &[(NodeId, usize, NodeId)],
    movie: NodeId,
    layer: NodeId,
    slot: Option<usize>,
) -> bool {
    slot.is_some_and(|slot| clips.binary_search(&(layer, slot, movie)).is_ok())
}

impl Handover {
    /// Reads the clips' movies again: call when the network changed, before
    /// the next [`Self::frame`]. A movie that is part of no clip any more is
    /// forgotten; the others are told what is new to them in that frame.
    pub fn read(&mut self, net: &Network, stage: &Stage, mut tell: impl FnMut(NodeId, Tell)) {
        self.tracks
            .retain(|t| stage.own_decks().any(|d| d.layer(t.layer).is_some()));
        self.clips.clear();
        for layer in stage.own_decks().flat_map(|d| &d.layers) {
            for clip in &layer.clips {
                clip_movies(net, clip.source, |m| {
                    self.clips.push((layer.node, clip.slot, m));
                });
            }
        }
        self.clips.sort_unstable();
        // A group's layers are in its own deck and in the one it is in.
        self.clips.dedup();
        let clips = &self.clips;
        self.movies.retain(|m| {
            let there = clips.iter().any(|c| c.2 == m.node);
            if !there && m.told != Tell::Forget {
                tell(m.node, Tell::Forget);
            }
            there
        });
        for (_, _, movie) in clips {
            if let Err(at) = self.movies.binary_search_by_key(movie, |m| m.node) {
                let new = Movie {
                    node: *movie,
                    place: None,
                    told: Tell::Forget,
                };
                self.movies.insert(at, new);
            }
        }
        self.read = true;
    }

    /// One frame at show time `time`, after the frame's launches are on
    /// the layers' targets and before the cook. `status` is a layer's
    /// status line as its last cook left it, and how often it has cooked.
    /// Allocates nothing once every layer has been seen.
    pub fn frame(
        &mut self,
        stage: &Stage,
        time: f64,
        status: impl Fn(NodeId) -> Option<(LayerStatus, u64)>,
        mut tell: impl FnMut(NodeId, Tell),
    ) {
        let before = self.before.replace(time).unwrap_or(time);
        self.frames += 1;
        let frame = self.frames;
        let mut changed = std::mem::take(&mut self.read);
        let Self {
            clips,
            movies,
            tracks,
            ..
        } = self;
        for layer in stage.own_decks().flat_map(|d| &d.layers) {
            let known = tracks.iter().position(|t| t.layer == layer.node);
            if known.is_some_and(|i| tracks[i].frame == frame) {
                continue;
            }
            let Some((status, cooks)) = status(layer.node) else {
                continue;
            };
            let i = known.unwrap_or_else(|| {
                // First sight: what plays was not launched just now.
                tracks.push(Track {
                    layer: layer.node,
                    frame,
                    // It has cooked, or it had no status.
                    cooks: cooks.wrapping_sub(1),
                    cooking: false,
                    playing: status.playing,
                    from: status.from,
                    origin: before,
                    pending: None,
                });
                tracks.len() - 1
            });
            let t = &mut tracks[i];
            t.frame = frame;
            let cooking = t.cooks != cooks;
            let switched = status.playing != t.playing;
            // The layer switched in the frame before. Legato keeps the
            // origin when a clip takes over from a clip.
            if switched && !(layer.legato && t.playing.is_some()) {
                t.origin = before;
            }
            if switched {
                for m in movies.iter_mut() {
                    if part_of(clips, m.node, layer.node, status.playing) {
                        m.place = Some(t.origin);
                    }
                }
            }
            // The clip the layer heads for, unless it is still on screen
            // (fading out). A driven target is not known here; its
            // launches are told as they are seen.
            let shown = |slot: usize| Some(slot) == status.playing || Some(slot) == status.from;
            let pending = layer
                .target
                .filter(|slot| !layer.target_driven && !shown(*slot))
                .map(|slot| {
                    let legato = layer.legato && status.playing.is_some();
                    (
                        slot,
                        if legato {
                            Tell::At(t.origin)
                        } else {
                            Tell::Wait
                        },
                    )
                });
            changed |=
                switched || cooking != t.cooking || status.from != t.from || pending != t.pending;
            t.cooks = cooks;
            t.cooking = cooking;
            t.playing = status.playing;
            t.from = status.from;
            t.pending = pending;
        }
        if !changed {
            return;
        }
        for m in movies {
            let shows = |t: &Track| {
                part_of(clips, m.node, t.layer, t.playing)
                    || part_of(clips, m.node, t.layer, t.from)
            };
            let shown = tracks.iter().any(shows);
            let on_screen = tracks.iter().any(|t| t.cooking && shows(t));
            if !shown {
                m.place = None;
            }
            // The layer heading for it; one that cooks before one that
            // does not.
            let queued = tracks
                .iter()
                .filter(|t| part_of(clips, m.node, t.layer, t.pending.map(|p| p.0)))
                .max_by_key(|t| t.cooking)
                .and_then(|t| t.pending)
                .filter(|_| !on_screen);
            let now = match (queued, m.place) {
                (Some((_, tell)), _) => tell,
                (None, Some(place)) => Tell::At(place),
                (None, None) => Tell::Forget,
            };
            if now != m.told {
                m.told = now;
                tell(m.node, now);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Stage;
    use lsr_core::graph::{Edit, Endpoint, Node, Param, Wire};
    use lsr_core::registry::Registry;
    use serde_json::{Value, json};

    fn node(net: &mut Network, reg: &Registry, ty: &str, name: &str) -> NodeId {
        let id = net.alloc_id();
        let node = Node::new(id, ty, name);
        net.apply(reg, Edit::AddNode { node }).unwrap();
        id
    }

    fn connect(net: &mut Network, reg: &Registry, wires: &[(NodeId, NodeId, &str)]) {
        for (from, to, input) in wires {
            let wire = Wire::new(Endpoint::new(*from, "out"), Endpoint::new(*to, *input));
            net.apply(reg, Edit::Connect { wire }).unwrap();
        }
    }

    fn set(net: &mut Network, reg: &Registry, node: NodeId, param: &str, value: Value) {
        let edit = Edit::SetParam {
            node,
            param: param.into(),
            value: Some(Param::constant(value)),
        };
        net.apply(reg, edit).unwrap();
    }

    /// A deck with one layer "l" of four clips: a movie, a movie behind a
    /// Level, a noise, and the first movie again behind another Level.
    /// Its target and status are set by the test, as the show's launches
    /// and the layer's cook would.
    struct Fixture {
        reg: Registry,
        net: Network,
        layer: NodeId,
        movies: [NodeId; 2],
        handover: Handover,
        target: Option<usize>,
        status: Option<LayerStatus>,
        cooks: u64,
    }

    fn fixture(params: &[(&str, Value)]) -> Fixture {
        let mut reg = Registry::default();
        lsr_ops_img::register(&mut reg);
        let mut net = Network::default();
        let mixer = node(&mut net, &reg, "img.mixer", "deck");
        let layer = node(&mut net, &reg, "img.layer", "l");
        let a = node(&mut net, &reg, MOVIE, "a");
        let b = node(&mut net, &reg, MOVIE, "b");
        let fx = node(&mut net, &reg, "img.level", "fx");
        let n = node(&mut net, &reg, "img.noise", "n");
        let again = node(&mut net, &reg, "img.level", "again");
        connect(
            &mut net,
            &reg,
            &[
                (layer, mixer, "layer0"),
                (a, layer, "clip0"),
                (b, fx, "in"),
                (fx, layer, "clip1"),
                (n, layer, "clip2"),
                (a, again, "in"),
                (again, layer, "clip3"),
            ],
        );
        for (p, v) in params {
            set(&mut net, &reg, layer, p, v.clone());
        }
        let mut f = Fixture {
            reg,
            net,
            layer,
            movies: [a, b],
            handover: Handover::default(),
            target: None,
            status: None,
            cooks: 0,
        };
        let stage = f.stage();
        f.handover.read(&f.net, &stage, |_, _| {});
        f
    }

    impl Fixture {
        fn stage(&self) -> Stage {
            let mut stage = Stage::read(&self.net, &self.reg);
            stage.follow_live(|_| Some(self.target));
            stage
        }

        /// The show's frame at `time`; returns what was told in it.
        fn frame(&mut self, time: f64) -> Vec<(NodeId, Tell)> {
            let stage = self.stage();
            let (status, layer) = (self.status, self.layer);
            self.cooks += 1;
            let mut told = Vec::new();
            self.handover.frame(
                &stage,
                time,
                |n| Some((status.filter(|_| n == layer)?, self.cooks)),
                |m, t| told.push((m, t)),
            );
            told
        }

        /// The network changed; returns what was told of it at once.
        fn read(&mut self) -> Vec<(NodeId, Tell)> {
            let stage = self.stage();
            let mut told = Vec::new();
            self.handover
                .read(&self.net, &stage, |m, t| told.push((m, t)));
            told
        }

        /// The layer's cook left this status, with no transition running.
        fn cooked(&mut self, playing: Option<usize>, queued: Option<Option<usize>>) {
            self.status = Some(LayerStatus {
                playing,
                from: None,
                queued,
            });
        }

        /// The same with `from` fading out.
        fn fading(&mut self, playing: usize, from: usize, queued: Option<Option<usize>>) {
            self.status = Some(LayerStatus {
                playing: Some(playing),
                from: Some(from),
                queued,
            });
        }
    }

    #[test]
    fn a_clips_movies_are_found_through_effects() {
        let f = fixture(&[]);
        let found = |slot| {
            let mut out = Vec::new();
            let stage = f.stage();
            let source = stage.decks[0].layers[0].clip(slot).unwrap().source;
            clip_movies(&f.net, source, |m| out.push(m));
            out
        };
        assert_eq!(found(0), [f.movies[0]]);
        assert_eq!(found(1), [f.movies[1]], "behind the Level");
        assert_eq!(found(2), [], "a noise is no movie");
        assert_eq!(found(3), [f.movies[0]], "one movie in two clips");
    }

    #[test]
    fn a_launch_is_told_with_the_time_of_the_layers_switch() {
        let mut f = fixture(&[]);
        let [a, b] = f.movies;
        f.cooked(None, None);
        assert_eq!(f.frame(1.0), [], "nothing plays, nothing is told");
        // Pressed before the frame at 2 s: the clip waits for the layer.
        f.target = Some(0);
        assert_eq!(f.frame(2.0), [(a, Tell::Wait)]);
        // A layer without Quantise switched in that cook.
        f.cooked(Some(0), None);
        assert_eq!(f.frame(2.02), [(a, Tell::At(2.0))]);
        assert_eq!(f.frame(2.04), [], "told once");

        // A quantised launch: queued for a second, then switched at 4 s.
        // The clip before is off the screen and is told nothing any more.
        f.target = Some(1);
        assert_eq!(f.frame(3.0), [(b, Tell::Wait)]);
        f.cooked(Some(0), Some(Some(1)));
        assert_eq!(f.frame(3.5), []);
        assert_eq!(f.frame(4.0), []);
        f.cooked(Some(1), None);
        assert_eq!(f.frame(4.02), [(a, Tell::Forget), (b, Tell::At(4.0))]);

        // A clip without a movie, then a stop.
        f.target = Some(2);
        assert_eq!(f.frame(5.0), []);
        f.cooked(Some(2), None);
        assert_eq!(f.frame(5.02), [(b, Tell::Forget)]);
        f.target = None;
        f.cooked(None, None);
        assert_eq!(f.frame(6.0), []);
    }

    #[test]
    fn a_press_that_does_not_launch_ends_the_wait() {
        let mut f = fixture(&[]);
        let [a, b] = f.movies;
        f.cooked(Some(2), None);
        f.target = Some(2);
        f.frame(1.0);
        f.target = Some(0);
        assert_eq!(f.frame(2.0), [(a, Tell::Wait)]);
        // Another clip is pressed while the first is queued.
        f.target = Some(1);
        assert_eq!(f.frame(2.5), [(a, Tell::Forget), (b, Tell::Wait)]);
        // Back to what plays: nothing is queued any more.
        f.target = Some(2);
        assert_eq!(f.frame(3.0), [(b, Tell::Forget)]);
        // An edit of the network leaves a queued movie waiting; one that
        // is part of no clip any more is forgotten.
        f.target = Some(0);
        f.frame(4.0);
        assert_eq!(f.read(), []);
        assert_eq!(f.frame(4.02), [], "still queued");
        let wires: Vec<Wire> = f
            .net
            .wires()
            .filter(|w| ["clip0", "clip3"].contains(&w.to.socket.as_str()))
            .collect();
        for wire in wires {
            f.net.apply(&f.reg, Edit::Disconnect { wire }).unwrap();
        }
        assert_eq!(f.read(), [(a, Tell::Forget)]);
        assert_eq!(f.frame(4.04), []);
    }

    #[test]
    fn legato_keeps_the_layers_origin() {
        let mut f = fixture(&[("legato", json!(true))]);
        let [a, b] = f.movies;
        f.cooked(None, None);
        f.frame(1.0);
        // From a stopped layer there is nothing to take over: a launch.
        f.target = Some(0);
        assert_eq!(f.frame(2.0), [(a, Tell::Wait)]);
        f.cooked(Some(0), None);
        assert_eq!(f.frame(2.02), [(a, Tell::At(2.0))]);
        // Over a playing clip the origin is known at the press, so the
        // movie is in step while it is queued and when it appears.
        f.target = Some(1);
        assert_eq!(f.frame(9.0), [(b, Tell::At(2.0))]);
        f.cooked(Some(0), Some(Some(1)));
        assert_eq!(f.frame(9.5), []);
        f.cooked(Some(1), None);
        assert_eq!(f.frame(10.0), [(a, Tell::Forget)], "b keeps its place");
        // Back to the first clip: the same origin, told again.
        f.target = Some(0);
        assert_eq!(f.frame(11.0), [(a, Tell::At(2.0))]);
        f.cooked(Some(0), None);
        assert_eq!(f.frame(11.02), [(b, Tell::Forget)]);
        // Through a clip without a movie the origin holds.
        f.target = Some(2);
        f.frame(12.0);
        f.cooked(Some(2), None);
        assert_eq!(f.frame(12.02), [(a, Tell::Forget)]);
        f.target = Some(0);
        assert_eq!(f.frame(13.0), [(a, Tell::At(2.0))]);
        f.cooked(Some(0), None);
        f.frame(13.02);
        // A stop breaks the run.
        f.target = None;
        f.cooked(None, None);
        assert_eq!(f.frame(14.0), [(a, Tell::Forget)]);
        f.target = Some(0);
        assert_eq!(f.frame(15.0), [(a, Tell::Wait)]);
        f.cooked(Some(0), None);
        assert_eq!(f.frame(15.02), [(a, Tell::At(15.0))]);
    }

    /// A flash or a one-shot is a launch and a launch back: without legato
    /// the clip below starts again, with it the clip below is where it
    /// would have been.
    #[test]
    fn a_return_is_a_launch_of_the_clip_below() {
        for legato in [false, true] {
            let mut f = fixture(&[("legato", json!(legato))]);
            let [a, b] = f.movies;
            f.target = Some(0);
            f.cooked(Some(0), None);
            f.frame(1.0);
            // The flash is pressed and plays.
            f.target = Some(1);
            f.frame(2.0);
            f.cooked(Some(1), None);
            f.frame(2.02);
            // Let go: back to clip 0.
            f.target = Some(0);
            let told = f.frame(3.0);
            f.cooked(Some(0), None);
            let after = f.frame(3.02);
            if legato {
                assert_eq!(told, [(a, Tell::At(1.0))], "the origin of first sight");
                assert_eq!(after, [(b, Tell::Forget)]);
            } else {
                assert_eq!(told, [(a, Tell::Wait)]);
                assert_eq!(after, [(a, Tell::At(3.0)), (b, Tell::Forget)]);
            }
        }
    }

    /// A movie on the screen is not made to wait: not the clip fading
    /// out when it is pressed again, nor a movie the playing clip shares
    /// with the queued one.
    #[test]
    fn a_movie_on_screen_does_not_wait() {
        let mut f = fixture(&[]);
        let [a, b] = f.movies;
        f.target = Some(0);
        f.cooked(Some(0), None);
        f.frame(1.0);
        // Clip 1 fades in over clip 0, which keeps what it was told.
        f.target = Some(1);
        assert_eq!(f.frame(2.0), [(b, Tell::Wait)]);
        f.fading(1, 0, None);
        assert_eq!(f.frame(2.02), [(b, Tell::At(2.0))]);
        // Clip 0 is pressed again while it fades out, on a quantised layer.
        f.target = Some(0);
        f.fading(1, 0, Some(Some(0)));
        assert_eq!(f.frame(2.5), [], "still on screen");
        // The fade is over and the launch still queued: now it waits.
        f.cooked(Some(1), Some(Some(0)));
        assert_eq!(f.frame(3.0), [(a, Tell::Wait)]);
        f.cooked(Some(0), None);
        assert_eq!(f.frame(4.0), [(a, Tell::At(3.0)), (b, Tell::Forget)]);

        // Clip 3 is the same movie behind an effect: queued, it must not
        // stop the movie that plays; launched, the movie is its own.
        f.target = Some(3);
        f.cooked(Some(0), Some(Some(3)));
        assert_eq!(f.frame(5.0), []);
        f.cooked(Some(3), None);
        assert_eq!(f.frame(6.0), [(a, Tell::At(5.0))], "and not forgotten");
    }

    #[test]
    fn a_layer_seen_playing_was_not_launched_and_a_driven_target_is_told_late() {
        // A project opens with clip 0 playing.
        let mut f = fixture(&[("target", json!(0))]);
        let [_, b] = f.movies;
        f.target = Some(0);
        f.cooked(Some(0), None);
        assert_eq!(f.frame(1.0), []);
        // The target follows an expression: the model's target is not what
        // plays, so nothing waits, and the switch is told when it is seen.
        f.net
            .apply(
                &f.reg,
                Edit::SetParam {
                    node: f.layer,
                    param: "target".into(),
                    value: Some(Param {
                        expr: Some("1".into()),
                        ..Param::constant(json!(0))
                    }),
                },
            )
            .unwrap();
        assert_eq!(f.read(), []);
        assert_eq!(f.frame(2.0), []);
        f.cooked(Some(1), None);
        assert_eq!(f.frame(2.02), [(b, Tell::At(2.0))]);
    }

    /// Two decks: "one", which the Stage shows, with the layer `x` (clips:
    /// movie `a`, the `shared` movie, a noise) and "two" with the layer `y`
    /// (movie `b`, the `shared` movie, a noise) and a group with the layer
    /// `z` (movie `c`, a noise).
    struct Decks {
        reg: Registry,
        net: Network,
        mixers: [NodeId; 2],
        layers: [NodeId; 3],
        b: NodeId,
        c: NodeId,
        shared: NodeId,
        handover: Handover,
        /// By layer: its target, what its last cook left, and its cooks.
        targets: [Option<usize>; 3],
        status: [LayerStatus; 3],
        cooks: [u64; 3],
        /// Whether deck "one" is read, so that it cooks.
        one_cooks: bool,
    }

    const X: usize = 0;
    const Y: usize = 1;
    const Z: usize = 2;
    const STOPPED: LayerStatus = LayerStatus {
        playing: None,
        from: None,
        queued: None,
    };

    fn decks(legato: bool) -> Decks {
        let mut reg = Registry::default();
        lsr_ops_img::register(&mut reg);
        let mut net = Network::default();
        let mut add = |ty: &str, name: &str| node(&mut net, &reg, ty, name);
        let mixers = [add("img.mixer", "one"), add("img.mixer", "two")];
        let group = add("img.mixer", "group");
        let layers = ["x", "y", "z"].map(|n| add("img.layer", n));
        let [a, b, c, shared] = ["a", "b", "c", "shared"].map(|n| add(MOVIE, n));
        let still = add("img.noise", "still");
        let [x, y, z] = layers;
        connect(
            &mut net,
            &reg,
            &[
                (x, mixers[0], "layer0"),
                (y, mixers[1], "layer0"),
                (group, mixers[1], "layer1"),
                (z, group, "layer0"),
                (a, x, "clip0"),
                (shared, x, "clip1"),
                (still, x, "clip2"),
                (b, y, "clip0"),
                (shared, y, "clip1"),
                (still, y, "clip2"),
                (c, z, "clip0"),
                (still, z, "clip2"),
            ],
        );
        set(&mut net, &reg, mixers[0], "stage", json!(true));
        for l in layers {
            set(&mut net, &reg, l, "legato", json!(legato));
        }
        let mut d = Decks {
            reg,
            net,
            mixers,
            layers,
            b,
            c,
            shared,
            handover: Handover::default(),
            targets: [None; 3],
            status: [STOPPED; 3],
            cooks: [0; 3],
            one_cooks: true,
        };
        assert_eq!(d.read(), []);
        assert_eq!(d.frame(0.0), []);
        d
    }

    impl Decks {
        fn stage(&self) -> Stage {
            let mut stage = Stage::read(&self.net, &self.reg);
            stage.follow_live(|n| {
                let i = self.layers.iter().position(|l| *l == n)?;
                Some(self.targets[i])
            });
            stage
        }

        fn read(&mut self) -> Vec<(NodeId, Tell)> {
            let stage = self.stage();
            let mut told = Vec::new();
            self.handover
                .read(&self.net, &stage, |m, t| told.push((m, t)));
            told
        }

        fn frame(&mut self, time: f64) -> Vec<(NodeId, Tell)> {
            for (i, cooks) in self.cooks.iter_mut().enumerate() {
                *cooks += u64::from(i != X || self.one_cooks);
            }
            let stage = self.stage();
            let mut told = Vec::new();
            self.handover.frame(
                &stage,
                time,
                |n| {
                    let i = self.layers.iter().position(|l| *l == n)?;
                    Some((self.status[i], self.cooks[i]))
                },
                |m, t| told.push((m, t)),
            );
            told
        }

        /// `layer` has switched to its target.
        fn switched(&mut self, layer: usize) {
            self.status[layer].playing = self.targets[layer];
        }

        /// A clip launched on a layer without Quantise in the frame at
        /// `time`, and the frame after it.
        fn launch(&mut self, layer: usize, slot: usize, time: f64) {
            self.targets[layer] = Some(slot);
            self.frame(time);
            self.switched(layer);
            self.frame(time + 0.02);
        }
    }

    /// A launch on a deck the Stage does not show, and in a group under
    /// it, is told as on the Stage's own, once.
    #[test]
    fn every_decks_movies_are_told() {
        for (layer, legato) in [(Y, false), (Z, false), (Y, true), (Z, true)] {
            let mut d = decks(legato);
            let movie = if layer == Y { d.b } else { d.c };
            d.launch(layer, 2, 1.0);
            d.targets[layer] = Some(0);
            let place = if legato { 1.0 } else { 4.0 };
            let queued = if legato { Tell::At(1.0) } else { Tell::Wait };
            assert_eq!(d.frame(3.0), [(movie, queued)]);
            assert_eq!(d.frame(4.0), [], "queued until the beat");
            d.switched(layer);
            let told = d.frame(4.02);
            if legato {
                assert_eq!(told, [], "in place since the press");
            } else {
                assert_eq!(told, [(movie, Tell::At(place))]);
            }
            d.targets[layer] = None;
            d.switched(layer);
            assert_eq!(d.frame(5.0), [(movie, Tell::Forget)]);
        }
    }

    /// A movie in clips of two decks follows the clip launched last, and
    /// while one deck shows it a launch queued on the other neither stops
    /// nor moves it.
    #[test]
    fn a_movie_of_two_decks_follows_the_last_launch() {
        for legato in [false, true] {
            let mut d = decks(legato);
            let shared = d.shared;
            d.launch(Y, 2, 1.0);
            d.targets[X] = Some(1);
            assert_eq!(d.frame(2.0), [(shared, Tell::Wait)]);
            d.switched(X);
            assert_eq!(d.frame(2.02), [(shared, Tell::At(2.0))]);
            d.targets[Y] = Some(1);
            assert_eq!(d.frame(3.0), [], "on screen");
            d.switched(Y);
            let place = if legato { 1.0 } else { 3.0 };
            assert_eq!(d.frame(3.02), [(shared, Tell::At(place))]);
            // It keeps its place until both have left it.
            d.launch(X, 2, 4.0);
            assert_eq!(d.handover.movies.last().unwrap().told, Tell::At(place));
            d.targets[Y] = Some(2);
            d.switched(Y);
            assert_eq!(d.frame(5.0), [(shared, Tell::Forget)]);
        }
    }

    /// The clip that shows a movie ends while the movie is queued on the
    /// other deck: from then on it waits for its beat.
    #[test]
    fn a_queued_movie_waits_once_it_is_off_the_screen() {
        let mut d = decks(false);
        d.launch(X, 1, 1.0);
        d.targets[Y] = Some(1);
        assert_eq!(d.frame(2.0), []);
        d.targets[X] = Some(2);
        d.switched(X);
        assert_eq!(d.frame(2.5), [(d.shared, Tell::Wait)]);
    }

    /// Showing another deck changes nothing for the movies of either, with
    /// a clip playing on each and one queued.
    #[test]
    fn showing_another_deck_tells_no_movie() {
        let mut d = decks(false);
        d.launch(X, 0, 1.0);
        d.launch(Y, 0, 2.0);
        d.targets[Y] = Some(1);
        assert_eq!(d.frame(3.0), [(d.shared, Tell::Wait)]);
        for shown in [1, 0] {
            for (i, mixer) in d.mixers.into_iter().enumerate() {
                set(&mut d.net, &d.reg, mixer, "stage", json!(i == shown));
            }
            assert_eq!(d.stage().deck().unwrap().mixer, d.mixers[shown]);
            assert_eq!(d.read(), []);
            assert_eq!(d.frame(4.0), []);
            assert_eq!(d.frame(4.02), []);
        }
    }

    /// A deck that nothing reads shows nothing: its movie waits when it is
    /// queued on another deck, and is back in its place when that comes to
    /// nothing or the deck is read again.
    #[test]
    fn a_deck_that_does_not_cook_holds_no_movie_back() {
        let mut d = decks(false);
        let shared = d.shared;
        d.launch(X, 1, 1.0);
        d.one_cooks = false;
        assert_eq!(d.frame(2.0), [], "it keeps its place");
        d.targets[Y] = Some(1);
        assert_eq!(d.frame(3.0), [(shared, Tell::Wait)]);
        d.targets[Y] = None;
        assert_eq!(d.frame(4.0), [(shared, Tell::At(1.0))]);
        d.targets[Y] = Some(1);
        assert_eq!(d.frame(5.0), [(shared, Tell::Wait)]);
        d.one_cooks = true;
        assert_eq!(d.frame(5.02), [(shared, Tell::At(1.0))], "on screen again");
        d.switched(Y);
        assert_eq!(d.frame(6.0), [(shared, Tell::At(5.02))]);
    }
}
