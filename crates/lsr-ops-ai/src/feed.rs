//! The Prompt Clips playing on a deck, set on the AI nodes that follow it
//! (FR-A5): what `lsr_stage::ai` works out, as live values of an engine.
//! The show and `lasair render` run it once a frame before the cook, so a
//! deck gives its followers the same prompts live and offline.
//!
//! A text wired into a clip is read as it was after the last cook, like the
//! deck's clock. Whoever cooks asks for [`ClipFeeds::texts`] too, so a
//! clip's text is there when the clip is launched.

use lsr_core::dat::Dat;
use lsr_core::graph::NodeId;
use lsr_gpu::engine::Engine;
use lsr_stage::Stage;
use lsr_stage::ai::{Feeds, LiveValue};
use serde_json::{Value, json};

use crate::text::wired_prompt;

/// See the module docs.
#[derive(Debug, Default)]
pub struct ClipFeeds {
    /// The feeds and the engine revision they were read at.
    feeds: Option<(u64, Feeds)>,
    /// Crossfaders this frame, by mixer (keeps its capacity).
    crossfaders: Vec<(NodeId, f64)>,
    /// The wired texts this frame, by node (keeps its capacity).
    texts: Vec<(NodeId, Dat)>,
}

impl ClipFeeds {
    /// Sets the followers' live values for what plays on `stage` (read from
    /// the engine's network, with this frame's targets) at `beat`. Allocates
    /// nothing while neither the network nor a prompt changes.
    pub fn frame(&mut self, engine: &mut Engine, stage: &Stage, beat: f64) {
        let rev = engine.revision();
        if self.feeds.as_ref().is_none_or(|f| f.0 != rev) {
            let feeds = Feeds::read(engine.network(), engine.registry(), stage);
            self.feeds = Some((rev, feeds));
        }
        let Some((_, feeds)) = &mut self.feeds else {
            return;
        };
        self.crossfaders.clear();
        for f in &feeds.feeds {
            if let Some(x) = engine
                .live_values()
                .get(f.mixer, "crossfader")
                .and_then(Value::as_f64)
            {
                self.crossfaders.push((f.mixer, x));
            }
        }
        // Shared values: a clone is a counter, not a copy of the text.
        for n in feeds.texts() {
            if let Some(d) = engine.dat(n) {
                self.texts.push((n, d.clone()));
            }
        }
        let (crossfaders, texts) = (&self.crossfaders, &self.texts);
        feeds.frame(
            beat,
            |m| crossfaders.iter().find(|c| c.0 == m).map(|c| c.1),
            |layer| {
                stage
                    .decks
                    .iter()
                    .find_map(|d| d.layer(layer))
                    .and_then(|l| l.target)
            },
            |n| wired_prompt(texts.iter().find(|t| t.0 == n).map(|t| &t.1)),
            |node, param, v| match v {
                LiveValue::Value(v) => engine.set_live(node, param, Some(v)),
                LiveValue::Text(t) => {
                    // A `Value` of a text is a copy of it: made only when
                    // the text changes.
                    let set = engine.live_values().get(node, param);
                    if set.and_then(Value::as_str) != Some(t) {
                        engine.set_live(node, param, Some(&json!(t)));
                    }
                }
                LiveValue::Float(f) => engine.set_live(node, param, Some(&json!(f))),
                LiveValue::Int(i) => engine.set_live(node, param, Some(&json!(i))),
            },
        );
        self.texts.clear();
    }

    /// Whether an AI node follows a deck, as of the last frame.
    pub fn active(&self) -> bool {
        self.feeds.as_ref().is_some_and(|f| !f.1.feeds.is_empty())
    }

    /// The nodes whose texts the clips of the followed decks read: they
    /// cook with the frame, whichever clips play.
    pub fn texts(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.feeds.iter().flat_map(|f| f.1.texts())
    }
}
