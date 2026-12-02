use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    time::Duration,
};

use openlang_core::{
    Error, Result,
    domain::*,
    ports::*,
    realtime::{self, AudioReader},
    registry::Registry,
    session::{Choice, Plan, Session},
    voice::FRAME,
};

fn descriptor(id: &'static str) -> Descriptor {
    Descriptor {
        id,
        name: id,
        summary: "",
        fields: vec![],
    }
}

struct Base {
    d: Descriptor,
    location: Location,
}

macro_rules! provider {
    ($t:ty) => {
        impl Provider for $t {
            fn descriptor(&self) -> &Descriptor {
                &self.base.d
            }
            fn location(&self, _: &Options) -> Location {
                self.base.location
            }
            fn languages(&self) -> Languages {
                Languages {
                    tags: vec![],
                    can_detect: true,
                }
            }
        }
    };
}

/// Says a partial as audio arrives and the final text only when the session ends.
struct FakeStt {
    base: Base,
    fail: bool,
}
provider!(FakeStt);
impl SpeechToText for FakeStt {
    fn open(&self, _: &Job, out: SttOutput) -> Result<Box<dyn SttSession>> {
        if self.fail {
            return Err(Error::Provider("down".into()));
        }
        Ok(Box::new(FakeSttSession { out }))
    }
}
struct FakeSttSession {
    out: SttOutput,
}
impl FakeSttSession {
    fn say(&self, text: &str, is_final: bool) {
        (self.out)(Ok(SttUpdate {
            text: text.into(),
            language: None,
            start: Duration::ZERO,
            end: Duration::from_secs(1),
            is_final,
        }));
    }
}
impl SttSession for FakeSttSession {
    fn push(&mut self, _: &AudioChunk) -> Result<()> {
        self.say("hello", false);
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        self.say("hello world", true);
        Ok(())
    }
}

struct FakeTranslator {
    base: Base,
    fail: bool,
}
provider!(FakeTranslator);
impl Translator for FakeTranslator {
    fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
        Ok(Box::new(FakeTranslatorSession(self.base.d.id, self.fail)))
    }
}
struct FakeTranslatorSession(&'static str, bool);
impl TranslatorSession for FakeTranslatorSession {
    fn translate(&mut self, text: &str, _: &str) -> Result<String> {
        if self.1 {
            return Err(Error::Provider("down".into()));
        }
        Ok(format!("{}:{text}", self.0))
    }
}

struct FakeSource {
    d: Descriptor,
    origin: Origin,
}
struct Running;
impl Capture for Running {}
impl AudioSource for FakeSource {
    fn descriptor(&self) -> &Descriptor {
        &self.d
    }
    fn origin(&self) -> Origin {
        self.origin
    }
    fn open(&self) -> Result<(AudioReader, Box<dyn Capture>)> {
        let (mut w, r) = realtime::channel(AudioFormat::SPEECH, 1);
        w.write(&[0.5; 1600]);
        Ok((r, Box::new(Running)))
    }
}

struct Passthrough;
impl AudioTransform for Passthrough {
    fn process(&mut self, c: &AudioChunk) -> Result<Option<AudioChunk>> {
        Ok(Some(c.clone()))
    }
    fn flush(&mut self) -> Result<Option<AudioChunk>> {
        Ok(None)
    }
}
impl TransformFactory for Passthrough {
    fn create(&self, _: AudioFormat) -> Box<dyn AudioTransform> {
        Box::new(Passthrough)
    }
}

/// Keeps every event in memory, as the history of the app does on disk.
#[derive(Default)]
struct Recorder(Mutex<Vec<SessionEvent>>);
impl EventSink for Recorder {
    fn accept(&self, e: &SessionEvent) -> Result<()> {
        self.0.lock().unwrap().push(e.clone());
        Ok(())
    }
}
impl Recorder {
    fn events(&self) -> Vec<EventBody> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.body.clone())
            .collect()
    }
    fn transcripts(&self) -> Vec<Transcript> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                EventBody::Transcript(t) => Some(t),
                _ => None,
            })
            .collect()
    }
    fn finals(&self) -> Vec<Translation> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                EventBody::Translation(t) if t.segment.is_final => Some(t),
                _ => None,
            })
            .collect()
    }
}

