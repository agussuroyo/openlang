//! Apple on-device speech recognition and translation. Free, offline, nothing bundled.
#![cfg(target_os = "macos")]

use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    thread::JoinHandle,
};

use openlang_apple_bridge::{Status, speech, translation};
use openlang_core::{
    Error, Result,
    domain::{AudioChunk, SPEECH_RATE},
    ports::*,
    registry::Registry,
};

pub fn register(registry: &mut Registry) {
    registry.stt.push(Arc::new(AppleSpeech::default()));
    registry
        .translators
        .push(Arc::new(AppleTranslator::default()));
}

pub struct AppleSpeech(Descriptor);

impl Default for AppleSpeech {
    fn default() -> Self {
        Self(Descriptor {
            id: "apple-speech",
            name: "Apple Speech",
            summary: "On this Mac, free, works offline.",
            fields: vec![],
        })
    }
}

const SPEECH_NEEDS_SOURCE: &str =
    "Apple Speech cannot detect the language; choose the spoken language";
const TRANSLATION_NEEDS_SOURCE: &str = "Apple Translate needs the spoken language";

fn source<'a>(job: &'a Job, missing: &str) -> Result<&'a str> {
    job.source
        .as_deref()
        .ok_or_else(|| Error::Language(missing.into()))
}

impl Provider for AppleSpeech {
    fn descriptor(&self) -> &Descriptor {
        &self.0
    }
    fn languages(&self) -> Languages {
        Languages {
            tags: speech::languages(),
            can_detect: false,
        }
    }
    fn readiness(&self, job: &Job) -> Readiness {
        let Some(tag) = job.source.as_deref() else {
            return unsupported(SPEECH_NEEDS_SOURCE);
        };
        match speech::status(tag) {
            Status::Ready => Readiness::Ready,
            Status::Downloadable => Readiness::NeedsDownload { bytes: None },
            Status::Unsupported => unsupported(format!("Apple has no model for {tag}")),
        }
    }
    fn prepare(&self, job: &Job, progress: &Progress) -> Result<()> {
        let tag = source(job, SPEECH_NEEDS_SOURCE)?;
        speech::install(tag, &|done| progress.report(done)).map_err(Error::Provider)
    }
}

impl SpeechToText for AppleSpeech {
    fn open(&self, job: &Job, out: SttOutput) -> Result<Box<dyn SttSession>> {
        self.readiness(job).into_result()?;
        let tag = source(job, SPEECH_NEEDS_SOURCE)?;
        let output: speech::Output = Box::new(move |update| {
            out(update.map_err(Error::Provider).map(|u| SttUpdate {
                text: u.text,
                language: None,
                start: u.start,
                end: u.end,
                is_final: u.is_final,
            }))
        });
        let session = speech::Session::open(tag, SPEECH_RATE, output).map_err(Error::Provider)?;
        Ok(Box::new(Speech(session)))
    }
}

/// Apple's recognizer as a session: the bridge's errors become provider errors.
struct Speech(speech::Session);

impl SttSession for Speech {
    fn push(&mut self, chunk: &AudioChunk) -> Result<()> {
        self.0.push(&chunk.samples).map_err(Error::Provider)
    }
    fn finish(&mut self) -> Result<()> {
        self.0.finish().map_err(Error::Provider)
    }
}

pub struct AppleTranslator {
    descriptor: Descriptor,
    offers: Arc<Offers>,
}

impl Default for AppleTranslator {
    fn default() -> Self {
        Self {
            descriptor: Descriptor {
                id: "apple-translate",
                name: "Apple Translate",
                summary: "On this Mac, free, works offline.",
                fields: vec![],
            },
            offers: Arc::default(),
        }
    }
}

/// Whether the pair can be translated now, at whichever speed.
fn usable(source: &str, target: &str) -> Readiness {
    match translation::status(source, target) {
        Status::Ready => Readiness::Ready,
        Status::Downloadable => Readiness::NeedsAction {
            message: "Download this language in System Settings > General > Language & Region > Translation Languages.".into(),
        },
        Status::Unsupported => unsupported(format!("Apple cannot translate {source} to {target}")),
    }
}

/// A language pack is missing that would make the pair usable, or fast: the fast pack turns half
/// a second per sentence into tens of milliseconds.
fn missing(source: &str, target: &str) -> bool {
    translation::status(source, target) == Status::Downloadable
        || translation::fast_status(source, target) == Status::Downloadable
}

