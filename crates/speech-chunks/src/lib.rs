//! Live recognition for engines that only understand whole recordings: cuts the stream at pauses
//! and hands each utterance to the engine on a worker thread.

use std::{
    collections::VecDeque,
    sync::mpsc::{Receiver, Sender, channel},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use openlang_core::{
    Error, Result,
    domain::{AudioChunk, Speaker, speech_duration, speech_samples},
    ports::{SttOutput, SttSession, SttUpdate},
    voice::{FRAME, Framer, Heard, Speaking, level},
};

/// Text and, when the engine detects it, the language. The text is trimmed here, so an engine
/// passes it on as it came.
pub struct Recognized {
    pub text: String,
    pub language: Option<String>,
}

pub trait Recognizer: Send + 'static {
    /// 16 kHz mono. `is_final` is the last call for this utterance; the next call starts a new one.
    fn recognize(&mut self, samples: &[f32], is_final: bool) -> Result<Recognized>;
}

/// Samples in `ms` milliseconds. Every length here is in samples.
const fn ms(ms: u64) -> usize {
    speech_samples(Duration::from_millis(ms))
}

/// Sound kept from before speech is heard: every utterance starts this much before its voice.
pub const PRE_ROLL: usize = ms(300);
/// A pause this long ends an utterance.
const PAUSE: usize = ms(600);
/// Once someone has talked this long, a shorter pause ends the utterance too: turns in a
/// conversation are farther apart than the pauses inside one speaker's sentences.
const TALKING: usize = ms(1500);
const TURN_PAUSE: usize = ms(300);
const MIN_SPEECH: usize = ms(160);
const LONGEST: usize = ms(12_000);
/// A long utterance is cut at the least speech-like frame of its last stretch, so words stay
/// whole.
const LOOK_BACK: usize = ms(1500);

/// Samples that end at `end` samples into the stream.
#[derive(Debug, PartialEq)]
struct Cut {
    samples: Vec<f32>,
    end: usize,
    is_final: bool,
    speaker: Option<Speaker>,
}

struct Frame {
    len: usize,
    chance: f32,
    level: f32,
    /// Counted as speech, which the frames before it decide too (`Speaking`).
    speaking: bool,
}

/// Cuts where the voice stage hears a pause. Speech is what it marked as speech, so music and
/// effects neither start an utterance nor hide the pauses between sentences.
struct Cutter {
    /// Hears chunks the voice stage did not mark, such as audio pushed straight to a session.
    unmarked: Framer,
    speaking: Speaking,
    before: VecDeque<f32>,
    speech: Vec<f32>,
    /// The frames `speech` is made of.
    frames: Vec<Frame>,
    /// Samples since speech was last heard.
    quiet: usize,
    /// Samples of speech in `speech`.
    voiced: usize,
    partial_every: Option<usize>,
    /// Samples since the last partial; `None` before the utterance's first, which is asked as
    /// soon as speech is sure, so the first words show without waiting `partial_every`.
    since_partial: Option<usize>,
    position: usize,
    speaker: Option<Speaker>,
    /// Speaker changes told before their audio came, applied once it has.
    coming: VecDeque<(usize, Speaker)>,
}

impl Cutter {
    fn new(partial_every: Option<Duration>) -> Self {
        Self {
            unmarked: Framer::energy(),
            speaking: Speaking::default(),
            before: VecDeque::new(),
            speech: Vec::new(),
            frames: Vec::new(),
            quiet: 0,
            voiced: 0,
            partial_every: partial_every.map(speech_samples),
            since_partial: None,
            position: 0,
            speaker: None,
            coming: VecDeque::new(),
        }
    }

    /// Someone else talks from `at` samples into the stream: the utterance ends there, so one
    /// cut never holds two speakers' words. A change ahead of the audio waits for it.
    fn talker(&mut self, at: usize, speaker: Speaker) -> Option<Cut> {
        if at > self.position || !self.coming.is_empty() {
            self.coming.push_back((at, speaker));
            return None;
        }
        self.change(at, speaker)
    }

