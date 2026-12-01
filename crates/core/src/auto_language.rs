//! Automatic spoken language for recognizers that cannot detect it: a detector names the
//! language, then the recognizer opens for it. With a hint, the recognizer opens at once in the
//! language heard last time, and the detector only corrects it.

use std::{
    collections::{BTreeSet, VecDeque},
    mem,
    sync::{
        Arc, Mutex,
        mpsc::{
            Receiver, RecvTimeoutError, SendError, SyncSender, TryRecvError, channel, sync_channel,
        },
    },
    thread::JoinHandle,
    time::Duration,
};

use crate::{
    Error, Result,
    domain::{AudioChunk, SPEECH_RATE, Speaker, speech_duration},
    graph::lock,
    language::primary,
    ports::*,
};

const RATE: usize = SPEECH_RATE;
/// How much speech one detection hears.
pub const WINDOW: usize = RATE * 3;
/// How often a detection starts.
const STEP: usize = RATE;
/// How often a detection starts while a recognizer is open and no switch is pending.
const LOCKED_STEP: usize = RATE * 5;
/// Audio kept for the recognizer while the language is still unknown, and heard audio kept
/// while a vote for a new language is pending.
const WAITING: usize = RATE * 10;
/// Heard audio kept, while no switch is pending, so a new recognizer can start where its
/// language began.
const KEPT: usize = WINDOW + 2 * STEP;
/// Heard audio kept while a new recognizer opens, which may first download its model.
const REPLAY: usize = RATE * 30;
/// How long `finish` waits for a recognizer that is still opening.
const OPEN_LIMIT: Duration = Duration::from_secs(3);
/// How long a new recognizer's output waits for the last words of the one it replaces.
const LAST_WORDS_LIMIT: Duration = Duration::from_secs(3);

/// Opening needs one sure answer; switching needs the same new answer twice.
const FIRST: Vote = Vote {
    confidence: 0.5,
    times: 1,
};
const SWITCH: Vote = Vote {
    confidence: 0.6,
    times: 2,
};

struct Vote {
    confidence: f32,
    times: u32,
}

/// Settles the spoken language from detector answers: one sure answer sets it, and switching
/// to another needs the same new answer twice. `T` marks where each answer was heard.
#[derive(Debug)]
pub struct Votes<T> {
    current: Option<String>,
    /// `current` was confirmed by a sure answer, so a switch needs more.
    settled: bool,
    /// A new language, its answers so far, and where its first answer was heard.
    candidate: Option<(String, u32, T)>,
}

/// What one answer decided.
#[derive(Debug, PartialEq)]
pub enum Verdict<T> {
    /// Nothing changes yet.
    Wait,
    /// The answer agrees with the current language.
    Agreed,
    /// Switch to this language, first heard at `T`.
    Switch(String, T),
}

impl<T> Default for Votes<T> {
    fn default() -> Self {
        Self {
            current: None,
            settled: false,
            candidate: None,
        }
    }
}

impl<T: Copy> Votes<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// The settled language, or the guess before it.
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    pub fn settled(&self) -> bool {
        self.settled
    }

    /// Starts from a guess, such as the language heard last time: one sure answer replaces it.
    pub fn guess(&mut self, language: String) {
        self.current = Some(language);
        self.settled = false;
        self.candidate = None;
    }

    /// A switch failed, so the language is again `language`, the one before it. With none, the
    /// next sure answer sets it, as at the start.
    pub fn back_to(&mut self, language: Option<String>) {
        self.settled = language.is_some();
        self.current = language;
        self.candidate = None;
    }

    pub fn hear(&mut self, found: &Detected, at: T) -> Verdict<T> {
        let rule = if self.settled { SWITCH } else { FIRST };
        if found.confidence < rule.confidence {
            self.candidate = None;
            return Verdict::Wait;
        }
        if self.current() == Some(found.language.as_str()) {
            self.candidate = None;
            self.settled = true;
            return Verdict::Agreed;
        }
        let (times, first) = match &self.candidate {
            Some((language, times, first)) if *language == found.language => (times + 1, *first),
            _ => (1, at),
        };
        if times < rule.times {
            self.candidate = Some((found.language.clone(), times, first));
            return Verdict::Wait;
        }
        self.candidate = None;
        self.current = Some(found.language.clone());
        self.settled = true;
        Verdict::Switch(found.language.clone(), first)
    }

    pub fn pending(&self) -> bool {
        self.candidate.is_some()
    }

    pub fn clear(&mut self) {
        self.candidate = None;
    }
}