/// Language pack downloads offered to the user, at most once per pair while the app runs: one
/// answer is enough.
#[derive(Default)]
struct Offers {
    made: Mutex<HashSet<(String, String)>>,
    /// Counts finished offers, so open sessions reopen with what was installed.
    finished: AtomicUsize,
}

impl Offers {
    fn made(&self) -> std::sync::MutexGuard<'_, HashSet<(String, String)>> {
        self.made.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Shows the system's download sheet, unless this pair was offered already. Saying no is
    /// fine: translation then runs at the speed of what is installed.
    fn offer(&self, source: &str, target: &str) {
        if self.made().insert((source.to_owned(), target.to_owned())) {
            // Its error, such as the user saying no, changes nothing: what is installed
            // afterwards decides (`usable`, and sessions reopening).
            let _ = translation::install(source, target);
            self.finished.fetch_add(1, SeqCst);
        }
    }

    /// Like `offer`, while translation goes on. For a pair that is known only once someone
    /// speaks.
    fn offer_meanwhile(self: &Arc<Self>, source: &str, target: &str) {
        let pair = (source.to_owned(), target.to_owned());
        if self.made().contains(&pair) || !missing(source, target) {
            return;
        }
        let offers = self.clone();
        std::thread::spawn(move || offers.offer(&pair.0, &pair.1));
    }
}

impl Provider for AppleTranslator {
    fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }
    fn languages(&self) -> Languages {
        Languages {
            tags: translation::languages(),
            can_detect: false,
        }
    }
    fn readiness(&self, job: &Job) -> Readiness {
        // With automatic detection the pair is known only once someone speaks.
        let Some(source) = &job.source else {
            return Readiness::Ready;
        };
        let pair = (source.clone(), job.target.clone());
        if !self.offers.made().contains(&pair) && missing(source, &job.target) {
            return Readiness::NeedsDownload { bytes: None };
        }
        usable(source, &job.target)
    }
    fn prepare(&self, job: &Job, _: &Progress) -> Result<()> {
        let source = source(job, TRANSLATION_NEEDS_SOURCE)?;
        self.offers.offer(source, &job.target);
        usable(source, &job.target).into_result()
    }
}

impl Translator for AppleTranslator {
    fn open(&self, job: &Job) -> Result<Box<dyn TranslatorSession>> {
        let source = source(job, TRANSLATION_NEEDS_SOURCE)?.to_owned();
        let target = job.target.clone();
        self.offers.offer_meanwhile(&source, &target);
        usable(&source, &target).into_result()?;
        Ok(Box::new(Translation {
            warm: Some(warm_up(&source, &target)),
            finished: self.offers.finished.load(SeqCst),
            offers: self.offers.clone(),
            source,
            target,
            session: None,
        }))
    }
}

/// The first translation takes seconds while the system loads its model. Doing it before anyone
/// speaks keeps the first caption fast.
fn warm_up(source: &str, target: &str) -> JoinHandle<translation::Session> {
    let mut session = translation::Session::open(source, target);
    std::thread::spawn(move || {
        // A failure here shows up again, with its message, on the first real sentence.
        let _ = session.translate("OK");
        session
    })
}

/// Reopens when the spoken language changes, which happens with a detecting recognizer, and
/// once a language pack was downloaded.
struct Translation {
    source: String,
    target: String,
    warm: Option<JoinHandle<translation::Session>>,
    session: Option<translation::Session>,
    offers: Arc<Offers>,
    /// Offers finished when `session` opened.
    finished: usize,
}

impl TranslatorSession for Translation {
    fn translate(&mut self, text: &str, source: &str) -> Result<String> {
        if let Some(warm) = self.warm.take() {
            // A warm-up that panicked leaves no session; one is opened below.
            self.session = warm.join().ok();
        }
        if self.source != source {
            self.source = source.to_owned();
            self.session = None;
            self.offers.offer_meanwhile(source, &self.target);
        }
        let finished = self.offers.finished.load(SeqCst);
        if finished != self.finished {
            self.finished = finished;
            self.session = None;
        }
        self.session
            .get_or_insert_with(|| translation::Session::open(&self.source, &self.target))
            .translate(text)
            .map_err(Error::Provider)
    }
}
