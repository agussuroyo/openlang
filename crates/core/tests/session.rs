use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    time::{Duration, Instant},
};

use openlang_core::{
    Error, Result,
    domain::*,
    graph::{Emitter, Graph, GraphBuilder, Node},
    nodes::{EnhanceNode, Lane, SttNode, TranslateNode, VoiceNode},
    ports::*,
    realtime::{self, AudioReader},
    registry::Registry,
    session::{Choice, Extension, Plan, Session, Taps},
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

#[derive(Clone, Copy)]
enum Speech {
    /// Emits partials as audio arrives and the final text only when the session ends.
    Normal,
    /// The first chunk ends one utterance with an empty final, then a silent one, then starts
    /// another.
    EmptyFinals,
    /// Pushes 1, 2 and 4 fail.
    FlakyPush,
}

struct FakeStt {
    base: Base,
    fail: bool,
    speech: Speech,
}
provider!(FakeStt);
impl SpeechToText for FakeStt {
    fn open(&self, _: &Job, out: SttOutput) -> Result<Box<dyn SttSession>> {
        if self.fail {
            return Err(Error::Provider("down".into()));
        }
        Ok(Box::new(FakeSttSession {
            out,
            speech: self.speech,
            pushes: 0,
        }))
    }
}
struct FakeSttSession {
    out: SttOutput,
    speech: Speech,
    pushes: u32,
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
        self.pushes += 1;
        match self.speech {
            Speech::Normal => self.say("hello", false),
            Speech::EmptyFinals if self.pushes == 1 => {
                self.say("hello", false);
                self.say(" ", true);
                self.say("", true);
                self.say("again", false);
            }
            Speech::EmptyFinals => {}
            Speech::FlakyPush if matches!(self.pushes, 1 | 2 | 4) => {
                return Err(Error::Provider("bad chunk".into()));
            }
            Speech::FlakyPush => {}
        }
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
    for (id, fail, speech) in [
        ("stt", false, Speech::Normal),
        ("bad", true, Speech::Normal),
    ] {
        r.stt.push(Arc::new(FakeStt {
            base: base(id, Location::OnDevice),
            fail,
            speech,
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
        partial_interval: Duration::from_millis(10),
        speakers: Speakers::Off,
    }
}

/// Counts the opens of the source it wraps.
struct Watched {
    source: Arc<dyn AudioSource>,
    opened: Arc<AtomicUsize>,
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
        self.opened.fetch_add(1, SeqCst);
        opened
    }
}

/// Runs a session and stops it once each of its sources opened: a stop then hears all the
/// audio they gave.
fn run(p: Plan, sinks: Vec<Arc<dyn EventSink>>, ext: &[Arc<dyn Extension>]) {
    let mut registry = registry();
    let opened = Arc::new(AtomicUsize::new(0));
    for source in &mut registry.sources {
        *source = Arc::new(Watched {
            source: source.clone(),
            opened: opened.clone(),
        });
    }
    let s = Session::start(&registry, &p, sinks, ext).unwrap();
    let waited = Instant::now();
    while opened.load(SeqCst) < p.sources.len() && waited.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(1));
    }
    s.stop();
}

#[test]
fn final_words_are_delivered_before_the_session_ends() {
    let rec = Arc::new(Recorder::default());
    run(plan(&["stt"], &["good"]), vec![rec.clone()], &[]);
    assert_eq!(rec.finals()[0].text, "good:hello world");
    assert!(matches!(rec.events().first(), Some(EventBody::Started(_))));
    assert!(matches!(rec.events().last(), Some(EventBody::Ended { .. })));
}

#[test]
fn partial_and_final_share_a_segment() {
    let rec = Arc::new(Recorder::default());
    let s = Session::start(
        &registry(),
        &plan(&["stt"], &["good"]),
        vec![rec.clone()],
        &[],
    )
    .unwrap();
    // A final replaces its partial still waiting in the queue, so the partial must arrive first.
    let waited = Instant::now();
    while rec.transcripts().is_empty() && waited.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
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
    run(
        plan(&["bad", "stt"], &["bad", "good"]),
        vec![rec.clone()],
        &[],
    );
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
    assert!(Session::start(&registry(), &p, vec![], &[]).is_err());
    p.allow_network = true;
    Session::start(&registry(), &p, vec![], &[]).unwrap().stop();
}

#[test]
fn same_language_is_not_translated() {
    let rec = Arc::new(Recorder::default());
    let mut p = plan(&["stt"], &["good"]);
    p.target_language = "en".into();
    run(p, vec![rec.clone()], &[]);
    assert_eq!(rec.finals()[0].text, "hello world");
}

#[test]
fn a_broken_history_sink_does_not_stop_captions() {
    let rec = Arc::new(Recorder::default());
    run(
        plan(&["stt"], &["good"]),
        vec![Arc::new(Broken), rec.clone()],
        &[],
    );
    assert_eq!(rec.finals().len(), 1);
}

#[test]
fn two_sources_share_one_session_and_keep_their_origin() {
    let rec = Arc::new(Recorder::default());
    let mut p = plan(&["stt"], &["good"]);
    p.sources.push("mic".into());
    run(p, vec![rec.clone()], &[]);
    let mut origins: Vec<_> = rec.finals().iter().map(|t| t.segment.origin).collect();
    origins.sort_by_key(|o| *o as u8);
    assert_eq!(origins, [Origin::System, Origin::Microphone]);
}

/// Cannot be attached to the lane of its origin.
struct RefusesOrigin(Origin);
impl Extension for RefusesOrigin {
    fn attach(&self, _: &mut GraphBuilder, taps: &Taps) -> Result<()> {
        if taps.origin == self.0 {
            return Err(Error::Config("no room".into()));
        }
        Ok(())
    }
}

#[test]
fn a_source_that_fails_to_build_stops_the_sources_already_started() {
    let rec = Arc::new(Recorder::default());
    let mut p = plan(&["stt"], &["good"]);
    p.sources.push("mic".into());
    let refuses: Arc<dyn Extension> = Arc::new(RefusesOrigin(Origin::Microphone));
    let started = Session::start(&registry(), &p, vec![rec.clone()], &[refuses]);
    assert!(started.is_err());
    assert!(matches!(rec.events().last(), Some(EventBody::Ended { .. })));
    let origins: Vec<_> = rec.finals().iter().map(|t| t.segment.origin).collect();
    assert_eq!(origins, [Origin::System], "the started lane is drained");
}

#[test]
fn events_survive_serialization() {
    let rec = Arc::new(Recorder::default());
    run(plan(&["stt"], &["good"]), vec![rec.clone()], &[]);
    for e in rec.0.lock().unwrap().iter() {
        let json = serde_json::to_string(e).unwrap();
        assert!(json.contains(&format!("\"schema\":{EVENT_SCHEMA}")));
        assert_eq!(&serde_json::from_str::<SessionEvent>(&json).unwrap(), e);
    }
}

/// Stands in for future speech synthesis: final translations become audio, slowly.
struct Voice {
    out: Option<Emitter>,
}
impl Node for Voice {
    fn name(&self) -> String {
        "voice".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Translation]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn start(&mut self, out: Emitter) -> Result<()> {
        self.out = Some(out);
        Ok(())
    }
    fn handle(&mut self, p: Packet) -> Result<()> {
        if let (Packet::Translation(t), Some(out)) = (p, &self.out)
            && t.segment.is_final
        {
            std::thread::sleep(Duration::from_millis(300));
            out.emit(Packet::Audio(Arc::new(AudioChunk {
                format: AudioFormat::SPEECH,
                samples: vec![0.1; 160],
                at: t.segment.start,
                segment: Some(t.segment.id),
                speech: None,
            })));
        }
        Ok(())
    }
}
struct Speaker(mpsc::Sender<(SegmentId, Instant)>);
impl Node for Speaker {
    fn name(&self) -> String {
        "speaker".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[]
    }
    fn handle(&mut self, p: Packet) -> Result<()> {
        if let Packet::Audio(a) = p {
            self.0.send((a.segment.unwrap(), Instant::now())).unwrap();
        }
        Ok(())
    }
}
struct SpokenOutput(Mutex<mpsc::Sender<(SegmentId, Instant)>>);
impl Extension for SpokenOutput {
    fn attach(&self, g: &mut GraphBuilder, taps: &Taps) -> Result<()> {
        let voice = g.add(Box::new(Voice { out: None }), &[taps.translation])?;
        g.add(Box::new(Speaker(self.0.lock().unwrap().clone())), &[voice])?;
        Ok(())
    }
}
struct CaptionTime(Mutex<Option<(SegmentId, Instant)>>);
impl EventSink for CaptionTime {
    fn accept(&self, e: &SessionEvent) -> Result<()> {
        if let EventBody::Translation(t) = &e.body
            && t.segment.is_final
        {
            *self.0.lock().unwrap() = Some((t.segment.id, Instant::now()));
        }
        Ok(())
    }
}

#[test]
fn spoken_output_can_be_attached_without_delaying_text() {
    let (tx, rx) = mpsc::channel();
    let captions = Arc::new(CaptionTime(Mutex::new(None)));
    run(
        plan(&["stt"], &["good"]),
        vec![captions.clone()],
        &[Arc::new(SpokenOutput(Mutex::new(tx)))],
    );
    let (spoken, spoken_at) = rx.try_recv().unwrap();
    let (shown, shown_at) = captions.0.lock().unwrap().unwrap();
    assert_eq!(spoken, shown);
    assert!(spoken_at.duration_since(shown_at) > Duration::from_millis(200));
}

#[test]
fn incompatible_nodes_are_rejected() {
    let (tx, _rx) = mpsc::channel();
    let mut g = GraphBuilder::default();
    let root = g.root(Box::new(Voice { out: None })).unwrap();
    let err = g.add(Box::new(Voice { out: None }), &[root]);
    assert!(matches!(err, Err(Error::Graph(_))));
    g.add(Box::new(Speaker(tx)), &[root]).unwrap();
}

struct Panics;
impl Node for Panics {
    fn name(&self) -> String {
        "panics".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[]
    }
    fn handle(&mut self, _: Packet) -> Result<()> {
        panic!("boom")
    }
}

#[test]
fn a_panicking_node_is_reported_and_contained() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let mut g = GraphBuilder::default();
    g.root(Box::new(Panics)).unwrap();
    let graph = g
        .start(Arc::new(move |n, _| log.lock().unwrap().push(n.to_owned())))
        .unwrap();
    for _ in 0..300 {
        graph.input().emit(Packet::Audio(Arc::new(AudioChunk {
            format: AudioFormat::SPEECH,
            samples: vec![],
            at: Duration::ZERO,
            segment: None,
            speech: None,
        })));
    }
    graph.finish();
    assert_eq!(*seen.lock().unwrap(), ["panics"]);
}

