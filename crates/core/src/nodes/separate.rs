use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

use super::started;
use crate::{
    Error, Result,
    domain::*,
    graph::{Emitter, Node},
    ports::*,
    timeline::Timeline,
};

/// Output for the voice that was talking, or the only one.
pub const LANE_A: usize = 0;
/// Output for a second voice talking at the same time.
pub const LANE_B: usize = 1;

const RATE: usize = AudioFormat::SPEECH.sample_rate as usize;
/// Each sample's weight in the gain fit, for a time constant of 0.25 s.
const GAIN_MEMORY: f32 = 1.0 - 4.0 / RATE as f32;
/// The most of the lifted voice taken out of the mix.
const MOST_GAIN: f32 = 1.5;
/// Audio kept, so lane B starts where two voices began, though that is known later.
const KEEP: Duration = Duration::from_secs(3);
/// Separation this far behind real time stops for the rest of the session.
const BEHIND: Duration = Duration::from_secs(1);
/// A lifted piece later than this passes as it came: the mix to lane A, silence to lane B.
const LATEST: Duration = Duration::from_millis(150);

fn seconds(samples: usize) -> Duration {
    Duration::from_secs_f64(samples as f64 / RATE as f64)
}

fn end(chunk: &AudioChunk) -> Duration {
    chunk.at + seconds(chunk.samples.len())
}

/// Audio in the place of `frame`.
fn like(frame: &AudioChunk, samples: Vec<f32>, speech: Option<f32>) -> Packet {
    Packet::Audio(Arc::new(AudioChunk {
        format: frame.format,
        samples,
        at: frame.at,
        segment: frame.segment,
        speech,
    }))
}

/// Splits two voices talking at once into two lanes. One voice, or none, passes to lane A
/// untouched and at once. With two, the second voice is lifted out to lane B, from where it
/// began, and lane A gets the mix without it. Lane B hears nothing until two voices talk at once.
/// While lifting, both lanes are only as late as the separator.
pub struct SeparateNode {
    separator: Arc<dyn VoiceSeparator>,
    kept: VecDeque<Arc<AudioChunk>>,
    talk: Timeline,
    /// Lane A has every frame that ends at or before this.
    a_until: Duration,
    /// Same for lane B, once it began.
    b_until: Option<Duration>,
    /// Frames that end at or before this were routed by who talks.
    decided: Duration,
    lifting: Option<Lifting>,
    /// Separation failed or fell behind; voices pass as they came for the rest of the session.
    gave_up: bool,
    began: Instant,
    clock: Clock,
    out: Option<Emitter>,
}

impl SeparateNode {
    pub fn new(separator: Arc<dyn VoiceSeparator>) -> Self {
        Self {
            separator,
            kept: VecDeque::new(),
            talk: Timeline::default(),
            a_until: Duration::ZERO,
            b_until: None,
            decided: Duration::ZERO,
            lifting: None,
            gave_up: false,
            began: Instant::now(),
            clock: Clock::default(),
            out: None,
        }
    }

    fn hear(&mut self, chunk: Arc<AudioChunk>) -> Result<()> {
        self.clock.heard(self.began.elapsed(), end(&chunk));
        self.kept.push_back(chunk.clone());
        self.forget_old()?;
        if let Some(lifting) = &mut self.lifting {
            lifting.feed(&chunk);
            return self.lift(false);
        }
        self.send_a(&chunk, Packet::Audio(chunk.clone()))
    }

    /// Audio older than `KEEP` is let go; lane B, once begun, hears it as silence.
    fn forget_old(&mut self) -> Result<()> {
        let newest = self.kept.back().map_or(Duration::ZERO, |c| end(c));
        while let Some(old) = self
            .kept
            .front()
            .filter(|c| end(c) + KEEP < newest)
            .cloned()
        {
            self.kept.pop_front();
            self.quiet_b(&old)?;
            self.decided = self.decided.max(end(&old));
        }
        Ok(())
    }