/// Tells each transcript.
struct Said(mpsc::Sender<()>);
impl EventSink for Said {
    fn accept(&self, e: &SessionEvent) -> Result<()> {
        if matches!(e.body, EventBody::Transcript(_)) {
            let _ = self.0.send(());
        }
        Ok(())
    }
}

struct Broken;
impl EventSink for Broken {
    fn accept(&self, _: &SessionEvent) -> Result<()> {
        Err(Error::Provider("disk full".into()))
    }
}

fn registry() -> Registry {
    let base = |id, location| Base {
        d: descriptor(id),
        location,
    };
    let mut r = Registry::default();
    r.sources.push(Arc::new(FakeSource {
        d: descriptor("system"),
        origin: Origin::System,
    }));
    r.sources.push(Arc::new(FakeSource {
        d: descriptor("mic"),
        origin: Origin::Microphone,
    }));
    for (id, fail) in [("stt", false), ("bad", true)] {
        r.stt.push(Arc::new(FakeStt {
            base: base(id, Location::OnDevice),
            fail,
        }));
    }
    for (id, location, fail) in [
        ("good", Location::OnDevice, false),
        ("bad", Location::OnDevice, true),
        ("cloud", Location::Network, false),
    ] {
        r.translators.push(Arc::new(FakeTranslator {
            base: base(id, location),
            fail,
        }));
    }
    r.resampler = Some(Arc::new(Passthrough));
    r
}

fn plan(stt: &[&str], translators: &[&str]) -> Plan {
    let choice = |x: &&str| Choice {
        id: x.to_string(),
        options: Options::default(),
    };
    Plan {
        sources: vec!["system".into()],
        stt: stt.iter().map(choice).collect(),
        translators: translators.iter().map(choice).collect(),
        source_language: Some("en-US".into()),
        language_hint: None,
        target_language: "id".into(),
        allow_network: false,
        speakers: Speakers::Off,
    }
}

/// Tells each open of the source it wraps.
struct Watched {
    source: Arc<dyn AudioSource>,
    opened: mpsc::Sender<()>,
}
impl AudioSource for Watched {
    fn descriptor(&self) -> &Descriptor {
        self.source.descriptor()
    }
    fn origin(&self) -> Origin {
        self.source.origin()
    }
    fn open(&self) -> Result<(AudioReader, Box<dyn Capture>)> {
        let opened = self.source.open();
        let _ = self.opened.send(());
        opened
    }
}

/// Runs a session and stops it once each of its sources opened: a stop then hears all the
/// audio they gave.
fn run_on(mut registry: Registry, p: &Plan, sinks: Vec<Arc<dyn EventSink>>) {
    let (tx, opened) = mpsc::channel();
    for source in &mut registry.sources {
        *source = Arc::new(Watched {
            source: source.clone(),
            opened: tx.clone(),
        });
    }
    let s = Session::start(&registry, p, sinks).unwrap();
    for _ in &p.sources {
        opened.recv_timeout(HANG).expect("the source opened");
    }
    s.stop();
}

fn run(p: Plan, sinks: Vec<Arc<dyn EventSink>>) {
    run_on(registry(), &p, sinks);
}

/// Waits that end only if something hangs.
const HANG: Duration = Duration::from_secs(10);

#[test]
fn final_words_are_delivered_before_the_session_ends() {
    let rec = Arc::new(Recorder::default());
    run(plan(&["stt"], &["good"]), vec![rec.clone()]);
    assert_eq!(rec.finals()[0].text, "good:hello world");
    assert!(matches!(rec.events().first(), Some(EventBody::Started(_))));
    assert!(matches!(rec.events().last(), Some(EventBody::Ended { .. })));
}