struct Stuck;
impl Node for Stuck {
    fn name(&self) -> String {
        "stuck".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[]
    }
    fn handle(&mut self, _: Packet) -> Result<()> {
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        std::thread::sleep(Duration::from_secs(600));
        Ok(())
    }
}

#[test]
fn a_stuck_provider_cannot_block_stop() {
    let mut g = GraphBuilder::default();
    g.root(Box::new(Stuck)).unwrap();
    let graph = g.start(Arc::new(|_, _| {})).unwrap();
    let t = Instant::now();
    assert_eq!(
        graph.finish_by(Instant::now() + Duration::from_millis(200)),
        ["stuck"]
    );
    assert!(t.elapsed() < Duration::from_secs(1));
}

/// Tells when it is finished.
struct TellsFinish(mpsc::Sender<()>);
impl Node for TellsFinish {
    fn name(&self) -> String {
        "tells finish".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn handle(&mut self, _: Packet) -> Result<()> {
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

struct RefusesToStart;
impl Node for RefusesToStart {
    fn name(&self) -> String {
        "refuses".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[]
    }
    fn start(&mut self, _: Emitter) -> Result<()> {
        Err(Error::Config("refused".into()))
    }
    fn handle(&mut self, _: Packet) -> Result<()> {
        Ok(())
    }
}

#[test]
fn nodes_started_before_one_that_fails_to_start_are_finished() {
    let (tx, finished) = mpsc::channel();
    let mut g = GraphBuilder::default();
    let root = g.root(Box::new(TellsFinish(tx))).unwrap();
    g.add(Box::new(RefusesToStart), &[root]).unwrap();
    assert!(g.start(Arc::new(|_, _| {})).is_err());
    finished.recv_timeout(Duration::from_secs(1)).unwrap();
}

/// Forwards every packet it receives to a channel, with the time it arrived.
struct Collect(mpsc::Sender<(Packet, Instant)>, &'static [PacketKind]);
impl Node for Collect {
    fn name(&self) -> String {
        "collect".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        self.1
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[]
    }
    fn handle(&mut self, p: Packet) -> Result<()> {
        let _ = self.0.send((p, Instant::now()));
        Ok(())
    }
}

fn job() -> Job {
    Job {
        source: Some("en-US".into()),
        target: "id".into(),
        options: Options::default(),
    }
}

/// Runs an `SttNode` alone on `chunks` audio chunks. Returns the reported nodes and transcripts.
fn recognize(speech: Speech, chunks: usize) -> (Vec<String>, Vec<Transcript>) {
    let stt: Arc<dyn SpeechToText> = Arc::new(FakeStt {
        base: Base {
            d: descriptor("fake"),
            location: Location::OnDevice,
        },
        fail: false,
        speech,
    });
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let (tx, rx) = mpsc::channel();
    let mut g = GraphBuilder::default();
    let node = SttNode::new(vec![(stt, job())], None, Origin::System, Lane::A);
    let root = g.root(Box::new(node)).unwrap();
    g.add(Box::new(Collect(tx, &[PacketKind::Transcript])), &[root])
        .unwrap();
    let graph = g
        .start(Arc::new(move |n, _| log.lock().unwrap().push(n.to_owned())))
        .unwrap();
    for _ in 0..chunks {
        graph.input().emit(Packet::Audio(Arc::new(AudioChunk {
            format: AudioFormat::SPEECH,
            samples: vec![0.1; 160],
            at: Duration::ZERO,
            segment: None,
            speech: None,
        })));
    }
    graph.finish();
    let transcripts = rx
        .try_iter()
        .filter_map(|(p, _)| match p {
            Packet::Transcript(t) => Some((*t).clone()),
            _ => None,
        })
        .collect();
    let seen = seen.lock().unwrap().clone();
    (seen, transcripts)
}

#[test]
fn an_empty_final_closes_the_shown_line_and_the_next_one_starts_fresh() {
    let (_, t) = recognize(Speech::EmptyFinals, 1);
    let texts: Vec<_> = t
        .iter()
        .map(|t| (t.text.as_str(), t.segment.is_final))
        .collect();
    assert_eq!(
        texts,
        [
            ("hello", false),
            ("hello", true),
            ("again", false),
            ("hello world", true)
        ]
    );
    assert_eq!(t[0].segment.id, t[1].segment.id);
    assert_ne!(t[1].segment.id, t[2].segment.id);
    assert_eq!(t[2].segment.id, t[3].segment.id);
}

#[test]
fn a_failed_push_is_reported_once_and_recognition_goes_on() {
    let (seen, t) = recognize(Speech::FlakyPush, 5);
    assert_eq!(seen, ["stt", "stt"]);
    assert_eq!(t.last().map(|t| t.text.as_str()), Some("hello world"));
}

fn transcript(text: &str, is_final: bool) -> Packet {
    transcript_of(SegmentId::new(), text, is_final)
}

fn transcript_of(id: SegmentId, text: &str, is_final: bool) -> Packet {
    Packet::Transcript(Arc::new(Transcript {
        segment: Segment {
            id,
            revision: 0,
            origin: Origin::System,
            speaker: None,
            start: Duration::ZERO,
            end: Duration::ZERO,
            is_final,
        },
        language: Some("en-US".into()),
        text: text.into(),
    }))
}

#[test]
fn a_final_does_not_hold_back_the_next_partial() {
    let good: Arc<dyn Translator> = registry().translator("good").unwrap().clone();
    let (tx, rx) = mpsc::channel();
    let mut g = GraphBuilder::default();
    let node = TranslateNode::new(
        vec![(good, job())],
        "id".into(),
        Duration::from_secs(5),
        Lane::A,
    );
    let root = g.root(Box::new(node)).unwrap();
    g.add(Box::new(Collect(tx, &[PacketKind::Translation])), &[root])
        .unwrap();
    let graph = g.start(Arc::new(|_, _| {})).unwrap();
    let t = Instant::now();
    graph.input().emit(transcript("one", true));
    graph.input().emit(transcript("two", false));
    let got: Vec<_> = (0..2)
        .map_while(|_| rx.recv_timeout(Duration::from_secs(1)).ok())
        .collect();
    assert_eq!(got.len(), 2);
    assert!(got[1].1.duration_since(t) < Duration::from_secs(1));
    graph.finish();
}

/// Holds unfinished speech, any text ending in "...", until the test lets it go.
struct HeldOnPartials {
    base: Base,
    gate: Arc<Gate>,
}
struct Gate {
    /// Told each time unfinished speech is held.
    held: Mutex<mpsc::Sender<()>>,
    /// Lets go of all held speech once its sender is dropped.
    released: Mutex<mpsc::Receiver<()>>,
}
provider!(HeldOnPartials);
impl Translator for HeldOnPartials {
    fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
        Ok(Box::new(HeldSession(self.gate.clone())))
    }
}
struct HeldSession(Arc<Gate>);
impl TranslatorSession for HeldSession {
    fn translate(&mut self, text: &str, _: &str) -> Result<String> {
        if text.ends_with("...") {
            let _ = self.0.held.lock().unwrap().send(());
            let _ = self.0.released.lock().unwrap().recv();
        }
        Ok(format!("slow:{text}"))
    }
}

/// A `TranslateNode` whose translator holds partials, what it emits, when a partial is held,
/// and the sender whose drop lets them go.
struct Holding {
    graph: Graph,
    out: mpsc::Receiver<(Packet, Instant)>,
    held: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
}

fn translate_holding_partials() -> Holding {
    let (held_tx, held) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let translator: Arc<dyn Translator> = Arc::new(HeldOnPartials {
        base: Base {
            d: descriptor("slow"),
            location: Location::OnDevice,
        },
        gate: Arc::new(Gate {
            held: Mutex::new(held_tx),
            released: Mutex::new(released),
        }),
    });
    let (graph, out) = translating(vec![(translator, job())], Duration::ZERO);
    Holding {
        graph,
        out,
        held,
        release,
    }
}

/// The text of the next translation `rx` gets.
fn next_translation(rx: &mpsc::Receiver<(Packet, Instant)>) -> String {
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok((Packet::Translation(t), _)) => t.text.clone(),
        other => panic!("{other:?}"),
    }
}

/// A `TranslateNode` over `chain`, and the translations it emits.
fn translating(
    chain: Vec<(Arc<dyn Translator>, Job)>,
    partial_interval: Duration,
) -> (Graph, mpsc::Receiver<(Packet, Instant)>) {
    let (tx, rx) = mpsc::channel();
    let mut g = GraphBuilder::default();
    let node = TranslateNode::new(chain, "id".into(), partial_interval, Lane::A);
    let root = g.root(Box::new(node)).unwrap();
    g.add(Box::new(Collect(tx, &[PacketKind::Translation])), &[root])
        .unwrap();
    (g.start(Arc::new(|_, _| {})).unwrap(), rx)
}

#[test]
fn a_final_is_not_held_back_by_a_slow_partial() {
    let h = translate_holding_partials();
    h.graph.input().emit(transcript("one...", false));
    h.held.recv_timeout(Duration::from_secs(5)).unwrap();
    h.graph.input().emit(transcript("two", true));
    // Comes while the partial is still held.
    assert_eq!(next_translation(&h.out), "slow:two");
    drop(h.release);
    h.graph.finish();
}

#[test]
fn a_late_partial_never_replaces_its_final() {
    let h = translate_holding_partials();
    let id = SegmentId::new();
    h.graph.input().emit(transcript_of(id, "one...", false));
    h.held.recv_timeout(Duration::from_secs(5)).unwrap();
    h.graph.input().emit(transcript_of(id, "one two", true));
    assert_eq!(next_translation(&h.out), "slow:one two");
    drop(h.release);
    // Partials are translated in order, so this one comes after the late one was dropped.
    h.graph.input().emit(transcript("three", false));
    assert_eq!(next_translation(&h.out), "slow:three");
    h.graph.finish();
}

/// Answers at once, and remembers every text it was asked.
struct Recording {
    base: Base,
    asked: Arc<Mutex<Vec<String>>>,
}
provider!(Recording);
impl Translator for Recording {
    fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
        Ok(Box::new(RecordingSession(self.asked.clone())))
    }
}
struct RecordingSession(Arc<Mutex<Vec<String>>>);
impl TranslatorSession for RecordingSession {
    fn translate(&mut self, text: &str, _: &str) -> Result<String> {
        self.0.lock().unwrap().push(text.to_owned());
        Ok(text.to_owned())
    }
}

#[test]
fn a_fast_translator_translates_a_final_whole_once_it_is_known_to_be_fast() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let fast: Arc<dyn Translator> = Arc::new(Recording {
        base: Base {
            d: descriptor("fast"),
            location: Location::OnDevice,
        },
        asked: asked.clone(),
    });
    let mut g = GraphBuilder::default();
    let node = TranslateNode::new(vec![(fast, job())], "id".into(), Duration::ZERO, Lane::A);
    g.root(Box::new(node)).unwrap();
    let graph = g.start(Arc::new(|_, _| {})).unwrap();
    let say = |partial: &str, end: &str| {
        let id = SegmentId::new();
        graph.input().emit(transcript_of(id, partial, false));
        std::thread::sleep(Duration::from_millis(50));
        asked.lock().unwrap().clear();
        graph.input().emit(transcript_of(id, end, true));
        std::thread::sleep(Duration::from_millis(50));
        asked.lock().unwrap().clone()
    };
    // Its speed is not known yet: the final reuses the clause its partial translated.
    assert_eq!(say("Hello, th", "Hello, there"), ["there"]);
    assert_eq!(say("Bye, no", "Bye, now"), ["Bye, now"]);
    graph.finish();
}