    fn change(&mut self, at: usize, speaker: Speaker) -> Option<Cut> {
        let before = self.speaker.replace(speaker);
        if before.is_none_or(|s| s == speaker) {
            return None;
        }
        let start = self.position - self.speech.len();
        if at <= start {
            return None;
        }
        let mut covered = start;
        let last = self.frames.iter().position(|f| {
            covered += f.len;
            covered >= at
        })?;
        self.speaker = before;
        let cut = self.split_after(last);
        self.speaker = Some(speaker);
        cut
    }

    fn push(&mut self, chunk: &AudioChunk) -> Result<Vec<Cut>> {
        if let Some(chance) = chunk.speech {
            // Unmarked samples still waiting come first, so audio never changes order.
            let waiting = self.unmarked.flush()?;
            let mut cuts = self.frames(waiting);
            cuts.extend(self.frame(&chunk.samples, chance));
            return Ok(cuts);
        }
        let heard = self.unmarked.push(&chunk.samples)?;
        Ok(self.frames(heard))
    }

    fn end(&mut self) -> Result<Vec<Cut>> {
        let heard = self.unmarked.flush()?;
        let mut cuts = self.frames(heard);
        cuts.extend(self.finish());
        Ok(cuts)
    }

    fn frames(&mut self, heard: Vec<Heard>) -> Vec<Cut> {
        let mut cuts = Vec::new();
        for (samples, chance) in heard {
            cuts.extend(self.frame(&samples, chance));
        }
        cuts
    }

    /// Hears one frame, then the speaker changes its audio reached.
    fn frame(&mut self, samples: &[f32], chance: f32) -> Vec<Cut> {
        let mut cuts = Vec::from_iter(self.hear(samples, chance));
        while let Some((at, speaker)) = self.coming.pop_front() {
            if at > self.position {
                self.coming.push_front((at, speaker));
                break;
            }
            cuts.extend(self.change(at, speaker));
        }
        cuts
    }

    fn hear(&mut self, samples: &[f32], chance: f32) -> Option<Cut> {
        self.position += samples.len();
        let speaking = self.speaking.hear(chance);
        if self.speech.is_empty() {
            if !speaking {
                self.before.extend(samples);
                let excess = self.before.len().saturating_sub(PRE_ROLL);
                self.before.drain(..excess);
                return None;
            }
            let before: Vec<f32> = self.before.drain(..).collect();
            if !before.is_empty() {
                self.frames.push(Frame {
                    len: before.len(),
                    chance: 0.0,
                    level: level(&before),
                    speaking: false,
                });
                self.speech = before;
            }
        }
        self.speech.extend_from_slice(samples);
        self.frames.push(Frame {
            len: samples.len(),
            chance,
            level: level(samples),
            speaking,
        });
        if let Some(since) = &mut self.since_partial {
            *since += samples.len();
        }
        if speaking {
            self.voiced += samples.len();
            self.quiet = 0;
        } else {
            self.quiet += samples.len();
        }
        let pause = if self.speech.len() >= TALKING {
            TURN_PAUSE
        } else {
            PAUSE
        };
        if self.quiet >= pause {
            return self.finish();
        }
        if self.speech.len() >= LONGEST {
            return self.cut_long();
        }
        // A partial asked during a pause would make the coming final wait behind it.
        if speaking
            && self.voiced >= MIN_SPEECH
            && self
                .partial_every
                .is_some_and(|n| self.since_partial.is_none_or(|since| since >= n))
        {
            self.since_partial = Some(0);
            return Some(Cut {
                samples: self.speech.clone(),
                end: self.position,
                is_final: false,
                speaker: self.speaker,
            });
        }
        None
    }

    fn finish(&mut self) -> Option<Cut> {
        let speech = std::mem::take(&mut self.speech);
        let voiced = std::mem::take(&mut self.voiced);
        self.frames.clear();
        self.quiet = 0;
        self.since_partial = None;
        (voiced >= MIN_SPEECH).then_some(Cut {
            samples: speech,
            end: self.position,
            is_final: true,
            speaker: self.speaker,
        })
    }

