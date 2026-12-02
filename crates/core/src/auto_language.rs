//! Automatic spoken language for recognizers that cannot detect it: a detector names the
//! language, then the recognizer opens for it. With a hint, the recognizer opens at once in the
//! language heard last time, and the detector only corrects it.

use std::{
    collections::{BTreeSet, VecDeque},
    mem,
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, RecvTimeoutError, SendError, channel},
    },
    time::Duration,
};

use crate::{
    Error, Result,
    clock::{Clock, Feed, Inbox},
    domain::{AudioChunk, SPEECH_RATE, Speaker, speech_duration},
    language::{primary, same_tag},
    ports::*,
    sync::lock,
    votes::{Verdict, Votes, WINDOW},
};

const RATE: usize = SPEECH_RATE;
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
/// How long `finish` waits for the detection under way.
const DETECTION_LIMIT: Duration = Duration::from_secs(2);
/// How long a new recognizer's output waits for the last words of the one it replaces.
const LAST_WORDS_LIMIT: Duration = Duration::from_secs(3);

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
    /// Replaced recognizers finishing on their own thread, each after the one before it. Tells
    /// once they are done; ends without a word if one panicked.
    retiring: Option<Inbox<()>>,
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
    /// `None` once finishing.
    requests: Option<Feed<(Duration, Vec<f32>)>>,
    /// A detection is running; windows are skipped meanwhile.
    detecting: bool,
    /// `None` once the detector stopped.
    answers: Option<Receiver<(Duration, Result<Option<Detected>>)>>,
    clock: Clock,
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
        Self::timed(provider, job, detection, out, Clock::default())
    }

    fn timed(
        provider: Arc<dyn SpeechToText>,
        job: Job,
        detection: &Detection,
        out: SttOutput,
        clock: Clock,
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
            .filter(|h| allowed.iter().any(|a| same_tag(a, h)))
            .map(str::to_owned);
        let mut detection = detection.detector.open(allowed.into_iter().collect())?;
        // One request at a time: a busy detector skips windows instead of falling behind.
        // No queue either, so every answer is about the newest window.
        let (requests, inbox) = clock.channel::<(Duration, Vec<f32>)>();
        let (reply, answers) = channel();
        clock.spawn(move || {
            while let Some((from, samples)) = inbox.recv() {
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
            votes: Votes::default(),
            requests: Some(requests),
            detecting: false,
            answers: Some(answers),
            clock,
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
        // A detection is still running; this window is skipped.
        if self.detecting {
            return;
        }
        let from = chunk.end().saturating_sub(speech_duration(WINDOW));
        // Fails only once the detector stopped, which `read_answers` reports.
        self.detecting = self.requests.as_ref().is_some_and(|r| {
            r.send((from, self.window.iter().copied().collect()))
                .is_ok()
        });
    }

    fn read_answers(&mut self) {
        while let Some(answers) = &self.answers {
            let answer = self.clock.recv_until(answers, self.clock.now());
            if answer.is_ok() {
                self.detecting = false;
            }
            match answer {
                Ok((from, Ok(Some(found)))) => self.vote(found, from),
                Ok((_, Ok(None))) => {}
                Ok((_, Err(e))) => (self.out)(Err(e)),
                Err(RecvTimeoutError::Timeout) => return,
                Err(RecvTimeoutError::Disconnected) => {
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
        self.clock.spawn(move || {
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
        let (retired, retiring) = self.clock.channel();
        let clock = self.clock.clone();
        self.clock.spawn(move || {
            if let Some(before) = before
                && before.recv().is_none()
            {
                out(Err(Error::Graph("a replaced recognizer panicked".into())));
            }
            let (said, last_words) = clock.channel();
            let report = out.clone();
            clock.spawn(move || {
                if let Err(e) = old.finish() {
                    report(Err(e));
                }
                // Nobody listens after `LAST_WORDS_LIMIT`.
                let _ = said.send(());
            });
            if last_words
                .recv_until(clock.now() + LAST_WORDS_LIMIT)
                .is_err()
            {
                lock(&replaced).held = Some(Vec::new());
            }
            let mut next = lock(&next);
            for update in next.held.take().into_iter().flatten() {
                out(update);
            }
            drop(next);
            let _ = retired.send(());
        });
        self.retiring = Some(retiring);
    }

    /// Puts the new recognizer in place once it opened, waiting at most `wait` for it.
    fn take_opened(&mut self, wait: Duration) {
        let Some(opening) = self.opening.take() else {
            return;
        };
        let next = match self
            .clock
            .recv_until(&opening.done, self.clock.now() + wait)
        {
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
            .filter(|c| c.end() > opening.from)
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

    /// The detector is let go once its detection under way is done, waited for at most
    /// `DETECTION_LIMIT`: a Whisper detector holds GPU memory, which ggml aborts on when it is
    /// still held at process exit. A recognizer still opening is waited for at most
    /// `OPEN_LIMIT`, then left to its thread to finish.
    fn finish(&mut self) -> Result<()> {
        self.requests = None;
        if let Some(answers) = self.answers.take() {
            let deadline = self.clock.now() + DETECTION_LIMIT;
            while self.clock.recv_until(&answers, deadline).is_ok() {}
        }
        self.take_opened(OPEN_LIMIT);
        self.opening = None;
        self.votes.clear();
        self.feed();
        if let Some(retiring) = self.retiring.take()
            && self.clock.recv(&retiring).is_none()
        {
            (self.out)(Err(Error::Graph("a replaced recognizer panicked".into())));
        }
        self.recognizer.take().map_or(Ok(()), |mut r| r.finish())
    }
}

#[cfg(test)]
mod tests;