#[test]
fn a_failed_final_translation_closes_with_the_original_text() {
    let rec = Arc::new(Recorder::default());
    run(plan(&["stt"], &["bad"]), vec![rec.clone()], &[]);
    assert_eq!(rec.finals()[0].text, "hello world");
    let failures = rec
        .events()
        .iter()
        .filter(|e| matches!(e, EventBody::Failed { .. }))
        .count();
    assert_eq!(failures, 1, "the failed partial is not reported");
}

/// Its model is missing until `arrived`, as while a model downloads.
struct Downloading {
    base: Base,
    arrived: Arc<Mutex<bool>>,
}
provider!(Downloading);
impl Translator for Downloading {
    fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
        if !*self.arrived.lock().unwrap() {
            return Err(Error::ModelMissing("downloading".into()));
        }
        Ok(Box::new(FakeTranslatorSession("local", false)))
    }
}

#[test]
fn the_preferred_translator_answers_again_once_its_model_arrived() {
    let arrived = Arc::new(Mutex::new(false));
    let local: Arc<dyn Translator> = Arc::new(Downloading {
        base: Base {
            d: descriptor("local"),
            location: Location::OnDevice,
        },
        arrived: arrived.clone(),
    });
    let cloud = registry().translator("cloud").unwrap().clone();
    let (graph, rx) = translating(vec![(local, job()), (cloud, job())], Duration::ZERO);
    let said = |text: &str| said_finally(&graph, &rx, text);
    assert_eq!(said("one"), "cloud:one");
    *arrived.lock().unwrap() = true;
    assert_eq!(said("two"), "local:two");
    graph.finish();
}

