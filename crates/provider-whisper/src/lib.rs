//! Whisper running locally. Detects the language by itself. Models are downloaded on first use.

mod detect;
mod models;
mod voice;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, Weak},
    time::Duration,
};

use openlang_core::{
    Error, Result,
    auto_language::{self, Verdict, Votes},
    domain::SPEECH_RATE,
    ports::*,
    registry::Registry,
};
use openlang_speech_chunks::{ChunkedSession, Heard, Recognizer};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperSegment,
    WhisperState, get_lang_max_id, get_lang_str,
};

pub fn register(registry: &mut Registry, models: PathBuf) {
    openlang_models::remove_stale_parts(&models, 0);
    whisper_rs::install_logging_hooks();
    registry.stt.push(Arc::new(Whisper {
        descriptor: Descriptor {
            id: "whisper",
            name: "Whisper",
            summary: "On this computer, free, detects the language.",
            fields: vec![Field {
                key: "model",
                label: "Model",
                kind: FieldKind::Choice {
                    choices: models::ALL
                        .iter()
                        .map(|m| Choice {
                            value: m.id,
                            label: m.label,
                        })
                        .collect(),
                },
                default: models::ALL[0].id,
            }],
        },
        models: models.clone(),
    }));
    registry.detector = Some(Arc::new(detect::WhisperDetector::new(models.clone())));
    registry.voice = Some(Arc::new(voice::Silero::new(models)));
}

struct Whisper {
    descriptor: Descriptor,
    models: PathBuf,
}

impl Whisper {
    fn model(&self, options: &Options) -> Result<&'static models::Model> {
        models::find(self.descriptor.option(options, "model"))
    }
}

impl Provider for Whisper {
    fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }
    fn location(&self, _: &Options) -> Location {
        Location::OnDevice
    }
    fn languages(&self) -> Languages {
        Languages {
            tags: (0..=get_lang_max_id())
                .filter_map(get_lang_str)
                .map(str::to_owned)
                .collect(),
            can_detect: true,
        }
    }
    fn readiness(&self, job: &Job) -> Readiness {
        self.model(&job.options).map_or_else(
            |e| unsupported(e.to_string()),
            |m| m.readiness(&self.models),
        )
    }
    fn prepare(&self, job: &Job, progress: &Progress) -> Result<()> {
        self.model(&job.options)?.download(&self.models, progress)
    }
    fn can_halt(&self) -> bool {
        true
    }
}

fn failed(e: whisper_rs::WhisperError) -> Error {
    Error::Provider(format!("whisper: {e}"))
}

/// A session's own state on a model file loaded once for every session using it at the time.
struct Loaded {
    state: WhisperState,
    /// Keeps the model shared while this session lives.
    _model: Arc<WhisperContext>,
}

/// Models in use, by file. Two lanes and the language detector share one copy.
static MODELS: Mutex<Vec<(PathBuf, Weak<WhisperContext>)>> = Mutex::new(Vec::new());

fn load(model: &Path) -> Result<Loaded> {
    openlang_core::cpu::check(openlang_core::cpu::Baseline::Ggml)?;
    let mut models = MODELS.lock().unwrap_or_else(PoisonError::into_inner);
    models.retain(|(_, shared)| shared.strong_count() > 0);
    let found = models
        .iter()
        .find(|(path, _)| path == model)
        .and_then(|(_, shared)| shared.upgrade());
    let shared = match found {
        Some(shared) => shared,
        None => {
            let mut params = WhisperContextParameters::default();
            params.flash_attn(true);
            let shared = Arc::new(WhisperContext::new_with_params(model, params).map_err(failed)?);
            models.push((model.to_owned(), Arc::downgrade(&shared)));
            shared
        }
    };
    Ok(Loaded {
        state: shared.create_state().map_err(failed)?,
        _model: shared,
    })
}

impl SpeechToText for Whisper {
    fn open(&self, job: &Job, out: SttOutput) -> Result<Box<dyn SttSession>> {
        self.readiness(job).into_result()?;
        let loaded = load(&self.model(&job.options)?.path(&self.models))?;
        let language = job
            .source
            .as_deref()
            .map(|tag| openlang_core::language::primary(tag).to_owned());
        Ok(Box::new(ChunkedSession::new(
            Listen {
                loaded,
                language,
                utterance: None,
                heard: None,
                checked: false,
                session: None,
                settled: false,
                votes: Votes::new(),
                languages: (0..=get_lang_max_id()).collect(),
            },
            out,
            Some(PARTIAL_EVERY),
        )))
    }
}