    fn hear_talkers(&mut self, said: Arc<Talkers>) -> Result<()> {
        let (a, b) = split(&said);
        let out = started(&self.out)?;
        out.emit_on(LANE_A, Packet::Talkers(Arc::new(a)));
        out.emit_on(LANE_B, Packet::Talkers(Arc::new(b)));
        let oldest = self.kept.front().map_or(said.from, |c| c.at);
        self.talk.forget(oldest);
        self.talk.insert(said);
        self.decide()
    }

    /// Routes every kept frame that who talks is now known for.
    fn decide(&mut self) -> Result<()> {
        let until = self.talk.until().unwrap_or_default();
        let known: Vec<Arc<AudioChunk>> = self
            .kept
            .iter()
            .filter(|c| end(c) > self.decided && end(c) <= until)
            .cloned()
            .collect();
        for frame in known {
            self.route(&frame)?;
            self.decided = end(&frame);
        }
        Ok(())
    }

    fn route(&mut self, frame: &Arc<AudioChunk>) -> Result<()> {
        let middle = frame.at + seconds(frame.samples.len() / 2);
        let second = second(self.talk.at(middle)).cloned();
        if let Some(lifting) = &self.lifting {
            if second.as_ref().map(|t| t.speaker) == Some(lifting.speaker) {
                return Ok(());
            }
            self.lift(true)?;
            self.lifting = None;
        }
        match second {
            Some(talker) if !self.gave_up => self.begin(frame, &talker),
            _ => self.quiet_b(frame),
        }
    }

    /// Lifts `talker` out from `frame` on, using the audio kept.
    fn begin(&mut self, frame: &AudioChunk, talker: &Talker) -> Result<()> {
        let session = match self.separator.open(&talker.enrollment) {
            Ok(session) => session,
            Err(e) => return self.give_up(e),
        };
        let from = frame.at.max(self.b_until.unwrap_or_default());
        self.b_until.get_or_insert(from);
        let mut lifting = Lifting::new(session, talker.speaker, self.began.elapsed());
        for chunk in self.kept.iter().filter(|c| c.at >= from) {
            lifting.feed(chunk);
        }
        self.lifting = Some(lifting);
        self.lift(false)
    }

    /// Separates what it can, or with `all` everything fed, and sends it on.
    fn lift(&mut self, all: bool) -> Result<()> {
        let Some(lifting) = &mut self.lifting else {
            return Ok(());
        };
        if let Err(e) = lifting.separate(all) {
            return self.give_up(e);
        }
        if lifting.behind > BEHIND {
            return self.give_up(Error::Provider(
                "voices talking at once are no longer separated: this computer is too slow".into(),
            ));
        }
        let (since, delay) = (lifting.since, lifting.delay);
        for lifted in lifting.ready() {
            let late = self
                .clock
                .late(self.began.elapsed(), end(&lifted.chunk) + delay, since);
            if late > LATEST {
                self.send_a(&lifted.chunk, Packet::Audio(lifted.chunk.clone()))?;
                self.quiet_b(&lifted.chunk)?;
                continue;
            }
            let speech = lifted.chunk.speech;
            let a = like(&lifted.chunk, lifted.a, speech);
            let b = like(&lifted.chunk, lifted.b, speech);
            self.send_a(&lifted.chunk, a)?;
            self.send_b(&lifted.chunk, b)?;
        }
        Ok(())
    }

    /// Reported once; what was being separated passes as it came.
    fn give_up(&mut self, error: Error) -> Result<()> {
        self.gave_up = true;
        started(&self.out)?.report(error);
        let Some(lifting) = self.lifting.take() else {
            return Ok(());
        };
        for chunk in lifting.frames {
            self.send_a(&chunk, Packet::Audio(chunk.clone()))?;
            self.quiet_b(&chunk)?;
        }
        Ok(())
    }

    fn send_a(&mut self, frame: &AudioChunk, packet: Packet) -> Result<()> {
        if end(frame) <= self.a_until {
            return Ok(());
        }
        self.a_until = end(frame);
        started(&self.out)?.emit_on(LANE_A, packet);
        Ok(())
    }

