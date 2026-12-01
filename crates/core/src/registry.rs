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

impl Registry {
    /// The models a session at `level` tells voices apart with, so they can be prepared first.
    pub fn speaker_models(&self, level: Speakers) -> Vec<&dyn Provider> {
        let (Some(overlap), Some(embedder)) = (&self.overlap, &self.embedder) else {
            return vec![];
        };
        if level == Speakers::Off {
            return vec![];
        }
        let mut models: Vec<&dyn Provider> = vec![overlap.as_ref(), embedder.as_ref()];
        if let Some(separator) = self
            .separator
            .as_ref()
            .filter(|_| level == Speakers::Separate)
        {
            models.push(separator.as_ref());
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
pub fn check_consent(p: &dyn Provider, options: &Options, allow_network: bool) -> Result<()> {
    if p.location(options) == Location::Network && !allow_network {
        return Err(Error::Config(format!(
            "Allow online engines to use {}",
            p.descriptor().name
        )));
    }
    Ok(())
}