struct Listen {
    loaded: Loaded,
    language: Option<String>,
    /// With Auto, the current utterance's own language, when it is not the session's.
    utterance: Option<String>,
    /// With Auto, the current utterance's language when it is detected `LIKELY` or more.
    heard: Option<String>,
    /// The current utterance's language was detected.
    checked: bool,
    /// With Auto, the language this session settled on; utterances are heard in it, so a short
    /// or fast one is never taken for a neighbouring language.
    session: Option<String>,
    /// `session` was confirmed by a sure detection.
    settled: bool,
    votes: Votes<()>,
    /// Every language Whisper knows.
    languages: Vec<i32>,
}

/// A partial takes about 80 ms with Metal on an M1 (140 ms at the 90th percentile, all cores
/// busy). A slower machine skips partials instead of falling behind.
const PARTIAL_EVERY: Duration = Duration::from_millis(300);

/// Whisper rejects anything shorter than a second.
const SHORTEST: usize = SPEECH_RATE * 11 / 10;
/// Enough sound to trust the detected language for the rest of the utterance.
const DETECT_AFTER: usize = auto_language::WINDOW;
/// An utterance detected this surely as another language is heard in it before the session
/// switches, as in a meeting held in several languages (measured: real changes 93 to 100 %).
const SURE: f32 = 0.9;
/// An utterance detected this surely as another language is also heard in it, and the words
/// Whisper is surer of are kept: the first sentence after a video changed language was
/// detected at 89 % and, heard in the old language, came out as nothing or as a translation.
const LIKELY: f32 = 0.6;
const THREADS: usize = 4;

/// The most likely of `allowed` languages in `samples`, with its chance.
fn detect_language(
    state: &mut WhisperState,
    samples: &[f32],
    allowed: &[i32],
    threads: usize,
) -> Result<Option<Detected>> {
    state.pcm_to_mel(samples, threads).map_err(failed)?;
    let (_, chances) = state.lang_detect(0, threads).map_err(failed)?;
    let best = allowed
        .iter()
        .filter_map(|&id| Some((id, *chances.get(usize::try_from(id).ok()?)?)))
        .max_by(|a, b| a.1.total_cmp(&b.1));
    Ok(best.and_then(|(id, confidence)| {
        Some(Detected {
            language: get_lang_str(id)?.to_owned(),
            confidence,
        })
    }))
}

/// A short window can make Whisper repeat itself. Chinese or Japanese speech takes about this
/// many tokens per second at most.
fn max_tokens(samples: usize) -> i32 {
    const PER_SECOND: usize = 12;
    const SLACK: usize = 10;
    (samples / SPEECH_RATE * PER_SECOND + SLACK) as i32
}

/// Sound Whisper cannot make out can send it round in a loop ("wait, wait, wait, ...", "But
/// you. But you."): most tokens are repeats.
fn looping(segment: &WhisperSegment) -> bool {
    const SHORTEST_LOOP: usize = 12;
    let mut ids: Vec<i32> = (0..segment.n_tokens())
        .filter_map(|i| segment.get_token(i))
        .map(|t| t.token_id())
        .collect();
    let count = ids.len();
    ids.sort_unstable();
    ids.dedup();
    count >= SHORTEST_LOOP && ids.len() * 10 < count * 3
}

/// Text up to where a run of one to four words starts repeating itself four times or more,
/// the way Whisper loops on sound it cannot make out. A loop usually follows real words.
fn before_loop(text: &str) -> &str {
    const TIMES: usize = 4;
    let words: Vec<(usize, String)> = text
        .split_whitespace()
        .map(|w| {
            let end = w.as_ptr() as usize - text.as_ptr() as usize + w.len();
            let key = w
                .chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect();
            (end, key)
        })
        .collect();
    for start in 0..words.len() {
        for n in 1..=4 {
            let first = &words[start..(start + n).min(words.len())];
            let repeats = (1..TIMES).all(|k| {
                words
                    .get(start + k * n..start + (k + 1) * n)
                    .is_some_and(|w| w.iter().zip(first).all(|(a, b)| a.1 == b.1))
            });
            if first.len() == n && repeats {
                return &text[..first[n - 1].0];
            }
        }
    }
    text
}

/// Words and how sure Whisper was of them: the mean log probability of their tokens.
struct Decoded {
    text: String,
    sure: f32,
}