#[test]
fn partial_and_final_share_a_segment() {
    let rec = Arc::new(Recorder::default());
    let (tx, said) = mpsc::channel();
    let sinks: Vec<Arc<dyn EventSink>> = vec![rec.clone(), Arc::new(Said(tx))];
    let s = Session::start(&registry(), &plan(&["stt"], &["good"]), sinks).unwrap();
    // A final replaces its partial still waiting in the queue, so the partial must arrive first.
    said.recv_timeout(HANG).expect("a transcript");
    s.stop();
    // The voice stage sends audio in frames, and this recognizer says a partial for each.
    let t = rec.transcripts();
    assert!(t.len() >= 2, "{t:?}");
    assert!(t.windows(2).all(|w| w[0].segment.id == w[1].segment.id));
    assert!(
        t.windows(2)
            .all(|w| w[0].segment.revision < w[1].segment.revision)
    );
    assert!(t.iter().rev().skip(1).all(|t| !t.segment.is_final));
    assert!(t.last().unwrap().segment.is_final);
}

#[test]
fn falls_back_to_the_next_provider() {
    let rec = Arc::new(Recorder::default());
    run(plan(&["bad", "stt"], &["bad", "good"]), vec![rec.clone()]);
    assert_eq!(rec.finals()[0].text, "good:hello world");
    assert!(
        rec.events()
            .iter()
            .any(|e| matches!(e, EventBody::Failed { .. }))
    );
}

#[test]
fn network_provider_needs_consent() {
    let mut p = plan(&["stt"], &["good", "cloud"]);
    assert!(Session::start(&registry(), &p, vec![]).is_err());
    p.allow_network = true;
    Session::start(&registry(), &p, vec![]).unwrap().stop();
}

#[test]
fn same_language_is_not_translated() {
    let rec = Arc::new(Recorder::default());
    let mut p = plan(&["stt"], &["good"]);
    p.target_language = "en".into();
    run(p, vec![rec.clone()]);
    assert_eq!(rec.finals()[0].text, "hello world");
}

#[test]
fn a_broken_history_sink_does_not_stop_captions() {
    let rec = Arc::new(Recorder::default());
    run(
        plan(&["stt"], &["good"]),
        vec![Arc::new(Broken), rec.clone()],
    );
    assert_eq!(rec.finals().len(), 1);
    let failed = rec
        .events()
        .into_iter()
        .filter(|e| matches!(e, EventBody::Failed { node, .. } if node == "sink"))
        .count();
    assert_eq!(failed, 1, "a broken sink is reported once");
}

#[test]
fn two_sources_share_one_session_and_keep_their_origin() {
    let rec = Arc::new(Recorder::default());
    let mut p = plan(&["stt"], &["good"]);
    p.sources.push("mic".into());
    run(p, vec![rec.clone()]);
    let mut origins: Vec<_> = rec.finals().iter().map(|t| t.segment.origin).collect();
    origins.sort_by_key(|o| *o as u8);
    assert_eq!(origins, [Origin::System, Origin::Microphone]);
}

/// A microphone that cannot be opened.
struct Refused(Descriptor);
impl AudioSource for Refused {
    fn descriptor(&self) -> &Descriptor {
        &self.0
    }
    fn origin(&self) -> Origin {
        Origin::Microphone
    }
    fn open(&self) -> Result<(AudioReader, Box<dyn Capture>)> {
        Err(Error::Config("no room".into()))
    }
}

#[test]
fn a_source_that_fails_to_open_stops_the_sources_already_started() {
    let rec = Arc::new(Recorder::default());
    let mut p = plan(&["stt"], &["good"]);
    p.sources.push("mic".into());
    let mut registry = registry();
    registry.sources[1] = Arc::new(Refused(descriptor("mic")));
    let started = Session::start(&registry, &p, vec![rec.clone()]);
    assert!(started.is_err());
    assert!(matches!(rec.events().last(), Some(EventBody::Ended { .. })));
    let origins: Vec<_> = rec.finals().iter().map(|t| t.segment.origin).collect();
    assert_eq!(origins, [Origin::System], "the started lane is drained");
}

