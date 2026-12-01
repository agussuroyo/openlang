use std::{
    collections::VecDeque,
    sync::{
        Arc,
        mpsc::{Receiver, Sender, TryRecvError, channel},
    },
    time::{Duration, Instant},
};

use super::{started, voice::Marker};
use crate::{
    Error, Result,
    clock::{Clock, Feed, Inbox},
    domain::*,
    graph::{Emitter, Node},
    ports::*,
    timeline::Timeline,
};

/// Output for the voice that was talking, or the only one.
pub const LANE_A: usize = 0;
/// Output for a second voice talking at the same time.
pub const LANE_B: usize = 1;

/// Each sample's weight in the gain fit, for a time constant of 0.25 s.
const GAIN_MEMORY: f32 = 1.0 - 4.0 / SPEECH_RATE as f32;
/// The most of the lifted voice taken out of the mix.
const MOST_GAIN: f32 = 1.5;
/// Audio kept, so lane B starts where two voices began, though that is known later, up to this
/// long.
const KEEP: Duration = Duration::from_secs(3);
/// Of the audio kept, lane B gets at most this much from before the voice was learnt: enough for
/// the first words, as a voice is known about 0.5 to 1 s after it began.
const BACKLOG: Duration = Duration::from_millis(1500);
/// Separation this far behind real time stops for the rest of the session.
const BEHIND: Duration = Duration::from_secs(1);
/// A lifted piece later than this passes as it came: the mix to lane A, silence to lane B. Kept
/// audio lane A already has is never too late.
const LATEST: Duration = Duration::from_millis(150);
/// Fed to the separator to push its last samples out.
const QUIET: [f32; 1024] = [0.0; 1024];
/// How long the end waits, in all, for a session still opening and the voice it lifts; the rest
/// passes as it came. Short, as the recognizers and translators after it wait too.
const LAST: Duration = Duration::from_secs(1);
/// Audio is due by its steadiest arrival over this long, so a source reopened or a clock that
/// drifts settles again.
const LEAD_WINDOW: Duration = Duration::from_secs(5);

fn end(chunk: &AudioChunk) -> Duration {
    chunk.at + speech_duration(chunk.samples.len())
}

fn silence(frame: &AudioChunk) -> Packet {
    like(frame, vec![0.0; frame.samples.len()], Some(0.0))
}

