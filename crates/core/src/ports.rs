//! What the outside world must implement. Each trait is one small responsibility.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use crate::{
    Error, Result,
    domain::{AudioChunk, AudioFormat, Origin, SessionEvent, Speaker},
    realtime::AudioReader,
};

pub use crate::progress::{Halt, HaltFlag, Progress};

pub type Options = BTreeMap<String, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Location {
    OnDevice,
    /// Data may leave this computer.
    Network,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Descriptor {
    pub id: &'static str,
    pub name: &'static str,
    pub summary: &'static str,
    pub fields: Vec<Field>,
}

/// One setting a provider needs. The settings screen is drawn from these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: FieldKind,
    pub default: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FieldKind {
    Text,
    Secret,
    Choice { choices: Vec<Choice> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Choice {
    pub value: &'static str,
    pub label: &'static str,
}

impl Descriptor {
    /// The user's value for a field, or its default when empty.
    pub fn option<'a>(&'a self, options: &'a Options, key: &str) -> &'a str {
        options
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| {
                self.fields
                    .iter()
                    .find(|f| f.key == key)
                    .map_or("", |f| f.default)
            })
    }
}

/// What the user asked a provider to do.
#[derive(Debug, Clone, Default)]
pub struct Job {
    /// `None` asks the provider to detect the language.
    pub source: Option<String>,
    pub target: String,
    pub options: Options,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Readiness {
    Ready,
    NeedsDownload {
        bytes: Option<u64>,
    },
    /// The user has to do something the app cannot do for them.
    NeedsAction {
        message: String,
    },
    Unsupported {
        message: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Languages {
    /// BCP 47 tags.
    pub tags: Vec<String>,
    pub can_detect: bool,
}

pub trait Provider: Send + Sync {
    fn descriptor(&self) -> &Descriptor;
    /// Depends on the options: the same client may talk to localhost or to a cloud. A provider
    /// that sends anything off this computer says so here, or consent is never asked.
    fn location(&self, _options: &Options) -> Location {
        Location::OnDevice
    }
    /// None for a stage that does not work on words.
    fn languages(&self) -> Languages {
        Languages::default()
    }
    fn readiness(&self, _job: &Job) -> Readiness {
        Readiness::Ready
    }
    /// Downloads whatever `readiness` asked for.
    fn prepare(&self, _job: &Job, _progress: &Progress) -> Result<()> {
        Ok(())
    }
    /// Downloads what `readiness` asks for, if anything, then says whether it is ready.
    fn ensure(&self, job: &Job, progress: &Progress) -> Result<()> {
        if self.readiness(job).needs_download() {
            self.prepare(job, progress)?;
        }
        self.readiness(job).into_result()
    }
    /// True when `prepare` stops on `Progress::halt`.
    fn can_halt(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SttUpdate {
    pub text: String,
    /// Detected language; `None` means the one that was asked for, or, with Auto, not known.
    pub language: Option<String>,
    /// Offsets from the first pushed sample.
    pub start: Duration,
    pub end: Duration,
    pub is_final: bool,
}

pub type SttOutput = Arc<dyn Fn(Result<SttUpdate>) + Send + Sync>;

pub trait SpeechToText: Provider {
    fn open(&self, job: &Job, out: SttOutput) -> Result<Box<dyn SttSession>>;
}

pub trait SttSession: Send {
    fn push(&mut self, chunk: &AudioChunk) -> Result<()>;
    /// Who talks from `at` on, an offset like `SttUpdate::start`. A recognizer that cuts the
    /// stream ends an utterance there; others need not care.
    fn talker(&mut self, _at: Duration, _speaker: Speaker) {}
    /// Returns after the last final update was delivered.
    fn finish(&mut self) -> Result<()>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct Detected {
    /// Primary tag, such as `id`.
    pub language: String,
    /// From 0 to 1.
    pub confidence: f32,
}

/// Finds the spoken language for recognizers that cannot.
pub trait LanguageDetector: Provider {
    /// `allowed` are primary tags; any other language is never answered.
    fn open(&self, allowed: Vec<String>) -> Result<Box<dyn DetectorSession>>;
}

pub trait DetectorSession: Send {
    /// 16 kHz mono. `None` when nobody speaks.
    fn detect(&mut self, samples: &[f32]) -> Result<Option<Detected>>;
}

/// Lifts voices out of music and effects before speech is looked for.
pub trait Enhancer: Provider {
    /// Mono at the rate the model works in; the session converts to it.
    fn format(&self) -> AudioFormat;
    fn open(&self) -> Result<Box<dyn EnhanceSession>>;
}

pub trait EnhanceSession: Send {
    /// Audio in `Enhancer::format`, in order. Returns as many samples as it was given over the
    /// whole stream, a little late; `flush` returns the rest.
    fn process(&mut self, samples: &[f32]) -> Result<Vec<f32>>;
    fn flush(&mut self) -> Result<Vec<f32>>;
}

/// Tells speech from music, effects and silence, for every recognizer.
pub trait VoiceDetector: Provider {
    fn open(&self) -> Result<Box<dyn VoiceSession>>;
}

pub trait VoiceSession: Send {
    /// 16 kHz mono in whole `voice::FRAME`s, in order. Returns the chance of speech, from 0 to
    /// 1, of the oldest frames not answered yet; the rest are answered by later calls.
    fn hear(&mut self, samples: &[f32]) -> Result<Vec<f32>>;
    /// Answers every frame still waiting; hearing may go on after.
    fn flush(&mut self) -> Result<Vec<f32>>;
    /// `frames` whole frames of exact silence, after every frame before was answered, which the
    /// caller answers 0 without hearing them. A session that keeps what it heard takes them in.
    fn silence(&mut self, _frames: usize) {}
}

/// Tells how many people speak at once, for up to `OVERLAP_SPEAKERS` voices.
pub trait OverlapDetector: Provider {
    fn open(&self) -> Result<Box<dyn OverlapSession>>;
}

pub const OVERLAP_SPEAKERS: usize = 3;

pub trait OverlapSession: Send {
    /// Length of one answered frame.
    fn frame_seconds(&self) -> f32;
    /// 16 kHz mono window. For each frame, the chance each local speaker talks, from 0 to 1.
    fn activity(&mut self, samples: &[f32]) -> Result<Vec<[f32; OVERLAP_SPEAKERS]>>;
}

/// Turns one person's speech into a vector; close vectors mean the same voice.
pub trait SpeakerEmbedder: Provider {
    fn open(&self) -> Result<Box<dyn SpeakerSession>>;
}

pub trait SpeakerSession: Send {
    /// 16 kHz mono of a single speaker.
    fn embed(&mut self, samples: &[f32]) -> Result<Vec<f32>>;
}

/// Keeps a model loaded while held.
pub type Warm = Box<dyn Send>;

/// Lifts one known voice out of several talking at once.
pub trait VoiceSeparator: Provider {
    /// Loads the model and runs it once, so a later `open` only learns the voice. The model stays
    /// loaded while the answer is held.
    fn warm(&self) -> Result<Warm> {
        Ok(Box::new(()))
    }
    /// `enrollment` is 16 kHz mono of the wanted voice alone, about 3 s.
    fn open(&self, enrollment: &[f32]) -> Result<Box<dyn SeparatorSession>>;
}

pub trait SeparatorSession: Send {
    /// 16 kHz mono, in order; state carries over between calls. Adds the target voice alone to
    /// `voice`, as many samples as given, `delay` samples late.
    fn extract(&mut self, samples: &[f32], voice: &mut Vec<f32>) -> Result<()>;
    /// Samples the voice comes out late; the first ones out are silence.
    fn delay(&self) -> usize;
    /// The same voice, from no audio heard, able to run at the same time as this one.
    fn fork(&self) -> Result<Box<dyn SeparatorSession>>;
}

pub trait Translator: Provider {
    fn open(&self, job: &Job) -> Result<Box<dyn TranslatorSession>>;
}

pub trait TranslatorSession: Send {
    fn translate(&mut self, text: &str, source: &str) -> Result<String>;
}

pub trait AudioSource: Send + Sync {
    fn descriptor(&self) -> &Descriptor;
    fn origin(&self) -> Origin;
    /// Capture runs until the returned handle is dropped.
    fn open(&self) -> Result<(AudioReader, Box<dyn Capture>)>;
}

/// Keeps a capture alive; dropping it stops the capture.
pub trait Capture: Send {}

pub trait AudioTransform: Send {
    fn process(&mut self, chunk: &AudioChunk) -> Result<Option<AudioChunk>>;
    fn flush(&mut self) -> Result<Option<AudioChunk>>;
}

pub trait TransformFactory: Send + Sync {
    /// Converts any input format to `output`.
    fn create(&self, output: AudioFormat) -> Box<dyn AudioTransform>;
}

/// Receives everything that happens in a session: the screen today, history later.
pub trait EventSink: Send + Sync {
    fn accept(&self, event: &SessionEvent) -> Result<()>;
}

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>>;
    fn set(&self, key: &str, value: &str) -> Result<()>;
}

/// Shared by providers whose model list is fixed.
pub fn unsupported(message: impl Into<String>) -> Readiness {
    Readiness::Unsupported {
        message: message.into(),
    }
}

impl Readiness {
    pub fn needs_download(&self) -> bool {
        matches!(self, Self::NeedsDownload { .. })
    }

    pub fn into_result(self) -> Result<()> {
        match self {
            Self::Ready => Ok(()),
            Self::NeedsDownload { .. } => Err(Error::ModelMissing("download it first".into())),
            Self::NeedsAction { message } => Err(Error::NeedsAction(message)),
            Self::Unsupported { message } => Err(Error::Language(message)),
        }
    }
}
