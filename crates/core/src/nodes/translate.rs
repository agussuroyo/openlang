use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use super::started;
use crate::{
    Error, Result,
    clauses::Clauses,
    domain::*,
    graph::{Emitter, Node, QueuePolicy, lock},
    language::same_language,
    ports::*,
};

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
    fn start(chain: TranslatorChain, clauses: Arc<Clauses>, out: Emitter) -> Self {
        let (jobs, queue) = channel::<Arc<Transcript>>();
        let delivery = Arc::new((Mutex::new(Delivery::default()), Condvar::new()));
        let shared = delivery.clone();
        std::thread::spawn(move || {
            let work = || translate_partials(chain, &clauses, &out, &queue, &shared);
            if catch_unwind(AssertUnwindSafe(work)).is_err() {
                out.report(Error::Graph("partial translation panicked".into()));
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

fn translate_partials(
    mut chain: TranslatorChain,
    clauses: &Clauses,
    out: &Emitter,
    queue: &Receiver<Arc<Transcript>>,
    delivery: &(Mutex<Delivery>, Condvar),
) {
    chain.warm_up();
    let target = chain.target.clone();
    let (state, finals_done) = delivery;
    while let Ok(mut t) = queue.recv() {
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
}

/// Recent final translations kept, so a final told again with its speaker is not translated
/// twice.
const TRANSLATED_KEPT: usize = 16;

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
    /// Recent finals and their translations, so a final told again with its speaker is not
    /// translated twice.
    translated: VecDeque<(Arc<Transcript>, String)>,
    interval: Duration,
    next: Option<Instant>,
    out: Option<Emitter>,
    /// Opens on the first transcript instead of at start.
    lazy: bool,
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
            translated: VecDeque::new(),
            interval,
            next: None,
            out: None,
            lazy: false,
        }
    }

    /// Opens its translators on the first transcript, so a lane that never speaks costs nothing.
    pub fn lazy(mut self) -> Self {
        self.lazy = true;
        self
    }

    fn open(&mut self) -> Result<()> {
        self.finals.warm_up();
        let (chain, clauses) = (self.finals.twin(), self.clauses.clone());
        let out = started(&self.out)?.clone();
        self.partials = Some(PartialWorker::start(chain, clauses, out));
        Ok(())
    }

    /// The translation of a final told again with the same words.
    fn translated_before(&self, t: &Transcript) -> Option<String> {
        if !t.segment.is_final {
            return None;
        }
        self.translated
            .iter()
            .find(|(before, _)| before.segment.id == t.segment.id && before.text == t.text)
            .map(|(_, text)| text.clone())
    }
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
        self.out = Some(out);
        if self.lazy {
            return Ok(());
        }
        self.open()
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        if self.lazy && matches!(packet, Packet::Transcript(_)) {
            self.lazy = false;
            self.open()?;
        }
        let (Packet::Transcript(t), Some(partials)) = (packet, &self.partials) else {
            return Ok(());
        };
        if let Some(text) = self.translated_before(&t) {
            let out = started(&self.out)?;
            out.emit(translation(&t, &self.finals.target, text));
            return Ok(());
        }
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
        if let Ok(text) = &translated {
            self.translated.push_back((t.clone(), text.clone()));
            if self.translated.len() > TRANSLATED_KEPT {
                self.translated.pop_front();
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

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

    /// Counts its calls; answers with the text in capitals.
    struct Counting(Arc<std::sync::atomic::AtomicUsize>);
    impl Provider for Counting {
        fn descriptor(&self) -> &Descriptor {
            unimplemented!()
        }
        fn location(&self, _: &Options) -> Location {
            Location::OnDevice
        }
    }
    impl Translator for Counting {
        fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
            Ok(Box::new(Counting(self.0.clone())))
        }
    }
    impl TranslatorSession for Counting {
        fn translate(&mut self, text: &str, _: &str) -> Result<String> {
            self.0.fetch_add(1, Relaxed);
            Ok(text.to_uppercase())
        }
    }

    struct Translations(Arc<Mutex<Vec<Translation>>>);
    impl Node for Translations {
        fn name(&self) -> String {
            "translations".into()
        }
        fn accepts(&self) -> &'static [PacketKind] {
            &[PacketKind::Translation]
        }
        fn emits(&self) -> &'static [PacketKind] {
            &[]
        }
        fn handle(&mut self, packet: Packet) -> Result<()> {
            if let Packet::Translation(t) = packet {
                lock(&self.0).push((*t).clone());
            }
            Ok(())
        }
    }

    struct Panicking;
    impl Provider for Panicking {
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
    impl Translator for Panicking {
        fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
            Ok(Box::new(Panicking))
        }
    }
    impl TranslatorSession for Panicking {
        fn translate(&mut self, _: &str, _: &str) -> Result<String> {
            panic!("broken translator")
        }
    }

    #[test]
    fn a_panic_while_translating_a_partial_is_reported() {
        let translator: Arc<dyn Translator> = Arc::new(Panicking);
        let node = TranslateNode::new(vec![(translator, Job::default())], "id".into(), PLANNED);
        let mut graph = crate::graph::GraphBuilder::default();
        graph.root(Box::new(node)).unwrap();
        let reports = Arc::new(Mutex::new(Vec::new()));
        let log = reports.clone();
        let graph = graph
            .start(Arc::new(move |node, error| {
                lock(&log).push((node.to_owned(), error));
            }))
            .unwrap();
        let partial = Transcript {
            segment: Segment {
                id: SegmentId::new(),
                revision: 0,
                origin: Origin::System,
                speaker: None,
                start: Duration::ZERO,
                end: Duration::from_secs(1),
                is_final: false,
            },
            language: "en".into(),
            text: "hello".into(),
        };
        graph.input().emit(Packet::Transcript(Arc::new(partial)));
        let waited = Instant::now();
        while lock(&reports).is_empty() && waited.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        graph.finish();
        let error = Error::Graph("partial translation panicked".into());
        assert_eq!(*lock(&reports), [("translate".to_owned(), error)]);
    }

    #[test]
    fn a_final_told_again_with_its_speaker_is_not_translated_twice() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let translator: Arc<dyn Translator> = Arc::new(Counting(calls.clone()));
        let node = TranslateNode::new(vec![(translator, Job::default())], "id".into(), PLANNED);
        let mut graph = crate::graph::GraphBuilder::default();
        let translate = graph.root(Box::new(node)).unwrap();
        let sink = Translations(Arc::default());
        let got = sink.0.clone();
        graph
            .add_from(Box::new(sink), &[translate.output(0)])
            .unwrap();
        let graph = graph.start(Arc::new(|_, _| {})).unwrap();
        let first = Transcript {
            segment: Segment {
                id: SegmentId::new(),
                revision: 0,
                origin: Origin::System,
                speaker: None,
                start: Duration::ZERO,
                end: Duration::from_secs(1),
                is_final: true,
            },
            language: "en".into(),
            text: "hello there".into(),
        };
        let mut again = first.clone();
        again.segment.revision = 1;
        again.segment.speaker = Some(Speaker::Person { number: 2 });
        for t in [&first, &again] {
            graph.input().emit(Packet::Transcript(Arc::new(t.clone())));
        }
        graph.finish();
        let got = lock(&got);
        assert_eq!(calls.load(Relaxed), 1);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[1].text, "HELLO THERE");
        assert_eq!(got[1].segment, again.segment);
    }
}