    /// Ends the utterance after its least speech-like recent frame, the quietest of equals;
    /// what follows starts the next one.
    fn cut_long(&mut self) -> Option<Cut> {
        let count = self.frames.len();
        let quietest = (count.saturating_sub(LOOK_BACK.div_ceil(FRAME))..count)
            .min_by(|&a, &b| {
                let (a, b) = (&self.frames[a], &self.frames[b]);
                a.chance
                    .total_cmp(&b.chance)
                    .then(a.level.total_cmp(&b.level))
            })
            .unwrap_or(count - 1);
        self.split_after(quietest)
    }

    /// Ends the utterance after frame `last`; what follows starts the next one.
    fn split_after(&mut self, last: usize) -> Option<Cut> {
        let rest_frames = self.frames.split_off(last + 1);
        let rest_len: usize = rest_frames.iter().map(|f| f.len).sum();
        let rest = self.speech.split_off(self.speech.len() - rest_len);
        let rest_voiced = rest_frames
            .iter()
            .filter(|f| f.speaking)
            .map(|f| f.len)
            .sum();
        let end = self.position - rest_len;
        let quiet = self.quiet.min(rest_len);
        self.voiced = self.voiced.saturating_sub(rest_voiced);
        let mut cut = self.finish();
        if let Some(cut) = &mut cut {
            cut.end = end;
        }
        self.speech = rest;
        self.frames = rest_frames;
        self.voiced = rest_voiced;
        self.quiet = quiet;
        cut
    }
}

pub struct ChunkedSession {
    cutter: Cutter,
    jobs: Option<Sender<Cut>>,
    worker: Option<JoinHandle<()>>,
}

impl ChunkedSession {
    /// `partial_every: None` asks the engine only about finished utterances.
    pub fn new(
        recognizer: impl Recognizer,
        out: SttOutput,
        partial_every: Option<Duration>,
    ) -> Self {
        let (jobs, queue) = channel();
        let every = partial_every.unwrap_or(Duration::MAX);
        let worker = std::thread::spawn(move || work(recognizer, &queue, &out, every));
        Self {
            cutter: Cutter::new(partial_every),
            jobs: Some(jobs),
            worker: Some(worker),
        }
    }

    /// The engine hears what is queued, then its thread ends with it, so whatever the engine
    /// holds is released before this returns: ggml aborts at process exit while a Whisper
    /// session still holds GPU memory.
    fn stop(&mut self) -> Result<()> {
        self.jobs = None;
        match self.worker.take().map(JoinHandle::join) {
            Some(Err(_)) => Err(Error::Provider("recognizer crashed".into())),
            _ => Ok(()),
        }
    }

    fn send(&self, cut: Cut) -> Result<()> {
        self.jobs
            .as_ref()
            .and_then(|j| j.send(cut).ok())
            .ok_or_else(|| Error::Provider("recognizer stopped".into()))
    }
}

/// What the engine is asked about: one cut, or finished utterances that waited, heard together.
#[derive(Debug, PartialEq)]
struct Job {
    samples: Vec<f32>,
    start: usize,
    end: usize,
    is_final: bool,
}

impl From<Cut> for Job {
    fn from(cut: Cut) -> Self {
        Self {
            start: cut.end - cut.samples.len(),
            samples: cut.samples,
            end: cut.end,
            is_final: cut.is_final,
        }
    }
}

/// Finished utterances of one speaker in one call, a pause apart so the engine still hears
/// where each ends. Different speakers' words are never heard together.
fn merge(finals: Vec<Cut>) -> Vec<Job> {
    let mut jobs: Vec<(Option<Speaker>, Job)> = Vec::new();
    for cut in finals {
        let speaker = cut.speaker;
        match jobs.last_mut() {
            Some((said_by, job)) if *said_by == speaker => {
                job.samples.extend(std::iter::repeat_n(0.0, PAUSE));
                job.samples.extend(cut.samples);
                job.end = cut.end;
            }
            _ => jobs.push((speaker, Job::from(cut))),
        }
    }
    jobs.into_iter().map(|(_, job)| job).collect()
}