/// What Auto language needs besides the recognizer.
#[derive(Clone)]
pub struct Detection {
    pub detector: Arc<dyn LanguageDetector>,
    /// The language heard last time. Recognition starts in it before the first detection.
    pub hint: Option<String>,
}

/// Auto was asked for, and the recognizer cannot do it itself.
pub fn needs_detector(stt: &dyn Provider, job: &Job) -> bool {
    job.source.is_none() && !stt.languages().can_detect
}

/// The provider that must be ready before `stt` can run `job`: the detector when it finds
/// the language for `stt`.
pub fn to_prepare(
    stt: &Arc<dyn SpeechToText>,
    detector: Option<&Arc<dyn LanguageDetector>>,
    job: &Job,
) -> Arc<dyn Provider> {
    match detector {
        Some(detector) if needs_detector(stt.as_ref(), job) => detector.clone(),
        _ => stt.clone(),
    }
}

/// The languages of `stt`, which can detect when a detector finds the language for it.
pub fn languages(
    stt: &dyn SpeechToText,
    detector: Option<&Arc<dyn LanguageDetector>>,
) -> Languages {
    let mut languages = stt.languages();
    languages.can_detect |= detector.is_some();
    languages
}

/// What the current recognizer hears, shared with its output.
#[derive(Default)]
struct Current {
    language: String,
    /// Where the recognizer's first sample sits in this session.
    start: Duration,
    /// Output held while the recognizer before this one says its last words, so the two never
    /// mix in one segment. `None` lets output straight through.
    held: Option<Vec<Result<SttUpdate>>>,
}

pub struct AutoLanguage {
    provider: Arc<dyn SpeechToText>,
    job: Job,
    out: SttOutput,
    current: Arc<Mutex<Current>>,
    recognizer: Option<Box<dyn SttSession>>,
    opening: Option<Opening>,
    /// Replaced recognizers finishing on their own thread, each after the one before it.
    retiring: Option<JoinHandle<()>>,
    /// Audio the recognizer has not heard yet.
    waiting: VecDeque<AudioChunk>,
    waiting_samples: usize,
    /// Audio the recognizer has heard, kept for the one that may replace it.
    heard: VecDeque<AudioChunk>,
    heard_samples: usize,
    window: VecDeque<f32>,
    since_detection: usize,
    first_at: Option<Duration>,
    votes: Votes<Duration>,
    requests: SyncSender<(Duration, Vec<f32>)>,
    /// `None` once the detector stopped.
    answers: Option<Receiver<(Duration, Result<Option<Detected>>)>>,
}

/// A recognizer being prepared and opened on its own thread, so the graph never waits for it.
struct Opening {
    current: Arc<Mutex<Current>>,
    /// Where its language began: audio heard from here on is heard again by the new recognizer.
    from: Duration,
    done: Receiver<Result<Box<dyn SttSession>>>,
}

impl AutoLanguage {
    pub fn open(
        provider: Arc<dyn SpeechToText>,
        job: Job,
        detection: &Detection,
        out: SttOutput,
    ) -> Result<Self> {
        let allowed: BTreeSet<String> = provider
            .languages()
            .tags
            .iter()
            .map(|t| primary(t).to_owned())
            .collect();
        // Primary tags, as the detector answers, so a right hint is never switched for itself.
        let hint = detection
            .hint
            .as_deref()
            .map(primary)
            .filter(|h| allowed.contains(*h))
            .map(str::to_owned);
        let mut detection = detection.detector.open(allowed.into_iter().collect())?;
        // One request at a time: a busy detector skips windows instead of falling behind.
        // No queue either, so every answer is about the newest window.
        let (requests, inbox) = sync_channel::<(Duration, Vec<f32>)>(0);
        let (reply, answers) = channel();
        std::thread::spawn(move || {
            for (from, samples) in inbox {
                if reply.send((from, detection.detect(&samples))).is_err() {
                    return;
                }
            }
        });
        let mut auto = Self {
            provider,
            job,
            out,
            current: Arc::default(),
            recognizer: None,
            opening: None,
            retiring: None,
            waiting: VecDeque::new(),
            waiting_samples: 0,
            heard: VecDeque::new(),
            heard_samples: 0,
            window: VecDeque::with_capacity(WINDOW),
            since_detection: 0,
            first_at: None,
            votes: Votes::new(),
            requests,
            answers: Some(answers),
        };
        if let Some(hint) = hint {
            auto.votes.guess(hint.clone());
            auto.switch(hint, Duration::ZERO);
        }
        Ok(auto)
    }