impl Listen {
    /// Names the utterance's language from enough of it; a final also votes on the session's.
    fn detect(&mut self, samples: &[f32], is_final: bool) -> Result<()> {
        self.checked = true;
        let Some(found) =
            detect_language(&mut self.loaded.state, samples, &self.languages, THREADS)?
        else {
            return Ok(());
        };
        self.heard = (found.confidence >= LIKELY).then(|| found.language.clone());
        if is_final {
            match self
                .votes
                .hear(&found, (), self.session.as_deref(), self.settled)
            {
                Verdict::Wait => {}
                Verdict::Agreed => self.settled = true,
                Verdict::Switch(language, ()) => {
                    self.session = Some(language);
                    self.settled = true;
                }
            }
        }
        self.utterance = match &self.session {
            None => Some(found.language),
            Some(session) if *session != found.language && found.confidence >= SURE => {
                Some(found.language)
            }
            Some(_) => None,
        };
        Ok(())
    }

    /// The words in `samples`, in `language` or the one Whisper detects. The voice stage
    /// already decided this is speech, so Whisper's own guess that nobody spoke is not asked:
    /// over music it said so of whole sentences it heard right.
    fn decode(
        &mut self,
        samples: &[f32],
        language: Option<&str>,
        is_final: bool,
    ) -> Result<Decoded> {
        let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        p.set_language(Some(language.unwrap_or("auto")));
        p.set_n_threads(THREADS as i32);
        // Only partials: a final on a short window can lose words. Partials keep the whole
        // 30 s encoder window: a shorter one (`audio_ctx`) turned fast speech into other words.
        if !is_final {
            p.set_single_segment(true);
            p.set_max_tokens(max_tokens(samples.len()));
        }
        p.set_no_context(true);
        p.set_suppress_nst(true);
        p.set_temperature_inc(0.0);
        p.set_print_special(false);
        p.set_print_progress(false);
        p.set_print_realtime(false);
        p.set_print_timestamps(false);
        self.loaded.state.full(p, samples).map_err(failed)?;
        let mut text = String::new();
        let mut chances = Vec::new();
        for s in self.loaded.state.as_iter() {
            let words = s.to_string();
            let kept = before_loop(&words);
            let whole = kept.len() == words.len() && !looping(&s);
            // A loop with no words before it says nothing.
            if whole || kept.len() < words.len() {
                text.push_str(kept);
            }
            // A loop is sure of itself, so only segments without one count.
            if whole {
                chances.extend(
                    (0..s.n_tokens()).filter_map(|i| Some(s.get_token(i)?.token_data().plog)),
                );
            }
        }
        let sure = if chances.is_empty() {
            f32::NEG_INFINITY
        } else {
            chances.iter().sum::<f32>() / chances.len() as f32
        };
        Ok(Decoded {
            text: text.trim().to_owned(),
            sure,
        })
    }
}

impl Recognizer for Listen {
    fn recognize(&mut self, samples: &[f32], is_final: bool) -> Result<Heard> {
        let heard_enough = samples.len() >= DETECT_AFTER;
        if self.language.is_none() && heard_enough && (is_final || !self.checked) {
            self.detect(samples, is_final)?;
        }
        let mut padded;
        let samples = if samples.len() < SHORTEST {
            padded = samples.to_vec();
            padded.resize(SHORTEST, 0.0);
            &padded
        } else {
            samples
        };
        let mut known = self
            .language
            .clone()
            .or_else(|| self.utterance.clone())
            .or_else(|| self.session.clone());
        let mut decoded = self.decode(samples, known.as_deref(), is_final)?;
        if is_final && let Some(heard) = self.heard.take().filter(|h| known.as_ref() != Some(h)) {
            let other = self.decode(samples, Some(&heard), is_final)?;
            if other.sure > decoded.sure {
                decoded = other;
                known = Some(heard);
            }
        }
        let language = match (&self.language, known) {
            (Some(_), _) => None,
            (None, Some(heard)) => Some(heard),
            (None, None) => {
                get_lang_str(self.loaded.state.full_lang_id_from_state()).map(str::to_owned)
            }
        };
        if is_final {
            self.utterance = None;
            self.heard = None;
            self.checked = false;
        }
        Ok(Heard {
            text: decoded.text,
            language,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::before_loop;

    #[test]
    fn a_loop_keeps_the_words_before_it() {
        assert_eq!(
            before_loop(" Wait, wait, wait, wait, wait, wait,"),
            " Wait,"
        );
        assert_eq!(
            before_loop(" I don't have the streams again. I can I can I can I can I can"),
            " I don't have the streams again. I can"
        );
        assert_eq!(
            before_loop(" Wait. But you. But you. But you. But you. But you."),
            " Wait. But you."
        );
    }

    #[test]
    fn speech_that_repeats_a_little_stays_whole() {
        for text in [
            " No, no, no, that is not it.",
            " Very very very good.",
            " Did you finish the report for the meeting tomorrow morning?",
        ] {
            assert_eq!(before_loop(text), text);
        }
    }
}
