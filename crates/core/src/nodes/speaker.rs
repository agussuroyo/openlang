use std::{
    collections::VecDeque,
    sync::{
        Arc,
        mpsc::{
            Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError, TrySendError, channel,
            sync_channel,
        },
    },
    time::{Duration, Instant},
};

use super::started;
use crate::{
    Result,
    domain::*,
    graph::{Emitter, Node},
    ports::*,
    speakers::{NEW_VOICE, Voices},
    voice::SPEAKING,
};

/// Audio the overlap detector hears at once, as long as the model's own window.
const WINDOW: usize = SPEECH_RATE * 5;
/// How often who talks is looked at.
const STEP: usize = SPEECH_RATE / 2;
/// Each look tells again about this much before its end, so a voice known late labels its
/// first words too.
const RETOLD: Duration = Duration::from_secs(3);
/// A speaker this likely or more talks in a frame.
const ACTIVE: f32 = 0.5;
/// A voice's vector is taken from at most this much of one stretch.
const LONGEST_PRINT: usize = SPEECH_RATE * 3;
/// How long the end waits, in all, for the looks still unanswered: one look's model calls, a
/// first one slower.
const LAST_LOOK: Duration = Duration::from_secs(1);

/// Tells who talks: every `STEP` with speech, the overlap detector hears the last `WINDOW`, and
/// each stretch of one voice of `NEW_VOICE` or more gets a speaker. Audio passes on at once;
/// `Talkers` follow it when the models have answered, on their own thread.
pub struct SpeakerNode {
    overlap: Arc<dyn OverlapDetector>,
    embedder: Arc<dyn SpeakerEmbedder>,
    window: VecDeque<f32>,
    /// Where the window ends in the session.
    end: Option<Duration>,
    since_look: usize,
    spoke: bool,
    /// Where the last `Talkers` ended.
    told: Duration,
    looks: Option<SyncSender<Look>>,
    /// Looks the listener has not answered yet.
    asking: usize,
    /// Windows the listener is done with, to fill again. Disconnected once the listener ended.
    spare: Option<Receiver<Vec<f32>>>,
    /// A window the busy listener did not take, to fill again.
    unsent: Vec<f32>,
    /// Told once the listener opened its models.
    opened: Option<Receiver<()>>,
    out: Option<Emitter>,
}

struct Look {
    samples: Vec<f32>,
    from: Duration,
}

impl SpeakerNode {
    pub fn new(overlap: Arc<dyn OverlapDetector>, embedder: Arc<dyn SpeakerEmbedder>) -> Self {
        Self {
            overlap,
            embedder,
            window: VecDeque::with_capacity(WINDOW + SPEECH_RATE),
            end: None,
            since_look: 0,
            spoke: false,
            told: Duration::ZERO,
            looks: None,
            asking: 0,
            spare: None,
            unsent: Vec::new(),
            opened: None,
            out: None,
        }
    }

    /// Asks the listener about the window; without speech, nobody talks and no model runs.
    fn look(&mut self) -> Result<()> {
        let end = self.end.unwrap_or_default();
        self.take_answered();
        if !self.spoke {
            return self.tell_nobody(end);
        }
        let Some(looks) = &self.looks else {
            return self.tell_nobody(end);
        };
        let mut samples = std::mem::take(&mut self.unsent);
        samples.clear();
        samples.extend(&self.window);
        let from = end.saturating_sub(speech_duration(samples.len()));
        match looks.try_send(Look { samples, from }) {
            Ok(()) => {
                self.asking += 1;
                self.spoke = false;
                self.told = end;
                Ok(())
            }
            // Still busy: the next look hears this audio too.
            Err(TrySendError::Full(look)) => {
                self.unsent = look.samples;
                Ok(())
            }
            Err(TrySendError::Disconnected(_)) => {
                self.looks = None;
                self.asking = 0;
                self.tell_nobody(end)
            }
        }
    }

