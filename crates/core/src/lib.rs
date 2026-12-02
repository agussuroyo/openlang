//! Domain model, ports and the processing graph. Knows no OS, UI or provider.

pub mod auto_language;
mod clauses;
mod clock;
pub mod cpu;
pub mod domain;
pub mod error;
pub(crate) mod graph;
pub mod language;
pub(crate) mod nodes;
pub mod ports;
mod progress;
pub mod realtime;
pub mod registry;
pub mod session;
pub mod settle;
mod speakers;
mod sync;
#[cfg(test)]
mod testing;
mod timeline;
pub mod utterance;
pub mod voice;
pub mod votes;

pub use error::{Error, Result};