    fn send_b(&mut self, frame: &AudioChunk, packet: Packet) -> Result<()> {
        if self.b_until.is_some_and(|until| end(frame) <= until) {
            return Ok(());
        }
        self.b_until = Some(end(frame));
        started(&self.out)?.emit_on(LANE_B, packet);
        Ok(())
    }

    /// Lane B, once begun, hears silence while no second voice talks.
    fn quiet_b(&mut self, frame: &AudioChunk) -> Result<()> {
        if self.b_until.is_none() {
            return Ok(());
        }
        let silence = like(frame, vec![0.0; frame.samples.len()], Some(0.0));
        self.send_b(frame, silence)
    }
}

impl Node for SeparateNode {
    fn name(&self) -> String {
        "separate".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio, PacketKind::Talkers]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio, PacketKind::Talkers]
    }
    fn start(&mut self, out: Emitter) -> Result<()> {
        self.out = Some(out);
        Ok(())
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        match packet {
            Packet::Audio(chunk) => self.hear(chunk),
            Packet::Talkers(said) => self.hear_talkers(said),
            _ => Ok(()),
        }
    }
    fn finish(&mut self) -> Result<()> {
        self.lift(true)
    }
}

/// One voice lifted out of the mix, and the mix waiting for it.
struct Lifting {
    session: Box<dyn SeparatorSession>,
    speaker: Speaker,
    /// Frames fed and not sent on yet; `mix` holds their samples.
    frames: VecDeque<Arc<AudioChunk>>,
    mix: Vec<f32>,
    /// Samples of `mix` the separator has heard.
    fed: usize,
    /// The lifted voice of the start of `mix`.
    voice: Vec<f32>,
    /// Lifted samples still to drop: the separator's silence before the voice.
    late: usize,
    gain: Gain,
    /// How late the separator gives its voice.
    delay: Duration,
    /// When lifting began, since the node began: audio kept from before is due from then.
    since: Duration,
    /// Time spent separating beyond the length of the audio separated.
    behind: Duration,
}

/// One frame of each lane.
struct Lifted {
    chunk: Arc<AudioChunk>,
    a: Vec<f32>,
    b: Vec<f32>,
}

impl Lifting {
    fn new(session: Box<dyn SeparatorSession>, speaker: Speaker, since: Duration) -> Self {
        Self {
            late: session.delay(),
            delay: seconds(session.delay()),
            since,
            session,
            speaker,
            frames: VecDeque::new(),
            mix: Vec::new(),
            fed: 0,
            voice: Vec::new(),
            gain: Gain::default(),
            behind: Duration::ZERO,
        }
    }

    fn feed(&mut self, chunk: &Arc<AudioChunk>) {
        self.frames.push_back(chunk.clone());
        self.mix.extend(&chunk.samples);
    }

    /// Separates what was fed; with `all` also pushes the separator's last samples out.
    fn separate(&mut self, all: bool) -> Result<()> {
        let began = Instant::now();
        let length = self.mix.len() - self.fed;
        if length > 0 {
            let voice = self.session.extract(&self.mix[self.fed..])?;
            self.fed = self.mix.len();
            self.keep(voice);
        }
        if all {
            let silence = vec![0.0; self.session.delay()];
            let voice = self.session.extract(&silence)?;
            self.keep(voice);
            self.voice.resize(self.mix.len(), 0.0);
        }
        self.behind = (self.behind + began.elapsed()).saturating_sub(seconds(length));
        Ok(())
    }

    fn keep(&mut self, voice: Vec<f32>) {
        let skip = self.late.min(voice.len());
        self.late -= skip;
        self.voice.extend(&voice[skip..]);
    }

    /// The frames whose voice is known.
    fn ready(&mut self) -> Vec<Lifted> {
        let mut lifted = Vec::new();
        while let Some(length) = self.frames.front().map(|c| c.samples.len()) {
            if self.voice.len() < length {
                return lifted;
            }
            let chunk = self.frames.pop_front().expect("a frame waits");
            let (mix, voice) = (&self.mix[..length], &self.voice[..length]);
            lifted.push(Lifted {
                a: self.gain.remove(mix, voice),
                b: voice.to_vec(),
                chunk,
            });
            self.mix.drain(..length);
            self.voice.drain(..length);
            self.fed -= length;
        }
        lifted
    }
}