    /// Each window the listener gives back is a look it answered.
    fn take_answered(&mut self) {
        let Some(spare) = &self.spare else {
            return;
        };
        loop {
            match spare.try_recv() {
                Ok(window) => {
                    self.asking = self.asking.saturating_sub(1);
                    self.unsent = window;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.asking = 0;
                    return;
                }
            }
        }
    }

    /// Waits while a look is unanswered, so `Talkers` stay in time order; a later step tells.
    fn tell_nobody(&mut self, end: Duration) -> Result<()> {
        self.spoke = false;
        if self.asking > 0 {
            return Ok(());
        }
        let from = std::mem::replace(&mut self.told, end);
        if from < end {
            started(&self.out)?.emit(Packet::Talkers(Arc::new(Talkers {
                from,
                to: end,
                talkers: Vec::new(),
            })));
        }
        Ok(())
    }

    /// Waits for the listener to end, though never longer than `LAST_LOOK` and not while it
    /// still opens its models; true when it did.
    fn listener_ended(&mut self) -> bool {
        let Some(spare) = self.spare.take() else {
            return true;
        };
        if self.listener_opening() {
            return false;
        }
        let deadline = Instant::now() + LAST_LOOK;
        loop {
            match spare.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(_) => continue,
                Err(RecvTimeoutError::Disconnected) => return true,
                Err(RecvTimeoutError::Timeout) => return false,
            }
        }
    }

    /// The listener has neither opened its models nor ended.
    fn listener_opening(&self) -> bool {
        let opened = self.opened.as_ref().map(Receiver::try_recv);
        opened == Some(Err(TryRecvError::Empty))
    }
}

impl Node for SpeakerNode {
    fn name(&self) -> String {
        "speakers".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio, PacketKind::Talkers]
    }
    /// The models load and open on the listener's thread, so audio passes meanwhile. A model
    /// that cannot open is reported; nobody is known after that.
    fn start(&mut self, out: Emitter) -> Result<()> {
        let (looks, wanted) = sync_channel(1);
        let (spare, done) = channel();
        let (opened, open) = channel();
        let (overlap, embedder) = (self.overlap.clone(), self.embedder.clone());
        let emitter = out.clone();
        std::thread::spawn(move || {
            match Listener::open(overlap.as_ref(), embedder.as_ref(), emitter.clone(), spare) {
                Ok(listener) => {
                    let _ = opened.send(());
                    listener.run(&wanted)
                }
                Err(e) => emitter.report(e),
            }
        });
        self.looks = Some(looks);
        self.spare = Some(done);
        self.opened = Some(open);
        self.out = Some(out);
        Ok(())
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        let Packet::Audio(chunk) = &packet else {
            return Ok(());
        };
        let (at, length) = (chunk.at, chunk.samples.len());
        let spoke = chunk.speech.is_some_and(|c| c >= SPEAKING);
        self.window.extend(&chunk.samples);
        let excess = self.window.len().saturating_sub(WINDOW);
        self.window.drain(..excess);
        started(&self.out)?.emit(packet);
        let end = self.end.get_or_insert(at);
        *end += speech_duration(length);
        self.spoke |= spoke;
        self.since_look += length;
        if self.since_look < STEP {
            return Ok(());
        }
        self.since_look = 0;
        self.look()
    }
    /// The last look is waited for, though not a listener still opening its models: it ends
    /// on its own, and nobody is told after the last look.
    fn finish(&mut self) -> Result<()> {
        if self.since_look > 0 {
            self.look()?;
        }
        self.looks = None;
        if !self.listener_ended() {
            return Ok(());
        }
        self.asking = 0;
        if self.spoke {
            return Ok(());
        }
        self.tell_nobody(self.end.unwrap_or_default())
    }
}

/// One voice alone from `from` to `to`, and who it is.
struct Stretch {
    from: Duration,
    to: Duration,
    speaker: Speaker,
}