/// Waits for the user to install something, and counts how often it is asked.
struct WaitsForUser {
    base: Base,
    opens: Arc<Mutex<usize>>,
}
provider!(WaitsForUser);
impl Translator for WaitsForUser {
    fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
        *self.opens.lock().unwrap() += 1;
        Err(Error::NeedsAction("install the language".into()))
    }
}

#[test]
fn a_translator_waiting_for_the_user_is_not_asked_every_sentence() {
    let opens = Arc::new(Mutex::new(0));
    let waiting: Arc<dyn Translator> = Arc::new(WaitsForUser {
        base: Base {
            d: descriptor("waiting"),
            location: Location::OnDevice,
        },
        opens: opens.clone(),
    });
    let cloud = registry().translator("cloud").unwrap().clone();
    let (graph, rx) = translating(vec![(waiting, job()), (cloud, job())], Duration::ZERO);
    assert_eq!(said_finally(&graph, &rx, "one"), "cloud:one");
    let asked = *opens.lock().unwrap();
    assert_eq!(said_finally(&graph, &rx, "two"), "cloud:two");
    assert_eq!(*opens.lock().unwrap(), asked);
    graph.finish();
}

/// Says `text` as a final and waits for its translation.
fn said_finally(graph: &Graph, rx: &mpsc::Receiver<(Packet, Instant)>, text: &str) -> String {
    graph.input().emit(transcript(text, true));
    match rx.recv_timeout(Duration::from_secs(1)).unwrap().0 {
        Packet::Translation(t) => t.text.clone(),
        other => panic!("{other:?}"),
    }
}

