use std::sync::Arc;

use crate::{
    Error, Result,
    domain::Speakers,
    ports::{
        AudioSource, Enhancer, LanguageDetector, Location, Options, OverlapDetector, Provider,
        SpeakerEmbedder, SpeechToText, TransformFactory, Translator, VoiceDetector, VoiceSeparator,
    },
};

/// Everything that was plugged in. An adapter crate adds itself with one `register` function.
/// A list holds every module of its kind; an `Option` holds one, and a later `register`
/// replaces it.
#[derive(Default)]
pub struct Registry {
    pub sources: Vec<Arc<dyn AudioSource>>,
    pub stt: Vec<Arc<dyn SpeechToText>>,
    pub translators: Vec<Arc<dyn Translator>>,
    pub resampler: Option<Arc<dyn TransformFactory>>,
    pub detector: Option<Arc<dyn LanguageDetector>>,
    /// Without one, loudness decides what is speech.
    pub voice: Option<Arc<dyn VoiceDetector>>,
    /// Without one, recognizers hear the audio as it came.
    pub enhancer: Option<Arc<dyn Enhancer>>,
    /// Speakers are told apart only with both an overlap detector and an embedder.
    pub overlap: Option<Arc<dyn OverlapDetector>>,
    pub embedder: Option<Arc<dyn SpeakerEmbedder>>,
    /// Without one, two voices at once are heard as they came.
    pub separator: Option<Arc<dyn VoiceSeparator>>,
}

fn find<'a, T: ?Sized>(
    list: &'a [Arc<T>],
    id: &str,
    get: impl Fn(&T) -> &str,
) -> Result<&'a Arc<T>> {
    list.iter()
        .find(|x| get(x) == id)
        .ok_or_else(|| Error::Config(format!("module `{id}` is not installed")))
}

/// The models that tell voices apart in a session.
pub struct SpeakerStage<'a> {
    pub overlap: &'a Arc<dyn OverlapDetector>,
    pub embedder: &'a Arc<dyn SpeakerEmbedder>,
    /// Only at `Speakers::Separate`, when one is installed.
    pub separator: Option<&'a Arc<dyn VoiceSeparator>>,
}

impl Registry {
    /// How a session at `level` tells voices apart: not at all when it is off or a model is
    /// missing. The only place that decides which speaker models a level uses.
    pub fn speaker_stage(&self, level: Speakers) -> Option<SpeakerStage<'_>> {
        let (Some(overlap), Some(embedder)) = (&self.overlap, &self.embedder) else {
            return None;
        };
        if level == Speakers::Off {
            return None;
        }
        Some(SpeakerStage {
            overlap,
            embedder,
            separator: self
                .separator
                .as_ref()
                .filter(|_| level == Speakers::Separate),
        })
    }

    /// The models a session at `level` tells voices apart with, so they can be prepared first.
    pub fn speaker_models(&self, level: Speakers) -> Vec<Arc<dyn Provider>> {
        let Some(stage) = self.speaker_stage(level) else {
            return vec![];
        };
        let mut models: Vec<Arc<dyn Provider>> =
            vec![stage.overlap.clone(), stage.embedder.clone()];
        if let Some(separator) = stage.separator {
            models.push(separator.clone());
        }
        models
    }

    pub fn source(&self, id: &str) -> Result<&Arc<dyn AudioSource>> {
        find(&self.sources, id, |x| x.descriptor().id)
    }

    pub fn stt(&self, id: &str) -> Result<&Arc<dyn SpeechToText>> {
        find(&self.stt, id, |x| x.descriptor().id)
    }

    pub fn translator(&self, id: &str) -> Result<&Arc<dyn Translator>> {
        find(&self.translators, id, |x| x.descriptor().id)
    }
}

/// Refuses to send speech or text off this computer without the user's consent.
pub fn check_consent(
    p: &(impl Provider + ?Sized),
    options: &Options,
    allow_network: bool,
) -> Result<()> {
    if p.location(options) == Location::Network && !allow_network {
        return Err(Error::Config(format!(
            "Allow online engines to use {}",
            p.descriptor().name
        )));
    }
    Ok(())
}
