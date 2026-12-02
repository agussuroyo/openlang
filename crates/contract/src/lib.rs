//! What every provider must do, checked the same way for all of them. Used by tests only.

mod settle;

use std::{
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use openlang_core::{
    Result,
    auto_language::Detection,
    domain::*,
    ports::*,
    realtime::{self, AudioReader},
    registry::Registry,
    session::{Choice, Plan, Session},
    voice::level,
};

/// Where tests keep downloaded models, so every test binary downloads each one once.
pub fn models() -> PathBuf {
    std::env::temp_dir().join("openlang-test-models")
}

/// How fast test audio reaches an engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// As a device delivers it. Only tests that measure time need it.
    RealTime,
    /// All at once, so the engine hears it as fast as it can.
    Fast,
}

/// 16 kHz mono speech made by macOS `say`.
#[cfg(target_os = "macos")]
pub fn speak(voice: &str, text: &str) -> Vec<f32> {
    use std::process::Command;
    let path = std::env::temp_dir().join(format!("openlang-{}.wav", SegmentId::new().0));
    let status = Command::new("say")
        .args([
            "-v",
            voice,
            "--file-format=WAVE",
            "--data-format=LEF32@16000",
            "-o",
        ])
        .arg(&path)
        .arg(text)
        .status()
        .unwrap();
    assert!(status.success());
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let data = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
    bytes[data..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

/// One sentence for tests that need some speech, made by `speak`.
#[cfg(target_os = "macos")]
pub fn sample_speech() -> Option<Vec<f32>> {
    Some(speak(
        "Samantha",
        "Good morning everyone. Today we will review the project budget.",
    ))
}

/// Only macOS can make speech.
#[cfg(not(target_os = "macos"))]
pub fn sample_speech() -> Option<Vec<f32>> {
    println!("skipped: the checks with speech, which only macOS `say` makes");
    None
}

pub fn descriptor(p: &dyn Provider) {
    let d = p.descriptor();
    assert!(!d.id.is_empty() && !d.name.is_empty() && !d.summary.is_empty());
    for f in &d.fields {
        if let FieldKind::Choice { choices } = &f.kind {
            assert!(
                choices.iter().any(|c| c.value == f.default),
                "{}: bad default",
                f.key
            );
        }
    }
}

pub fn make_ready(p: &dyn Provider, job: &Job) {
    descriptor(p);
    p.ensure(job, &Progress::silent()).unwrap();
}

/// Stopping before any sound arrived must not hang.
pub fn stops_without_audio(stt: &dyn SpeechToText, job: &Job) {
    make_ready(stt, job);
    let mut session = stt.open(job, Arc::new(|_| {})).unwrap();
    let began = Instant::now();
    session.finish().unwrap();
    drop(session);
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "stop took {:?}",
        began.elapsed()
    );
}

/// A voice detector answers every frame, never takes music for a voice, and hears `speech`
/// (when given) through music 6 dB under it. Returns the share of `speech`'s voiced frames heard,
/// `None` without speech.
pub fn voice(detector: &dyn VoiceDetector, speech: Option<&[f32]>) -> Option<f32> {
    use openlang_core::voice::{FRAME, Framer, SPEAKING};
    make_ready(detector, &Job::default());
    let hear = |samples: &[f32]| {
        let mut framer = Framer::new(detector.open().unwrap());
        let mut heard: Vec<(Vec<f32>, f32)> = samples
            .chunks(700)
            .flat_map(|part| framer.push(part).unwrap())
            .collect();
        heard.extend(framer.flush().unwrap());
        let frames: Vec<f32> = heard.iter().flat_map(|(s, _)| s.clone()).collect();
        assert_eq!(frames, samples, "every sample answered once, in order");
        heard
            .into_iter()
            .map(|(_, chance)| chance)
            .collect::<Vec<_>>()
    };
    let music = soundtrack(SPEECH_RATE * 10);
    let taken = hear(&music).iter().filter(|c| **c >= SPEAKING).count();
    assert_eq!(taken, 0, "music taken for a voice");
    let speech = speech?;
    let mixed = Talk::default().turn(speech, "", 0, 0.0).with_music(-6.0);
    let chances = hear(&mixed.samples);
    let voiced: Vec<bool> = speech.chunks(FRAME).map(|f| loudness(f) > 0.0).collect();
    let heard = voiced
        .iter()
        .zip(&chances)
        .filter(|(v, c)| **v && **c >= SPEAKING)
        .count();
    Some(heard as f32 / voiced.iter().filter(|v| **v).count().max(1) as f32)
}

/// An enhancer returns every sample once and on time, lowers music by at least 10 dB, and keeps
/// `speech` (16 kHz, when given) within 3 dB.
pub fn enhancement(enhancer: &dyn Enhancer, speech: Option<&[f32]>) {
    let format = enhancer.format();
    assert_eq!(format.channels, 1);
    let ratio = format.sample_rate as usize / SPEECH_RATE;
    let lift = |samples: &[f32]| {
        let mut session = enhancer.open().unwrap();
        let mut out: Vec<f32> = samples
            .chunks(1000)
            .flat_map(|part| session.process(part).unwrap())
            .collect();
        out.extend(session.flush().unwrap());
        assert_eq!(out.len(), samples.len(), "every sample returned once");
        out
    };
    let db = |a: &[f32], b: &[f32]| 20.0 * (loudness(b) / loudness(a)).log10();
    let music: Vec<f32> = soundtrack(format.sample_rate as usize * 6)
        .iter()
        .map(|s| s * 0.2)
        .collect();
    let change = db(&music, &lift(&music));
    assert!(change < -10.0, "music only {change:.1} dB lower");
    let Some(speech) = speech else {
        return;
    };
    // To the enhancer's rate, each sample held.
    let voice: Vec<f32> = speech
        .iter()
        .flat_map(|s| std::iter::repeat_n(*s, ratio))
        .collect();
    let out = lift(&voice);
    let change = db(&voice, &out);
    assert!(change > -3.0, "voice {change:.1} dB lower");
    let lag = |shift: isize| -> f32 {
        voice
            .iter()
            .enumerate()
            .filter_map(|(i, v)| Some(v * out.get(usize::try_from(i as isize + shift).ok()?)?))
            .sum()
    };
    let best = (-480..=480)
        .step_by(8)
        .max_by(|a, b| lag(*a).total_cmp(&lag(*b)));
    assert!(
        best.is_some_and(|b: isize| b.abs() <= 48),
        "voice comes back {best:?} samples late"
    );
}

/// What an engine made of some speech.
#[derive(Debug)]
pub struct Heard {
    /// The finals, joined.
    pub text: String,
    /// The language of the first final.
    pub language: Option<String>,
    /// Updates before their utterance ended. An engine that only finishes utterances has none,
    /// and a chunked engine may skip them when the audio comes faster than it hears.
    pub partials: usize,
}

/// Plays `samples` at `pace` and returns what the engine heard.
pub fn speech(stt: &dyn SpeechToText, job: &Job, samples: &[f32], pace: Pace) -> Heard {
    make_ready(stt, job);
    let heard: Arc<Mutex<Vec<(Instant, SttUpdate)>>> = Arc::default();
    let log = heard.clone();
    let out: SttOutput = Arc::new(move |u| log.lock().unwrap().push((Instant::now(), u.unwrap())));
    let mut session = stt.open(job, out).unwrap();
    let began = Instant::now();
    for part in samples.chunks(800) {
        let chunk = AudioChunk {
            format: AudioFormat::SPEECH,
            samples: part.to_vec(),
            at: Duration::ZERO,
            speech: None,
        };
        session.push(&chunk).unwrap();
        if pace == Pace::RealTime {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    session.finish().unwrap();
    let delivered = heard.lock().unwrap().len();
    session.finish().unwrap();
    drop(session);
    let heard = heard.lock().unwrap();
    assert_eq!(heard.len(), delivered, "updates arrived after finish");
    let finals: Vec<_> = heard
        .iter()
        .map(|(_, u)| u)
        .filter(|u| u.is_final)
        .collect();
    assert!(!finals.is_empty(), "no final result");
    assert!(heard.last().unwrap().1.is_final, "ended on a partial");
    assert!(
        finals.windows(2).all(|w| w[0].start <= w[1].start),
        "segments out of order"
    );
    println!(
        "{}: first update {:.2}s, {} finals",
        stt.descriptor().id,
        heard[0].0.duration_since(began).as_secs_f64(),
        finals.len()
    );
    let text = finals
        .iter()
        .map(|u| u.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    Heard {
        text,
        language: finals[0].language.clone(),
        partials: heard.len() - finals.len(),
    }
}

pub fn translation(t: &dyn Translator, job: &Job, text: &str) -> String {
    make_ready(t, job);
    let mut session = t.open(job).unwrap();
    let source = job.source.as_deref().unwrap();
    let at = Instant::now();
    let first = session.translate(text, source).unwrap();
    let cold = at.elapsed();
    let at = Instant::now();
    session.translate(text, source).unwrap();
    println!(
        "{}: first {:.2}s, next {:.2}s: {first}",
        t.descriptor().id,
        cold.as_secs_f64(),
        at.elapsed().as_secs_f64()
    );
    assert!(!first.trim().is_empty());
    first
}

/// The most a step may take for captions to keep up with speech. Shared CI runners are slower
/// and busier than a user's computer, so they get three times as long.
pub fn budget(millis: u64) -> Duration {
    let scale = if std::env::var_os("CI").is_some() {
        3
    } else {
        1
    };
    Duration::from_millis(millis * scale)
}

/// Delays of one kind, over `count` updates.
#[derive(Debug)]
pub struct Latency {
    pub count: usize,
    pub median: Duration,
    pub p90: Duration,
    pub max: Duration,
}

impl Latency {
    fn of(mut late: Vec<Duration>) -> Self {
        late.sort();
        assert!(!late.is_empty(), "nothing arrived");
        Self {
            count: late.len(),
            median: late[late.len() / 2],
            p90: late[late.len() * 9 / 10],
            max: late[late.len() - 1],
        }
    }
}

/// What a listener waits for.
#[derive(Debug)]
pub struct Report {
    /// From the end of speech to its final transcript.
    pub transcript: Latency,
    /// From the end of speech to its final translation.
    pub translation: Latency,
    /// From an unfinished transcript to its translation.
    pub partial_lag: Latency,
    /// From the start of a segment, which includes a little sound before speech, to its first
    /// transcript.
    pub first_original: Latency,
    /// From the start of a segment, which includes a little sound before speech, to its first
    /// translation.
    pub first_text: Latency,
    /// The longest time between two translations on screen while the talk goes on, from the
    /// first one to the last turn's end. The wait for the first one is `first_text`.
    pub longest_wait: Duration,
    /// Share of each turn's words found in the final transcripts.
    pub recall: Vec<f32>,
    /// For each word of the caption's original line, from when it was first shown to when it
    /// stopped being dimmed: two revisions in a row agreed on it, or it became final.
    pub unsettled_original: Latency,
    /// The same for the translation's line.
    pub unsettled_translation: Latency,
    /// Words of the original line shown solid whose text later changed, each with the line it
    /// was solid in and the line that changed it.
    pub changed_original: Vec<String>,
    /// The same for the translation's line, while its segment's original line kept every solid
    /// word: what the engine promised.
    pub changed_translation: Vec<String>,
    /// Solid words of the translation's line that changed after a solid word of their original
    /// line did: the recognizer rewrote words it had agreed on.
    pub changed_translation_rewritten: Vec<String>,
    /// Each final transcript and its translation.
    pub finals: Vec<(String, String)>,
}

/// What runs a session: the recognizer, the translator, Auto language and voice detection.
#[derive(Clone)]
pub struct Engines {
    pub stt: Arc<dyn SpeechToText>,
    pub translator: Arc<dyn Translator>,
    /// With one, the spoken language is Auto; `job.source` then only makes providers ready.
    pub detection: Option<Detection>,
    pub voice: Option<Arc<dyn VoiceDetector>>,
    pub enhancer: Option<Arc<dyn Enhancer>>,
}

#[derive(Debug, Clone)]
pub struct Turn {
    pub start: Duration,
    pub end: Duration,
    pub text: String,
}

/// Test audio, 16 kHz mono, and where each turn is in it.
#[derive(Debug, Clone, Default)]
pub struct Talk {
    pub samples: Vec<f32>,
    pub turns: Vec<Turn>,
}

fn gain(db: f32) -> f32 {
    10_f32.powf(db / 20.0)
}

/// Root mean square of what is louder than silence, so pauses do not count.
fn loudness(samples: &[f32]) -> f32 {
    let sound: Vec<f32> = samples.iter().copied().filter(|s| s.abs() > 0.01).collect();
    level(&sound)
}

impl Talk {
    /// Adds a turn `gap_ms` after the previous one ends; a negative gap talks over its end.
    /// `db` sets its level against the voice as `speak` makes it.
    pub fn turn(mut self, voice: &[f32], text: &str, gap_ms: i64, db: f32) -> Self {
        let end = self.turns.last().map_or(0, |t| speech_samples(t.end));
        let shift = speech_samples(Duration::from_millis(gap_ms.unsigned_abs()));
        let start = if gap_ms < 0 {
            end.saturating_sub(shift)
        } else {
            end + shift
        };
        let length = start + voice.len();
        if self.samples.len() < length {
            self.samples.resize(length, 0.0);
        }
        for (mixed, s) in self.samples[start..].iter_mut().zip(voice) {
            *mixed += s * gain(db);
        }
        self.turns.push(Turn {
            start: speech_duration(start),
            end: speech_duration(length),
            text: text.into(),
        });
        self
    }

    /// A soundtrack under the whole talk, `db` against the voices.
    pub fn with_music(mut self, db: f32) -> Self {
        let voices = loudness(&self.samples);
        let music = soundtrack(self.samples.len());
        let scale = voices * gain(db) / loudness(&music).max(f32::EPSILON);
        for (mixed, m) in self.samples.iter_mut().zip(music) {
            *mixed += m * scale;
        }
        self
    }

    /// The whole mix `db` louder or quieter, as with the volume of a video.
    pub fn louder(mut self, db: f32) -> Self {
        for s in &mut self.samples {
            *s *= gain(db);
        }
        self
    }
}

/// Music without voices, the same every time: chords changing twice a second, a kick on every
/// beat and a little noise.
pub fn soundtrack(length: usize) -> Vec<f32> {
    use std::f32::consts::TAU;
    const CHORDS: [[f32; 3]; 4] = [
        [220.0, 277.2, 329.6],
        [196.0, 246.9, 293.7],
        [174.6, 220.0, 261.6],
        [196.0, 246.9, 311.1],
    ];
    let mut seed = 1_u32;
    (0..length)
        .map(|i| {
            let t = i as f32 / SPEECH_RATE as f32;
            let chord = CHORDS[(t * 2.0) as usize % CHORDS.len()];
            let tone = chord
                .iter()
                .map(|f| (t * f * TAU).sin() + 0.4 * (t * f * 2.0 * TAU).sin())
                .sum::<f32>()
                / 4.0;
            let beat = (t * 2.0).fract();
            let kick = (-beat * 20.0).exp() * (t * 60.0 * TAU).sin() * 1.5;
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (seed >> 9) as f32 / (1_u32 << 23) as f32 - 0.5;
            tone + kick + noise * 0.1
        })
        .collect()
}

/// When each transcript and translation arrived, and what it said.
struct Arrival {
    at: Instant,
    segment: Segment,
    translated: bool,
    text: String,
    /// How much of `text` (in bytes) the engine will not change.
    fixed: usize,
}

/// How long a session fed at `Pace::Fast` says nothing before its engines count as caught up.
const SETTLED: Duration = Duration::from_secs(2);

/// Plays `samples` at `pace` through a whole session, as the app runs it. `stress` keeps every
/// core busy meanwhile. Returns when the session started and what arrived.
fn play(
    engines: &Engines,
    job: &Job,
    samples: &[f32],
    stress: bool,
    pace: Pace,
) -> (Instant, Vec<Arrival>) {
    make_ready(engines.stt.as_ref(), job);
    make_ready(engines.translator.as_ref(), job);
    if let Some(d) = &engines.detection {
        make_ready(d.detector.as_ref(), job);
    }
    if let Some(v) = &engines.voice {
        make_ready(v.as_ref(), job);
    }
    let source_language = match &engines.detection {
        Some(_) => None,
        None => job.source.clone(),
    };
    let language_hint = engines.detection.as_ref().and_then(|d| d.hint.clone());
    let mut registry = Registry {
        detector: engines.detection.clone().map(|d| d.detector),
        voice: engines.voice.clone(),
        enhancer: engines.enhancer.clone(),
        ..Registry::default()
    };
    registry.sources.push(Arc::new(Player {
        descriptor: Descriptor {
            id: "player",
            name: "Player",
            summary: "Plays test audio.",
            fields: vec![],
        },
        samples: samples.to_vec().into(),
        pace,
    }));
    // The app's resampler, so an enhancer gets its own rate.
    openlang_audio_dsp::register(&mut registry);
    let choice = |id: &str| Choice {
        id: id.into(),
        options: job.options.clone(),
    };
    let plan = Plan {
        sources: vec!["player".into()],
        stt: vec![choice(engines.stt.descriptor().id)],
        translators: vec![choice(engines.translator.descriptor().id)],
        source_language,
        language_hint,
        target_language: job.target.clone(),
        allow_network: false,
        speakers: openlang_core::domain::Speakers::Off,
    };
    registry.stt.push(engines.stt.clone());
    registry.translators.push(engines.translator.clone());
    let cores = std::thread::available_parallelism().map_or(4, usize::from);
    let done = Arc::new(AtomicBool::new(false));
    let busy: Vec<_> = (0..if stress { cores } else { 0 })
        .map(|_| {
            let done = done.clone();
            std::thread::spawn(move || {
                while !done.load(SeqCst) {
                    std::hint::spin_loop();
                }
            })
        })
        .collect();
    let sink = Arc::new(Arrivals::default());
    let began = Instant::now();
    let session = Session::start(&registry, &plan, vec![sink.clone()]).unwrap();
    let talked = speech_duration(samples.len()) + AFTER_TALK;
    match pace {
        Pace::RealTime => std::thread::sleep(talked),
        // Stop drains only for a while, so the engines catch up first.
        Pace::Fast => sink.settle(Instant::now() + talked + Duration::from_secs(10)),
    }
    session.stop();
    done.store(true, SeqCst);
    for b in busy {
        b.join().unwrap();
    }
    let arrivals = std::mem::take(&mut *sink.list.lock().unwrap());
    (began, arrivals)
}

/// The final transcripts of `samples`, played at `pace` through a whole session.
pub fn transcribe(engines: &Engines, job: &Job, samples: &[f32], pace: Pace) -> Vec<String> {
    let (_, arrivals) = play(engines, job, samples, false, pace);
    arrivals
        .into_iter()
        .filter(|a| a.segment.is_final && !a.translated)
        .map(|a| a.text)
        .collect()
}

/// Share of each of `talk`'s turns' words found in `finals`.
pub fn recall(talk: &Talk, finals: &[String]) -> Vec<f32> {
    let heard: Vec<String> = finals.iter().flat_map(|f| words(f)).collect();
    talk.turns
        .iter()
        .map(|t| {
            let said = words(&t.text);
            let found = said.iter().filter(|w| heard.contains(w)).count();
            found as f32 / said.len().max(1) as f32
        })
        .collect()
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Plays `talk` in real time through a whole session, as the app runs it, and measures what a
/// listener waits for.
pub fn latency(engines: &Engines, job: &Job, talk: &Talk, stress: bool) -> Report {
    let (began, arrivals) = play(engines, job, &talk.samples, stress, Pace::RealTime);
    let since = |a: &Arrival| a.at.duration_since(began);
    let after_speech = |translated: bool| {
        Latency::of(
            arrivals
                .iter()
                .filter(|a| a.segment.is_final && a.translated == translated)
                .map(|a| since(a).saturating_sub(a.segment.end))
                .collect(),
        )
    };
    let heard_at = |s: &Segment| {
        arrivals
            .iter()
            .find(|a| !a.translated && a.segment.id == s.id && a.segment.revision == s.revision)
            .map(|a| a.at)
    };
    let partial_lag = arrivals
        .iter()
        .filter(|a| a.translated && !a.segment.is_final)
        .filter_map(|a| Some(a.at.duration_since(heard_at(&a.segment)?)))
        .collect();
    let first = |translated: bool| {
        let mut seen = Vec::new();
        let mut late = Vec::new();
        for a in arrivals.iter().filter(|a| a.translated == translated) {
            if seen.contains(&a.segment.id) {
                continue;
            }
            seen.push(a.segment.id);
            late.push(since(a).saturating_sub(a.segment.start));
        }
        Latency::of(late)
    };
    let (talk_start, talk_end) = (
        talk.turns.first().map_or(Duration::ZERO, |t| t.start),
        talk.turns.last().map_or(Duration::ZERO, |t| t.end),
    );
    let mut shown: Vec<Duration> = arrivals
        .iter()
        .filter(|a| a.translated)
        .map(since)
        .filter(|t| *t > talk_start && *t < talk_end)
        .collect();
    if shown.is_empty() {
        shown.push(talk_start);
    }
    shown.push(talk_end);
    let longest_wait = shown
        .windows(2)
        .map(|w| w[1].saturating_sub(w[0]))
        .max()
        .unwrap_or_default();
    let finals: Vec<String> = arrivals
        .iter()
        .filter(|a| a.segment.is_final && !a.translated)
        .map(|a| a.text.clone())
        .collect();
    let recall = recall(talk, &finals);
    let mut caption = settle::Caption::default();
    for a in &arrivals {
        caption.arrive(
            &a.segment,
            usize::from(a.translated),
            &a.text,
            a.fixed,
            a.at,
        );
    }
    let finals = arrivals
        .iter()
        .enumerate()
        .filter(|(at, a)| {
            let told_again = arrivals[at + 1..]
                .iter()
                .any(|b| b.segment.is_final && !b.translated && b.segment.id == a.segment.id);
            a.segment.is_final && !a.translated && !told_again
        })
        .map(|(_, heard)| {
            let translated = arrivals
                .iter()
                .rfind(|a| a.translated && a.segment.is_final && a.segment.id == heard.segment.id);
            (
                heard.text.clone(),
                translated.map_or_else(String::new, |a| a.text.clone()),
            )
        })
        .collect();
    Report {
        changed_original: [caption.changed(0, false), caption.changed(0, true)].concat(),
        changed_translation: caption.changed(1, false),
        changed_translation_rewritten: caption.changed(1, true),
        finals,
        unsettled_original: Latency::of(caption.unsettled(0)),
        unsettled_translation: Latency::of(caption.unsettled(1)),
        first_original: first(false),
        first_text: first(true),
        transcript: after_speech(false),
        translation: after_speech(true),
        partial_lag: Latency::of(partial_lag),
        longest_wait,
        recall,
    }
}

#[derive(Default)]
struct Arrivals {
    list: Mutex<Vec<Arrival>>,
    arrived: Condvar,
}

impl Arrivals {
    /// Waits until something arrived and then nothing for `SETTLED`, or until `limit`.
    fn settle(&self, limit: Instant) {
        let mut list = self.list.lock().unwrap();
        while Instant::now() < limit {
            let seen = list.len();
            let wait = if seen == 0 {
                limit.saturating_duration_since(Instant::now())
            } else {
                SETTLED
            };
            let (now, waited) = self
                .arrived
                .wait_timeout_while(list, wait, |l| l.len() == seen)
                .unwrap();
            list = now;
            if waited.timed_out() && seen > 0 {
                return;
            }
        }
    }
}

/// The bytes of `text`'s first `utf16` UTF-16 code units.
fn bytes(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    text.char_indices()
        .find(|(_, c)| {
            units += c.len_utf16();
            units > utf16
        })
        .map_or(text.len(), |(at, _)| at)
}

impl EventSink for Arrivals {
    fn accept(&self, event: &SessionEvent) -> Result<()> {
        let (segment, translated, text, fixed) = match &event.body {
            EventBody::Transcript(t) => (&t.segment, false, &t.text, 0),
            EventBody::Translation(t) => (&t.segment, true, &t.text, bytes(&t.text, t.settled)),
            _ => return Ok(()),
        };
        self.list.lock().unwrap().push(Arrival {
            at: Instant::now(),
            segment: segment.clone(),
            translated,
            text: text.clone(),
            fixed,
        });
        self.arrived.notify_all();
        Ok(())
    }
}

/// Silence a device keeps delivering after the talk, so its last pause is heard.
const AFTER_TALK: Duration = Duration::from_secs(3);

struct Player {
    descriptor: Descriptor,
    samples: Arc<[f32]>,
    pace: Pace,
}

struct Playing(Arc<AtomicBool>);

impl Capture for Playing {}

/// Audio already written whole; the ring lives while the session reads it.
struct Written {
    _ring: realtime::AudioWriter,
}

impl Capture for Written {}

impl Drop for Playing {
    fn drop(&mut self) {
        self.0.store(true, SeqCst);
    }
}

impl AudioSource for Player {
    fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }
    fn origin(&self) -> Origin {
        Origin::System
    }
    fn open(&self) -> Result<(AudioReader, Box<dyn Capture>)> {
        if self.pace == Pace::Fast {
            let silence = vec![0.0; speech_samples(AFTER_TALK)];
            let seconds = (self.samples.len() + silence.len()).div_ceil(SPEECH_RATE);
            let (mut writer, reader) = realtime::channel(AudioFormat::SPEECH, seconds);
            writer.write(&self.samples);
            writer.write(&silence);
            return Ok((reader, Box::new(Written { _ring: writer })));
        }
        let (mut writer, reader) = realtime::channel(AudioFormat::SPEECH, 2);
        let stopped = Arc::new(AtomicBool::new(false));
        let (samples, stop) = (self.samples.clone(), stopped.clone());
        std::thread::spawn(move || {
            let began = Instant::now();
            let every = AudioFormat::SPEECH.sample_rate as usize / 50;
            // A device keeps delivering silence after the talk, so the last pause is heard.
            let silence = vec![0.0; every];
            let parts = samples.chunks(every).chain(std::iter::repeat(&silence[..]));
            for (i, part) in parts.enumerate() {
                if stop.load(SeqCst) {
                    return;
                }
                writer.write(part);
                let due = began + Duration::from_millis(20 * (i as u64 + 1));
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
            }
        });
        Ok((reader, Box::new(Playing(stopped))))
    }
}
