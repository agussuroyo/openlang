//! Who is speaking, and each voice alone when two talk at once. Three models run by tract on
//! the CPU, downloaded on demand: overlap detection, voice prints and voice separation.

mod embedder;
mod fbank;
mod module;
mod overlap;
mod separator;

use std::{path::PathBuf, sync::Arc};

use openlang_core::registry::Registry;

use crate::module::Module;

pub use separator::DELAY as SEPARATOR_DELAY;

/// `models` is the app's model folder; these live in its `speakers` folder.
pub fn register(registry: &mut Registry, models: PathBuf) {
    let directory = models.join("speakers");
    openlang_models::remove_stale_parts(&directory, 0);
    registry.overlap = Some(Arc::new(Module::<overlap::Overlap>::new(directory.clone())));
    registry.embedder = Some(Arc::new(Module::<embedder::Embedder>::new(
        directory.clone(),
    )));
    registry.separator = Some(Arc::new(Module::<separator::Separator>::new(directory)));
}