#[test]
fn events_survive_serialization() {
    let rec = Arc::new(Recorder::default());
    run(plan(&["stt"], &["good"]), vec![rec.clone()]);
    for e in rec.0.lock().unwrap().iter() {
        let json = serde_json::to_string(e).unwrap();
        assert!(json.contains(&format!("\"schema\":{EVENT_SCHEMA}")));
        assert_eq!(&serde_json::from_str::<SessionEvent>(&json).unwrap(), e);
    }
}

#[test]
fn a_failed_final_translation_closes_with_the_original_text() {
    let rec = Arc::new(Recorder::default());
    run(plan(&["stt"], &["bad"]), vec![rec.clone()]);
    assert_eq!(rec.finals()[0].text, "hello world");
    let failures = rec
        .events()
        .iter()
        .filter(|e| matches!(e, EventBody::Failed { .. }))
        .count();
    assert_eq!(failures, 1, "the failed partial is not reported");
}

/// Says every frame is 80 % speech.
struct FakeVoice {
    base: Base,
}
provider!(FakeVoice);
impl VoiceDetector for FakeVoice {
    fn open(&self) -> Result<Box<dyn VoiceSession>> {
        Ok(Box::new(FakeVoiceSession))
    }
}
struct FakeVoiceSession;
impl VoiceSession for FakeVoiceSession {
    fn hear(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        Ok(vec![0.8; samples.len() / FRAME])
    }
    fn flush(&mut self) -> Result<Vec<f32>> {
        Ok(vec![])
    }
}

const RATE: usize = openlang_core::domain::SPEECH_RATE;
/// Two voices as two tones, each a whole number of cycles in a frame and in a separator block.
const ONE_HZ: f32 = 500.0;
const TWO_HZ: f32 = 1250.0;

fn wave(i: usize, hz: f32, f: fn(f32) -> f32) -> f32 {
    f(i as f32 * hz * std::f32::consts::TAU / RATE as f32)
}

/// How strong the tone at `hz` is in `samples`, whatever its phase: half its amplitude.
fn tone_in(samples: &[f32], hz: f32) -> f32 {
    let along = |f| -> f32 {
        samples
            .iter()
            .enumerate()
            .map(|(i, s)| s * wave(i, hz, f))
            .sum()
    };
    let (sine, cosine) = (along(f32::sin), along(f32::cos));
    (sine * sine + cosine * cosine).sqrt() / samples.len().max(1) as f32
}

fn talks(samples: &[f32], hz: f32) -> bool {
    tone_in(samples, hz) > 0.02
}

/// Voice one and voice two talking in the given stretches of seconds.
fn conversation(one: &[(f32, f32)], two: &[(f32, f32)], length: f32) -> Vec<f32> {
    let within =
        |at: f32, stretches: &[(f32, f32)]| stretches.iter().any(|&(f, t)| f <= at && at < t);
    (0..(length * RATE as f32) as usize)
        .map(|i| {
            let at = i as f32 / RATE as f32;
            let one = if within(at, one) {
                wave(i, ONE_HZ, f32::sin)
            } else {
                0.0
            };
            let two = if within(at, two) {
                wave(i, TWO_HZ, f32::sin)
            } else {
                0.0
            };
            (one + two) * 0.1
        })
        .collect()
}

/// Gives its whole recording at once.
/// Plays its audio once the speaker models opened: audio heard while they still open is never
/// looked at, by design, and a test about who talks needs every look.
struct Tape {
    d: Descriptor,
    audio: Vec<f32>,
    models: Mutex<mpsc::Receiver<()>>,
}
impl AudioSource for Tape {
    fn descriptor(&self) -> &Descriptor {
        &self.d
    }
    fn origin(&self) -> Origin {
        Origin::System
    }
    fn open(&self) -> Result<(AudioReader, Box<dyn Capture>)> {
        let (mut w, r) = realtime::channel(AudioFormat::SPEECH, 10);
        let audio = self.audio.clone();
        let models = std::mem::replace(&mut *self.models.lock().unwrap(), mpsc::channel().1);
        // The session opens its sources before its nodes start, so the models open after this.
        std::thread::spawn(move || {
            if models.recv_timeout(HANG).is_ok() {
                w.write(&audio);
            }
        });
        Ok((r, Box::new(Running)))
    }
}