/// Answers like "cloud", and counts how often it is opened.
struct CountsOpens {
    base: Base,
    opens: Arc<Mutex<usize>>,
}
provider!(CountsOpens);
impl Translator for CountsOpens {
    fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
        *self.opens.lock().unwrap() += 1;
        Ok(Box::new(FakeTranslatorSession("cloud", false)))
    }
}

#[test]
fn a_fallback_stays_open_while_the_preferred_model_downloads() {
    let local: Arc<dyn Translator> = Arc::new(Downloading {
        base: Base {
            d: descriptor("local"),
            location: Location::OnDevice,
        },
        arrived: Arc::default(),
    });
    let opens = Arc::new(Mutex::new(0));
    let cloud: Arc<dyn Translator> = Arc::new(CountsOpens {
        base: Base {
            d: descriptor("cloud"),
            location: Location::OnDevice,
        },
        opens: opens.clone(),
    });
    let (graph, rx) = translating(vec![(local, job()), (cloud, job())], Duration::ZERO);
    for text in ["one", "two", "three"] {
        assert_eq!(said_finally(&graph, &rx, text), format!("cloud:{text}"));
    }
    assert_eq!(*opens.lock().unwrap(), 1);
    graph.finish();
}

#[test]
fn an_online_fallback_for_partials_slows_the_next_partials() {
    let local: Arc<dyn Translator> = Arc::new(Downloading {
        base: Base {
            d: descriptor("local"),
            location: Location::OnDevice,
        },
        arrived: Arc::default(),
    });
    let cloud = registry().translator("cloud").unwrap().clone();
    let chain = vec![(local, job()), (cloud, job())];
    let (graph, rx) = translating(chain, Duration::from_millis(10));
    let id = SegmentId::new();
    let said = |text: &str| {
        let sent = Instant::now();
        graph.input().emit(transcript_of(id, text, false));
        let (_, at) = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        at.duration_since(sent)
    };
    // The first partial finds the local model missing and is answered online.
    said("one");
    said("one two");
    assert!(said("one two three") >= Duration::from_secs(1));
    graph.finish();
}