/// An engine slower than real time never falls further behind: finished utterances that
/// waited are heard in one call, and partials are skipped while a call takes longer than
/// `partial_every`.
fn work(
    mut recognizer: impl Recognizer,
    queue: &Receiver<Cut>,
    out: &SttOutput,
    partial_every: Duration,
) {
    let mut took = Duration::ZERO;
    while let Ok(first) = queue.recv() {
        let mut finals = Vec::new();
        let mut partial = None;
        for cut in std::iter::once(first).chain(queue.try_iter()) {
            // A final replaces the partials of its utterance; a later partial is the next one's.
            if cut.is_final {
                finals.push(cut);
                partial = None;
            } else {
                partial = Some(cut);
            }
        }
        // A slow engine skips one partial; the next one tries again.
        let partial = match partial {
            Some(_) if took >= partial_every => {
                took = Duration::ZERO;
                None
            }
            partial => partial.map(Job::from),
        };
        for job in merge(finals).into_iter().chain(partial) {
            let began = Instant::now();
            out(recognize(&mut recognizer, &job));
            took = began.elapsed();
        }
    }
}

fn recognize(recognizer: &mut impl Recognizer, job: &Job) -> Result<SttUpdate> {
    recognizer
        .recognize(&job.samples, job.is_final)
        .map(|h| SttUpdate {
            text: h.text.trim().to_owned(),
            language: h.language,
            start: speech_duration(job.start),
            end: speech_duration(job.end),
            is_final: job.is_final,
        })
}

impl SttSession for ChunkedSession {
    fn push(&mut self, chunk: &AudioChunk) -> Result<()> {
        for cut in self.cutter.push(chunk)? {
            self.send(cut)?;
        }
        Ok(())
    }

    fn talker(&mut self, at: Duration, speaker: Speaker) {
        if let Some(cut) = self.cutter.talker(speech_samples(at), speaker) {
            // A stopped recognizer is reported by the next push.
            let _ = self.send(cut);
        }
    }

    fn finish(&mut self) -> Result<()> {
        let heard = self
            .cutter
            .end()
            .and_then(|cuts| cuts.into_iter().try_for_each(|cut| self.send(cut)));
        heard.and(self.stop())
    }
}

