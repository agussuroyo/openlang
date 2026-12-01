//! What the three models share: their files on disk, how tract loads two of them, and one provider
//! that downloads, loads and warms a model, then lends it to every session while any holds it.

use std::{
    marker::PhantomData,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, Weak},
};

use openlang_core::{Error, Result, ports::*};
use openlang_models::Download;
use tract_onnx::prelude::*;

pub type Plan = Arc<TypedRunnableModel>;

pub fn failed(e: impl std::fmt::Display) -> Error {
    Error::Provider(format!("speakers: {e}"))
}

/// One model file, pinned by its checksum.
pub struct File {
    pub name: &'static str,
    pub url: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

impl File {
    pub fn path(&self, directory: &Path) -> PathBuf {
        directory.join(self.name)
    }
}

/// Loads an ONNX file with the given input shapes; an empty list keeps the file's own.
pub fn load(path: &Path, shapes: &[&[usize]]) -> Result<Plan> {
    let mut model = tract_onnx::onnx()
        .with_ignore_value_info(true)
        .with_ignore_output_shapes(true)
        .model_for_path(path)
        .map_err(failed)?;
    for (input, shape) in shapes.iter().enumerate() {
        model = model
            .with_input_fact(input, f32::fact(*shape).into())
            .map_err(failed)?;
    }
    model
        .into_optimized()
        .and_then(|m| m.into_runnable())
        .map_err(failed)
}

/// The output tensor `index` as plain numbers.
pub fn numbers(outputs: &TVec<TValue>, index: usize) -> Result<&[f32]> {
    outputs
        .get(index)
        .ok_or_else(|| failed(format!("model has no output {index}")))?
        .try_as_plain_ram()
        .and_then(|view| view.as_slice::<f32>())
        .map_err(failed)
}

/// Fills a reused input tensor without allocating while no run still holds it.
pub fn fill(tensor: &mut Arc<Tensor>, fill: impl FnOnce(&mut [f32])) -> Result<()> {
    let mut view = Arc::make_mut(tensor)
        .try_as_plain_ram_mut()
        .map_err(failed)?;
    fill(view.as_slice_mut::<f32>().map_err(failed)?);
    Ok(())
}

/// One of this crate's models.
pub trait Kind: Send + Sync + 'static {
    const ID: &'static str;
    const NAME: &'static str;
    const SUMMARY: &'static str;
    const FILES: &'static [File];
    /// The loaded model, shared by every session.
    type Loaded: Send + Sync + 'static;
    /// Loads and runs once, so a session's first call is as fast as the rest.
    fn load(directory: &Path) -> Result<Arc<Self::Loaded>>;
}

pub struct Module<K: Kind> {
    descriptor: Descriptor,
    directory: PathBuf,
    /// Unloaded once no session holds it, as after a session stops.
    loaded: Mutex<Weak<K::Loaded>>,
    kind: PhantomData<K>,
}

impl<K: Kind> Module<K> {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            descriptor: Descriptor {
                id: K::ID,
                name: K::NAME,
                summary: K::SUMMARY,
                fields: vec![],
            },
            directory,
            loaded: Mutex::new(Weak::new()),
            kind: PhantomData,
        }
    }

    /// Loads on the caller's thread when no session holds the model; otherwise shares it.
    pub fn loaded(&self) -> Result<Arc<K::Loaded>> {
        self.readiness(&Job::default()).into_result()?;
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(model) = loaded.upgrade() {
            return Ok(model);
        }
        let model = K::load(&self.directory)?;
        *loaded = Arc::downgrade(&model);
        Ok(model)
    }

    fn missing(&self) -> impl Iterator<Item = &'static File> + '_ {
        K::FILES
            .iter()
            .filter(|f| !f.path(&self.directory).is_file())
    }
}

impl<K: Kind> Provider for Module<K> {
    fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }
    fn location(&self, _: &Options) -> Location {
        Location::OnDevice
    }
    fn languages(&self) -> Languages {
        Languages {
            tags: vec![],
            can_detect: false,
        }
    }
    /// A file only gets its name once its checksum matched.
    fn readiness(&self, _: &Job) -> Readiness {
        let bytes: u64 = self.missing().map(|f| f.bytes).sum();
        if bytes == 0 {
            return Readiness::Ready;
        }
        Readiness::NeedsDownload { bytes: Some(bytes) }
    }
    fn prepare(&self, _: &Job, progress: &Progress) -> Result<()> {
        let missing: Vec<&File> = self.missing().collect();
        let total = missing.iter().map(|f| f.bytes).sum::<u64>().max(1) as f32;
        let mut done = 0;
        for file in missing {
            let download = Download {
                url: file.url,
                bytes: file.bytes,
                sha256: file.sha256,
                gzip: false,
            };
            let share = file.bytes as f32 / total;
            progress.part(done as f32 / total, share, |part| {
                download.fetch(&file.path(&self.directory), part)
            })?;
            done += file.bytes;
        }
        Ok(())
    }
    fn can_halt(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    use super::*;

    static LOADS: AtomicUsize = AtomicUsize::new(0);

    struct Counted;
    impl Kind for Counted {
        const ID: &'static str = "counted";
        const NAME: &'static str = "Counted";
        const SUMMARY: &'static str = "Counts its loads.";
        const FILES: &'static [File] = &[];
        type Loaded = usize;
        fn load(_: &Path) -> Result<Arc<usize>> {
            Ok(Arc::new(LOADS.fetch_add(1, SeqCst)))
        }
    }

    #[test]
    fn a_model_is_shared_while_held_and_let_go_after() {
        let module = Module::<Counted>::new(PathBuf::new());
        let first = module.loaded().unwrap();
        let second = module.loaded().unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        drop((first, second));
        assert_eq!(*module.loaded().unwrap(), 1);
        assert_eq!(LOADS.load(SeqCst), 2);
    }
}