/// Says every frame is 80 % speech, one frame late. Fails to open, or to hear once it heard
/// `fails_after` frames.
struct FakeVoice {
    base: Base,
    opens: bool,
    fails_after: usize,
}
provider!(FakeVoice);
impl VoiceDetector for FakeVoice {
    fn open(&self) -> Result<Box<dyn VoiceSession>> {
        if !self.opens {
            return Err(Error::ModelMissing("voice".into()));
        }
        Ok(Box::new(FakeVoiceSession {
            heard: 0,
            answered: 0,
            fails_after: self.fails_after,
        }))
    }
}
struct FakeVoiceSession {
    heard: usize,
    answered: usize,
    fails_after: usize,
}
impl VoiceSession for FakeVoiceSession {
    fn hear(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        self.heard += samples.len() / FRAME;
        if self.heard > self.fails_after {
            return Err(Error::Provider("voice broke".into()));
        }
        let due = self.heard.saturating_sub(1);
        let answers = vec![0.8; due - self.answered];
        self.answered = due;
        Ok(answers)
    }
    fn flush(&mut self) -> Result<Vec<f32>> {
        let answers = vec![0.8; self.heard - self.answered];
        self.answered = self.heard;
        Ok(answers)
    }
}

/// Runs a `VoiceNode` alone on `audio`. Returns the reported nodes and the marked chunks.
fn hear(voice: Option<FakeVoice>, audio: &[f32]) -> (Vec<String>, Vec<AudioChunk>) {
    let detector = voice.map(|v| Arc::new(v) as Arc<dyn VoiceDetector>);
    run_audio(Box::new(VoiceNode::new(detector)), audio)
}

/// Runs one audio node alone on `audio`, 16 kHz from 2 s on. Returns the reported nodes and
/// what it sent on.
fn run_audio(node: Box<dyn Node>, audio: &[f32]) -> (Vec<String>, Vec<AudioChunk>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let (tx, rx) = mpsc::channel();
    let mut g = GraphBuilder::default();
    let root = g.root(node).unwrap();
    g.add(Box::new(Collect(tx, &[PacketKind::Audio])), &[root])
        .unwrap();
    let graph = g
        .start(Arc::new(move |n, _| log.lock().unwrap().push(n.to_owned())))
        .unwrap();
    for (i, part) in audio.chunks(700).enumerate() {
        graph.input().emit(Packet::Audio(Arc::new(AudioChunk {
            format: AudioFormat::SPEECH,
            samples: part.to_vec(),
            at: Duration::from_secs(2) + speech_duration(i * 700),
            segment: None,
            speech: None,
        })));
    }
    graph.finish();
    let chunks = rx
        .try_iter()
        .filter_map(|(p, _)| match p {
            Packet::Audio(c) => Some((*c).clone()),
            _ => None,
        })
        .collect();
    let seen = seen.lock().unwrap().clone();
    (seen, chunks)
}

fn voice(opens: bool, fails_after: usize) -> FakeVoice {
    FakeVoice {
        base: Base {
            d: descriptor("voice"),
            location: Location::OnDevice,
        },
        opens,
        fails_after,
    }
}

/// Every sample once, in order, in frames, on one clock that starts where the audio started.
fn whole(audio: &[f32], chunks: &[AudioChunk]) {
    let samples: Vec<f32> = chunks.iter().flat_map(|c| c.samples.clone()).collect();
    assert_eq!(samples, audio);
    assert!(
        chunks
            .iter()
            .all(|c| c.samples.len() <= FRAME && c.speech.is_some())
    );
    assert_eq!(chunks[0].at, Duration::from_secs(2));
    let frame = speech_duration(FRAME);
    assert!(chunks.windows(2).all(|w| w[1].at - w[0].at == frame));
}

#[test]
fn every_frame_reaches_recognition_with_its_chance_of_speech() {
    let audio: Vec<f32> = (0..FRAME * 20 + 37)
        .map(|i| (i as f32 * 0.2).sin() * 0.3)
        .collect();
    let (seen, chunks) = hear(Some(voice(true, usize::MAX)), &audio);
    assert!(seen.is_empty());
    whole(&audio, &chunks);
    assert!(chunks.iter().all(|c| c.speech == Some(0.8)));
}

#[test]
fn a_broken_voice_detector_is_reported_once_and_loudness_takes_over() {
    let audio: Vec<f32> = (0..FRAME * 20)
        .map(|i| (i as f32 * 0.2).sin() * 0.3)
        .collect();
    let (seen, chunks) = hear(Some(voice(true, 6)), &audio);
    assert_eq!(seen, ["voice"]);
    whole(&audio, &chunks);
    assert_eq!(chunks.last().unwrap().speech, Some(1.0), "loud is speech");
    let (seen, chunks) = hear(Some(voice(false, 0)), &audio);
    assert_eq!(seen, ["voice"]);
    whole(&audio, &chunks);
}