/// How much of `from..to` lies inside `stretch`.
fn inside(stretch: &Stretch, from: Duration, to: Duration) -> Duration {
    stretch.to.min(to).saturating_sub(stretch.from.max(from))
}

/// The speaker of a stretch heard before that holds most of `from..to`. That stretch then reaches
/// to `to`, though never into another voice's stretch, so a quick handover is heard again.
fn reuse(heard: &mut [Stretch], from: Duration, to: Duration) -> Option<Speaker> {
    let i = heard
        .iter()
        .position(|s| inside(s, from, to) * 2 > to - from)?;
    let (speaker, start) = (heard[i].speaker, heard[i].from);
    let next_voice = heard
        .iter()
        .filter(|s| s.speaker != speaker && s.from > start)
        .map(|s| s.from)
        .min()
        .unwrap_or(to);
    heard[i].to = heard[i].to.max(to.min(next_voice));
    Some(speaker)
}

/// Keeps a newly heard stretch; another voice's stretch reaching into it ends where it begins.
fn remember(heard: &mut Vec<Stretch>, new: Stretch) {
    for s in heard.iter_mut() {
        if s.speaker != new.speaker && s.from < new.from && new.from < s.to {
            s.to = new.from;
        }
    }
    heard.push(new);
}

/// Runs the models on its own thread, so audio never waits for them.
struct Listener {
    overlap: Box<dyn OverlapSession>,
    embedder: Box<dyn SpeakerSession>,
    frame: Duration,
    voices: Voices,
    enrollments: Enrollments,
    /// Stretches already given a speaker, so one is never heard twice.
    heard: Vec<Stretch>,
    /// For each frame of the last look, a bit for each local speaker talking.
    active: Vec<u8>,
    out: Emitter,
    spare: Sender<Vec<f32>>,
}

/// Frames of one local speaker alone, `from` to `to` (excluded).
struct Alone {
    local: usize,
    from: usize,
    to: usize,
}

impl Listener {
    fn open(
        overlap: &dyn OverlapDetector,
        embedder: &dyn SpeakerEmbedder,
        out: Emitter,
        spare: Sender<Vec<f32>>,
    ) -> Result<Self> {
        let overlap = overlap.open()?;
        Ok(Self {
            frame: Duration::from_secs_f32(overlap.frame_seconds()),
            overlap,
            embedder: embedder.open()?,
            voices: Voices::new(),
            enrollments: Enrollments::default(),
            heard: Vec::new(),
            active: Vec::new(),
            out,
            spare,
        })
    }

    /// A model that fails is reported once; nobody is known after that.
    fn run(mut self, looks: &Receiver<Look>) {
        while let Ok(look) = looks.recv() {
            if let Err(e) = self.look(&look) {
                self.out.report(e);
                return;
            }
            let _ = self.spare.send(look.samples);
        }
    }

    fn look(&mut self, look: &Look) -> Result<()> {
        let activity = self.overlap.activity(&look.samples)?;
        self.active.clear();
        self.active.extend(activity.iter().map(|chances| {
            (0..OVERLAP_SPEAKERS)
                .filter(|&s| chances[s] >= ACTIVE)
                .fold(0, |bits, s| bits | 1 << s)
        }));
        let end = look.from + speech_duration(look.samples.len());
        self.heard.retain(|s| s.to > look.from);
        let mut known: [Option<Speaker>; OVERLAP_SPEAKERS] = [None; OVERLAP_SPEAKERS];
        for alone in alone_stretches(&self.active) {
            known[alone.local] = self.speaker(look, &alone)?.or(known[alone.local]);
        }
        self.tell(look.from, end, &known);
        Ok(())
    }

