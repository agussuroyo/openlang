use serde::{Deserialize, Serialize};

use crate::domain::Origin;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "code", content = "detail", rename_all = "snake_case")]
// `Error` is a global in TypeScript.
#[cfg_attr(feature = "ts", ts(rename = "AppError"))]
pub enum Error {
    /// The system refused to record this side of the conversation.
    #[error("permission needed to record {0}")]
    Permission(Origin),
    #[error("language not supported: {0}")]
    Language(String),
    #[error("model not installed: {0}")]
    ModelMissing(String),
    /// The user has to do something the app cannot do for them.
    #[error("action needed: {0}")]
    NeedsAction(String),
    #[error("invalid configuration: {0}")]
    Config(String),
    #[error("audio device: {0}")]
    Device(String),
    #[error("provider: {0}")]
    Provider(String),
    #[error("graph: {0}")]
    Graph(String),
    #[error("download paused: {0}")]
    Paused(String),
    #[error("download cancelled: {0}")]
    Cancelled(String),
}