#[test]
fn without_a_voice_detector_loudness_decides() {
    let audio = [vec![0.0005; FRAME * 4], vec![0.3; FRAME * 4]].concat();
    let (seen, chunks) = hear(None, &audio);
    assert!(seen.is_empty());
    whole(&audio, &chunks);
    let chances: Vec<f32> = chunks.iter().filter_map(|c| c.speech).collect();
    assert_eq!(chances, [0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
}

/// Halves the audio and answers 100 samples late; fails to open, or once it heard `fails_after`
/// samples.
struct FakeEnhancer {
    base: Base,
    opens: bool,
    fails_after: usize,
}
provider!(FakeEnhancer);
impl Enhancer for FakeEnhancer {
    fn format(&self) -> AudioFormat {
        AudioFormat::SPEECH
    }
    fn open(&self) -> Result<Box<dyn EnhanceSession>> {
        if !self.opens {
            return Err(Error::Provider("no model".into()));
        }
        Ok(Box::new(FakeLift {
            held: vec![0.0; 100],
            skip: 100,
            heard: 0,
            fails_after: self.fails_after,
        }))
    }
}
struct FakeLift {
    held: Vec<f32>,
    skip: usize,
    heard: usize,
    fails_after: usize,
}
impl EnhanceSession for FakeLift {
    fn process(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        self.heard += samples.len();
        if self.heard > self.fails_after {
            return Err(Error::Provider("enhancer broke".into()));
        }
        self.held.extend(samples.iter().map(|s| s / 2.0));
        let out: Vec<f32> = self.held.drain(..samples.len()).collect();
        let drop = self.skip.min(out.len());
        self.skip -= drop;
        Ok(out[drop..].to_vec())
    }
    fn flush(&mut self) -> Result<Vec<f32>> {
        Ok(std::mem::take(&mut self.held))
    }
}

fn enhancer(opens: bool, fails_after: usize) -> Arc<dyn Enhancer> {
    Arc::new(FakeEnhancer {
        base: Base {
            d: descriptor("enhancer"),
            location: Location::OnDevice,
        },
        opens,
        fails_after,
    })
}

fn joined(chunks: &[AudioChunk]) -> Vec<f32> {
    chunks.iter().flat_map(|c| c.samples.clone()).collect()
}

#[test]
fn enhanced_audio_comes_out_whole_and_on_the_session_clock() {
    let audio: Vec<f32> = (0..5_000).map(|i| i as f32).collect();
    let (seen, chunks) = run_audio(
        Box::new(EnhanceNode::new(enhancer(true, usize::MAX))),
        &audio,
    );
    assert!(seen.is_empty());
    let halved: Vec<f32> = audio.iter().map(|s| s / 2.0).collect();
    assert_eq!(joined(&chunks), halved);
    assert_eq!(chunks[0].at, Duration::from_secs(2));
}

#[test]
fn a_broken_enhancer_is_reported_once_and_the_audio_goes_on() {
    let audio: Vec<f32> = (0..5_000).map(|i| i as f32).collect();
    let (seen, chunks) = run_audio(Box::new(EnhanceNode::new(enhancer(true, 2_000))), &audio);
    assert_eq!(seen, ["enhance"]);
    let out = joined(&chunks);
    // Chunks of 700: the enhancer answered 1,300 of the first 1,400 samples, then failed while
    // holding the last 100 of them.
    let halved: Vec<f32> = audio[..1_300].iter().map(|s| s / 2.0).collect();
    assert_eq!(
        out,
        [&halved[..], &audio[1_300..]].concat(),
        "nothing lost or doubled"
    );
    assert_eq!(
        chunks.last().unwrap().at,
        Duration::from_secs(2) + speech_duration(4_900)
    );
    let (seen, chunks) = run_audio(Box::new(EnhanceNode::new(enhancer(false, 0))), &audio);
    assert_eq!(seen, ["enhance"]);
    assert_eq!(joined(&chunks), audio);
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
struct Tape {
    d: Descriptor,
    audio: Vec<f32>,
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
        w.write(&self.audio);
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

/// Says for each frame which tones talk, its first call taking `slow`, as a model's first run.
struct ToneOverlap {
    base: Base,
    slow: Duration,
}
provider!(ToneOverlap);
impl OverlapDetector for ToneOverlap {
    fn open(&self) -> Result<Box<dyn OverlapSession>> {
        Ok(Box::new(ToneOverlapSession(Some(self.slow))))
    }
}
struct ToneOverlapSession(Option<Duration>);
impl OverlapSession for ToneOverlapSession {
    fn frame_seconds(&self) -> f32 {
        FRAME as f32 / RATE as f32
    }
    fn activity(&mut self, samples: &[f32]) -> Result<Vec<[f32; OVERLAP_SPEAKERS]>> {
        if let Some(slow) = self.0.take() {
            std::thread::sleep(slow);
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
}
provider!(ToneEmbedder);
impl SpeakerEmbedder for ToneEmbedder {
    fn open(&self) -> Result<Box<dyn SpeakerSession>> {
        Ok(Box::new(ToneEmbedderSession))
    }
}
struct ToneEmbedderSession;
impl SpeakerSession for ToneEmbedderSession {
    fn embed(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        Ok(vec![tone_in(samples, ONE_HZ), tone_in(samples, TWO_HZ)])
    }
}

/// Lifts its target's tone out of each call, taking `slow` per call, `SEPARATOR_DELAY` late.
struct ToneSeparator {
    base: Base,
    slow: Duration,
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
            slow: self.slow,
            late: VecDeque::from(vec![0.0; SEPARATOR_DELAY]),
        }))
    }
}
struct ToneSeparatorSession {
    hz: f32,
    slow: Duration,
    late: VecDeque<f32>,
}
impl SeparatorSession for ToneSeparatorSession {
    fn extract(&mut self, samples: &[f32], voice: &mut Vec<f32>) -> Result<()> {
        std::thread::sleep(self.slow);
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
            slow: self.slow,
            late: VecDeque::from(vec![0.0; SEPARATOR_DELAY]),
        }))
    }
}

