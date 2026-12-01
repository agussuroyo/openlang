//! What the audio sources share, whichever library captures.

/// Seconds of audio a capture holds for its reader.
pub const RING_SECONDS: usize = 4;

#[cfg(target_os = "macos")]
pub mod listener;
