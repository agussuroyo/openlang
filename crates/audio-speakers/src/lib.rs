//! Who is speaking, and each voice alone when two talk at once. Three models on the CPU,
//! downloaded on demand: overlap detection and voice prints run by tract, voice separation by
//! onnxruntime where it has binaries (not on Intel Macs).

mod embedder;
mod fbank;
mod module;
mod overlap;
#[cfg(separates)]
mod priority;
#[cfg(separates)]
mod separator;

use std::{path::PathBuf, sync::Arc};

use openlang_core::registry::Registry;

use crate::module::Module;

/// `models` is the app's model folder; these live in its `speakers` folder.
pub fn register(registry: &mut Registry, models: PathBuf) {
    let directory = models.join("speakers");
    openlang_models::remove_stale_parts(&directory, 0);
    registry.overlap = Some(Arc::new(Module::<overlap::Overlap>::new(directory.clone())));
    registry.embedder = Some(Arc::new(Module::<embedder::Embedder>::new(
        directory.clone(),
    )));
    #[cfg(separates)]
    {
        registry.separator = Some(Arc::new(Module::<separator::Separator>::new(directory)));
    }
}
