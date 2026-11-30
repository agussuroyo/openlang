//! Thin graph nodes around the ports.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{Sender, channel},
    },
    time::{Duration, Instant},
};

use crate::{
    Error, Result,
    auto_language::{AutoLanguage, Detection, needs_detector},
    clauses::Clauses,
    domain::*,
    graph::{Emitter, Node, QueuePolicy, lock},
    ports::*,
    voice::{Framer, Heard},
};

fn started(out: &Option<Emitter>) -> Result<&Emitter> {
    out.as_ref()
        .ok_or_else(|| Error::Graph("node used before start".into()))
}

pub struct TransformNode {
    transform: Box<dyn AudioTransform>,
    out: Option<Emitter>,
}

impl TransformNode {
    pub fn new(transform: Box<dyn AudioTransform>) -> Self {
        Self {
            transform,
            out: None,
        }
    }

    fn send(&self, chunk: Option<AudioChunk>) -> Result<()> {
        if let Some(c) = chunk {
            started(&self.out)?.emit(Packet::Audio(Arc::new(c)));
        }
        Ok(())
    }
}

impl Node for TransformNode {
    fn name(&self) -> String {
        "transform".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn start(&mut self, out: Emitter) -> Result<()> {
        self.out = Some(out);
        Ok(())
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        if let Packet::Audio(chunk) = packet {
            let converted = self.transform.process(&chunk)?;
            self.send(converted)?;
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        let rest = self.transform.flush()?;
        self.send(rest)
    }
}

/// Lifts voices out of music and effects. A failing enhancer is reported once; the audio then
/// passes as it came.
pub struct EnhanceNode {
    enhancer: Arc<dyn Enhancer>,
    session: Option<Box<dyn EnhanceSession>>,
    /// Audio given to the session and not returned yet, sent on as it came if the session fails.
    held: VecDeque<f32>,
    /// Where the next sample sits in the session.
    at: Option<Duration>,
    out: Option<Emitter>,
}

impl EnhanceNode {
    pub fn new(enhancer: Arc<dyn Enhancer>) -> Self {
        Self {
            enhancer,
            session: None,
            held: VecDeque::new(),
            at: None,
            out: None,
        }
    }

    fn send(&mut self, samples: Vec<f32>) -> Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        let format = self.enhancer.format();
        let at = self.at.unwrap_or_default();
        self.at = Some(
            at + Duration::from_secs_f64(samples.len() as f64 / f64::from(format.sample_rate)),
        );
        started(&self.out)?.emit(Packet::Audio(Arc::new(AudioChunk {
            format,
            samples,
            at,
            segment: None,
            speech: None,
        })));
        Ok(())
    }

    /// The enhanced audio, or after a failure, which is reported once, the audio it still held
    /// and then all audio as it came.
    fn lift(
        &mut self,
        result: impl FnOnce(&mut dyn EnhanceSession) -> Result<Vec<f32>>,
        raw: &[f32],
    ) -> Result<Vec<f32>> {
        let Some(session) = self.session.as_deref_mut() else {
            return Ok(raw.to_vec());
        };
        self.held.extend(raw);
        match result(session) {
            Ok(samples) => {
                self.held.drain(..samples.len().min(self.held.len()));
                Ok(samples)
            }
            Err(e) => {
                self.session = None;
                started(&self.out)?.report(e);
                Ok(self.held.drain(..).collect())
            }
        }
    }
}

impl Node for EnhanceNode {
    fn name(&self) -> String {
        "enhance".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn start(&mut self, out: Emitter) -> Result<()> {
        match self.enhancer.open() {
            Ok(session) => self.session = Some(session),
            Err(e) => out.report(e),
        }
        self.out = Some(out);
        Ok(())
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        if let Packet::Audio(chunk) = packet {
            self.at.get_or_insert(chunk.at);
            let samples = self.lift(|s| s.process(&chunk.samples), &chunk.samples)?;
            self.send(samples)?;
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        let rest = self.lift(|s| s.flush(), &[])?;
        self.send(rest)
    }
}

/// Marks each frame of speech audio with its chance of speech, for every recognizer after it.
pub struct VoiceNode {
    detector: Option<Arc<dyn VoiceDetector>>,
    framer: Framer,
    /// Where the next frame sits in the session.
    at: Option<Duration>,
    out: Option<Emitter>,
}

impl VoiceNode {
    /// Without a detector, loudness decides.
    pub fn new(detector: Option<Arc<dyn VoiceDetector>>) -> Self {
        Self {
            detector,
            framer: Framer::energy(),
            at: None,
            out: None,
        }
    }

    fn send(&mut self, heard: Vec<Heard>) -> Result<()> {
        let out = started(&self.out)?;
        let rate = f64::from(AudioFormat::SPEECH.sample_rate);
        for (samples, chance) in heard {
            let at = self.at.unwrap_or_default();
            self.at = Some(at + Duration::from_secs_f64(samples.len() as f64 / rate));
            out.emit(Packet::Audio(Arc::new(AudioChunk {
                format: AudioFormat::SPEECH,
                samples,
                at,
                segment: None,
                speech: Some(chance),
            })));
        }
        Ok(())
    }

    /// A failed detector is reported once; loudness decides for the rest of the session.
    fn heard(&mut self, result: Result<Vec<Heard>>) -> Result<()> {
        let heard = match result {
            Ok(heard) => heard,
            Err(e) => {
                started(&self.out)?.report(e);
                self.framer.fall_back()
            }
        };
        self.send(heard)
    }
}

impl Node for VoiceNode {
    fn name(&self) -> String {
        "voice".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn start(&mut self, out: Emitter) -> Result<()> {
        if let Some(detector) = &self.detector {
            match detector.open() {
                Ok(session) => self.framer = Framer::new(session),
                Err(e) => out.report(e),
            }
        }
        self.out = Some(out);
        Ok(())
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        if let Packet::Audio(chunk) = packet {
            self.at.get_or_insert(chunk.at);
            let heard = self.framer.push(&chunk.samples);
            self.heard(heard)?;
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        let heard = self.framer.flush();
        self.heard(heard)
    }
}

/// Gives provider updates a stable identity, so no provider has to manage segments itself.
struct Segmenter {
    id: SegmentId,
    revision: u32,
    origin: Origin,
    language: String,
    offset: Option<Duration>,
    /// Text of the last partial, to close the segment when its final comes back empty.
    last: String,
}

impl Segmenter {
    /// An empty final ends the utterance: a shown partial becomes final, otherwise nothing shows.
    fn close(&mut self, u: SttUpdate) -> Option<Transcript> {
        if self.revision == 0 {
            return None;
        }
        let text = std::mem::take(&mut self.last);
        Some(self.transcript(SttUpdate { text, ..u }))
    }

    fn transcript(&mut self, u: SttUpdate) -> Transcript {
        let offset = self.offset.unwrap_or_default();
        let t = Transcript {
            segment: Segment {
                id: self.id,
                revision: self.revision,
                origin: self.origin,
                start: offset + u.start,
                end: offset + u.end,
                is_final: u.is_final,
            },
            language: u.language.unwrap_or_else(|| self.language.clone()),
            text: u.text,
        };
        self.revision += 1;
        if u.is_final {
            self.id = SegmentId::new();
            self.revision = 0;
            self.last.clear();
        } else {
            self.last.clone_from(&t.text);
        }
        t
    }
}

pub struct SttNode {
    providers: Vec<(Arc<dyn SpeechToText>, Job)>,
    detection: Option<Detection>,
    segmenter: Arc<Mutex<Segmenter>>,
    session: Option<Box<dyn SttSession>>,
    out: Option<Emitter>,
    /// The last push failed and was reported, so the same trouble is not reported again.
    push_failed: bool,
}

impl SttNode {
    /// Providers are tried in order until one opens. `detection` serves those that cannot detect.
    pub fn new(
        providers: Vec<(Arc<dyn SpeechToText>, Job)>,
        detection: Option<Detection>,
        origin: Origin,
    ) -> Self {
        let language = providers
            .first()
            .and_then(|(_, j)| j.source.clone())
            .unwrap_or_else(|| "und".into());
        let segmenter = Segmenter {
            id: SegmentId::new(),
            revision: 0,
            origin,
            language,
            offset: None,
            last: String::new(),
        };
        Self {
            providers,
            detection,
            segmenter: Arc::new(Mutex::new(segmenter)),
            session: None,
            out: None,
            push_failed: false,
        }
    }

    fn open(
        &self,
        provider: &Arc<dyn SpeechToText>,
        job: &Job,
        out: SttOutput,
    ) -> Result<Box<dyn SttSession>> {
        let Some(detection) = self
            .detection
            .as_ref()
            .filter(|_| needs_detector(provider.as_ref(), job))
        else {
            return provider.open(job, out);
        };
        let auto = AutoLanguage::open(provider.clone(), job.clone(), detection, out)?;
        Ok(Box::new(auto))
    }
}

impl Node for SttNode {
    fn name(&self) -> String {
        "stt".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[PacketKind::Transcript]
    }
    fn start(&mut self, out: Emitter) -> Result<()> {
        self.out = Some(out.clone());
        let segmenter = self.segmenter.clone();
        let emit = out.clone();
        let output: SttOutput = Arc::new(move |update| match update {
            Ok(u) if u.text.trim().is_empty() && !u.is_final => {}
            Ok(u) => {
                let mut s = segmenter.lock().unwrap_or_else(PoisonError::into_inner);
                let transcript = if u.text.trim().is_empty() {
                    s.close(u)
                } else {
                    Some(s.transcript(u))
                };
                if let Some(t) = transcript {
                    emit.emit(Packet::Transcript(Arc::new(t)));
                }
            }
            Err(e) => emit.report(e),
        });
        let mut last = Error::Config("no speech recognizer selected".into());
        for (provider, job) in &self.providers {
            match self.open(provider, job, output.clone()) {
                Ok(session) => {
                    self.session = Some(session);
                    return Ok(());
                }
                Err(e) => {
                    out.report(e.clone());
                    last = e;
                }
            }
        }
        Err(last)
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        let (Packet::Audio(chunk), Some(session)) = (packet, &mut self.session) else {
            return Ok(());
        };
        self.segmenter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .offset
            .get_or_insert(chunk.at);
        // One bad chunk must not end recognition for the rest of the session.
        match session.push(&chunk) {
            Ok(()) => self.push_failed = false,
            Err(e) if !self.push_failed => {
                self.push_failed = true;
                started(&self.out)?.report(e);
            }
            Err(_) => {}
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        self.session.take().map_or(Ok(()), |mut s| s.finish())
    }
}

/// Translators in order of preference: a failing one hands the text to the next.
struct TranslatorChain {
    providers: Vec<(Arc<dyn Translator>, Job)>,
    target: String,
    active: usize,
    session: Option<Box<dyn TranslatorSession>>,
    /// A fallback answers until then; the preferred translator is tried again afterwards.
    retry_preferred_at: Instant,
    /// The translator that answered last is online. Shared with the twin, whichever answers.
    online: Arc<AtomicBool>,
}

/// How long a fallback answers after the preferred translator failed, so a slow failure does not
/// hold every sentence. A missing model fails at once and is tried again on the next sentence.
const RETRY_PREFERRED: Duration = Duration::from_secs(10);
/// Each request to an online translator may cost money, so unfinished speech is sent less often.
const NETWORK_PARTIAL_INTERVAL: Duration = Duration::from_millis(1500);

impl TranslatorChain {
    fn new(providers: Vec<(Arc<dyn Translator>, Job)>, target: String) -> Self {
        let chain = Self {
            providers,
            target,
            active: 0,
            session: None,
            retry_preferred_at: Instant::now(),
            online: Arc::default(),
        };
        chain.online.store(chain.is_online(0), Relaxed);
        chain
    }

    fn is_online(&self, provider: usize) -> bool {
        self.providers
            .get(provider)
            .is_some_and(|(p, job)| p.location(&job.options) == Location::Network)
    }

    fn online(&self) -> bool {
        self.online.load(Relaxed)
    }

    /// The same translators with sessions of their own.
    fn twin(&self) -> Self {
        Self {
            online: self.online.clone(),
            ..Self::new(self.providers.clone(), self.target.clone())
        }
    }

    /// Opening early lets a provider load its model before the first word. A failure is not
    /// final: it is tried again, with fallbacks, on the first text.
    fn warm_up(&mut self) {
        if let Some((provider, job)) = self.providers.first()
            && let Some(source) = &job.source
            && !same_language(source, &self.target)
        {
            self.session = provider.open(job).ok();
        }
    }

    /// Every failure goes to `report`, when there is one.
    fn translate(&mut self, text: &str, source: &str, report: Option<&Emitter>) -> Result<String> {
        if same_language(source, &self.target) {
            return Ok(text.to_owned());
        }
        let mut last = Error::Config("no translator selected".into());
        let first = if Instant::now() < self.retry_preferred_at {
            self.active
        } else {
            0
        };
        for i in first..self.providers.len() {
            match self.translate_with(i, text, source) {
                Ok(t) => {
                    self.online.store(self.is_online(i), Relaxed);
                    return Ok(t);
                }
                Err(e) => {
                    if i == 0 {
                        self.retry_preferred_at = retry_preferred_at(&e);
                    }
                    if let Some(out) = report {
                        out.report(e.clone());
                    }
                    last = e;
                }
            }
        }
        // Start from the preferred provider again next time.
        self.active = 0;
        Err(last)
    }

    /// A provider that fails to open leaves the open session alone, so a fallback that answers
    /// is not reopened each time the preferred one is tried again.
    fn translate_with(&mut self, provider: usize, text: &str, source: &str) -> Result<String> {
        if self.session.is_none() || self.active != provider {
            let (translator, job) = &self.providers[provider];
            let job = Job {
                source: Some(source.to_owned()),
                ..job.clone()
            };
            self.session = Some(translator.open(&job)?);
            self.active = provider;
        }
        let Some(session) = &mut self.session else {
            return Err(Error::Graph("translator session missing".into()));
        };
        let result = session.translate(text, source);
        if result.is_err() {
            self.session = None;
        }
        result
    }
}

fn retry_preferred_at(failure: &Error) -> Instant {
    if matches!(failure, Error::ModelMissing(_)) {
        return Instant::now();
    }
    Instant::now() + RETRY_PREFERRED
}

/// Online translators get unfinished speech less often.
fn partial_interval(planned: Duration, online: bool) -> Duration {
    if online {
        return planned.max(NETWORK_PARTIAL_INTERVAL);
    }
    planned
}

fn translation(t: &Transcript, language: &str, text: String) -> Packet {
    Packet::Translation(Arc::new(Translation {
        segment: t.segment.clone(),
        source: t.text.clone(),
        language: language.to_owned(),
        text,
    }))
}

/// Segments whose final the partial worker must not replace, and whether it may still emit.
#[derive(Default)]
struct Delivery {
    ended: VecDeque<SegmentId>,
    /// Finals emitted so far.
    ended_total: usize,
    closed: bool,
    /// Finals being translated. Translation services answer one request at a time, so the
    /// worker waits for these.
    finals: usize,
}

/// Ended segments remembered. A partial that took longer than this many finals is dropped, since
/// its own segment may be forgotten by then.
const ENDED_KEPT: usize = 16;

/// Translates unfinished speech on its own thread with its own translators, so a final never
/// waits for a partial. A busy worker skips to the newest partial.
struct PartialWorker {
    jobs: Sender<Arc<Transcript>>,
    delivery: Arc<(Mutex<Delivery>, Condvar)>,
}

impl PartialWorker {
    fn start(mut chain: TranslatorChain, clauses: Arc<Clauses>, out: Emitter) -> Self {
        let (jobs, queue) = channel::<Arc<Transcript>>();
        let delivery = Arc::new((Mutex::new(Delivery::default()), Condvar::new()));
        let shared = delivery.clone();
        std::thread::spawn(move || {
            chain.warm_up();
            let target = chain.target.clone();
            while let Ok(mut t) = queue.recv() {
                let (state, finals_done) = &*shared;
                let began_after = finals_done
                    .wait_while(lock(state), |d| d.finals > 0 && !d.closed)
                    .unwrap_or_else(PoisonError::into_inner)
                    .ended_total;
                while let Ok(newer) = queue.try_recv() {
                    t = newer;
                }
                // Not reported: the final retries and reports it.
                let translate = |clause: &str| chain.translate(clause, &t.language, None);
                let id = t.segment.id;
                let Ok(text) = clauses.translate(id, &t.text, &target, false, translate) else {
                    continue;
                };
                let delivery = lock(state);
                if delivery.closed {
                    return;
                }
                let late = delivery.ended_total - began_after >= ENDED_KEPT;
                if !late && !delivery.ended.contains(&t.segment.id) {
                    out.emit(translation(&t, &target, text));
                }
            }
        });
        Self { jobs, delivery }
    }

    fn send(&self, partial: Arc<Transcript>) {
        let _ = self.jobs.send(partial);
    }

    /// A final is being translated: the worker starts nothing new until it ends.
    fn final_started(&self) {
        lock(&self.delivery.0).finals += 1;
    }

    /// Called before the final of `segment` is emitted, so no partial can follow it.
    fn final_ended(&self, segment: SegmentId) {
        let mut delivery = lock(&self.delivery.0);
        delivery.finals -= 1;
        delivery.ended_total += 1;
        delivery.ended.push_back(segment);
        if delivery.ended.len() > ENDED_KEPT {
            delivery.ended.pop_front();
        }
        self.delivery.1.notify_all();
    }

    /// Nothing is emitted once this returns. A translation still running ends on its own.
    fn close(&self) {
        lock(&self.delivery.0).closed = true;
        self.delivery.1.notify_all();
    }
}

/// A translator that answers this fast translates a final whole, for the best wording. A slower
/// one reuses the clauses of its partials instead (see `Clauses`).
const FAST_CALL: Duration = Duration::from_millis(200);

/// Translates partials clause by clause, and finals whole or from clauses by the translator's
/// speed.
pub struct TranslateNode {
    finals: TranslatorChain,
    /// How long the last final translation call took.
    last_call: Duration,
    clauses: Arc<Clauses>,
    partials: Option<PartialWorker>,
    interval: Duration,
    next: Option<Instant>,
    out: Option<Emitter>,
}

impl TranslateNode {
    /// `interval` is the shortest time between two translations of unfinished speech.
    pub fn new(
        providers: Vec<(Arc<dyn Translator>, Job)>,
        target: String,
        interval: Duration,
    ) -> Self {
        Self {
            finals: TranslatorChain::new(providers, target),
            last_call: Duration::MAX,
            clauses: Arc::default(),
            partials: None,
            interval,
            next: None,
            out: None,
        }
    }
}

/// `en-US` and `en` are the same language for translation purposes.
pub fn primary(tag: &str) -> &str {
    tag.split(['-', '_']).next().unwrap_or(tag)
}

/// Chinese in traditional characters: `zh-Hant`, or a region that writes them.
pub fn traditional_chinese(tag: &str) -> bool {
    primary(tag).eq_ignore_ascii_case("zh")
        && tag.split(['-', '_']).skip(1).any(|part| {
            ["hant", "tw", "hk", "mo"]
                .iter()
                .any(|t| part.eq_ignore_ascii_case(t))
        })
}

/// Text in `a` reads as `b` without translation. Chinese scripts count as different.
pub fn same_language(a: &str, b: &str) -> bool {
    primary(a).eq_ignore_ascii_case(primary(b)) && traditional_chinese(a) == traditional_chinese(b)
}

impl Node for TranslateNode {
    fn name(&self) -> String {
        "translate".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Transcript]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[PacketKind::Translation]
    }
    fn queue(&self) -> QueuePolicy {
        QueuePolicy::Coalesce
    }
    fn ready_at(&self) -> Option<Instant> {
        self.next
    }
    fn start(&mut self, out: Emitter) -> Result<()> {
        self.finals.warm_up();
        let (chain, clauses) = (self.finals.twin(), self.clauses.clone());
        self.partials = Some(PartialWorker::start(chain, clauses, out.clone()));
        self.out = Some(out);
        Ok(())
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        let (Packet::Transcript(t), Some(partials)) = (packet, &self.partials) else {
            return Ok(());
        };
        if !t.segment.is_final {
            self.next =
                Some(Instant::now() + partial_interval(self.interval, self.finals.online()));
            partials.send(t);
            return Ok(());
        }
        // A new segment's first partial is not held back by the previous one.
        self.next = None;
        let out = started(&self.out)?;
        partials.final_started();
        let target = self.finals.target.clone();
        let whole = self.last_call < FAST_CALL;
        let (finals, last_call) = (&mut self.finals, &mut self.last_call);
        let mut translate = |text: &str| {
            let began = Instant::now();
            let translated = finals.translate(text, &t.language, Some(out));
            *last_call = began.elapsed();
            translated
        };
        let translated = if whole {
            translate(&t.text)
        } else {
            let id = t.segment.id;
            self.clauses
                .translate(id, &t.text, &target, true, translate)
        };
        // Already reported. The original text closes the segment, so no stale partial
        // translation stays on screen.
        let text = translated.unwrap_or_else(|_| t.text.clone());
        partials.final_ended(t.segment.id);
        out.emit(translation(&t, &target, text));
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        if let Some(partials) = &self.partials {
            partials.close();
        }
        Ok(())
    }
}

pub struct SinkNode {
    sink: Arc<dyn EventSink>,
    session: SessionId,
}

impl SinkNode {
    pub fn new(sink: Arc<dyn EventSink>, session: SessionId) -> Self {
        Self { sink, session }
    }
}

impl Node for SinkNode {
    fn name(&self) -> String {
        "sink".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Transcript, PacketKind::Translation]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[]
    }
    fn queue(&self) -> QueuePolicy {
        QueuePolicy::Coalesce
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        let body = match packet {
            Packet::Audio(_) => return Ok(()),
            Packet::Transcript(p) => EventBody::Transcript((*p).clone()),
            Packet::Translation(p) => EventBody::Translation((*p).clone()),
        };
        self.sink.accept(&SessionEvent {
            schema: EVENT_SCHEMA,
            session: self.session,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_scripts_are_different_languages() {
        assert!(same_language("id-ID", "id"));
        assert!(same_language("zh", "zh-Hans"));
        assert!(same_language("zh-TW", "zh_Hant"));
        assert!(!same_language("zh-CN", "zh-Hant"));
        assert!(!same_language("en", "id"));
    }

    const PLANNED: Duration = Duration::from_millis(250);

    #[test]
    fn only_an_online_translator_slows_partials() {
        assert_eq!(partial_interval(PLANNED, false), PLANNED);
        assert_eq!(partial_interval(PLANNED, true), NETWORK_PARTIAL_INTERVAL);
    }

    #[test]
    fn a_missing_model_is_tried_again_on_the_next_sentence() {
        let missing = retry_preferred_at(&Error::ModelMissing("en to id".into()));
        assert!(missing <= Instant::now());
        let down = retry_preferred_at(&Error::Provider("down".into()));
        assert!(down > Instant::now() + RETRY_PREFERRED / 2);
    }
}
