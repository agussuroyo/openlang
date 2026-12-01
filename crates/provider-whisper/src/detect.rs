//! Names the spoken language for recognizers that cannot, such as Apple Speech.

use std::path::PathBuf;

use openlang_core::{Result, ports::*, voice::has_speech};
use whisper_rs::get_lang_id;

use crate::{Loaded, detect_language, load, models};

/// The base model tells languages apart well, and Whisper speech shares the file.
const MODEL: &models::Model = &models::ALL[0];
const THREADS: usize = 2;

pub struct WhisperDetector {
    descriptor: Descriptor,
    models: PathBuf,
}

impl WhisperDetector {
    pub fn new(models: PathBuf) -> Self {
        Self {
            descriptor: Descriptor {
                id: "whisper-language",
                name: "Language detection",
                summary: "Finds the spoken language on this computer.",
                fields: vec![],
            },
            models,
        }
    }
}

impl Provider for WhisperDetector {
    fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }
    fn location(&self, _: &Options) -> Location {
        Location::OnDevice
    }
    fn languages(&self) -> Languages {
        Languages {
            tags: vec![],
            can_detect: true,
        }
    }
    fn readiness(&self, _: &Job) -> Readiness {
        MODEL.readiness(&self.models)
    }
    fn prepare(&self, _: &Job, progress: &Progress) -> Result<()> {
        MODEL.download(&self.models, progress)
    }
    fn can_halt(&self) -> bool {
        true
    }
}

impl LanguageDetector for WhisperDetector {
    fn open(&self, allowed: Vec<String>) -> Result<Box<dyn DetectorSession>> {
        self.readiness(&Job::default()).into_result()?;
        Ok(Box::new(Detect {
            loaded: load(&MODEL.path(&self.models))?,
            allowed: allowed.iter().filter_map(|tag| get_lang_id(tag)).collect(),
        }))
    }
}

struct Detect {
    loaded: Loaded,
    allowed: Vec<i32>,
}

impl DetectorSession for Detect {
    fn detect(&mut self, samples: &[f32]) -> Result<Option<Detected>> {
        if !has_speech(samples) {
            return Ok(None);
        }
        detect_language(&mut self.loaded.state, samples, &self.allowed, THREADS)
    }
}