/// Says which tones it heard, as a partial for every chunk and a final when the session ends.
struct ToneStt {
    base: Base,
    opened: Arc<AtomicUsize>,
}
provider!(ToneStt);
impl SpeechToText for ToneStt {
    fn open(&self, _: &Job, out: SttOutput) -> Result<Box<dyn SttSession>> {
        self.opened.fetch_add(1, SeqCst);
        Ok(Box::new(ToneSttSession {
            out,
            one: false,
            two: false,
            heard: 0,
        }))
    }
}
struct ToneSttSession {
    out: SttOutput,
    one: bool,
    two: bool,
    heard: usize,
}
impl ToneSttSession {
    fn say(&self, is_final: bool) {
        let words: Vec<&str> = [(self.one, "one"), (self.two, "two")]
            .into_iter()
            .filter_map(|(said, word)| said.then_some(word))
            .collect();
        (self.out)(Ok(SttUpdate {
            text: words.join(" "),
            language: None,
            start: Duration::ZERO,
            end: speech_duration(self.heard),
            is_final,
        }));
    }
}
impl SttSession for ToneSttSession {
    fn push(&mut self, chunk: &AudioChunk) -> Result<()> {
        self.heard += chunk.samples.len();
        self.one |= talks(&chunk.samples, ONE_HZ);
        self.two |= talks(&chunk.samples, TWO_HZ);
        self.say(false);
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        self.say(true);
        Ok(())
    }
}

/// Says for each frame which tones talk. Its first call, as a model's first run, waits until
/// `words` tells that words reached the screen, when there is `words`.
struct ToneOverlap {
    base: Base,
    words: Mutex<Option<mpsc::Receiver<()>>>,
}
provider!(ToneOverlap);
impl OverlapDetector for ToneOverlap {
    fn open(&self) -> Result<Box<dyn OverlapSession>> {
        Ok(Box::new(ToneOverlapSession(
            self.words.lock().unwrap().take(),
        )))
    }
}
struct ToneOverlapSession(Option<mpsc::Receiver<()>>);
impl OverlapSession for ToneOverlapSession {
    fn frame_seconds(&self) -> f32 {
        FRAME as f32 / RATE as f32
    }
    fn activity(&mut self, samples: &[f32]) -> Result<Vec<[f32; OVERLAP_SPEAKERS]>> {
        if let Some(words) = self.0.take() {
            words
                .recv_timeout(HANG)
                .map_err(|_| Error::Provider("no words while the first look ran".into()))?;
        }
        let chance = |frame: &[f32], hz| if talks(frame, hz) { 0.9 } else { 0.1 };
        Ok(samples
            .chunks(FRAME)
            .map(|f| [chance(f, ONE_HZ), chance(f, TWO_HZ), 0.0])
            .collect())
    }
}

/// A voice's vector is how strong each tone is.
struct ToneEmbedder {
    base: Base,
    opened: mpsc::Sender<()>,
}
provider!(ToneEmbedder);
impl SpeakerEmbedder for ToneEmbedder {
    fn open(&self) -> Result<Box<dyn SpeakerSession>> {
        let _ = self.opened.send(());
        Ok(Box::new(ToneEmbedderSession))
    }
}
struct ToneEmbedderSession;
impl SpeakerSession for ToneEmbedderSession {
    fn embed(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        Ok(vec![tone_in(samples, ONE_HZ), tone_in(samples, TWO_HZ)])
    }
}