/// When the first words reached the screen.
#[derive(Default)]
struct FirstWords(Mutex<Option<Instant>>);
impl EventSink for FirstWords {
    fn accept(&self, e: &SessionEvent) -> Result<()> {
        if matches!(e.body, EventBody::Transcript(_)) {
            self.0.lock().unwrap().get_or_insert_with(Instant::now);
        }
        Ok(())
    }
}

struct Slow {
    overlap: Duration,
    separator: Duration,
}

fn speakers_registry(audio: Vec<f32>, slow: Slow) -> Registry {
    let base = |id| Base {
        d: descriptor(id),
        location: Location::OnDevice,
    };
    let mut r = registry();
    r.sources.push(Arc::new(Tape {
        d: descriptor("recording"),
        audio,
    }));
    r.stt.push(Arc::new(ToneStt {
        base: base("tones"),
        opened: Arc::default(),
    }));
    r.voice = Some(Arc::new(voice(true, usize::MAX)));
    r.overlap = Some(Arc::new(ToneOverlap {
        base: base("overlap"),
        slow: slow.overlap,
    }));
    r.embedder = Some(Arc::new(ToneEmbedder {
        base: base("embedder"),
    }));
    r.separator = Some(Arc::new(ToneSeparator {
        base: base("separator"),
        slow: slow.separator,
    }));
    r
}

/// Runs a session on `audio` until every lane said its last words. Returns what it said and
/// how long the first words took.
fn listen(audio: Vec<f32>, slow: Slow) -> (Arc<Recorder>, Duration) {
    let (rec, first) = (
        Arc::new(Recorder::default()),
        Arc::new(FirstWords::default()),
    );
    let mut p = plan(&["tones"], &["good"]);
    p.sources = vec!["recording".into()];
    p.speakers = Speakers::Separate;
    let registry = speakers_registry(audio, slow);
    let started = Instant::now();
    let s = Session::start(&registry, &p, vec![rec.clone(), first.clone()], &[]).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    s.stop();
    let first = first.0.lock().unwrap().expect("no words");
    (rec, first - started)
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
    let slow = Slow {
        overlap: Duration::from_millis(800),
        separator: Duration::ZERO,
    };
    let busy = slow.overlap;
    let (rec, first_words) = listen(conversation(&[(0.0, 3.0)], &[], 3.0), slow);
    assert!(failed(&rec).is_empty(), "{:?}", failed(&rec));
    let spoken = spoken(&rec);
    let [only] = &spoken[..] else {
        panic!("{spoken:?}")
    };
    assert_eq!(only.text, "one");
    assert_eq!(only.segment.speaker, person(1));
    // Words came while the overlap detector was still busy with its first window.
    assert!(first_words < busy, "{first_words:?}");
}

#[test]
fn a_second_voice_at_once_gets_its_own_lane_from_where_it_began() {
    let slow = Slow {
        overlap: Duration::ZERO,
        separator: Duration::ZERO,
    };
    let (rec, _) = listen(two_at_once(), slow);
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
fn separation_too_slow_for_real_time_is_reported_at_most_once_and_captions_go_on() {
    let slow = Slow {
        overlap: Duration::ZERO,
        separator: Duration::from_millis(1600),
    };
    let (rec, _) = listen(two_at_once(), slow);
    // The tape comes at once, so the lift begins at the end, which waits for it only 1 s: it may
    // end before the separator is found too slow.
    let failed = failed(&rec);
    assert!(
        failed.len() <= 1 && failed.iter().all(|n| n == "separate"),
        "{failed:?}"
    );
    let spoken = spoken(&rec);
    assert!(spoken.iter().any(|t| t.text == "one two"), "{spoken:?}");
}

#[test]
fn the_second_lane_opens_a_recognizer_only_once_two_voices_talk() {
    let alone = conversation(&[(0.0, 3.0)], &[], 3.0);
    for (audio, opened) in [(alone, 1), (two_at_once(), 2)] {
        let slow = Slow {
            overlap: Duration::ZERO,
            separator: Duration::ZERO,
        };
        let mut registry = speakers_registry(audio, slow);
        let opens = Arc::new(AtomicUsize::new(0));
        registry.stt = vec![Arc::new(ToneStt {
            base: Base {
                d: descriptor("tones"),
                location: Location::OnDevice,
            },
            opened: opens.clone(),
        })];
        let mut p = plan(&["tones"], &["good"]);
        p.sources = vec!["recording".into()];
        p.speakers = Speakers::Separate;
        let s = Session::start(&registry, &p, vec![], &[]).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        s.stop();
        assert_eq!(opens.load(SeqCst), opened);
    }
}

/// Which sources the session says it tells apart, for `speakers`.
fn told_apart(speakers: Speakers) -> Vec<Origin> {
    let rec = Arc::new(Recorder::default());
    let mut p = plan(&["tones"], &["good"]);
    p.sources = vec!["recording".into()];
    p.speakers = speakers;
    let slow = Slow {
        overlap: Duration::ZERO,
        separator: Duration::ZERO,
    };
    let registry = speakers_registry(two_at_once(), slow);
    let s = Session::start(&registry, &p, vec![rec.clone()], &[]).unwrap();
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