    fn listen(&mut self, chunk: &AudioChunk) {
        self.window.extend(&chunk.samples);
        let excess = self.window.len().saturating_sub(WINDOW);
        self.window.drain(..excess);
        self.since_detection += chunk.samples.len();
        let locked = self.votes.settled() && !self.votes.pending();
        let step = if locked { LOCKED_STEP } else { STEP };
        if self.since_detection < step || self.window.len() < WINDOW {
            return;
        }
        self.since_detection = 0;
        let from = end(chunk).saturating_sub(speech_duration(WINDOW));
        // Full means a detection is still running; this window is skipped.
        let _ = self
            .requests
            .try_send((from, self.window.iter().copied().collect()));
    }

    fn read_answers(&mut self) {
        while let Some(answers) = &self.answers {
            match answers.try_recv() {
                Ok((from, Ok(Some(found)))) => self.vote(found, from),
                Ok((_, Ok(None))) => {}
                Ok((_, Err(e))) => (self.out)(Err(e)),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.answers = None;
                    (self.out)(Err(Error::Graph("language detection stopped".into())));
                }
            }
        }
    }

    /// `from`: where the window that gave `found` began.
    fn vote(&mut self, found: Detected, from: Duration) {
        // The recognizer being opened already follows an answer.
        if self.opening.is_some() {
            return;
        }
        if let Verdict::Switch(language, from) = self.votes.hear(&found, from) {
            self.switch(language, from);
        }
    }

    /// Prepares and opens a recognizer for `language` on its own thread. The current one keeps
    /// hearing meanwhile, so captions never wait for a switch. `from`: where the first window
    /// that voted for the language began.
    fn switch(&mut self, language: String, from: Duration) {
        let job = Job {
            source: Some(language.clone()),
            ..self.job.clone()
        };
        let current = Arc::new(Mutex::new(Current {
            language,
            ..Current::default()
        }));
        let out = output(&current, self.out.clone());
        let provider = self.provider.clone();
        let (answer, done) = channel();
        std::thread::spawn(move || {
            let opened = provider
                .ensure(&job, &Progress::silent())
                .and_then(|()| provider.open(&job, out));
            // Nobody waits any more: the session stopped first.
            if let Err(SendError(Ok(mut late))) = answer.send(opened) {
                let _ = late.finish();
            }
        });
        self.opening = Some(Opening {
            current,
            from,
            done,
        });
    }

    /// The replaced recognizer says its last words on its own thread, after the one replaced
    /// before it; the output of `next` waits for them, but never longer than `LAST_WORDS_LIMIT`.
    /// Words that come later would mix with the new language, so they are dropped.
    fn retire(&mut self, mut old: Box<dyn SttSession>, next: Arc<Mutex<Current>>) {
        let replaced = self.current.clone();
        lock(&next).held = Some(Vec::new());
        let before = self.retiring.take();
        let out = self.out.clone();
        self.retiring = Some(std::thread::spawn(move || {
            if let Some(before) = before {
                let _ = before.join();
            }
            let (said, last_words) = channel();
            let report = out.clone();
            std::thread::spawn(move || {
                if let Err(e) = old.finish() {
                    report(Err(e));
                }
                let _ = said.send(());
            });
            if last_words.recv_timeout(LAST_WORDS_LIMIT).is_err() {
                lock(&replaced).held = Some(Vec::new());
            }
            let mut next = lock(&next);
            for update in next.held.take().into_iter().flatten() {
                out(update);
            }
        }));
    }

    /// Puts the new recognizer in place once it opened, waiting at most `wait` for it.
    fn take_opened(&mut self, wait: Duration) {
        let Some(opening) = self.opening.take() else {
            return;
        };
        let next = match opening.done.recv_timeout(wait) {
            Ok(Ok(next)) => next,
            Ok(Err(e)) => return self.open_failed(e),
            Err(RecvTimeoutError::Timeout) => {
                self.opening = Some(opening);
                return;
            }
            Err(RecvTimeoutError::Disconnected) => {
                return self.open_failed(Error::Graph("opening the recognizer panicked".into()));
            }
        };
        // Heard by the old recognizer, but already in the new language.
        let replay: Vec<AudioChunk> = mem::take(&mut self.heard)
            .into_iter()
            .filter(|c| end(c) > opening.from)
            .collect();
        self.heard_samples = 0;
        let first_at = self.first_at.unwrap_or_default();
        let next_at = replay
            .first()
            .or(self.waiting.front())
            .map_or(first_at, |c| c.at);
        lock(&opening.current).start = next_at.saturating_sub(first_at);
        if let Some(old) = self.recognizer.take() {
            self.retire(old, opening.current.clone());
        }
        self.current = opening.current;
        self.recognizer = Some(next);
        for chunk in replay {
            self.hear(chunk);
        }
    }

    /// A language the recognizer cannot open keeps the one that works. With none open, the
    /// next sure answer opens one, as at the start.
    fn open_failed(&mut self, error: Error) {
        let working = self
            .recognizer
            .is_some()
            .then(|| lock(&self.current).language.clone());
        self.votes.back_to(working);
        (self.out)(Err(error));
    }

    /// Gives waiting audio to the recognizer. Until the first one opens, audio waits, bounded:
    /// the oldest is dropped.
    fn feed(&mut self) {
        let hold = self.recognizer.is_none();
        while self.waiting_samples > WAITING || (!hold && !self.waiting.is_empty()) {
            let Some(chunk) = self.waiting.pop_front() else {
                break;
            };
            self.waiting_samples -= chunk.samples.len();
            if self.recognizer.is_some() {
                self.hear(chunk);
            }
        }
    }

    fn hear(&mut self, chunk: AudioChunk) {
        self.push_recognizer(&chunk);
        self.heard_samples += chunk.samples.len();
        self.heard.push_back(chunk);
        let kept = match (&self.opening, self.votes.pending()) {
            (Some(_), _) => REPLAY,
            (None, true) => WAITING,
            (None, false) => KEPT,
        };
        while self.heard_samples > kept {
            let Some(old) = self.heard.pop_front() else {
                break;
            };
            self.heard_samples -= old.samples.len();
        }
    }

    fn push_recognizer(&mut self, chunk: &AudioChunk) {
        let Some(recognizer) = &mut self.recognizer else {
            return;
        };
        if let Err(e) = recognizer.push(chunk) {
            (self.out)(Err(e));
        }
    }
}