/// Lifts its target's tone out of each call, `SEPARATOR_DELAY` late.
struct ToneSeparator {
    base: Base,
}
/// Not a whole number of either tone's cycles, so a lane put out of line by it would show.
const SEPARATOR_DELAY: usize = 1000;
provider!(ToneSeparator);
impl VoiceSeparator for ToneSeparator {
    fn open(&self, enrollment: &[f32]) -> Result<Box<dyn SeparatorSession>> {
        let hz = if tone_in(enrollment, ONE_HZ) > tone_in(enrollment, TWO_HZ) {
            ONE_HZ
        } else {
            TWO_HZ
        };
        Ok(Box::new(ToneSeparatorSession {
            hz,
            late: VecDeque::from(vec![0.0; SEPARATOR_DELAY]),
        }))
    }
}
struct ToneSeparatorSession {
    hz: f32,
    late: VecDeque<f32>,
}
impl SeparatorSession for ToneSeparatorSession {
    fn extract(&mut self, samples: &[f32], voice: &mut Vec<f32>) -> Result<()> {
        let hz = self.hz;
        let fit = |f: fn(f32) -> f32| {
            let shared: f32 = samples
                .iter()
                .enumerate()
                .map(|(i, s)| s * wave(i, hz, f))
                .sum();
            let power: f32 = (0..samples.len()).map(|i| wave(i, hz, f).powi(2)).sum();
            shared / power.max(f32::EPSILON)
        };
        let (sine, cosine) = (fit(f32::sin), fit(f32::cos));
        self.late.extend(
            (0..samples.len())
                .map(|i| sine * wave(i, hz, f32::sin) + cosine * wave(i, hz, f32::cos)),
        );
        voice.extend(self.late.drain(..samples.len()));
        Ok(())
    }

    fn delay(&self) -> usize {
        SEPARATOR_DELAY
    }

    fn fork(&self) -> Result<Box<dyn SeparatorSession>> {
        Ok(Box::new(ToneSeparatorSession {
            hz: self.hz,
            late: VecDeque::from(vec![0.0; SEPARATOR_DELAY]),
        }))
    }
}

/// `words`: the overlap detector's first look waits until words reached the screen.
/// A registry that plays `audio` and tells voices apart, and how long `audio` lasts.
fn speakers_registry(audio: Vec<f32>, words: Option<mpsc::Receiver<()>>) -> (Registry, Duration) {
    let length = speech_duration(audio.len());
    let base = |id| Base {
        d: descriptor(id),
        location: Location::OnDevice,
    };
    let mut r = registry();
    let (opened, models) = mpsc::channel();
    r.sources.push(Arc::new(Tape {
        d: descriptor("recording"),
        audio,
        models: Mutex::new(models),
    }));
    r.stt.push(Arc::new(ToneStt {
        base: base("tones"),
        opened: Arc::default(),
    }));
    r.voice = Some(Arc::new(FakeVoice {
        base: base("voice"),
    }));
    r.overlap = Some(Arc::new(ToneOverlap {
        base: base("overlap"),
        words: Mutex::new(words),
    }));
    r.embedder = Some(Arc::new(ToneEmbedder {
        base: base("embedder"),
        opened,
    }));
    r.separator = Some(Arc::new(ToneSeparator {
        base: base("separator"),
    }));
    (r, length)
}

fn speakers_plan() -> Plan {
    let mut p = plan(&["tones"], &["good"]);
    p.sources = vec!["recording".into()];
    p.speakers = Speakers::Separate;
    p
}

/// Runs a session on `registry` until every lane said its last words. Returns what it said.
fn listen(
    (registry, length): (Registry, Duration),
    sinks: Vec<Arc<dyn EventSink>>,
) -> Arc<Recorder> {
    let rec = Arc::new(Recorder::default());
    let (tx, heard) = mpsc::channel();
    let sinks = [
        vec![rec.clone() as Arc<dyn EventSink>, Arc::new(HeardTo(tx))],
        sinks,
    ]
    .concat();
    let s = Session::start(&registry, &speakers_plan(), sinks).unwrap();
    // Every chunk is told as a partial, so the first lane has heard it all once one ends there.
    let frame = speech_duration(FRAME);
    while heard.recv_timeout(HANG).expect("the tape was heard") + frame < length {}
    s.stop();
    rec
}