    /// Who talks alone in `alone`: known when it continues a stretch heard before, otherwise
    /// heard by the embedder.
    fn speaker(&mut self, look: &Look, alone: &Alone) -> Result<Option<Speaker>> {
        let (from, to) = (self.at(look.from, alone.from), self.at(look.from, alone.to));
        if to - from < NEW_VOICE {
            return Ok(None);
        }
        if let Some(speaker) = reuse(&mut self.heard, from, to) {
            return Ok(Some(speaker));
        }
        let first = self.sample(look, alone.from);
        let last = self.sample(look, alone.to).min(first + LONGEST_PRINT);
        let alone = &look.samples[first..last];
        let vector = self.embedder.embed(alone)?;
        let speaker = self.voices.hear(&vector, speech_duration(last - first));
        if let Some(speaker) = speaker {
            remember(&mut self.heard, Stretch { from, to, speaker });
            self.enrollments.offer(speaker, alone);
        }
        Ok(speaker)
    }

    /// Where frame `frame` of a look starting at `from` begins.
    fn at(&self, from: Duration, frame: usize) -> Duration {
        from + self.frame * frame as u32
    }

    fn sample(&self, look: &Look, frame: usize) -> usize {
        let at = (self.frame * frame as u32).as_secs_f64() * SPEECH_RATE as f64;
        (at as usize).min(look.samples.len())
    }

    /// Sends who talks in the last `RETOLD` of the look, one `Talkers` per run of the same.
    fn tell(&self, from: Duration, end: Duration, known: &[Option<Speaker>]) {
        let since = end.saturating_sub(RETOLD).max(from);
        let runs = talker_runs(&self.active, known);
        if runs.is_empty() {
            return self.send(since, end, &[]);
        }
        for (i, run) in runs.iter().enumerate() {
            let start = self.at(from, run.from).max(since);
            let stop = match i + 1 == runs.len() {
                true => end,
                false => self.at(from, run.to),
            };
            if start < stop {
                self.send(start, stop, &run.speakers);
            }
        }
    }

    fn send(&self, from: Duration, to: Duration, speakers: &[Speaker]) {
        let talkers = speakers
            .iter()
            .filter_map(|&speaker| {
                let enrollment = self.enrollments.of(speaker)?;
                Some(Talker {
                    speaker,
                    enrollment,
                })
            })
            .collect();
        self.out
            .emit(Packet::Talkers(Arc::new(Talkers { from, to, talkers })));
    }
}

/// Each voice's loudest audio alone of up to `LONGEST_PRINT`, kept from the stretches embedded.
#[derive(Default)]
struct Enrollments {
    kept: Vec<Enrollment>,
}

struct Enrollment {
    speaker: Speaker,
    energy: f32,
    audio: Arc<Vec<f32>>,
}

impl Enrollments {
    /// Keeps `alone` when it has more energy than what `speaker` has, so longer and louder wins.
    fn offer(&mut self, speaker: Speaker, alone: &[f32]) {
        let alone = &alone[..alone.len().min(LONGEST_PRINT)];
        let energy = alone.iter().map(|s| s * s).sum();
        let audio = || Arc::new(alone.to_vec());
        match self.kept.iter_mut().find(|e| e.speaker == speaker) {
            Some(kept) if kept.energy >= energy => {}
            Some(kept) => {
                kept.energy = energy;
                kept.audio = audio();
            }
            None => self.kept.push(Enrollment {
                speaker,
                energy,
                audio: audio(),
            }),
        }
    }

    fn of(&self, speaker: Speaker) -> Option<Arc<Vec<f32>>> {
        self.kept
            .iter()
            .find(|e| e.speaker == speaker)
            .map(|e| e.audio.clone())
    }
}

/// Runs of frames with one local speaker alone.
fn alone_stretches(active: &[u8]) -> Vec<Alone> {
    let mut stretches: Vec<Alone> = Vec::new();
    for (i, bits) in active.iter().enumerate() {
        if bits.count_ones() != 1 {
            continue;
        }
        let local = bits.trailing_zeros() as usize;
        match stretches.last_mut() {
            Some(s) if s.local == local && s.to == i => s.to = i + 1,
            _ => stretches.push(Alone {
                local,
                from: i,
                to: i + 1,
            }),
        }
    }
    stretches
}