/// Where the middle of `frame` sits in the session.
fn middle(frame: &AudioChunk) -> Duration {
    frame.at + speech_duration(frame.samples.len() / 2)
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
/// While lifting, both lanes are only as late as the separator. The model loads, each voice is
/// learnt and lifted on threads of their own, so lane A never waits for them. Once a voice is
/// learnt, the audio kept from before (`BACKLOG`) and the live audio are lifted at the same
/// time on two threads: lane B waits once for the kept audio, then hears the live audio lifted
/// meanwhile. The model
/// loads once a second voice is known, so a talk of one never loads it. Lane B's chance of
/// speech is heard again in what was lifted, as the mix's tells nothing about the second voice.
pub struct SeparateNode {
    separator: Arc<dyn VoiceSeparator>,
    detector: Option<Arc<dyn VoiceDetector>>,
    /// Marks lane B's chance of speech, once started.
    lane_b: Option<Marker>,
    /// The first voice known, until a second one starts the opener.
    first_voice: Option<Speaker>,
    opener: Option<Opener>,
    /// The session asked for, while it opens.
    opening: Option<Opening>,
    asked: u64,
    kept: VecDeque<Arc<AudioChunk>>,
    talk: Timeline,
    /// Lane A has every frame that ends at or before this.
    a_until: Duration,
    /// Same for lane B, once it began.
    b_until: Option<Duration>,
    /// Frames that end at or before this were routed by who talks.
    decided: Duration,
    /// Lifts the live audio.
    lifting: Option<Lifter>,
    /// Lifts the audio kept from before the voice was learnt, then ends.
    backlog: Option<Lifter>,
    /// Lane B's live audio, waiting for the kept audio before it.
    after_backlog: Vec<(Arc<AudioChunk>, Packet)>,
    /// Separation failed or fell behind; voices pass as they came for the rest of the session.
    gave_up: bool,
    began: Instant,
    arrivals: Arrivals,
    clock: Clock,
    out: Option<Emitter>,
}

impl SeparateNode {
    /// Without a voice detector, loudness tells lane B's speech.
    pub fn new(
        separator: Arc<dyn VoiceSeparator>,
        detector: Option<Arc<dyn VoiceDetector>>,
    ) -> Self {
        Self::timed(separator, detector, Clock::default())
    }

    fn timed(
        separator: Arc<dyn VoiceSeparator>,
        detector: Option<Arc<dyn VoiceDetector>>,
        clock: Clock,
    ) -> Self {
        Self {
            separator,
            detector,
            lane_b: None,
            first_voice: None,
            opener: None,
            opening: None,
            asked: 0,
            kept: VecDeque::new(),
            talk: Timeline::default(),
            a_until: Duration::ZERO,
            b_until: None,
            decided: Duration::ZERO,
            lifting: None,
            backlog: None,
            after_backlog: Vec::new(),
            gave_up: false,
            began: clock.now(),
            arrivals: Arrivals::default(),
            clock,
            out: None,
        }
    }

    fn hear(&mut self, chunk: Arc<AudioChunk>) -> Result<()> {
        self.arrivals.heard(self.since_began(), end(&chunk));
        self.kept.push_back(chunk.clone());
        self.forget_old()?;
        self.take_lifted()?;
        if let Some(lifter) = self.lifting.as_mut().filter(|l| !l.ending) {
            let busy = lifter.unanswered > 0;
            lifter.feed(&chunk);
            if busy {
                return self.serve_waiting();
            }
            return self.wait_lifted();
        }
        self.send_a(&chunk, Packet::Audio(chunk.clone()))?;
        self.opened()
    }

    fn since_began(&self) -> Duration {
        self.clock.now() - self.began
    }

    /// Audio older than `KEEP` is let go; lane B, once begun, hears it as silence. While a
    /// voice is lifted, audio lane B still waits for is kept.
    fn forget_old(&mut self) -> Result<()> {
        let newest = self.kept.back().map_or(Duration::ZERO, |c| end(c));
        let lane_b = match self.lifts() {
            true => self.b_until.unwrap_or_default(),
            false => Duration::MAX,
        };
        while let Some(old) = self
            .kept
            .front()
            .filter(|c| end(c) + KEEP < newest && end(c) <= lane_b)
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
        self.warm(&said);
        let oldest = self.kept.front().map_or(said.from, |c| c.at);
        self.talk.forget(oldest);
        self.recall(&said);
        self.talk.insert(said);
        self.decide()
    }

    /// A second voice known only now, though it began in frames already routed: those lane B
    /// has not heard yet are routed again, from where it began. Lane A keeps what it got. While
    /// a voice is lifted or its session opens, routing goes on from where it is.
    fn recall(&mut self, said: &Talkers) {
        if self.lifts() || self.opening.is_some() || second(&said.talkers).is_none() {
            return;
        }
        let from = said.from.max(self.b_until.unwrap_or_default());
        self.decided = self.decided.min(from);
    }

    /// Routes every kept frame that who talks is now known for, though none after a second
    /// voice that ended while its session still opens or its last audio is lifted.
    fn decide(&mut self) -> Result<()> {
        let until = self.talk.until().unwrap_or_default();
        let known: Vec<Arc<AudioChunk>> = self
            .kept
            .iter()
            .filter(|c| end(c) > self.decided && end(c) <= until)
            .cloned()
            .collect();
        for frame in known {
            if self.held() {
                return Ok(());
            }
            self.route(&frame)?;
            if self.held() {
                return Ok(());
            }
            self.decided = end(&frame);
        }
        Ok(())
    }

    /// A second voice ended, and lane B still waits for its session or its last audio, or for
    /// the audio kept from before it was learnt.
    fn held(&self) -> bool {
        self.opening.as_ref().is_some_and(|o| o.until.is_some())
            || self.lifting.as_ref().is_some_and(|l| l.ending)
            || self.backlog.is_some()
    }

    fn lifts(&self) -> bool {
        self.lifting.is_some() || self.backlog.is_some()
    }

    fn route(&mut self, frame: &Arc<AudioChunk>) -> Result<()> {
        let second = second(self.talk.at(middle(frame))).cloned();
        if let Some(opening) = &mut self.opening {
            if second.as_ref().map(|t| t.speaker) != Some(opening.speaker) {
                opening.until = Some(frame.at);
            }
            return Ok(());
        }
        if let Some(lifter) = &self.lifting {
            if second.as_ref().map(|t| t.speaker) == Some(lifter.speaker) {
                return Ok(());
            }
            return self.end_lifting();
        }
        match second {
            Some(talker) if !self.gave_up => self.begin(frame, &talker),
            _ => self.quiet_b(frame),
        }
    }

    /// Starts loading the separator once a second voice is known, before it talks over the first.
    fn warm(&mut self, said: &Talkers) {
        if self.opener.is_some() || self.gave_up {
            return;
        }
        for talker in &said.talkers {
            let first = *self.first_voice.get_or_insert(talker.speaker);
            if first != talker.speaker {
                self.opener = Some(Opener::start(self.separator.clone(), &self.clock));
                return;
            }
        }
    }

    /// Asks for a session lifting `talker` from `frame` on; lane A goes on meanwhile.
    fn begin(&mut self, frame: &AudioChunk, talker: &Talker) -> Result<()> {
        self.asked += 1;
        let ask = (self.asked, talker.enrollment.clone());
        let opener = self
            .opener
            .get_or_insert_with(|| Opener::start(self.separator.clone(), &self.clock));
        if opener.asks.send(ask).is_err() {
            return self.give_up(Error::Graph("voice separation stopped".into()));
        }
        self.opening = Some(Opening {
            ask: self.asked,
            speaker: talker.speaker,
            from: frame.at,
            until: None,
        });
        Ok(())
    }

    /// Starts lifting once the session asked for is open. An opener that died while asked never
    /// answers: it is given up on.
    fn opened(&mut self) -> Result<()> {
        while let Some(answer) = self.opener.as_ref().map(|o| o.opened.try_recv()) {
            match answer {
                Ok(answer) => self.answered(answer)?,
                Err(TryRecvError::Disconnected) if self.opening.is_some() => return self.stopped(),
                Err(_) => return Ok(()),
            }
        }
        Ok(())
    }

    /// At the end, the session asked for is waited for, as audio may come faster than real time.
    fn last_opened(&mut self, deadline: Instant) -> Result<()> {
        while let Some(opener) = self.opening.as_ref().and(self.opener.as_ref()) {
            let Ok(answer) = self.clock.recv_until(&opener.opened, deadline) else {
                return Ok(());
            };
            self.answered(answer)?;
        }
        Ok(())
    }

    /// An answer for a session no longer wanted is let go. A second voice that already ended
    /// is lifted whole; the frames after it are routed once it is.
    fn answered(&mut self, (ask, session): Opened) -> Result<()> {
        let Some(opening) = self.opening.take_if(|o| o.ask == ask) else {
            return Ok(());
        };
        match session {
            Ok(session) => self.lift_from(session, &opening),
            Err(e) => {
                self.opening = Some(opening);
                self.give_up(e)?;
                self.decide()
            }
        }
    }

    /// Lifts from where the second voice began, up to `BACKLOG` of the audio kept, which lane
    /// A already has, alongside the live audio from now on.
    fn lift_from(&mut self, session: Box<dyn SeparatorSession>, opening: &Opening) -> Result<()> {
        let newest = self.kept.back().map_or(opening.from, |c| end(c));
        // On a frame's edge, so no frame is cut in two.
        let recent = self
            .kept
            .iter()
            .find(|c| end(c) > newest.saturating_sub(BACKLOG))
            .map_or(opening.from, |c| c.at);
        let from = opening
            .from
            .max(recent)
            .max(self.b_until.unwrap_or_default());
        self.quiet_kept(opening.from, from)?;
        self.b_until.get_or_insert(from);
        let live = match opening.until {
            Some(_) => None,
            None => match session.fork() {
                Ok(live) => Some(live),
                Err(e) => return self.give_up(e),
            },
        };
        let since = self.since_began();
        let mut backlog = Lifter::start(session, opening.speaker, since, &self.clock);
        let until = opening.until.unwrap_or(Duration::MAX);
        for chunk in self.kept.iter().filter(|c| c.at >= from && end(c) <= until) {
            backlog.feed(chunk);
        }
        backlog.end();
        self.backlog = Some(backlog);
        self.lifting = live.map(|live| Lifter::start(live, opening.speaker, since, &self.clock));
        Ok(())
    }

    /// Lifts what was fed to its end; lane A goes on with the mix meanwhile.
    fn end_lifting(&mut self) -> Result<()> {
        self.serve_waiting()?;
        if let Some(lifter) = &mut self.lifting {
            lifter.end();
        }
        Ok(())
    }

    /// Lane A gets the mix of every frame still waiting for the separator.
    fn serve_waiting(&mut self) -> Result<()> {
        let Some(lifter) = &self.lifting else {
            return Ok(());
        };
        let unserved: Vec<Arc<AudioChunk>> = lifter
            .waiting
            .iter()
            .filter(|c| end(c) > self.a_until)
            .cloned()
            .collect();
        for frame in unserved {
            self.send_a(&frame, Packet::Audio(frame.clone()))?;
        }
        Ok(())
    }

    /// Sends on what the separators answered so far.
    fn take_lifted(&mut self) -> Result<()> {
        while let Some(answer) = self.backlog.as_ref().map(|l| l.answers.try_recv()) {
            match answer {
                Ok(answer) => self.backlog_lifted(answer)?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return self.stopped(),
            }
        }
        while let Some(answer) = self.lifting.as_ref().map(|l| l.answers.try_recv()) {
            match answer {
                Ok(answer) => self.lifted(answer)?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return self.stopped(),
            }
        }
        Ok(())
    }

    fn stopped(&mut self) -> Result<()> {
        self.give_up(Error::Graph("voice separation stopped".into()))
    }

    /// Waits for the separator to answer what was fed, though never longer than `LATEST`.
    fn wait_lifted(&mut self) -> Result<()> {
        let deadline = self.clock.now() + LATEST;
        while let Some(lifter) = self.lifting.as_ref().filter(|l| l.unanswered > 0) {
            let Ok(answer) = self.clock.recv_until(&lifter.answers, deadline) else {
                return Ok(());
            };
            self.lifted(answer)?;
        }
        Ok(())
    }

    /// At the end, what was fed is lifted to its end, waited for until `deadline`.
    fn last_lifted(&mut self, deadline: Instant) -> Result<()> {
        if let Some(lifter) = self.lifting.as_mut().filter(|l| !l.ending) {
            lifter.end();
        }
        while let Some(answer) = self
            .backlog
            .as_ref()
            .map(|l| self.clock.recv_until(&l.answers, deadline))
        {
            let Ok(answer) = answer else {
                return self.pass_waiting();
            };
            self.backlog_lifted(answer)?;
        }
        while let Some(answer) = self
            .lifting
            .as_ref()
            .map(|l| self.clock.recv_until(&l.answers, deadline))
        {
            let Ok(answer) = answer else {
                return self.pass_waiting();
            };
            self.lifted(answer)?;
        }
        Ok(())
    }

    /// Lane B gets the kept audio lifted; once all of it is, the live audio lifted meanwhile
    /// follows, and routing goes on.
    fn backlog_lifted(&mut self, answer: Answer) -> Result<()> {
        let Some(backlog) = &mut self.backlog else {
            return Ok(());
        };
        backlog.unanswered -= 1;
        let lifted = match answer {
            Ok(lifted) => lifted,
            Err(e) => return self.give_up(e),
        };
        backlog.waiting.drain(..lifted.len());
        let (done, speaker) = (backlog.unanswered == 0, backlog.speaker);
        for lifted in lifted {
            let b = self.lifted_b(&lifted.chunk, lifted.b, speaker);
            self.send_a(&lifted.chunk, Packet::Audio(lifted.chunk.clone()))?;
            self.send_b(&lifted.chunk, b)?;
        }
        if !done {
            return Ok(());
        }
        self.backlog = None;
        self.send_after_backlog()?;
        self.decide()
    }

    fn send_after_backlog(&mut self) -> Result<()> {
        for (frame, packet) in std::mem::take(&mut self.after_backlog) {
            self.send_b(&frame, packet)?;
        }
        Ok(())
    }

    /// Sends lifted frames on; once the last one is, the frames after it are routed.
    fn lifted(&mut self, answer: Answer) -> Result<()> {
        let Some(lifter) = &mut self.lifting else {
            return Ok(());
        };
        lifter.unanswered -= 1;
        let lifted = match answer {
            Ok(lifted) => lifted,
            Err(e) => return self.give_up(e),
        };
        lifter.waiting.drain(..lifted.len());
        let (since, delay, speaker) = (lifter.since, lifter.delay, lifter.speaker);
        let done = lifter.ending && lifter.unanswered == 0;
        for lifted in lifted {
            // Lane A already has it: only lane B waits, so it is never too late.
            let served = end(&lifted.chunk) <= self.a_until;
            let late = self
                .arrivals
                .late(self.since_began(), end(&lifted.chunk) + delay, since);
            if late > LATEST && !served {
                self.send_a(&lifted.chunk, Packet::Audio(lifted.chunk.clone()))?;
                self.quiet_b(&lifted.chunk)?;
                continue;
            }
            let a = like(&lifted.chunk, lifted.a, lifted.chunk.speech);
            let b = self.lifted_b(&lifted.chunk, lifted.b, speaker);
            self.send_a(&lifted.chunk, a)?;
            self.queue_b(&lifted.chunk, b)?;
        }
        if !done {
            return Ok(());
        }
        self.lifting = None;
        self.decide()
    }

    /// The session still opening is not wanted: lane B hears silence where it would have lifted,
    /// and its answer is let go.
    fn drop_opening(&mut self) -> Result<()> {
        let Some(opening) = self.opening.take() else {
            return Ok(());
        };
        self.quiet_kept(opening.from, opening.until.unwrap_or(Duration::MAX))
    }

    /// Lane B hears silence for the kept frames from `from` to `until`.
    fn quiet_kept(&mut self, from: Duration, until: Duration) -> Result<()> {
        let skipped: Vec<Arc<AudioChunk>> = self
            .kept
            .iter()
            .filter(|c| c.at >= from && end(c) <= until)
            .cloned()
            .collect();
        for frame in skipped {
            self.quiet_b(&frame)?;
        }
        Ok(())
    }

    /// Reported once; what was being separated passes as it came. The model loaded is let go.
    fn give_up(&mut self, error: Error) -> Result<()> {
        self.gave_up = true;
        self.opener = None;
        started(&self.out)?.report(error);
        self.drop_opening()?;
        self.pass_waiting()
    }

    /// Frames still waiting for the separators pass as they came: the mix to lane A, silence to
    /// lane B.
    fn pass_waiting(&mut self) -> Result<()> {
        if let Some(backlog) = self.backlog.take() {
            self.pass(backlog.waiting)?;
        }
        self.send_after_backlog()?;
        if let Some(live) = self.lifting.take() {
            self.pass(live.waiting)?;
        }
        Ok(())
    }

    fn pass(&mut self, frames: VecDeque<Arc<AudioChunk>>) -> Result<()> {
        for chunk in frames {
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

    /// Lane B gets each frame once its chance of speech is heard, a few frames later. Exact
    /// silence, most of lane B, is never speech: the detector does not run on it.
    fn send_b(&mut self, frame: &AudioChunk, packet: Packet) -> Result<()> {
        if self.b_until.is_some_and(|until| end(frame) <= until) {
            return Ok(());
        }
        self.b_until = Some(end(frame));
        let Packet::Audio(chunk) = packet else {
            return Ok(());
        };
        let lane_b = self.lane_b()?;
        let marked = match chunk.samples.iter().all(|s| *s == 0.0) {
            true => lane_b.silence(&chunk),
            false => lane_b.push(&chunk),
        };
        self.emit_b(marked)
    }

    fn emit_b(&self, marked: Vec<Arc<AudioChunk>>) -> Result<()> {
        let out = started(&self.out)?;
        for chunk in marked {
            out.emit_on(LANE_B, Packet::Audio(chunk));
        }
        Ok(())
    }

    fn lane_b(&mut self) -> Result<&mut Marker> {
        self.lane_b
            .as_mut()
            .ok_or_else(|| Error::Graph("node used before start".into()))
    }

    /// The voice lifted for `speaker`, or silence once that voice is known to have stopped.
    fn lifted_b(&self, frame: &AudioChunk, voice: Vec<f32>, speaker: Speaker) -> Packet {
        let middle = middle(frame);
        let known = self.talk.until().is_some_and(|until| middle < until);
        let talks = second(self.talk.at(middle)).map(|t| t.speaker) == Some(speaker);
        if known && !talks {
            return silence(frame);
        }
        like(frame, voice, None)
    }

    /// Lane B gets `packet` once the kept audio before it was lifted.
    fn queue_b(&mut self, frame: &Arc<AudioChunk>, packet: Packet) -> Result<()> {
        if self.backlog.is_none() {
            return self.send_b(frame, packet);
        }
        self.after_backlog.push((frame.clone(), packet));
        Ok(())
    }

    /// Lane B, once begun, hears silence while no second voice talks.
    fn quiet_b(&mut self, frame: &Arc<AudioChunk>) -> Result<()> {
        if self.b_until.is_none() {
            return Ok(());
        }
        self.queue_b(frame, silence(frame))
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
        self.lane_b = Some(Marker::open(self.detector.as_ref(), out.clone()));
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
        let deadline = self.clock.now() + LAST;
        self.last_opened(deadline)?;
        self.drop_opening()?;
        self.last_lifted(deadline)?;
        // Frames routed once the last voice was lifted may have asked for another.
        self.drop_opening()?;
        let marked = self.lane_b()?.flush();
        self.emit_b(marked)
    }
}

/// A session asked for and not open yet.
struct Opening {
    ask: u64,
    speaker: Speaker,
    /// Where the second voice began.
    from: Duration,
    /// Where it ended, when it ended before its session opened.
    until: Option<Duration>,
}

/// A session asked for, and the voice it lifts.
type Ask = (u64, Arc<Vec<f32>>);
type Opened = (u64, Result<Box<dyn SeparatorSession>>);

/// Loads the separator, then opens each session asked for, on its own thread. It ends once the
/// node is gone.
struct Opener {
    asks: Feed<Ask>,
    opened: Receiver<Opened>,
}

impl Opener {
    fn start(separator: Arc<dyn VoiceSeparator>, clock: &Clock) -> Self {
        let (asks, wanted) = clock.channel::<Ask>();
        let (answer, opened) = channel();
        clock.spawn(move || {
            // A model that fails to load fails `open` too, which reports it.
            let _loaded = separator.warm();
            while let Some((ask, enrollment)) = wanted.recv() {
                if answer.send((ask, separator.open(&enrollment))).is_err() {
                    return;
                }
            }
        });
        Self { asks, opened }
    }
}

/// Fed to the lifting thread.
enum Fed {
    Frame(Arc<AudioChunk>),
    /// Lift everything fed, then stop.
    End,
}

/// The frames whose voice became known with one message.
type Answer = Result<Vec<Lifted>>;

/// Lifts one voice on a thread of its own, which ends after `Fed::End`, a failure, or once
/// this is dropped.
struct Lifter {
    speaker: Speaker,
    fed: Feed<Fed>,
    answers: Receiver<Answer>,
    /// Frames fed and not lifted yet, oldest first.
    waiting: VecDeque<Arc<AudioChunk>>,
    /// Messages sent and not answered yet.
    unanswered: usize,
    /// Told to lift everything fed; nothing more is fed.
    ending: bool,
    /// How late the separator gives its voice.
    delay: Duration,
    /// When lifting began, since the node began: audio kept from before is due from then.
    since: Duration,
}

impl Lifter {
    fn start(
        session: Box<dyn SeparatorSession>,
        speaker: Speaker,
        since: Duration,
        clock: &Clock,
    ) -> Self {
        let lifting = Lifting::new(session, clock.clone());
        let delay = lifting.delay;
        let (fed, wanted) = clock.channel();
        let (answer, answers) = channel();
        clock.spawn(move || lifting.run(&wanted, &answer));
        Self {
            speaker,
            fed,
            answers,
            waiting: VecDeque::new(),
            unanswered: 0,
            ending: false,
            delay,
            since,
        }
    }

    fn feed(&mut self, chunk: &Arc<AudioChunk>) {
        self.waiting.push_back(chunk.clone());
        self.send(Fed::Frame(chunk.clone()));
    }

    fn end(&mut self) {
        self.ending = true;
        self.send(Fed::End);
    }

    /// A thread that stopped is noticed by its answers.
    fn send(&mut self, fed: Fed) {
        if self.fed.send(fed).is_ok() {
            self.unanswered += 1;
        }
    }
}

/// One voice lifted out of the mix, and the mix waiting for it.
struct Lifting {
    session: Box<dyn SeparatorSession>,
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
    /// Time spent separating beyond the length of the audio separated.
    behind: Duration,
    clock: Clock,
}

/// One frame of each lane.
struct Lifted {
    chunk: Arc<AudioChunk>,
    a: Vec<f32>,
    b: Vec<f32>,
}

impl Lifting {
    fn new(session: Box<dyn SeparatorSession>, clock: Clock) -> Self {
        Self {
            late: session.delay(),
            delay: speech_duration(session.delay()),
            session,
            frames: VecDeque::new(),
            mix: Vec::new(),
            fed: 0,
            voice: Vec::new(),
            gain: Gain::default(),
            behind: Duration::ZERO,
            clock,
        }
    }

    /// Answers each message, frame by frame so a separator too slow for real time is soon
    /// known, until `Fed::End`, a failure, or the node is gone.
    fn run(mut self, wanted: &Inbox<Fed>, answers: &Sender<Answer>) {
        while let Some(fed) = wanted.recv() {
            let all = match fed {
                Fed::Frame(chunk) => {
                    self.feed(&chunk);
                    false
                }
                Fed::End => true,
            };
            let lifted = self.lift(all);
            let stop = all || lifted.is_err();
            if answers.send(lifted).is_err() || stop {
                return;
            }
        }
    }

    fn feed(&mut self, chunk: &Arc<AudioChunk>) {
        self.frames.push_back(chunk.clone());
        self.mix.extend(&chunk.samples);
    }

    /// Separates what was fed, with `all` to its end, and gives the frames whose voice is known.
    fn lift(&mut self, all: bool) -> Result<Vec<Lifted>> {
        self.separate(all)?;
        if self.behind > BEHIND {
            return Err(Error::Provider(
                "voices talking at once are no longer separated: this computer is too slow".into(),
            ));
        }
        let mut lifted = Vec::new();
        self.ready(&mut lifted);
        Ok(lifted)
    }

    /// Separates what was fed; with `all` also pushes the separator's last samples out.
    fn separate(&mut self, all: bool) -> Result<()> {
        let began = self.clock.now();
        let length = self.mix.len() - self.fed;
        if length > 0 {
            let known = self.voice.len();
            self.session
                .extract(&self.mix[self.fed..], &mut self.voice)?;
            self.fed = self.mix.len();
            self.drop_late(known);
        }
        let mut left = if all { self.session.delay() } else { 0 };
        while left > 0 {
            let quiet = &QUIET[..left.min(QUIET.len())];
            let known = self.voice.len();
            self.session.extract(quiet, &mut self.voice)?;
            self.drop_late(known);
            left -= quiet.len();
        }
        if all {
            self.voice.resize(self.mix.len(), 0.0);
        }
        let took = self.clock.now() - began;
        self.behind = (self.behind + took).saturating_sub(speech_duration(length));
        Ok(())
    }

    /// Drops the separator's silence before the voice from what it added after `known`.
    fn drop_late(&mut self, known: usize) {
        let skip = self.late.min(self.voice.len() - known);
        self.late -= skip;
        self.voice.drain(known..known + skip);
    }

    /// Adds the frames whose voice is known to `lifted`. Each lane's samples are its own, as
    /// they go on in packets.
    fn ready(&mut self, lifted: &mut Vec<Lifted>) {
        while let Some(length) = self.frames.front().map(|c| c.samples.len()) {
            if self.voice.len() < length {
                return;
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
    }
}

/// Tells how late audio is handled, against real time. Audio may come faster than real time, as
/// from a recording, so each frame is due by the earliest arrival seen over `LEAD_WINDOW`
/// before it. Audio time counts samples, so it falls behind real time when the source reopens,
/// samples are lost or the clocks drift: the window lets that settle.
#[derive(Default)]
struct Arrivals {
    /// Where each recent frame ends and when it was due, in seconds since the node began.
    due: VecDeque<(Duration, f64)>,
    /// Real time minus where the audio heard ends, over `LEAD_WINDOW`; each one less than all
    /// after it, so the first is the least.
    leads: VecDeque<(Duration, f64)>,
}

impl Arrivals {
    /// Audio ending at `end` arrived `now`, both since the node began.
    fn heard(&mut self, now: Duration, end: Duration) {
        let lead = now.as_secs_f64() - end.as_secs_f64();
        while self.leads.back().is_some_and(|(_, l)| *l >= lead) {
            self.leads.pop_back();
        }
        self.leads.push_back((end, lead));
        while self
            .leads
            .front()
            .is_some_and(|(e, _)| *e + LEAD_WINDOW < end)
        {
            self.leads.pop_front();
        }
        let least = self.leads.front().map_or(lead, |(_, l)| *l);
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
    use std::sync::Mutex;

    use super::*;
    use crate::progress::Progress;
    use crate::{graph::Probe, voice::SPEAKING};

    fn tone(hz: f32, length: usize) -> Vec<f32> {
        (0..length)
            .map(|i| (i as f32 * hz * std::f32::consts::TAU / SPEECH_RATE as f32).sin())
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
        let (one, two) = (tone(220.0, SPEECH_RATE * 2), tone(330.0, SPEECH_RATE * 2));
        let mix: Vec<f32> = one.iter().zip(&two).map(|(a, b)| a + 0.8 * b).collect();
        let mut gain = Gain::default();
        let rest = gain.remove(&mix, &two);
        assert!((gain.now() - 0.8).abs() < 0.01, "{}", gain.now());
        let last = SPEECH_RATE..SPEECH_RATE * 2;
        let left: f32 = rest[last.clone()]
            .iter()
            .zip(&one[last])
            .map(|(r, o)| (r - o).abs())
            .sum();
        assert!(left / (SPEECH_RATE as f32) < 0.01, "{left}");
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn audio_is_late_by_how_far_it_fell_behind_its_steadiest_arrival() {
        let mut arrivals = Arrivals::default();
        assert_eq!(arrivals.late(ms(500), ms(0), ms(0)), ms(0));
        arrivals.heard(ms(1100), ms(1000));
        arrivals.heard(ms(1132), ms(1032));
        assert_eq!(arrivals.late(ms(1150), ms(1032), ms(0)), ms(18));
        // Held up 300 ms: what it needed came at 1.164 s.
        arrivals.heard(ms(1464), ms(1064));
        assert_eq!(arrivals.late(ms(1464), ms(1064), ms(0)), ms(300));
        // Kept audio lifted late, but only due since lifting began.
        assert_eq!(arrivals.late(ms(1480), ms(1000), ms(1460)), ms(20));
    }

    #[test]
    fn a_recording_faster_than_real_time_is_never_late() {
        let mut arrivals = Arrivals::default();
        arrivals.heard(ms(1), ms(32));
        arrivals.heard(ms(2), ms(64));
        arrivals.heard(ms(3), ms(4000));
        // What it needed came at 2 ms.
        assert!(arrivals.late(ms(10), ms(64), ms(0)) <= ms(8));
    }

    #[test]
    fn a_gap_in_the_audio_is_late_only_until_the_lead_settles() {
        let heard = |arrivals: &mut Arrivals, from: u64, to: u64, gap: u64| {
            for t in (from..to).step_by(32) {
                arrivals.heard(ms(t + gap + 100), ms(t));
            }
        };
        let mut arrivals = Arrivals::default();
        heard(&mut arrivals, 0, 2000, 0);
        // The source reopened: audio time 500 ms behind real time from here.
        heard(&mut arrivals, 2000, 3000, 500);
        assert!(arrivals.late(ms(3500 + 100), ms(2968), ms(0)) >= ms(400));
        let later = 2000 + LEAD_WINDOW.as_millis() as u64 + 500;
        heard(&mut arrivals, 3000, later, 500);
        let end = 2000 + LEAD_WINDOW.as_millis() as u64 + 468;
        assert!(arrivals.late(ms(end + 500 + 100), ms(end), ms(0)) < LATEST);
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
        fn extract(&mut self, samples: &[f32], voice: &mut Vec<f32>) -> Result<()> {
            self.0.extend(samples);
            voice.extend(self.0.drain(..samples.len()));
            Ok(())
        }
        fn delay(&self) -> usize {
            LATE
        }
        fn fork(&self) -> Result<Box<dyn SeparatorSession>> {
            Ok(Box::new(Echo(VecDeque::from(vec![0.0; LATE]))))
        }
    }

    fn frame(at: usize, samples: Vec<f32>) -> Arc<AudioChunk> {
        Arc::new(AudioChunk {
            format: AudioFormat::SPEECH,
            samples,
            at: speech_duration(at),
            segment: None,
            speech: Some(1.0),
        })
    }

    #[test]
    fn lanes_wait_only_for_the_separator_and_line_up_with_the_mix() {
        let echo = Echo(VecDeque::from(vec![0.0; LATE]));
        let mut lifting = Lifting::new(Box::new(echo), Clock::default());
        let mix = tone(330.0, 512 * 6);
        let mut sent = Vec::new();
        for (i, samples) in mix.chunks(512).enumerate() {
            lifting.feed(&frame(i * 512, samples.to_vec()));
            lifting.separate(false).unwrap();
            lifting.ready(&mut sent);
            // A frame goes once `LATE` more samples were heard.
            assert_eq!(sent.len(), (512 * (i + 1)).saturating_sub(LATE) / 512);
        }
        lifting.separate(true).unwrap();
        lifting.ready(&mut sent);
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

    /// Gives the mix back as the voice, at once, but opening takes `open` and each session's
    /// first call `first`.
    struct Slow {
        open: Duration,
        first: Duration,
        clock: Clock,
    }
    impl Provider for Slow {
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
        fn prepare(&self, _: &Job, _: &Progress) -> Result<()> {
            Ok(())
        }
    }
    impl VoiceSeparator for Slow {
        fn open(&self, _: &[f32]) -> Result<Box<dyn SeparatorSession>> {
            self.clock.sleep(self.open);
            Ok(Box::new(SlowSession {
                first: Some(self.first),
                clock: self.clock.clone(),
            }))
        }
    }
    struct SlowSession {
        first: Option<Duration>,
        clock: Clock,
    }
    impl SeparatorSession for SlowSession {
        fn extract(&mut self, samples: &[f32], voice: &mut Vec<f32>) -> Result<()> {
            if let Some(wait) = self.first.take() {
                self.clock.sleep(wait);
            }
            voice.extend(samples);
            Ok(())
        }
        fn delay(&self) -> usize {
            0
        }
        fn fork(&self) -> Result<Box<dyn SeparatorSession>> {
            Ok(Box::new(SlowSession {
                first: self.first,
                clock: self.clock.clone(),
            }))
        }
    }

    /// One chunk a lane got, and when since playing began.
    #[derive(Debug)]
    struct Heard {
        at: Duration,
        end: Duration,
        when: Duration,
        sound: bool,
        speech: Option<f32>,
    }

    type Lanes = Arc<Mutex<[Vec<Heard>; 2]>>;

    /// Dates what each lane got since it was last looked at.
    fn record(probe: &Probe, lanes: &Lanes, when: Duration) {
        let mut lanes = lanes.lock().unwrap();
        for (output, lane) in lanes.iter_mut().enumerate() {
            for packet in probe.take(output) {
                let Packet::Audio(chunk) = packet else {
                    continue;
                };
                lane.push(Heard {
                    at: chunk.at,
                    end: end(&chunk),
                    when,
                    sound: chunk.samples.iter().any(|s| *s != 0.0),
                    speech: chunk.speech,
                });
            }
        }
    }

    /// Feeds the node on this thread as a capture does, against a manual clock: the separator's
    /// work takes the time it is given, however busy the machine is.
    struct Player {
        node: SeparateNode,
        clock: Clock,
        began: Instant,
        /// When the next frame comes.
        due: Instant,
        probe: Arc<Probe>,
        lanes: Lanes,
        reports: Arc<Mutex<Vec<Duration>>>,
    }

    /// What each lane got, when each report came, and how long the end took.
    struct Played {
        a: Vec<Heard>,
        b: Vec<Heard>,
        reports: Vec<Duration>,
        ending: Duration,
    }

    impl Player {
        fn new<S: VoiceSeparator + 'static>(separator: impl FnOnce(&Clock) -> S) -> Self {
            let clock = Clock::manual();
            let began = clock.now();
            let reports: Arc<Mutex<Vec<Duration>>> = Arc::default();
            let (reported, now) = (reports.clone(), clock.clone());
            let (probe, out) = Probe::new(
                2,
                Arc::new(move |_: &str, _| reported.lock().unwrap().push(now.now() - began)),
            );
            let (probe, lanes) = (Arc::new(probe), Lanes::default());
            let (seen, heard) = (probe.clone(), lanes.clone());
            clock.on_advance(move |now| record(&seen, &heard, now - began));
            let separator = Arc::new(separator(&clock));
            let mut node = SeparateNode::timed(separator, None, clock.clone());
            node.start(out).unwrap();
            Self {
                node,
                clock,
                began,
                due: began,
                probe,
                lanes,
                reports,
            }
        }

        /// Plays `frames` in real time; each `Talkers` comes after the frame given with it.
        /// After `pause`'s frame real time goes on its gap longer than the audio, as when the
        /// source reopens.
        fn play(
            &mut self,
            frames: std::ops::Range<usize>,
            told: &[(usize, Talkers)],
            pause: Option<(usize, Duration)>,
        ) {
            for i in frames {
                let audio = frame(i * FRAME, tone(330.0, FRAME));
                self.node.handle(Packet::Audio(audio)).unwrap();
                for (_, said) in told.iter().filter(|(after, _)| *after == i) {
                    let said = Packet::Talkers(Arc::new(said.clone()));
                    self.node.handle(said).unwrap();
                }
                self.due += speech_duration(FRAME);
                if let Some((_, gap)) = pause.filter(|(after, _)| *after == i) {
                    self.due += gap;
                }
                self.clock.advance_to(self.due);
            }
        }

        fn end(mut self) -> Played {
            let ending = self.clock.now();
            self.node.finish().unwrap();
            let ended = self.clock.now();
            record(&self.probe, &self.lanes, ended - self.began);
            let [a, b] = std::mem::take(&mut *self.lanes.lock().unwrap());
            let reports = std::mem::take(&mut *self.reports.lock().unwrap());
            Played {
                a,
                b,
                reports,
                ending: ended - ending,
            }
        }
    }

    /// Plays `frames`; each `Talkers` comes after the frame given with it.
    fn play<S: VoiceSeparator + 'static>(
        separator: impl FnOnce(&Clock) -> S,
        frames: usize,
        told: &[(usize, Talkers)],
    ) -> Played {
        let mut player = Player::new(separator);
        player.play(0..frames, told, None);
        player.end()
    }

    /// Plays 30 frames; after the tenth, two voices are known to talk since the start.
    fn two_voices<S: VoiceSeparator + 'static>(separator: impl FnOnce(&Clock) -> S) -> Played {
        play(separator, 30, &[(9, said(0, 10, &[1, 2]))])
    }

    const FRAME: usize = 512;

    /// Who talks from frame `from` to frame `to`.
    fn said(from: usize, to: usize, numbers: &[u8]) -> Talkers {
        Talkers {
            from: speech_duration(from * FRAME),
            to: speech_duration(to * FRAME),
            talkers: numbers.iter().map(|&n| talker(n)).collect(),
        }
    }

    fn assert_no_time_lost(lane: &[Heard]) {
        for pair in lane.windows(2) {
            assert_eq!(pair[0].end, pair[1].at, "a lane lost time: {lane:?}");
        }
    }

    /// The longest lane A went without a frame.
    fn longest_wait(a: &[Heard]) -> Duration {
        let waits = a.windows(2).map(|pair| pair[1].when - pair[0].when);
        waits.max().unwrap()
    }

    #[test]
    fn lane_b_loses_no_time_when_lifted_audio_comes_too_late() {
        let mut player = Player::new(|clock| Slow {
            open: Duration::ZERO,
            first: Duration::from_millis(300),
            clock: clock.clone(),
        });
        // The live lift of frame 11 takes 300 ms; after a pause, it comes before frame 12, late.
        let pause = Some((11, Duration::from_millis(500)));
        player.play(0..30, &[(9, said(0, 10, &[1, 2]))], pause);
        let Played { a, b, .. } = player.end();
        let late = b.iter().find(|c| !c.sound).map(|c| c.at);
        assert_eq!(late, Some(speech_duration(11 * FRAME)), "{b:?}");
        assert_eq!(b.first().map(|c| c.at), Some(Duration::ZERO), "{b:?}");
        assert_no_time_lost(&b);
        assert_eq!(b.last().map(|c| c.end), a.last().map(|c| c.end));
    }

    /// Gives `voice` of the mix back as the voice; learning a voice takes `open`, and separating
    /// takes `pace` of the audio's length, as a real model does.
    struct Paced {
        open: Duration,
        pace: f64,
        voice: f32,
        clock: Clock,
    }
    impl Provider for Paced {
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
        fn prepare(&self, _: &Job, _: &Progress) -> Result<()> {
            Ok(())
        }
    }
    impl VoiceSeparator for Paced {
        fn open(&self, _: &[f32]) -> Result<Box<dyn SeparatorSession>> {
            self.clock.sleep(self.open);
            Ok(Box::new(PacedSession(
                self.pace,
                self.voice,
                self.clock.clone(),
            )))
        }
    }
    struct PacedSession(f64, f32, Clock);
    impl SeparatorSession for PacedSession {
        fn extract(&mut self, samples: &[f32], voice: &mut Vec<f32>) -> Result<()> {
            self.2.sleep(speech_duration(samples.len()).mul_f64(self.0));
            voice.extend(samples.iter().map(|s| s * self.1));
            Ok(())
        }
        fn delay(&self) -> usize {
            0
        }
        fn fork(&self) -> Result<Box<dyn SeparatorSession>> {
            Ok(Box::new(PacedSession(self.0, self.1, self.2.clone())))
        }
    }

    fn paced(clock: &Clock) -> Paced {
        Paced {
            open: Duration::from_millis(200),
            pace: 0.25,
            voice: 1.0,
            clock: clock.clone(),
        }
    }

    #[test]
    fn lane_b_hears_the_second_voice_from_where_it_began_after_a_long_catch_up() {
        // A second voice since frame 16, known at 2 s: 1.5 s kept take 0.4 s to separate.
        let b = play(paced, 90, &[(61, said(16, 62, &[1, 2]))]).b;
        let began = speech_duration(16 * FRAME);
        let backlog: Vec<&Heard> = b
            .iter()
            .filter(|c| c.at >= began && c.end <= Duration::from_secs(2))
            .collect();
        assert!(!backlog.is_empty(), "{b:?}");
        assert!(backlog.iter().all(|c| c.sound), "silent: {backlog:?}");
        assert_no_time_lost(&b);
    }

    /// Opening a session panics.
    struct Broken;
    impl Provider for Broken {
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
        fn prepare(&self, _: &Job, _: &Progress) -> Result<()> {
            Ok(())
        }
    }
    impl VoiceSeparator for Broken {
        fn open(&self, _: &[f32]) -> Result<Box<dyn SeparatorSession>> {
            panic!("the separator broke")
        }
    }

    #[test]
    fn a_separator_that_dies_while_opening_is_reported_once() {
        let played = two_voices(|_| Broken);
        assert_eq!(played.reports.len(), 1, "{:?}", played.reports);
        assert_no_time_lost(&played.a);
        let heard = played.a.last().map(|c| c.end);
        assert_eq!(heard, Some(speech_duration(30 * FRAME)));
    }

    /// Loads, though no voice opens; tells when the model loaded is let go.
    struct Unopened(LetGo);
    #[derive(Clone)]
    struct LetGo(Arc<Mutex<Option<Instant>>>, Clock);
    impl Drop for LetGo {
        fn drop(&mut self) {
            let now = self.1.now();
            self.0.lock().unwrap().get_or_insert(now);
        }
    }
    impl Provider for Unopened {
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
        fn prepare(&self, _: &Job, _: &Progress) -> Result<()> {
            Ok(())
        }
    }
    impl VoiceSeparator for Unopened {
        fn warm(&self) -> Result<Warm> {
            Ok(Box::new(self.0.clone()))
        }
        fn open(&self, _: &[f32]) -> Result<Box<dyn SeparatorSession>> {
            Err(Error::Provider("no voice".into()))
        }
    }

    #[test]
    fn the_model_is_let_go_once_separation_gives_up() {
        let let_go = Arc::default();
        let mut player = Player::new(|clock| Unopened(LetGo(Arc::clone(&let_go), clock.clone())));
        // Two voices again after giving up load nothing.
        let told = [(9, said(0, 10, &[1, 2])), (29, said(10, 30, &[1, 2]))];
        player.play(0..40, &told, None);
        let began = player.began;
        let let_go = let_go.lock().unwrap().expect("the model stays loaded");
        let reports = player.end().reports;
        assert_eq!(reports, [let_go - began]);
    }

    #[test]
    fn separation_slower_than_real_time_gives_up_once_and_the_mix_goes_on() {
        // Lifting takes 1.3 times the audio: about 5 s in, it is more than `BEHIND` late.
        let told: Vec<(usize, Talkers)> = (0..244)
            .step_by(16)
            .map(|f| (f + 15, said(f, f + 16, &[1, 2])))
            .collect();
        let slow = |clock: &Clock| Paced {
            pace: 1.3,
            ..paced(clock)
        };
        let Played { a, b, reports, .. } = play(slow, 260, &told);
        let [gave_up] = reports[..] else {
            panic!("{reports:?}")
        };
        assert_no_time_lost(&a);
        assert_no_time_lost(&b);
        assert!(
            longest_wait(&a) <= LATEST,
            "lane A waited {:?}",
            longest_wait(&a)
        );
        assert!(b.iter().any(|c| c.sound), "nothing lifted: {b:?}");
        // Lane B never gets a lifted frame lane A did not have when separation stopped.
        let lifted_until = a
            .iter()
            .filter(|c| c.when <= gave_up)
            .map(|c| c.end)
            .max()
            .unwrap_or_default();
        let after: Vec<&Heard> = b.iter().filter(|c| c.at >= lifted_until).collect();
        assert!(after.len() > 30, "gave up too late: {b:?}");
        assert!(after.iter().all(|c| !c.sound), "lifted after: {after:?}");
    }

    /// As measured: VoxLock learns a voice in about 375 ms and lifts at 0.55 to 0.73 of real time.
    fn voxlock(pace: f64) -> impl FnOnce(&Clock) -> Paced {
        move |clock| Paced {
            open: Duration::from_millis(375),
            pace,
            voice: 1.0,
            clock: clock.clone(),
        }
    }

    /// A second voice since frame 30, known at 2 s (frame 61), then all along: about 1.4 s kept
    /// to lift once the voice is learnt. Returns how late lane B is against real time at its
    /// first lifted frame and 2 s after the voice was known, and where it is live again.
    fn lane_b_lag(pace: f64) -> (Duration, Duration, Duration) {
        let mut told = vec![(61, said(30, 62, &[1, 2]))];
        told.extend(
            (62..190)
                .step_by(16)
                .map(|f| (f + 15, said(f, f + 16, &[1, 2]))),
        );
        let Played { a, b, .. } = play(voxlock(pace), 200, &told);
        assert_no_time_lost(&a);
        assert!(
            longest_wait(&a) <= LATEST,
            "lane A waited {:?}",
            longest_wait(&a)
        );
        let (began, ended) = (speech_duration(30 * FRAME), speech_duration(190 * FRAME));
        let second: Vec<&Heard> = b
            .iter()
            .filter(|c| c.at >= began && c.end <= ended)
            .collect();
        assert!(second.len() > 150, "{b:?}");
        assert!(second.iter().all(|c| c.sound), "silent: {second:?}");
        assert_no_time_lost(&b);
        // Real time from lane A's first frame, which waits for nothing.
        let lag = |c: &Heard| c.when.saturating_sub(a[0].when + (c.end - a[0].end));
        let later = speech_duration(62 * FRAME) + Duration::from_secs(2);
        let after = b.iter().find(|c| c.end >= later).unwrap();
        let live = second.iter().find(|c| lag(c) < LATEST).unwrap();
        (lag(second[0]), lag(after), live.end)
    }

    #[test]
    fn separation_goes_on_after_a_gap_in_the_audio() {
        let told: Vec<(usize, Talkers)> = (0..230)
            .step_by(16)
            .map(|f| (f + 15, said(f, f + 16, &[1, 2])))
            .collect();
        let mut player = Player::new(paced);
        player.play(0..230, &told, Some((40, Duration::from_millis(500))));
        let b = player.end().b;
        let last: Vec<&Heard> = b
            .iter()
            .filter(|c| {
                c.at >= speech_duration(200 * FRAME) && c.end <= speech_duration(224 * FRAME)
            })
            .collect();
        assert!(!last.is_empty(), "{b:?}");
        assert!(last.iter().all(|c| c.sound), "silent: {last:?}");
    }

    #[test]
    fn lane_b_is_live_soon_after_a_second_voice_is_learnt() {
        for pace in [0.55, 0.73] {
            let (first, after, live) = lane_b_lag(pace);
            println!(
                "at {pace}: lane B {first:?} late at first, {after:?} 2 s on, live at {live:?}"
            );
            assert!(after < LATEST, "{after:?}");
        }
    }

    /// Counts its loads; lifting gives the mix back as the voice.
    struct Counted(Arc<std::sync::atomic::AtomicUsize>);
    impl Provider for Counted {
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
        fn prepare(&self, _: &Job, _: &Progress) -> Result<()> {
            Ok(())
        }
    }
    impl VoiceSeparator for Counted {
        fn warm(&self) -> Result<Warm> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Box::new(()))
        }
        fn open(&self, _: &[f32]) -> Result<Box<dyn SeparatorSession>> {
            Ok(Box::new(SlowSession {
                first: None,
                clock: Clock::default(),
            }))
        }
    }

    #[test]
    fn the_separator_loads_only_once_a_second_voice_is_known() {
        let loads = |told: &[(usize, Talkers)]| {
            let count = Arc::default();
            let counted = Counted(Arc::clone(&count));
            play(|_| counted, 20, told);
            count.load(std::sync::atomic::Ordering::SeqCst)
        };
        let alone = [(9, said(0, 10, &[1])), (19, said(10, 20, &[1]))];
        assert_eq!(loads(&alone), 0);
        // Taking turns, never at once; the model loads while audio goes on.
        let turns = [(5, said(0, 6, &[1])), (9, said(6, 10, &[2]))];
        assert_eq!(loads(&turns), 1);
    }

    #[test]
    fn a_second_voice_known_late_is_lifted_from_where_it_began() {
        // First one voice is heard up to frame 40; a later look finds a second since frame 20.
        let told = [(39, said(0, 40, &[1])), (55, said(20, 56, &[1, 2]))];
        let b = play(paced, 80, &told).b;
        let first = b.iter().find(|c| c.sound).map(|c| c.at);
        assert_eq!(first, Some(speech_duration(20 * FRAME)), "{b:?}");
        assert_no_time_lost(&b);
    }

    #[test]
    fn lane_b_loses_no_frame_when_the_audio_kept_is_cut() {
        // Each second voice is known about 1.9 s after it began, more than `BACKLOG`.
        let told = [
            (9, said(0, 10, &[1])),
            (69, said(10, 70, &[1, 2])),
            (89, said(70, 90, &[1])),
            (149, said(90, 150, &[1, 2])),
            (169, said(150, 170, &[1])),
        ];
        let b = play(paced, 175, &told).b;
        assert_no_time_lost(&b);
        let heard = b.last().map_or(Duration::ZERO, |c| c.end);
        assert!(heard >= speech_duration(170 * FRAME), "{b:?}");
    }

    #[test]
    fn lane_b_hears_no_speech_where_the_lifted_voice_is_faint() {
        // The mix has speech all along; the voice lifted is near silence.
        let faint = |clock: &Clock| Paced {
            voice: 0.001,
            ..paced(clock)
        };
        let b = play(faint, 60, &[(29, said(0, 30, &[1, 2]))]).b;
        assert!(b.iter().any(|c| c.sound), "nothing lifted: {b:?}");
        let speech = b.iter().filter(|c| c.speech.is_some_and(|s| s >= SPEAKING));
        assert_eq!(speech.count(), 0, "{b:?}");
    }

    #[test]
    fn the_end_waits_at_most_a_second_for_a_voice_still_learnt() {
        let played = play(
            |clock| Slow {
                open: Duration::from_secs(4),
                first: Duration::ZERO,
                clock: clock.clone(),
            },
            20,
            &[(9, said(0, 10, &[1, 2]))],
        );
        assert_eq!(played.ending, LAST);
    }

    #[test]
    fn lane_a_never_waits_for_a_voice_to_be_learnt() {
        let Played { a, b, .. } = two_voices(|clock| Slow {
            open: Duration::from_secs(1),
            first: Duration::ZERO,
            clock: clock.clone(),
        });
        assert_no_time_lost(&a);
        assert_eq!(longest_wait(&a), speech_duration(FRAME), "{a:?}");
        // The kept audio since the second voice began is still lifted.
        assert_eq!(b.first().map(|c| c.at), Some(Duration::ZERO), "{b:?}");
        assert!(b.iter().any(|c| c.sound), "nothing lifted: {b:?}");
        assert_no_time_lost(&b);
    }
}
