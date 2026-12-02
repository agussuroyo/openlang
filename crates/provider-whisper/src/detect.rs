//! Names the spoken language for recognizers that cannot, such as Apple Speech.

use std::path::PathBuf;

use openlang_core::{
    Result,
    domain::SPEECH_RATE,
    ports::*,
    voice::{FLOOR, FRAME, level},
};
use whisper_rs::get_lang_id;

use crate::{DETECTOR_THREADS, Loaded, detect_language, load, models};

/// The base model tells languages apart well, and Whisper speech shares the file.
const MODEL: &models::Model = &models::BASE;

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
    fn readiness(&self, _: &Job) -> Readiness {
        MODEL.files(&self.models).readiness()
    }
    fn prepare(&self, _: &Job, progress: &Progress) -> Result<()> {
        MODEL.files(&self.models).fetch(progress)
    }
    fn can_halt(&self) -> bool {
        true
    }
}

impl LanguageDetector for WhisperDetector {
    fn open(&self, allowed: Vec<String>) -> Result<Box<dyn DetectorSession>> {
        Ok(Box::new(Detect {
            loaded: load(MODEL, &self.models)?,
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
        detect_language(
            &mut self.loaded.state,
            samples,
            &self.allowed,
            DETECTOR_THREADS,
        )
    }
}

/// At least one second of sound above silence.
fn has_speech(samples: &[f32]) -> bool {
    let (frames, _) = samples.as_chunks::<FRAME>();
    let loud = frames.iter().filter(|f| level(*f) > FLOOR).count();
    loud * FRAME >= SPEECH_RATE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_needs_one_loud_second() {
        let voice = |ms: usize| vec![0.3; SPEECH_RATE * ms / 1000];
        let silence = |ms: usize| vec![0.0005; SPEECH_RATE * ms / 1000];
        assert!(has_speech(&[silence(2000), voice(1100)].concat()));
        assert!(!has_speech(&[silence(2000), voice(900)].concat()));
    }
}