/// Tells where each transcript ends.
struct HeardTo(mpsc::Sender<Duration>);
impl EventSink for HeardTo {
    fn accept(&self, e: &SessionEvent) -> Result<()> {
        if let EventBody::Transcript(t) = &e.body {
            let _ = self.0.send(t.segment.end);
        }
        Ok(())
    }
}

fn spoken(rec: &Recorder) -> Vec<Transcript> {
    rec.transcripts()
        .into_iter()
        .filter(|t| t.segment.is_final)
        .collect()
}

fn failed(rec: &Recorder) -> Vec<String> {
    rec.events()
        .into_iter()
        .filter_map(|e| match e {
            EventBody::Failed { node, .. } => Some(node),
            _ => None,
        })
        .collect()
}

fn person(number: u8) -> Option<openlang_core::domain::Speaker> {
    Some(openlang_core::domain::Speaker::Person { number })
}

/// Voice two alone from 1.5 s, voice one joins it from 3 s to 4 s.
fn two_at_once() -> Vec<f32> {
    conversation(&[(0.0, 1.5), (3.0, 4.0)], &[(1.5, 4.0)], 4.5)
}

#[test]
fn one_voice_has_no_second_lane_and_never_waits_for_the_models() {
    let (tx, words) = mpsc::channel();
    let registry = speakers_registry(conversation(&[(0.0, 3.0)], &[], 3.0), Some(words));
    // The overlap detector's first look fails unless words come while it runs.
    let rec = listen(registry, vec![Arc::new(Said(tx))]);
    assert!(failed(&rec).is_empty(), "{:?}", failed(&rec));
    let spoken = spoken(&rec);
    let [only] = &spoken[..] else {
        panic!("{spoken:?}")
    };
    assert_eq!(only.text, "one");
    assert_eq!(only.segment.speaker, person(1));
}

#[test]
fn a_second_voice_at_once_gets_its_own_lane_from_where_it_began() {
    let rec = listen(speakers_registry(two_at_once(), None), vec![]);
    assert!(failed(&rec).is_empty(), "{:?}", failed(&rec));
    let spoken = spoken(&rec);
    let [a, b] = &spoken[..] else {
        panic!("{spoken:?}")
    };
    let (a, b) = if a.segment.start < b.segment.start {
        (a, b)
    } else {
        (b, a)
    };
    assert!(a.text.contains("two"), "{spoken:?}");
    assert_eq!(a.segment.speaker, person(2));
    assert_eq!(b.text, "one");
    assert_eq!(b.segment.speaker, person(1));
    let start = b.segment.start.as_secs_f32();
    assert!((2.95..=3.05).contains(&start), "lane B began at {start}");
}

#[test]
fn the_second_lane_opens_a_recognizer_only_once_two_voices_talk() {
    let alone = conversation(&[(0.0, 3.0)], &[], 3.0);
    for (audio, opened) in [(alone, 1), (two_at_once(), 2)] {
        let (mut registry, length) = speakers_registry(audio, None);
        let opens = Arc::new(AtomicUsize::new(0));
        registry.stt = vec![Arc::new(ToneStt {
            base: Base {
                d: descriptor("tones"),
                location: Location::OnDevice,
            },
            opened: opens.clone(),
        })];
        listen((registry, length), vec![]);
        assert_eq!(opens.load(SeqCst), opened);
    }
}

/// Which sources the session says it tells apart, for `speakers`.
fn told_apart(speakers: Speakers) -> Vec<Origin> {
    let rec = Arc::new(Recorder::default());
    let mut p = speakers_plan();
    p.speakers = speakers;
    let (registry, _) = speakers_registry(two_at_once(), None);
    let s = Session::start(&registry, &p, vec![rec.clone()]).unwrap();
    s.stop();
    match rec.events().into_iter().next() {
        Some(EventBody::Started(info)) => info.told_apart,
        other => panic!("first event {other:?}"),
    }
}

#[test]
fn the_session_says_which_sources_get_a_speaker() {
    assert_eq!(told_apart(Speakers::Labels), [Origin::System]);
    assert!(told_apart(Speakers::Off).is_empty());
}