/// Output of one recognizer: labelled with its language and place, and held while the one
/// before it finishes.
fn output(current: &Arc<Mutex<Current>>, out: SttOutput) -> SttOutput {
    let current = current.clone();
    Arc::new(move |update| {
        let mut current = lock(&current);
        let update = update.map(|u| label(&current, u));
        match &mut current.held {
            Some(held) => held.push(update),
            None => out(update),
        }
    })
}

fn end(chunk: &AudioChunk) -> Duration {
    chunk.at + speech_duration(chunk.samples.len())
}

fn label(current: &Current, mut update: SttUpdate) -> SttUpdate {
    update
        .language
        .get_or_insert_with(|| current.language.clone());
    update.start += current.start;
    update.end += current.start;
    update
}

impl SttSession for AutoLanguage {
    fn push(&mut self, chunk: &AudioChunk) -> Result<()> {
        self.first_at.get_or_insert(chunk.at);
        self.waiting_samples += chunk.samples.len();
        self.waiting.push_back(chunk.clone());
        self.take_opened(Duration::ZERO);
        self.read_answers();
        self.listen(chunk);
        self.feed();
        Ok(())
    }

    fn talker(&mut self, at: Duration, speaker: Speaker) {
        let start = lock(&self.current).start;
        if let Some(recognizer) = &mut self.recognizer {
            recognizer.talker(at.saturating_sub(start), speaker);
        }
    }

    /// The detector thread ends by itself once its last request is done. A recognizer still
    /// opening is waited for at most `OPEN_LIMIT`, then left to its thread to finish.
    fn finish(&mut self) -> Result<()> {
        self.take_opened(OPEN_LIMIT);
        self.opening = None;
        self.votes.clear();
        self.feed();
        if let Some(retiring) = self.retiring.take() {
            let _ = retiring.join();
        }
        self.recognizer.take().map_or(Ok(()), |mut r| r.finish())
    }
}