/// Tells how late audio is handled, against real time. Audio may come faster than real time, as
/// from a recording, so each frame is due by the earliest arrival seen up to it.
#[derive(Default)]
struct Clock {
    /// Where each recent frame ends and when it was due, in seconds since the node began.
    due: VecDeque<(Duration, f64)>,
    /// The least of real time minus where the audio heard ends.
    least: Option<f64>,
}

impl Clock {
    /// Audio ending at `end` arrived `now`, both since the node began.
    fn heard(&mut self, now: Duration, end: Duration) {
        let lead = now.as_secs_f64() - end.as_secs_f64();
        let least = self.least.map_or(lead, |least| least.min(lead));
        self.least = Some(least);
        self.due.push_back((end, least + end.as_secs_f64()));
        while self.due.front().is_some_and(|(e, _)| *e + KEEP < end) {
            self.due.pop_front();
        }
    }

    /// How late audio needing what ends at `end` is `now`, though never due before `since`.
    fn late(&self, now: Duration, end: Duration, since: Duration) -> Duration {
        let Some(&(_, due)) = self.due.iter().find(|(e, _)| *e >= end).or(self.due.back()) else {
            return Duration::ZERO;
        };
        let due = due.max(since.as_secs_f64());
        Duration::from_secs_f64((now.as_secs_f64() - due).max(0.0))
    }
}

/// How much of the lifted voice is in the mix: a least-squares fit that forgets with
/// `GAIN_MEMORY`, from past samples only, so no sample waits for later ones.
#[derive(Default)]
struct Gain {
    shared: f32,
    power: f32,
}

impl Gain {
    /// `mix` without `voice`, each sample by the fit of the samples before it.
    fn remove(&mut self, mix: &[f32], voice: &[f32]) -> Vec<f32> {
        mix.iter()
            .zip(voice)
            .map(|(m, v)| {
                let rest = m - self.now() * v;
                self.shared = self.shared * GAIN_MEMORY + m * v;
                self.power = self.power * GAIN_MEMORY + v * v;
                rest
            })
            .collect()
    }

    /// From 0 to `MOST_GAIN`.
    fn now(&self) -> f32 {
        if self.power <= f32::EPSILON {
            return 0.0;
        }
        (self.shared / self.power).clamp(0.0, MOST_GAIN)
    }
}

/// The second voice talking, which lane B gets.
fn second(talkers: &[Talker]) -> Option<&Talker> {
    talkers.get(1)
}

