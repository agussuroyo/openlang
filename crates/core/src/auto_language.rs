//! Automatic spoken language for recognizers that cannot detect it: a detector names the
//! language, then the recognizer opens for it. With a hint, the recognizer opens at once in the
//! language heard last time, and the detector only corrects it.

use std::{
    collections::{BTreeSet, VecDeque},
    mem,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{
            Receiver, RecvTimeoutError, SendError, SyncSender, TryRecvError, channel, sync_channel,
        },
    },
    thread::JoinHandle,
    time::Duration,
};

use crate::{
    Result,
    domain::{AudioChunk, AudioFormat, Speaker},
    nodes::primary,
    ports::*,
};

const RATE: usize = AudioFormat::SPEECH.sample_rate as usize;
/// How much speech one detection hears.
const WINDOW: usize = RATE * 3;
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
/// How long `finish` waits for a recognizer that is still opening, and a new recognizer for
/// the last words of the one it replaces.
const FINISH_LIMIT: Duration = Duration::from_secs(3);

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
        Self { candidate: None }
    }
}

impl<T: Copy> Votes<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// `settled`: the current language was already confirmed, so a switch needs more.
    pub fn hear(
        &mut self,
        found: &Detected,
        at: T,
        current: Option<&str>,
        settled: bool,
    ) -> Verdict<T> {
        let rule = if settled { SWITCH } else { FIRST };
        if found.confidence < rule.confidence {
            self.candidate = None;
            return Verdict::Wait;
        }
        if current == Some(found.language.as_str()) {
            self.candidate = None;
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
        Verdict::Switch(found.language.clone(), first)
    }

    /// A new language is gathering answers.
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

/// The provider that must be ready before `stt` can run `job`.
pub fn to_prepare<'a>(
    stt: &'a dyn Provider,
    detector: Option<&'a dyn Provider>,
    job: &Job,
) -> &'a dyn Provider {
    match detector {
        Some(d) if needs_detector(stt, job) => d,
        _ => stt,
    }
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
    /// The detector agreed with the recognizer's language, which may have been only a hint.
    confirmed: bool,
    requests: SyncSender<(Duration, Vec<f32>)>,
    answers: Receiver<(Duration, Result<Option<Detected>>)>,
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
            confirmed: true,
            requests,
            answers,
        };
        if let Some(hint) = hint {
            auto.confirmed = false;
            auto.switch(hint, Duration::ZERO);
        }
        Ok(auto)
    }

    fn listen(&mut self, chunk: &AudioChunk) {
        self.window.extend(&chunk.samples);
        let excess = self.window.len().saturating_sub(WINDOW);
        self.window.drain(..excess);
        self.since_detection += chunk.samples.len();
        let locked = self.confirmed
            && !self.votes.pending()
            && (self.recognizer.is_some() || self.opening.is_some());
        let step = if locked { LOCKED_STEP } else { STEP };
        if self.since_detection < step || self.window.len() < WINDOW {
            return;
        }
        self.since_detection = 0;
        let from = end(chunk).saturating_sub(Duration::from_secs_f64(seconds(WINDOW)));
        // Full means a detection is still running; this window is skipped.
        let _ = self
            .requests
            .try_send((from, self.window.iter().copied().collect()));
    }

    fn read_answers(&mut self) {
        loop {
            match self.answers.try_recv() {
                Ok((from, Ok(Some(found)))) => self.vote(found, from),
                Ok((_, Ok(None))) => {}
                Ok((_, Err(e))) => (self.out)(Err(e)),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return,
            }
        }
    }

    /// `from`: where the window that gave `found` began.
    fn vote(&mut self, found: Detected, from: Duration) {
        // The recognizer being opened already follows an answer.
        if self.opening.is_some() {
            return;
        }
        // A hint is not known yet, so one sure answer replaces it, as when nothing is open.
        let settled = self.recognizer.is_some() && self.confirmed;
        let current = lock(&self.current).language.clone();
        match self
            .votes
            .hear(&found, from, Some(current.as_str()), settled)
        {
            Verdict::Wait => {}
            Verdict::Agreed => self.confirmed = true,
            Verdict::Switch(language, from) => {
                self.confirmed = true;
                self.switch(language, from);
            }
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
            let opened = prepare(provider.as_ref(), &job).and_then(|()| provider.open(&job, out));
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
    /// before it; the output of `next` waits for them, but never longer than `FINISH_LIMIT`.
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
            if last_words.recv_timeout(FINISH_LIMIT).is_err() {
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
            // A language the recognizer cannot open keeps the one that works.
            Ok(Err(e)) => return (self.out)(Err(e)),
            Err(RecvTimeoutError::Timeout) => {
                self.opening = Some(opening);
                return;
            }
            Err(RecvTimeoutError::Disconnected) => return,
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

fn lock(current: &Mutex<Current>) -> MutexGuard<'_, Current> {
    current.lock().unwrap_or_else(PoisonError::into_inner)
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

fn prepare(provider: &dyn SpeechToText, job: &Job) -> Result<()> {
    if matches!(provider.readiness(job), Readiness::NeedsDownload { .. }) {
        provider.prepare(job, &Progress::silent())?;
    }
    Ok(())
}

fn seconds(samples: usize) -> f64 {
    samples as f64 / RATE as f64
}

/// Where the chunk's last sample ends in this session.
fn end(chunk: &AudioChunk) -> Duration {
    chunk.at + Duration::from_secs_f64(seconds(chunk.samples.len()))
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
    /// opening is waited for at most `FINISH_LIMIT`, then left to its thread to finish.
    fn finish(&mut self) -> Result<()> {
        self.take_opened(FINISH_LIMIT);
        self.opening = None;
        self.votes.clear();
        self.feed();
        if let Some(retiring) = self.retiring.take() {
            let _ = retiring.join();
        }
        self.recognizer.take().map_or(Ok(()), |mut r| r.finish())
    }
}
