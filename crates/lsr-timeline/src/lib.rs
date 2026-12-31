//! Timeline (PRD §7.4 FR-T1–T3, decision A54): keyframe tracks for any
//! number parameter, markers, cues with conditions, a transport, and
//! timecode chase.
//!
//! - The document is `timeline.toml` in the project
//!   (`lsr_format::timeline::TimelineDoc`).
//! - [`Timeline`] binds it to a network and, each frame, evaluates tracks
//!   at the playhead into live values and fires cues the playhead crossed
//!   (allocation-free after binding).
//! - [`Transport`] moves the playhead: play, pause, stop, loop, scrub, on
//!   the local clock or chasing MTC/LTC ([`chase`]).
//! - [`Player`] drives an engine with both: `Engine::set_live` for tracks
//!   and held cue values, edits for cue `set` and `launch` actions (live
//!   only; offline renders hold every action as a live value).
//! - [`Recorder`] keeps what parameters were while the playhead moved, and
//!   [`record::write`] puts the take into the document as step keys (the
//!   app records the Stage's launches with it, PRD A98).
//! - [`MoveRecorder`] keeps what a hand does to faders while the playhead
//!   moves, and [`moves::write`] puts those moves into the document as
//!   linear keys (the Stage's crossfader, master and levels, PRD A100).
//!
//! User reference: `docs/timeline.md`.

pub mod chase;
pub mod curve;
mod eval;
pub mod moves;
mod player;
pub mod record;
pub mod transport;

pub use chase::{Chase, ChaseConfig, ChaseState, LtcInput, MtcInput};
pub use eval::{NoSignals, Op, OpKind, Signals, Slot, Timeline};
pub use moves::{Fader, MoveRecorder, Moves, Reading};
pub use player::{EngineSignals, Player};
pub use record::{Recorder, Take};
pub use transport::{ClockSource, Motion, PlayState, Transport};