/// What each lane is told: lane A the first voice, lane B the second.
fn split(said: &Talkers) -> (Talkers, Talkers) {
    let lane = |talkers: &[Talker]| Talkers {
        from: said.from,
        to: said.to,
        talkers: talkers.to_vec(),
    };
    let first = said.talkers.len().min(1);
    (lane(&said.talkers[..first]), lane(&said.talkers[first..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, length: usize) -> Vec<f32> {
        (0..length)
            .map(|i| (i as f32 * hz * std::f32::consts::TAU / RATE as f32).sin())
            .collect()
    }

    fn talker(number: u8) -> Talker {
        Talker {
            speaker: Speaker::Person { number },
            enrollment: Arc::default(),
        }
    }

    #[test]
    fn the_gain_learns_how_much_of_the_voice_is_in_the_mix() {
        let (one, two) = (tone(220.0, RATE * 2), tone(330.0, RATE * 2));
        let mix: Vec<f32> = one.iter().zip(&two).map(|(a, b)| a + 0.8 * b).collect();
        let mut gain = Gain::default();
        let rest = gain.remove(&mix, &two);
        assert!((gain.now() - 0.8).abs() < 0.01, "{}", gain.now());
        let last = RATE..RATE * 2;
        let left: f32 = rest[last.clone()]
            .iter()
            .zip(&one[last])
            .map(|(r, o)| (r - o).abs())
            .sum();
        assert!(left / (RATE as f32) < 0.01, "{left}");
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn audio_is_late_by_how_far_it_fell_behind_its_steadiest_arrival() {
        let mut clock = Clock::default();
        assert_eq!(clock.late(ms(500), ms(0), ms(0)), ms(0));
        clock.heard(ms(1100), ms(1000));
        clock.heard(ms(1132), ms(1032));
        assert_eq!(clock.late(ms(1150), ms(1032), ms(0)), ms(18));
        // Held up 300 ms: what it needed came at 1.164 s.
        clock.heard(ms(1464), ms(1064));
        assert_eq!(clock.late(ms(1464), ms(1064), ms(0)), ms(300));
        // Kept audio lifted late, but only due since lifting began.
        assert_eq!(clock.late(ms(1480), ms(1000), ms(1460)), ms(20));
    }

    #[test]
    fn a_recording_faster_than_real_time_is_never_late() {
        let mut clock = Clock::default();
        clock.heard(ms(1), ms(32));
        clock.heard(ms(2), ms(64));
        clock.heard(ms(3), ms(4000));
        // What it needed came at 2 ms.
        assert!(clock.late(ms(10), ms(64), ms(0)) <= ms(8));
    }

    #[test]
    fn the_gain_only_knows_samples_before() {
        let mut gain = Gain::default();
        assert_eq!(gain.remove(&[0.5, 0.5], &[0.5, 0.5]), [0.5, 0.0]);
    }

    #[test]
    fn the_gain_stays_between_none_and_the_most() {
        let voice = tone(220.0, 800);
        let loud: Vec<f32> = voice.iter().map(|v| v * 3.0).collect();
        let opposite: Vec<f32> = voice.iter().map(|v| -v).collect();
        let after = |mix: &[f32], voice: &[f32]| {
            let mut gain = Gain::default();
            gain.remove(mix, voice);
            gain.now()
        };
        assert_eq!(after(&loud, &voice), MOST_GAIN);
        assert_eq!(after(&opposite, &voice), 0.0);
        assert_eq!(after(&loud, &[0.0; 800]), 0.0);
    }

    /// Gives back what it heard as the voice, `LATE` samples late.
    struct Echo(VecDeque<f32>);
    const LATE: usize = 1000;
    impl SeparatorSession for Echo {
        fn extract(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
            self.0.extend(samples);
            Ok(self.0.drain(..samples.len()).collect())
        }
        fn delay(&self) -> usize {
            LATE
        }
    }

    fn frame(at: usize, samples: Vec<f32>) -> Arc<AudioChunk> {
        Arc::new(AudioChunk {
            format: AudioFormat::SPEECH,
            samples,
            at: seconds(at),
            segment: None,
            speech: Some(1.0),
        })
    }

    #[test]
    fn lanes_wait_only_for_the_separator_and_line_up_with_the_mix() {
        let echo = Echo(VecDeque::from(vec![0.0; LATE]));
        let mut lifting = Lifting::new(Box::new(echo), Speaker::Person { number: 1 }, ms(0));
        let mix = tone(330.0, 512 * 6);
        let mut sent = Vec::new();
        for (i, samples) in mix.chunks(512).enumerate() {
            lifting.feed(&frame(i * 512, samples.to_vec()));
            lifting.separate(false).unwrap();
            sent.extend(lifting.ready());
            // A frame goes once `LATE` more samples were heard.
            assert_eq!(sent.len(), (512 * (i + 1)).saturating_sub(LATE) / 512);
        }
        lifting.separate(true).unwrap();
        sent.extend(lifting.ready());
        assert_eq!(sent.len(), 6);
        let lane_b: Vec<f32> = sent.iter().flat_map(|l| l.b.clone()).collect();
        assert_eq!(lane_b, mix);
        let rest: f32 = sent[5].a.iter().map(|a| a.abs()).sum();
        assert!(rest / 512.0 < 0.01, "{rest}");
    }

    #[test]
    fn one_voice_goes_to_lane_a_and_a_second_to_lane_b() {
        let said = |talkers: Vec<Talker>| Talkers {
            from: Duration::ZERO,
            to: Duration::from_secs(1),
            talkers,
        };
        let (a, b) = split(&said(vec![talker(1)]));
        assert_eq!((a.talkers, b.talkers), (vec![talker(1)], vec![]));
        let (a, b) = split(&said(vec![talker(2), talker(1)]));
        assert_eq!((a.talkers, b.talkers), (vec![talker(2)], vec![talker(1)]));
        let (a, b) = split(&said(vec![]));
        assert!(a.talkers.is_empty() && b.talkers.is_empty());
        assert_eq!(second(&[talker(1)]), None);
        assert_eq!(second(&[talker(1), talker(2)]), Some(&talker(2)));
    }

    /// Gives the mix back as the voice, at once, but its first call takes `SLOW_ONCE`.
    struct SlowOnce;
    const SLOW_ONCE: Duration = Duration::from_millis(300);
    impl Provider for SlowOnce {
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
    impl VoiceSeparator for SlowOnce {
        fn open(&self, _: &[f32]) -> Result<Box<dyn SeparatorSession>> {
            Ok(Box::new(SlowOnceSession(true)))
        }
    }
    struct SlowOnceSession(bool);
    impl SeparatorSession for SlowOnceSession {
        fn extract(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
            if std::mem::replace(&mut self.0, false) {
                std::thread::sleep(SLOW_ONCE);
            }
            Ok(samples.to_vec())
        }
        fn delay(&self) -> usize {
            0
        }
    }

    /// Where each chunk of one lane begins and ends.
    struct Lane(Arc<std::sync::Mutex<Vec<(Duration, Duration)>>>);
    impl Node for Lane {
        fn name(&self) -> String {
            "lane".into()
        }
        fn accepts(&self) -> &'static [PacketKind] {
            &[PacketKind::Audio]
        }
        fn emits(&self) -> &'static [PacketKind] {
            &[]
        }
        fn handle(&mut self, packet: Packet) -> Result<()> {
            if let Packet::Audio(chunk) = packet {
                self.0.lock().unwrap().push((chunk.at, end(&chunk)));
            }
            Ok(())
        }
    }

    #[test]
    fn lane_b_loses_no_time_when_lifted_audio_comes_too_late() {
        let mut graph = crate::graph::GraphBuilder::default();
        let separate = graph
            .root(Box::new(SeparateNode::new(Arc::new(SlowOnce))))
            .unwrap();
        let (a, b) = (Lane(Arc::default()), Lane(Arc::default()));
        let (a_lane, b_lane) = (a.0.clone(), b.0.clone());
        graph
            .add_from(Box::new(a), &[separate.output(LANE_A)])
            .unwrap();
        graph
            .add_from(Box::new(b), &[separate.output(LANE_B)])
            .unwrap();
        let graph = graph.start(Arc::new(|_, _| {})).unwrap();
        let input = graph.input();
        // In real time; the first lift is so slow its audio passes as it came.
        const FRAME: usize = 512;
        for i in 0..30 {
            input.emit(Packet::Audio(frame(i * FRAME, tone(330.0, FRAME))));
            if i == 9 {
                input.emit(Packet::Talkers(Arc::new(Talkers {
                    from: Duration::ZERO,
                    to: seconds(FRAME * 10),
                    talkers: vec![talker(1), talker(2)],
                })));
            }
            std::thread::sleep(seconds(FRAME));
        }
        graph.finish();
        let (a, b) = (a_lane.lock().unwrap(), b_lane.lock().unwrap());
        assert_eq!(b.first().map(|c| c.0), Some(Duration::ZERO), "{b:?}");
        for pair in b.windows(2) {
            assert_eq!(pair[0].1, pair[1].0, "lane B lost time: {b:?}");
        }
        assert_eq!(b.last().map(|c| c.1), a.last().map(|c| c.1));
    }
}