/// A session dropped without `finish` lets its engine go just the same.
impl Drop for ChunkedSession {
    fn drop(&mut self) {
        // Nobody is left to hear that the recognizer crashed.
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use openlang_core::domain::{AudioFormat, SPEECH_RATE};

    fn voice(ms: usize) -> Vec<f32> {
        (0..SPEECH_RATE * ms / 1000)
            .map(|i| (i as f32 * 0.2).sin() * 0.3)
            .collect()
    }
    fn silence(ms: usize) -> Vec<f32> {
        vec![0.0005; SPEECH_RATE * ms / 1000]
    }
    /// Voice with a short dip between words, every 350 ms.
    fn words(ms: usize) -> Vec<f32> {
        let word = SPEECH_RATE * 35 / 100;
        (0..SPEECH_RATE * ms / 1000)
            .map(|i| {
                if i % word < word * 4 / 5 {
                    (i as f32 * 0.2).sin() * 0.3
                } else {
                    0.0005
                }
            })
            .collect()
    }

    fn chunk(samples: &[f32], speech: Option<f32>) -> AudioChunk {
        AudioChunk {
            format: AudioFormat::SPEECH,
            samples: samples.to_vec(),
            at: Duration::ZERO,
            speech,
        }
    }
    /// Audio the voice stage did not mark, so loudness decides.
    fn unmarked(c: &mut Cutter, audio: &[f32]) -> Vec<Cut> {
        audio
            .chunks(777)
            .flat_map(|p| c.push(&chunk(p, None)).unwrap())
            .collect()
    }
    /// Frames as the voice stage sends them, each with the chance `chance` gives its start.
    fn marked(c: &mut Cutter, audio: &[f32], chance: impl Fn(usize) -> f32) -> Vec<Cut> {
        audio
            .chunks(FRAME)
            .enumerate()
            .flat_map(|(i, f)| c.push(&chunk(f, Some(chance(i * FRAME)))).unwrap())
            .collect()
    }
    fn finals(c: &[Cut]) -> usize {
        c.iter().filter(|c| c.is_final).count()
    }

    #[test]
    fn cuts_at_pauses_and_ignores_clicks_and_silence() {
        let mut c = Cutter::new(None);
        let audio = [
            silence(1000),
            voice(1000),
            silence(900),
            voice(40),
            silence(900),
            voice(800),
            silence(900),
        ]
        .concat();
        let cuts = unmarked(&mut c, &audio);
        assert_eq!(finals(&cuts), 2);
        assert_eq!(cuts.len(), 2);
    }

    #[test]
    fn keeps_the_start_of_the_first_word() {
        let mut c = Cutter::new(None);
        let cuts = unmarked(&mut c, &[silence(1000), voice(1000), silence(900)].concat());
        let Some(Cut {
            samples: s,
            is_final: true,
            ..
        }) = cuts.first()
        else {
            panic!("no utterance")
        };
        assert!(s.len() > SPEECH_RATE * 13 / 10);
    }

    #[test]
    fn long_speech_is_cut_and_partials_arrive() {
        let mut c = Cutter::new(Some(Duration::from_secs(1)));
        let cuts = unmarked(&mut c, &words(25_000));
        assert_eq!(finals(&cuts), 2);
        assert!(cuts.len() > 10);
    }

    #[test]
    fn long_speech_is_cut_between_words_without_losing_audio() {
        let mut c = Cutter::new(None);
        let audio = words(25_000);
        let mut cuts = unmarked(&mut c, &audio);
        assert_eq!(finals(&cuts), 2);
        for cut in &cuts {
            assert!(cut.samples.len() <= LONGEST);
            // Near the limit, not at the first dip between words.
            assert!(cut.samples.len() > ms(10_000), "{}", cut.samples.len());
            let last = &cut.samples[cut.samples.len() - FRAME..];
            assert!(level(last) < 0.004, "cut inside a word");
        }
        cuts.extend(c.end().unwrap());
        let mut start = 0;
        for cut in &cuts {
            assert_eq!(cut.end - cut.samples.len(), start, "gap or overlap");
            assert_eq!(cut.samples, audio[start..cut.end]);
            start = cut.end;
        }
        assert_eq!(start, audio.len(), "audio lost at the end");
    }

    #[test]
    fn pauses_are_found_over_steady_background() {
        let hum = |i: usize| (i as f32 * 0.05).sin() * 0.028;
        let mut audio: Vec<f32> = (0..SPEECH_RATE * 3).map(hum).collect();
        let mut burst_ends = Vec::new();
        for _ in 0..3 {
            for (gap, ms) in [(false, 1000), (true, 900)] {
                let from = audio.len();
                audio.extend((from..from + SPEECH_RATE * ms / 1000).map(|i| {
                    hum(i)
                        + if gap {
                            0.0
                        } else {
                            (i as f32 * 0.2).sin() * 0.3
                        }
                }));
                if !gap {
                    burst_ends.push(audio.len());
                }
            }
        }
        let mut c = Cutter::new(None);
        let cuts = unmarked(&mut c, &audio);
        for b in burst_ends {
            assert!(
                cuts.iter()
                    .any(|c| c.is_final && c.end > b && c.end <= b + SPEECH_RATE * 9 / 10),
                "no final in the pause after {b}: {:?}",
                cuts.iter().map(|c| c.end).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn the_voice_stage_decides_not_loudness() {
        // Loud music with a quiet voice over it, then the same music alone: the voice stage
        // hears the voice from 1 s to 3 s.
        let music: Vec<f32> = (0..SPEECH_RATE * 5)
            .map(|i| (i as f32 * 0.05).sin() * 0.5)
            .collect();
        let voiced = |at: usize| (SPEECH_RATE..SPEECH_RATE * 3).contains(&at);
        let mut c = Cutter::new(Some(Duration::from_millis(300)));
        let cuts = marked(&mut c, &music, |at| if voiced(at) { 0.9 } else { 0.05 });
        assert_eq!(
            finals(&cuts),
            1,
            "one utterance, ended by the pause under the music"
        );
        let last = cuts.last().unwrap();
        assert!(last.end >= SPEECH_RATE * 3 && last.end <= SPEECH_RATE * 3 + SPEECH_RATE * 7 / 10);
        assert!(
            cuts.iter().filter(|c| !c.is_final).count() >= 4,
            "partials while speaking"
        );
    }

    #[test]
    fn unmarked_audio_waiting_for_a_frame_keeps_its_place() {
        let mut c = Cutter::new(None);
        let loud = voice(1_000);
        let mut cuts = unmarked(&mut c, &loud[..700]);
        cuts.extend(marked(&mut c, &loud[700..], |_| 0.9));
        cuts.extend(c.end().unwrap());
        let [cut] = &cuts[..] else {
            panic!("{} cuts", cuts.len())
        };
        assert_eq!(cut.samples, loud);
    }

    #[test]
    fn a_quick_turn_ends_a_long_utterance_but_not_a_short_one() {
        let audio = voice(9_000);
        // Talk from 0 s, a 350 ms gap at 1 s and another at 5 s.
        let gap = |at: usize| {
            (SPEECH_RATE..SPEECH_RATE * 135 / 100).contains(&at)
                || (SPEECH_RATE * 5..SPEECH_RATE * 535 / 100).contains(&at)
        };
        let mut c = Cutter::new(None);
        let cuts = marked(&mut c, &audio, |at| if gap(at) { 0.1 } else { 0.9 });
        let ends: Vec<usize> = cuts.iter().filter(|c| c.is_final).map(|c| c.end).collect();
        assert_eq!(ends.len(), 1, "{ends:?}");
        assert!(
            ends[0] > SPEECH_RATE * 5 && ends[0] < SPEECH_RATE * 535 / 100,
            "{ends:?}"
        );
    }

    struct Slow;
    impl Recognizer for Slow {
        fn recognize(&mut self, s: &[f32], _: bool) -> Result<Recognized> {
            std::thread::sleep(Duration::from_millis(30));
            Ok(Recognized {
                text: s.len().to_string(),
                language: None,
            })
        }
    }

    /// Lets go of its engine only after a while, as a GPU model does.
    struct Held(Arc<Mutex<bool>>);
    impl Recognizer for Held {
        fn recognize(&mut self, _: &[f32], _: bool) -> Result<Recognized> {
            unreachable!("nothing was said")
        }
    }
    impl Drop for Held {
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(100));
            *self.0.lock().unwrap() = true;
        }
    }

    #[test]
    fn a_dropped_session_has_let_its_engine_go() {
        let gone = Arc::new(Mutex::new(false));
        let session = ChunkedSession::new(Held(gone.clone()), Arc::new(|_| {}), None);
        drop(session);
        assert!(*gone.lock().unwrap());
    }

    fn said(from: usize, to: usize, speaker: Option<Speaker>) -> Cut {
        Cut {
            samples: vec![1.0; to - from],
            end: to,
            is_final: true,
            speaker,
        }
    }

    #[test]
    fn waiting_finals_are_heard_together_a_pause_apart() {
        let cut = |from, to| said(from, to, None);
        let [job] = &merge(vec![cut(0, 100), cut(900, 1000)])[..] else {
            panic!("not one job")
        };
        assert_eq!(job.start, 0);
        assert_eq!(job.end, 1000);
        assert_eq!(job.samples.len(), 200 + PAUSE);
        assert!(job.samples[100..100 + PAUSE].iter().all(|s| *s == 0.0));
    }

    #[test]
    fn different_speakers_are_never_heard_together() {
        let (one, two) = (
            Some(Speaker::Person { number: 1 }),
            Some(Speaker::Person { number: 2 }),
        );
        let jobs = merge(vec![
            said(0, 100, one),
            said(200, 300, one),
            said(400, 500, two),
            said(600, 700, one),
        ]);
        let spans: Vec<_> = jobs.iter().map(|j| (j.start, j.end)).collect();
        assert_eq!(spans, [(0, 300), (400, 500), (600, 700)]);
    }

    #[test]
    fn another_speaker_ends_the_utterance_where_they_start() {
        let (one, two) = (Speaker::Person { number: 1 }, Speaker::Person { number: 2 });
        let mut c = Cutter::new(None);
        assert_eq!(c.talker(0, one), None);
        let audio = voice(3_000);
        let mut cuts = marked(&mut c, &audio[..SPEECH_RATE * 2], |_| 0.9);
        cuts.extend(c.talker(SPEECH_RATE, two));
        cuts.extend(marked(&mut c, &audio[SPEECH_RATE * 2..], |_| 0.9));
        cuts.extend(c.end().unwrap());
        let finals: Vec<_> = cuts.iter().filter(|c| c.is_final).collect();
        let [first, second] = &finals[..] else {
            panic!("{} finals", finals.len())
        };
        // Where the other voice starts, to within a few milliseconds.
        assert!(first.end.abs_diff(SPEECH_RATE) < ms(50), "{}", first.end);
        assert_eq!(first.speaker, Some(one));
        assert_eq!(second.end - second.samples.len(), first.end);
        assert_eq!((second.end, second.speaker), (SPEECH_RATE * 3, Some(two)));
    }

    #[test]
    fn a_speaker_change_told_before_its_audio_cuts_where_it_starts() {
        let (one, two) = (Speaker::Person { number: 1 }, Speaker::Person { number: 2 });
        let mut c = Cutter::new(None);
        let audio = voice(3_000);
        let mut cuts = marked(&mut c, &audio[..SPEECH_RATE], |_| 0.9);
        cuts.extend(c.talker(0, one));
        // The old voice's last words are still on their way.
        cuts.extend(c.talker(SPEECH_RATE * 2, two));
        cuts.extend(marked(&mut c, &audio[SPEECH_RATE..], |_| 0.9));
        cuts.extend(c.end().unwrap());
        let finals: Vec<_> = cuts.iter().filter(|c| c.is_final).collect();
        let [first, second] = &finals[..] else {
            panic!("{} finals", finals.len())
        };
        assert!(
            first.end.abs_diff(SPEECH_RATE * 2) < ms(50),
            "{}",
            first.end
        );
        assert_eq!(first.speaker, Some(one));
        assert_eq!((second.end, second.speaker), (SPEECH_RATE * 3, Some(two)));
    }

    #[test]
    fn a_speaker_known_late_labels_the_utterance_without_a_cut() {
        let mut c = Cutter::new(None);
        let mut cuts = marked(&mut c, &voice(1_000), |_| 0.9);
        cuts.extend(c.talker(0, Speaker::Person { number: 1 }));
        cuts.extend(c.end().unwrap());
        let [cut] = &cuts[..] else {
            panic!("{} cuts", cuts.len())
        };
        assert_eq!(cut.speaker, Some(Speaker::Person { number: 1 }));
    }

    #[test]
    fn a_slow_engine_drops_partials_but_never_the_words_of_a_final() {
        let seen: Arc<Mutex<Vec<SttUpdate>>> = Arc::default();
        let log = seen.clone();
        let mut s = ChunkedSession::new(
            Slow,
            Arc::new(move |u| log.lock().unwrap().push(u.unwrap())),
            Some(Duration::from_millis(200)),
        );
        for _ in 0..5 {
            for samples in [voice(1500), silence(900)] {
                s.push(&AudioChunk {
                    format: AudioFormat::SPEECH,
                    samples,
                    at: Duration::ZERO,
                    speech: None,
                })
                .unwrap();
            }
        }
        s.finish().unwrap();
        let seen = seen.lock().unwrap();
        let finals: Vec<_> = seen.iter().filter(|u| u.is_final).collect();
        assert!((1..=5).contains(&finals.len()));
        // From the first word of the first utterance to the last word of the fifth.
        assert_eq!(finals[0].start, Duration::ZERO);
        assert!(finals.last().unwrap().end >= Duration::from_millis(4 * 2400 + 1500));
        assert!(seen.len() < 20);
        assert!(seen.windows(2).all(|w| w[0].end <= w[1].end));
    }
}