/// Frames `from` to `to` (excluded) with the same known speakers.
struct Run {
    from: usize,
    to: usize,
    speakers: Vec<Speaker>,
}

/// Runs of frames with the same known speakers, the one who began talking first first.
fn talker_runs(active: &[u8], known: &[Option<Speaker>]) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    let mut began = [0usize; OVERLAP_SPEAKERS];
    let mut before = 0u8;
    let mut locals = Vec::with_capacity(OVERLAP_SPEAKERS);
    let mut speakers = Vec::with_capacity(OVERLAP_SPEAKERS);
    for (i, &bits) in active.iter().enumerate() {
        for (s, start) in began.iter_mut().enumerate() {
            if bits & 1 << s != 0 && before & 1 << s == 0 {
                *start = i;
            }
        }
        before = bits;
        locals.clear();
        locals.extend((0..OVERLAP_SPEAKERS).filter(|s| bits & 1 << s != 0));
        locals.sort_by_key(|&s| began[s]);
        speakers.clear();
        for speaker in locals.iter().filter_map(|&s| known[s]) {
            if !speakers.contains(&speaker) {
                speakers.push(speaker);
            }
        }
        match runs.last_mut() {
            Some(run) if run.speakers == speakers => run.to = i + 1,
            _ => runs.push(Run {
                from: i,
                to: i + 1,
                speakers: speakers.clone(),
            }),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Option<Speaker> = Some(Speaker::Person { number: 1 });
    const TWO: Option<Speaker> = Some(Speaker::Person { number: 2 });

    #[test]
    fn each_voice_keeps_its_strongest_audio_alone() {
        let mut kept = Enrollments::default();
        let (one, two) = (ONE.unwrap(), TWO.unwrap());
        kept.offer(one, &[0.5; 100]);
        kept.offer(one, &[0.1; 100]);
        kept.offer(two, &[0.2; 100]);
        assert_eq!(*kept.of(one).unwrap(), [0.5; 100]);
        kept.offer(one, &[0.4; 1000]);
        assert_eq!(*kept.of(one).unwrap(), [0.4; 1000]);
        assert_eq!(*kept.of(two).unwrap(), [0.2; 100]);
        kept.offer(two, &vec![0.3; LONGEST_PRINT * 2]);
        assert_eq!(kept.of(two).unwrap().len(), LONGEST_PRINT);
        assert!(kept.of(Speaker::You).is_none());
    }

    #[test]
    fn stretches_of_one_voice_alone() {
        let stretches = alone_stretches(&[1, 1, 3, 2, 2, 0, 2]);
        let found: Vec<_> = stretches.iter().map(|s| (s.local, s.from, s.to)).collect();
        assert_eq!(found, [(0, 0, 2), (1, 3, 5), (1, 6, 7)]);
    }

    #[test]
    fn the_one_already_talking_comes_first() {
        let runs = talker_runs(&[2, 3, 3, 1, 0], &[ONE, TWO, None]);
        let found: Vec<_> = runs
            .iter()
            .map(|r| (r.from, r.to, r.speakers.clone()))
            .collect();
        let (one, two) = (ONE.unwrap(), TWO.unwrap());
        assert_eq!(
            found,
            [
                (0, 1, vec![two]),
                (1, 3, vec![two, one]),
                (3, 4, vec![one]),
                (4, 5, vec![]),
            ]
        );
    }

    fn stretch(from: u64, to: u64, speaker: Option<Speaker>) -> Stretch {
        Stretch {
            from: Duration::from_millis(from),
            to: Duration::from_millis(to),
            speaker: speaker.unwrap(),
        }
    }

    fn reused(heard: &mut [Stretch], from: u64, to: u64) -> Option<Speaker> {
        reuse(
            heard,
            Duration::from_millis(from),
            Duration::from_millis(to),
        )
    }

    #[test]
    fn a_quick_handover_is_heard_again_while_shifting_boundaries_reuse() {
        let mut heard = vec![stretch(0, 5000, ONE)];
        // The same voice, its end heard a little later.
        assert_eq!(reused(&mut heard, 1000, 5300), ONE);
        assert_eq!(heard[0].to, Duration::from_millis(5300));
        // Another voice that only touches the end of the first.
        assert_eq!(reused(&mut heard, 5200, 7500), None);
        remember(&mut heard, stretch(5200, 7500, TWO));
        assert_eq!(heard[0].to, Duration::from_millis(5200));
        assert_eq!(reused(&mut heard, 5250, 8000), TWO);
        // The first voice again, never reaching into the second.
        assert_eq!(reused(&mut heard, 4000, 5400), ONE);
        assert_eq!(heard[0].to, Duration::from_millis(5200));
    }

    /// Hears nobody; opening takes `open`, its first call as long as a model's first run, later
    /// ones less.
    struct Models {
        open: Duration,
        first: Duration,
        later: Duration,
    }
    impl Provider for Models {
        fn descriptor(&self) -> &Descriptor {
            unimplemented!()
        }
        fn location(&self, _: &Options) -> Location {
            Location::OnDevice
        }
        fn languages(&self) -> Languages {
            unimplemented!()
        }
        fn readiness(&self, _: &Job) -> Readiness {
            Readiness::Ready
        }
        fn prepare(&self, _: &Job, _: &dyn Fn(f32)) -> Result<()> {
            Ok(())
        }
    }
    impl OverlapDetector for Models {
        fn open(&self) -> Result<Box<dyn OverlapSession>> {
            std::thread::sleep(self.open);
            Ok(Box::new(Nobody {
                waits: vec![self.first, self.later],
            }))
        }
    }
    impl SpeakerEmbedder for Models {
        fn open(&self) -> Result<Box<dyn SpeakerSession>> {
            Ok(Box::new(Unheard))
        }
    }
    struct Unheard;
    impl SpeakerSession for Unheard {
        fn embed(&mut self, _: &[f32]) -> Result<Vec<f32>> {
            unimplemented!("nobody talks alone")
        }
    }
    struct Nobody {
        waits: Vec<Duration>,
    }
    impl OverlapSession for Nobody {
        fn frame_seconds(&self) -> f32 {
            0.016
        }
        fn activity(&mut self, samples: &[f32]) -> Result<Vec<[f32; OVERLAP_SPEAKERS]>> {
            let wait = match self.waits.len() {
                1 => self.waits[0],
                _ => self.waits.remove(0),
            };
            std::thread::sleep(wait);
            Ok(vec![[0.0; OVERLAP_SPEAKERS]; samples.len() / 256])
        }
    }

    /// Where each `Talkers` ends, in the order they came.
    struct Told(Arc<std::sync::Mutex<Vec<Duration>>>);
    impl Node for Told {
        fn name(&self) -> String {
            "told".into()
        }
        fn accepts(&self) -> &'static [PacketKind] {
            &[PacketKind::Audio, PacketKind::Talkers]
        }
        fn emits(&self) -> &'static [PacketKind] {
            &[]
        }
        fn handle(&mut self, packet: Packet) -> Result<()> {
            if let Packet::Talkers(said) = packet {
                self.0.lock().unwrap().push(said.to);
            }
            Ok(())
        }
    }

    #[test]
    fn who_talks_is_told_in_time_order_while_a_look_is_slow() {
        let models = Arc::new(Models {
            open: Duration::ZERO,
            first: Duration::from_millis(700),
            later: Duration::from_millis(80),
        });
        let mut graph = crate::graph::GraphBuilder::default();
        let speakers = graph
            .root(Box::new(SpeakerNode::new(models.clone(), models)))
            .unwrap();
        let told = Told(Arc::default());
        let order = told.0.clone();
        graph.add(Box::new(told), &[speakers]).unwrap();
        let graph = graph.start(Arc::new(|_, _| {})).unwrap();
        let input = graph.input();
        const FRAME: usize = 512;
        // Half a second of speech, then a second of quiet, in real time.
        for i in 0..48 {
            input.emit(Packet::Audio(Arc::new(AudioChunk {
                format: AudioFormat::SPEECH,
                samples: vec![0.1; FRAME],
                at: speech_duration(i * FRAME),
                segment: None,
                speech: Some(if i < 16 { 1.0 } else { 0.0 }),
            })));
            std::thread::sleep(speech_duration(FRAME));
        }
        graph.finish();
        let order = order.lock().unwrap().clone();
        assert!(order.len() >= 2, "{order:?}");
        assert!(order.is_sorted(), "out of order: {order:?}");
    }

    #[test]
    fn a_session_starts_while_the_models_load() {
        let models = Arc::new(Models {
            open: Duration::from_millis(800),
            first: Duration::ZERO,
            later: Duration::ZERO,
        });
        let mut graph = crate::graph::GraphBuilder::default();
        graph
            .root(Box::new(SpeakerNode::new(models.clone(), models)))
            .unwrap();
        let began = std::time::Instant::now();
        let graph = graph.start(Arc::new(|_, _| {})).unwrap();
        assert!(began.elapsed() < Duration::from_millis(200), "{began:?}");
        graph.finish();
    }

    #[test]
    fn stop_never_waits_for_the_voice_print_model_to_open() {
        // As measured: the voice-print model takes 3 s to open.
        let models = Arc::new(Models {
            open: Duration::from_secs(3),
            first: Duration::from_millis(70),
            later: Duration::from_millis(70),
        });
        let mut graph = crate::graph::GraphBuilder::default();
        graph
            .root(Box::new(SpeakerNode::new(models.clone(), models)))
            .unwrap();
        let graph = graph.start(Arc::new(|_, _| {})).unwrap();
        let input = graph.input();
        for i in 0..16 {
            input.emit(Packet::Audio(Arc::new(AudioChunk {
                format: AudioFormat::SPEECH,
                samples: vec![0.1; 512],
                at: speech_duration(i * 512),
                segment: None,
                speech: Some(1.0),
            })));
        }
        let stopping = std::time::Instant::now();
        graph.finish();
        let took = stopping.elapsed();
        assert!(took < Duration::from_millis(300), "{took:?}");
    }

    #[test]
    fn stop_waits_for_looks_at_most_once() {
        let models = Arc::new(Models {
            open: Duration::ZERO,
            first: Duration::from_millis(900),
            later: Duration::from_millis(900),
        });
        let mut graph = crate::graph::GraphBuilder::default();
        graph
            .root(Box::new(SpeakerNode::new(models.clone(), models)))
            .unwrap();
        let graph = graph.start(Arc::new(|_, _| {})).unwrap();
        let input = graph.input();
        // Three seconds of speech at once: one look runs, another waits.
        for i in 0..96 {
            input.emit(Packet::Audio(Arc::new(AudioChunk {
                format: AudioFormat::SPEECH,
                samples: vec![0.1; 512],
                at: speech_duration(i * 512),
                segment: None,
                speech: Some(1.0),
            })));
        }
        let stopping = std::time::Instant::now();
        graph.finish();
        let took = stopping.elapsed();
        assert!(took < LAST_LOOK + Duration::from_millis(200), "{took:?}");
    }

    #[test]
    fn unknown_or_repeated_voices_are_left_out() {
        let runs = talker_runs(&[5, 7], &[ONE, ONE, None]);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].speakers, [ONE.unwrap()]);
    }
}
