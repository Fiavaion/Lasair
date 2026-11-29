//! Telling a clip's movies that the clip was launched (PRD A97).
//!
//! A layer switches clips inside its own cook, with Quantise some time
//! after the press, and its clips are never told. A Movie In restarts by
//! itself when it is shown after a time in which nothing read it; that is
//! not enough on the Stage, where a queued clip is read (it prerolls)
//! before it is shown, and where legato wants the place in time of the clip
//! before. So the show runs a [`Handover`] every frame. It reads each
//! layer's status line and target, and tells the Movie In nodes upstream of
//! a clip one number, their `launched` parameter, as a live value:
//!
//! - [`Tell::Wait`] while the clip is queued: the movie waits at Cue;
//! - [`Tell::At`] when the layer has switched to it: the time the movie's
//!   position counts from. That is the launch, or with legato the layer's
//!   origin, the launch of the first clip in an unbroken run of clips;
//! - [`Tell::NoWait`] when a queued clip was not launched after all.
//!
//! The layer's switch is seen a frame late, in its status line, so a launch
//! is told with the time of the frame before; the movie counts from that
//! time and is in step from its second frame, having shown Cue in its
//! first. A legato launch is told at the press instead: the origin is
//! known then, and the movie prerolls in step.

use lsr_core::graph::{Network, NodeId};

use crate::{Deck, LAYER, LayerStatus, MAX_UPSTREAM};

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
    /// The clip is no longer queued: stop waiting, if it still waits.
    NoWait,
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
    /// What plays, by the layer's status line as last read.
    playing: Option<usize>,
    /// The time the layer's position counts from: its last launch that
    /// was not legato.
    origin: f64,
    /// The clip the layer is heading for and whose movies were told so.
    pending: Option<usize>,
}

/// See the module docs.
#[derive(Debug, Default)]
pub struct Handover {
    /// (layer, slot, movie) for every Movie In upstream of a clip, sorted.
    movies: Vec<(NodeId, usize, NodeId)>,
    tracks: Vec<Track>,
    /// The time of the frame before: a switch seen now happened then.
    before: Option<f64>,
}

/// The movies of `layer`'s clip in `slot`.
fn movies_of(
    movies: &[(NodeId, usize, NodeId)],
    layer: NodeId,
    slot: usize,
) -> impl Iterator<Item = NodeId> + '_ {
    let start = movies.partition_point(|m| (m.0, m.1) < (layer, slot));
    movies[start..]
        .iter()
        .take_while(move |m| (m.0, m.1) == (layer, slot))
        .map(|m| m.2)
}

impl Handover {
    /// Reads the clips' movies again: call when the network changed, with
    /// the deck the Stage shows. Movies that wait stop waiting first (the
    /// next [`Self::frame`] tells those still queued again), since a clip
    /// may have lost its movie or the deck its layer.
    pub fn read(&mut self, net: &Network, deck: Option<&Deck>, mut tell: impl FnMut(NodeId, Tell)) {
        for t in &mut self.tracks {
            if let Some(slot) = t.pending.take() {
                for m in movies_of(&self.movies, t.layer, slot) {
                    tell(m, Tell::NoWait);
                }
            }
        }
        self.tracks
            .retain(|t| deck.is_some_and(|d| d.layer(t.layer).is_some()));
        self.movies.clear();
        for layer in deck.iter().flat_map(|d| &d.layers) {
            for clip in &layer.clips {
                clip_movies(net, clip.source, |m| {
                    self.movies.push((layer.node, clip.slot, m));
                });
            }
        }
        self.movies.sort_unstable();
    }

