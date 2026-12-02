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
pub use separate::SeparateNode;
pub(crate) use sink::ReportOnce;
pub use sink::SinkNode;
pub use speaker::SpeakerNode;
pub use stt::SttNode;
pub use transform::TransformNode;
pub use translate::TranslateNode;
pub use voice::VoiceNode;

use crate::{Error, Result};
use separate::{LANE_A, LANE_B};

/// One speech lane: a recognizer, a translator and the sinks after them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    /// The voice that was talking, or the only one.
    A,
    /// A second voice talking at the same time. It is silent until two voices talk at once, so
    /// its recognizer and translators open on its first sound: a lane that never talks costs
    /// nothing.
    B,
}

impl Lane {
    /// The output of `SeparateNode` that feeds this lane.
    pub fn output(self) -> usize {
        match self {
            Self::A => LANE_A,
            Self::B => LANE_B,
        }
    }

    fn opens_at_start(self) -> bool {
        self == Self::A
    }

    /// The name of this lane's `stage`, as failures name it. Lane A's is the stage alone, as in a
    /// session of one lane.
    fn name(self, stage: &str) -> String {
        match self {
            Self::A => stage.to_owned(),
            Self::B => format!("{stage} (second voice)"),
        }
    }
}

/// What `Node::start` sets, or an error when it was not called.
fn started<T>(value: &Option<T>) -> Result<&T> {
    value.as_ref().ok_or_else(not_started)
}

fn not_started() -> Error {
    Error::Graph("node used before start".into())
}
