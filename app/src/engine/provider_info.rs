//! What Settings shows about each recognizer and translator.

use std::sync::Arc;

use openlang_core::{
    auto_language,
    ports::{
        Descriptor, FieldKind, Job, Languages, Location, Options, Provider, Readiness, SpeechToText,
    },
};
use serde::Serialize;

use super::Engine;
use crate::settings::Settings;

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProviderInfo {
    descriptor: Descriptor,
    location: Location,
    languages: Languages,
    readiness: Readiness,
    /// Keys of secrets already stored. Their values never reach the window.
    stored_secrets: Vec<&'static str>,
}

impl Engine {
    /// A recognizer that cannot find the language counts the detector a Start prepares with it.
    pub fn stt_info(&self, s: &Settings) -> Vec<ProviderInfo> {
        let detector = self.registry.detector.as_ref();
        let describe = |stt: &Arc<dyn SpeechToText>| {
            let options = self.options_shown(s, stt.descriptor());
            let job = job(&s.source_language, &s.target_language, &options);
            let readiness = auto_language::to_prepare(stt, detector, &job).readiness(&job);
            let mut info = info(stt.as_ref(), &options, readiness);
            info.languages = auto_language::languages(stt.as_ref(), detector);
            info
        };
        self.registry.stt.iter().map(describe).collect()
    }

    pub fn translator_info(&self, s: &Settings) -> Vec<ProviderInfo> {
        let describe = |p: &dyn Provider| {
            let options = self.options_shown(s, p.descriptor());
            let job = job(&s.source_language, &s.target_language, &options);
            info(p, &options, p.readiness(&job))
        };
        self.registry
            .translators
            .iter()
            .map(|p| describe(p.as_ref()))
            .collect()
    }

    /// The options of `d` with its stored secrets. Without a system keychain (Linux with no Secret
    /// Service) those without secrets, so Settings still opens.
    fn options_shown(&self, s: &Settings, d: &Descriptor) -> Options {
        s.options_for(d, self.secrets.as_ref())
            .unwrap_or_else(|_| s.options.get(d.id).cloned().unwrap_or_default())
    }
}

/// What a provider is asked to work with: from `source` (`None` detects) into `target`.
fn job(source: &Option<String>, target: &str, options: &Options) -> Job {
    Job {
        source: source.clone(),
        target: target.to_owned(),
        options: options.clone(),
    }
}

fn info(p: &dyn Provider, options: &Options, readiness: Readiness) -> ProviderInfo {
    let descriptor = p.descriptor().clone();
    let stored_secrets = descriptor
        .fields
        .iter()
        .filter(|f| f.kind == FieldKind::Secret && options.contains_key(f.key))
        .map(|f| f.key)
        .collect();
    ProviderInfo {
        location: p.location(options),
        languages: p.languages(),
        readiness,
        stored_secrets,
        descriptor,
    }
}