    /// One frame at show time `time`, after the frame's launches are on
    /// the layers' targets and before the cook. `status` is a layer's
    /// status line as its last cook left it. Allocates nothing once every
    /// layer has been seen.
    pub fn frame(
        &mut self,
        deck: &Deck,
        time: f64,
        status: impl Fn(NodeId) -> Option<LayerStatus>,
        mut tell: impl FnMut(NodeId, Tell),
    ) {
        let before = self.before.replace(time).unwrap_or(time);
        let Self { movies, tracks, .. } = self;
        for layer in &deck.layers {
            let Some(status) = status(layer.node) else {
                continue;
            };
            let i = tracks
                .iter()
                .position(|t| t.layer == layer.node)
                .unwrap_or_else(|| {
                    // First sight: what plays was not launched just now.
                    tracks.push(Track {
                        layer: layer.node,
                        playing: status.playing,
                        origin: before,
                        pending: None,
                    });
                    tracks.len() - 1
                });
            let t = &mut tracks[i];
            if status.playing != t.playing {
                // The layer switched in the frame before. Legato keeps the
                // origin when a clip takes over from a clip.
                if !(layer.legato && t.playing.is_some()) {
                    t.origin = before;
                }
                t.playing = status.playing;
                if let Some(slot) = status.playing {
                    for m in movies_of(movies, layer.node, slot) {
                        tell(m, Tell::At(t.origin));
                    }
                    if t.pending == Some(slot) {
                        t.pending = None;
                    }
                }
            }
            // A driven target is not known here; its launches are told as
            // they are seen.
            let pending = layer
                .target
                .filter(|slot| !layer.target_driven && Some(*slot) != t.playing);
            if pending != t.pending {
                if let Some(old) = t.pending {
                    for m in movies_of(movies, layer.node, old) {
                        tell(m, Tell::NoWait);
                    }
                }
                if let Some(new) = pending {
                    let say = if layer.legato && t.playing.is_some() {
                        Tell::At(t.origin)
                    } else {
                        Tell::Wait
                    };
                    for m in movies_of(movies, layer.node, new) {
                        tell(m, say);
                    }
                }
                t.pending = pending;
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

    /// A deck with one layer "l" of three clips: a movie, a movie behind a
    /// Level, and a noise. Its target and status are set by the test, as
    /// the show's launches and the layer's cook would.
    struct Fixture {
        reg: Registry,
        net: Network,
        layer: NodeId,
        movies: [NodeId; 2],
        handover: Handover,
        target: Option<usize>,
        status: Option<LayerStatus>,
        told: Vec<(NodeId, Tell)>,
    }

    fn fixture(params: &[(&str, Value)]) -> Fixture {
        let mut reg = Registry::default();
        lsr_ops_img::register(&mut reg);
        let mut net = Network::default();
        let node = |net: &mut Network, ty: &str, name: &str| {
            let id = net.alloc_id();
            net.apply(
                &reg,
                Edit::AddNode {
                    node: Node::new(id, ty, name),
                },
            )
            .unwrap();
            id
        };
        let mixer = node(&mut net, "img.mixer", "deck");
        let layer = node(&mut net, "img.layer", "l");
        let a = node(&mut net, MOVIE, "a");
        let b = node(&mut net, MOVIE, "b");
        let fx = node(&mut net, "img.level", "fx");
        let n = node(&mut net, "img.noise", "n");
        for (from, to, input) in [
            (layer, mixer, "layer0"),
            (a, layer, "clip0"),
            (b, fx, "in"),
            (fx, layer, "clip1"),
            (n, layer, "clip2"),
        ] {
            net.apply(
                &reg,
                Edit::Connect {
                    wire: Wire::new(Endpoint::new(from, "out"), Endpoint::new(to, input)),
                },
            )
            .unwrap();
        }
        for (p, v) in params {
            net.apply(
                &reg,
                Edit::SetParam {
                    node: layer,
                    param: (*p).into(),
                    value: Some(Param::constant(v.clone())),
                },
            )
            .unwrap();
        }
        let mut f = Fixture {
            reg,
            net,
            layer,
            movies: [a, b],
            handover: Handover::default(),
            target: None,
            status: None,
            told: Vec::new(),
        };
        let deck = f.deck();
        f.handover.read(&f.net, Some(&deck), |_, _| {});
        f
    }

    impl Fixture {
        fn deck(&self) -> Deck {
            let mut stage = Stage::read(&self.net, &self.reg);
            stage.follow_live(|_| Some(self.target));
            stage.deck().unwrap().clone()
        }

        /// The show's frame at `time`; returns what was told in it.
        fn frame(&mut self, time: f64) -> Vec<(NodeId, Tell)> {
            let deck = self.deck();
            let (status, layer) = (self.status, self.layer);
            self.told.clear();
            let told = &mut self.told;
            self.handover.frame(
                &deck,
                time,
                |n| status.filter(|_| n == layer),
                |m, t| told.push((m, t)),
            );
            self.told.clone()
        }

        /// The layer's cook left this status.
        fn cooked(&mut self, playing: Option<usize>, queued: Option<Option<usize>>) {
            self.status = Some(LayerStatus { playing, queued });
        }
    }

    #[test]
    fn a_clips_movies_are_found_through_effects() {
        let f = fixture(&[]);
        let found = |slot| {
            let mut out = Vec::new();
            let deck = f.deck();
            let source = deck.layers[0].clip(slot).unwrap().source;
            clip_movies(&f.net, source, |m| out.push(m));
            out
        };
        assert_eq!(found(0), [f.movies[0]]);
        assert_eq!(found(1), [f.movies[1]], "behind the Level");
        assert_eq!(found(2), [], "a noise is no movie");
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
        f.target = Some(1);
        assert_eq!(f.frame(3.0), [(b, Tell::Wait)]);
        f.cooked(Some(0), Some(Some(1)));
        assert_eq!(f.frame(3.5), []);
        assert_eq!(f.frame(4.0), []);
        f.cooked(Some(1), None);
        assert_eq!(f.frame(4.02), [(b, Tell::At(4.0))]);

        // A clip without a movie, then a stop: nothing to tell.
        f.target = Some(2);
        assert_eq!(f.frame(5.0), []);
        f.cooked(Some(2), None);
        assert_eq!(f.frame(5.02), []);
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
        assert_eq!(f.frame(2.5), [(a, Tell::NoWait), (b, Tell::Wait)]);
        // Back to what plays: nothing is queued any more.
        f.target = Some(2);
        assert_eq!(f.frame(3.0), [(b, Tell::NoWait)]);
        // An edit of the network ends every wait before it reads again.
        f.target = Some(0);
        f.frame(4.0);
        let deck = f.deck();
        let mut told = Vec::new();
        f.handover
            .read(&f.net, Some(&deck), |m, t| told.push((m, t)));
        assert_eq!(told, [(a, Tell::NoWait)]);
        assert_eq!(f.frame(4.02), [(a, Tell::Wait)], "still queued: told again");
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
        assert_eq!(f.frame(10.0), [(b, Tell::At(2.0))], "the same time again");
        // Through a clip without a movie the origin holds.
        f.target = Some(2);
        f.frame(11.0);
        f.cooked(Some(2), None);
        f.frame(11.02);
        f.target = Some(0);
        assert_eq!(f.frame(12.0), [(a, Tell::At(2.0))]);
        // A stop breaks the run.
        f.target = None;
        f.cooked(None, None);
        f.frame(13.0);
        f.target = Some(0);
        assert_eq!(f.frame(14.0), [(a, Tell::Wait)]);
        f.cooked(Some(0), None);
        assert_eq!(f.frame(14.02), [(a, Tell::At(14.0))]);
    }

    #[test]
    fn a_layer_seen_playing_was_not_launched_and_a_driven_target_is_told_late() {
        // A project opens with clip 0 playing.
        let mut f = fixture(&[("target", json!(0))]);
        let [a, b] = f.movies;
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
        let deck = f.deck();
        f.handover.read(&f.net, Some(&deck), |_, _| {});
        assert_eq!(f.frame(2.0), []);
        f.cooked(Some(1), None);
        assert_eq!(f.frame(2.02), [(b, Tell::At(2.0))]);
        let _ = a;
    }
}
