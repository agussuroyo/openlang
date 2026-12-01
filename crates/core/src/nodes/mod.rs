//! Thin graph nodes around the ports.

mod enhance;
mod sink;
mod speaker;
mod stt;
mod transform;
mod translate;
mod voice;

pub use enhance::EnhanceNode;
pub use sink::SinkNode;
pub use speaker::SpeakerNode;
pub use stt::SttNode;
pub use transform::TransformNode;
pub use translate::{TranslateNode, primary, same_language, traditional_chinese};
pub use voice::VoiceNode;

use crate::{Error, Result, graph::Emitter};

fn started(out: &Option<Emitter>) -> Result<&Emitter> {
    out.as_ref()
        .ok_or_else(|| Error::Graph("node used before start".into()))
}
