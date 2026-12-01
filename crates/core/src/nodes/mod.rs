//! Thin graph nodes around the ports.

mod enhance;
mod separate;
mod sink;
mod speaker;
mod stt;
mod transform;
mod translate;
mod voice;

pub use enhance::EnhanceNode;
pub use separate::{LANE_A, LANE_B, SeparateNode};
pub use sink::SinkNode;
pub use speaker::SpeakerNode;
pub use stt::SttNode;
pub use transform::TransformNode;
pub use translate::TranslateNode;
pub use voice::VoiceNode;

use crate::{Error, Result};

/// What `Node::start` sets, or an error when it was not called.
fn started<T>(value: &Option<T>) -> Result<&T> {
    value.as_ref().ok_or_else(not_started)
}

fn not_started() -> Error {
    Error::Graph("node used before start".into())
}
