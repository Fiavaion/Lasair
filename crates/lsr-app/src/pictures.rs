//! The pictures the show makes for the editor (PRD A78): the viewed
//! node's image and each output window's, drawn into display textures
//! (`viewer.rs`). The report carries the textures themselves, which are
//! handles to GPU memory both sides may hold; the editor gives them to
//! egui and never touches the engine's own results.

use lsr_core::graph::NodeId;
use lsr_gpu::engine::Engine;

use crate::viewer::{Display, Mode, Picture};

/// The pictures as of the last frame.
#[derive(Debug, Default)]
pub struct PicturesReport {
    /// The viewed node's picture, if it has an image.
    pub viewed: Option<(NodeId, Picture)>,
    /// One per node cooked for an output that has an image.
    pub outputs: Vec<(NodeId, Picture)>,
    /// The Stage's clips, by their source node, while the Stage tab asks
    /// for them (`clip_pictures.rs`).
    pub clips: Vec<(NodeId, Picture)>,
}

impl PicturesReport {
    pub fn output(&self, node: NodeId) -> Option<&Picture> {
        self.outputs
            .iter()
            .find(|(n, _)| *n == node)
            .map(|(_, p)| p)
    }
}

/// See the module docs.
#[derive(Debug, Default)]
pub struct Pictures {
    viewer: Display,
    /// The viewer's settings.
    mode: Mode,
    ev: f32,
    outputs: Vec<(NodeId, Display)>,
}

impl Pictures {
    pub fn set_viewer(&mut self, mode: Mode, ev: f32) {
        self.mode = mode;
        self.ev = ev;
    }

    /// After the cook: draws the pictures that need it (all when
    /// something `cooked`) and refills `out`. Allocates nothing while the
    /// nodes and their sizes stay the same.
    pub fn frame(
        &mut self,
        engine: &Engine,
        viewed: Option<NodeId>,
        outputs: &[NodeId],
        cooked: bool,
        out: &mut PicturesReport,
    ) {
        let (device, queue) = (engine.device(), engine.queue());
        out.viewed = None;
        if let Some(node) = viewed
            && let Some(source) = engine.result(node)
        {
            let (mode, ev) = (self.mode, self.ev);
            let picture = self
                .viewer
                .show(device, queue, node, source, mode, ev, cooked);
            out.viewed = Some((node, picture.clone()));
        }
        self.outputs.retain(|(id, _)| outputs.contains(id));
        out.outputs.clear();
        for &id in outputs {
            let Some(source) = engine.result(id) else {
                continue;
            };
            let i = match self.outputs.iter().position(|(n, _)| *n == id) {
                Some(i) => i,
                None => {
                    self.outputs.push((id, Display::default()));
                    self.outputs.len() - 1
                }
            };
            // RGB: projectors show no alpha.
            let picture = self.outputs[i]
                .1
                .show(device, queue, id, source, Mode::Rgb, 0.0, cooked);
            out.outputs.push((id, picture.clone()));
        }
    }
}
