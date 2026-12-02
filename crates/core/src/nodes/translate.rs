use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    time::{Duration, Instant},
};

use super::{Lane, not_started, started};
use crate::{
    Error, Result,
    clauses::{Clauses, RECENT_SEGMENTS},
    domain::*,
    graph::{Emitter, Node, QueuePolicy},
    language::{UNDETERMINED, same_language, spaced},
    ports::*,
    sync::lock,
};

/// Translators in order of preference: a failing one hands the text to the next.
struct TranslatorChain {
    providers: Vec<(Arc<dyn Translator>, Job)>,
    target: String,
    /// The provider of `session`, or the one that answered last.
    active: usize,
    session: Option<Box<dyn TranslatorSession>>,
    /// A fallback answers until then; the preferred translator is tried again afterwards.
    retry_preferred_at: Instant,
    /// The translator that answered last is online. Shared with the twin, whichever answers.
    online: Arc<AtomicBool>,
    /// Translators that reported their model missing and have not answered since.
    missing: Vec<usize>,
}

/// The first translator of the chain.
const PREFERRED: usize = 0;
/// How long a fallback answers after the preferred translator failed, so a slow failure does not
/// hold every sentence. A missing model fails at once and is tried again on the next sentence.
const RETRY_PREFERRED: Duration = Duration::from_secs(10);
/// Each request to an online translator may cost money, so unfinished speech is sent less often.
const NETWORK_PARTIAL_INTERVAL: Duration = Duration::from_millis(1500);

impl TranslatorChain {
    fn new(providers: Vec<(Arc<dyn Translator>, Job)>, target: String) -> Self {
        let chain = Self::sharing(providers, target, Arc::default());
        chain.online.store(chain.is_online(PREFERRED), Relaxed);
        chain
    }

    fn sharing(
        providers: Vec<(Arc<dyn Translator>, Job)>,
        target: String,
        online: Arc<AtomicBool>,
    ) -> Self {
        Self {
            providers,
            target,
            active: PREFERRED,
            session: None,
            retry_preferred_at: Instant::now(),
            online,
            missing: Vec::new(),
        }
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
        Self::sharing(
            self.providers.clone(),
            self.target.clone(),
            self.online.clone(),
        )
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

    /// Tries the preferred translator when it is due, then the fallbacks: while one answers for
    /// the preferred, from the one that answered last. Every failure goes to `report`, when there
    /// is one.
    fn translate(&mut self, text: &str, source: &str, report: Option<&Emitter>) -> Result<String> {
        if same_language(source, &self.target) {
            return Ok(text.to_owned());
        }
        if self.providers.is_empty() {
            return Err(Error::Config("no translator selected".into()));
        }
        let preferred_due = self.active == PREFERRED || Instant::now() >= self.retry_preferred_at;
        let mut fallbacks = self.active..self.providers.len();
        let mut last = None;
        if preferred_due {
            match self.attempt(PREFERRED, text, source, report) {
                Ok(t) => return Ok(t),
                Err(e) => {
                    self.retry_preferred_at = retry_preferred_at(&e);
                    last = Some(e);
                }
            }
            fallbacks = PREFERRED + 1..self.providers.len();
        }
        for i in fallbacks {
            match self.attempt(i, text, source, report) {
                Ok(t) => return Ok(t),
                Err(e) => last = Some(e),
            }
        }
        self.active = PREFERRED;
        Err(last.unwrap_or_else(|| Error::Config("no translator selected".into())))
    }

    fn attempt(
        &mut self,
        provider: usize,
        text: &str,
        source: &str,
        report: Option<&Emitter>,
    ) -> Result<String> {
        let translated = self.translate_with(provider, text, source);
        match &translated {
            Ok(_) => {
                self.online.store(self.is_online(provider), Relaxed);
                if let Some(out) = report
                    && let Some(at) = self.missing.iter().position(|&p| p == provider)
                {
                    self.missing.swap_remove(at);
                    out.arrived();
                }
            }
            Err(e) => {
                if let Some(out) = report {
                    if matches!(e, Error::ModelMissing(_)) && !self.missing.contains(&provider) {
                        self.missing.push(provider);
                    }
                    out.report(e.clone());
                }
            }
        }
        translated
    }

    /// A provider that fails to open leaves the open session alone, so a fallback that answers
    /// is not reopened each time the preferred one is tried again.
    fn translate_with(&mut self, provider: usize, text: &str, source: &str) -> Result<String> {
        let mut session = match self.session.take() {
            Some(open) if self.active == provider => open,
            open => {
                self.session = open;
                let (translator, job) = &self.providers[provider];
                let job = Job {
                    source: Some(source.to_owned()),
                    ..job.clone()
                };
                let opened = translator.open(&job)?;
                self.active = provider;
                opened
            }
        };
        let result = session.translate(text, source);
        self.session = result.is_ok().then_some(session);
        result
    }
}

/// A missing model may arrive any moment, as while it downloads. Anything else, such as a
/// translator waiting for the user, is tried again later.
fn retry_preferred_at(failure: &Error) -> Instant {
    if matches!(failure, Error::ModelMissing(_)) {
        return Instant::now();
    }
    Instant::now() + RETRY_PREFERRED
}

fn partial_interval(planned: Duration, online: bool) -> Duration {
    if online {
        return planned.max(NETWORK_PARTIAL_INTERVAL);
    }
    planned
}

/// The language `t` is in, as translators take it.
fn source(t: &Transcript) -> &str {
    t.language.as_deref().unwrap_or(UNDETERMINED)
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
const ENDED_KEPT: usize = RECENT_SEGMENTS;

/// Translates unfinished speech on its own thread with its own translators, so a final never
/// waits for a partial. A busy worker skips to the newest partial.
struct PartialWorker {
    jobs: Sender<Arc<Transcript>>,
    delivery: Arc<(Mutex<Delivery>, Condvar)>,
}

/// What the partial worker works with, besides its queue.
struct Partials {
    chain: TranslatorChain,
    clauses: Arc<Clauses>,
    separator: &'static str,
    /// The shortest time between two translations of unfinished speech.
    interval: Duration,
    out: Emitter,
}

impl PartialWorker {
    fn start(partials: Partials) -> Self {
        let (jobs, queue) = channel::<Arc<Transcript>>();
        let delivery = Arc::new((Mutex::new(Delivery::default()), Condvar::new()));
        let shared = delivery.clone();
        std::thread::spawn(move || {
            let out = partials.out.clone();
            let work = || translate_partials(partials, &queue, &shared);
            if catch_unwind(AssertUnwindSafe(work)).is_err() {
                out.report(Error::Graph("partial translation panicked".into()));
            }
        });
        Self { jobs, delivery }
    }

    fn send(&self, partial: Arc<Transcript>) {
        // Fails only once the worker is gone, which it reported; finals go on without it.
        let _ = self.jobs.send(partial);
    }

    /// The final of `segment` is being translated: the worker starts nothing new until the
    /// answer is dropped. Drop it before the final is emitted, so no partial can follow it.
    fn final_started(&self, segment: SegmentId) -> FinalUnderway<'_> {
        lock(&self.delivery.0).finals += 1;
        FinalUnderway {
            worker: self,
            segment,
        }
    }

    /// Nothing is emitted once this returns. A translation still running ends on its own.
    fn close(&self) {
        lock(&self.delivery.0).closed = true;
        self.delivery.1.notify_all();
    }
}

/// A final being translated. Its end is told on drop, so no early return or panic leaves the
/// partial worker waiting.
struct FinalUnderway<'a> {
    worker: &'a PartialWorker,
    segment: SegmentId,
}

impl Drop for FinalUnderway<'_> {
    fn drop(&mut self) {
        let (state, finals_done) = &*self.worker.delivery;
        let mut delivery = lock(state);
        delivery.finals -= 1;
        delivery.ended_total += 1;
        delivery.ended.push_back(self.segment);
        if delivery.ended.len() > ENDED_KEPT {
            delivery.ended.pop_front();
        }
        finals_done.notify_all();
    }
}

fn translate_partials(
    partials: Partials,
    queue: &Receiver<Arc<Transcript>>,
    delivery: &(Mutex<Delivery>, Condvar),
) {
    let Partials {
        mut chain,
        clauses,
        separator,
        interval,
        out,
    } = partials;
    chain.warm_up();
    let target = chain.target.clone();
    let (state, finals_done) = delivery;
    // When the next partial may start, and the finals ended by the last one: a final since then
    // lets a new segment's first partial start at once.
    let mut next: Option<(Instant, usize)> = None;
    while let Ok(mut t) = queue.recv() {
        // A newer partial replaces the one that waits.
        while let Some(wait) = next.and_then(|(at, ended)| {
            let d = lock(state);
            let final_since = d.finals > 0 || d.ended_total != ended;
            if final_since || d.closed {
                return None;
            }
            at.checked_duration_since(Instant::now())
        }) {
            match queue.recv_timeout(wait) {
                Ok(newer) => t = newer,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        let began_after = finals_done
            .wait_while(lock(state), |d| d.finals > 0 && !d.closed)
            .unwrap_or_else(PoisonError::into_inner)
            .ended_total;
        while let Ok(newer) = queue.try_recv() {
            t = newer;
        }
        next = Some((
            Instant::now() + partial_interval(interval, chain.online()),
            began_after,
        ));
        // Not reported: the final retries and reports it.
        let translate = |clause: &str| chain.translate(clause, source(&t), None);
        let id = t.segment.id;
        let Ok(text) = clauses.translate_partial(id, &t.text, separator, translate) else {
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
const TRANSLATED_KEPT: usize = RECENT_SEGMENTS;

/// A translator that answers this fast translates a final whole, for the best wording. A slower
/// one reuses the clauses of its partials instead (see `Clauses`).
const FAST_CALL: Duration = Duration::from_millis(200);

/// Translates partials clause by clause, at most once per interval, and finals whole or from
/// clauses by the translator's speed.
pub struct TranslateNode {
    lane: Lane,
    finals: TranslatorChain,
    /// Between translated clauses: a space, unless the target writes none.
    separator: &'static str,
    /// How long the last final translation call took.
    last_call: Duration,
    clauses: Arc<Clauses>,
    /// Set once the translators are open: at start in lane A, on the first transcript in lane B.
    partials: Option<PartialWorker>,
    /// Recent finals and their translations, so a final told again with its speaker is not
    /// translated twice.
    translated: VecDeque<(Arc<Transcript>, String)>,
    interval: Duration,
    out: Option<Emitter>,
}

impl TranslateNode {
    /// `interval` is the shortest time between two translations of unfinished speech.
    pub fn new(
        providers: Vec<(Arc<dyn Translator>, Job)>,
        target: String,
        interval: Duration,
        lane: Lane,
    ) -> Self {
        Self {
            lane,
            separator: if spaced(&target) { " " } else { "" },
            finals: TranslatorChain::new(providers, target),
            last_call: Duration::MAX,
            clauses: Arc::default(),
            partials: None,
            translated: VecDeque::new(),
            interval,
            out: None,
        }
    }

    fn open(&mut self) -> Result<()> {
        self.finals.warm_up();
        let partials = Partials {
            chain: self.finals.twin(),
            clauses: self.clauses.clone(),
            separator: self.separator,
            interval: self.interval,
            out: started(&self.out)?.clone(),
        };
        self.partials = Some(PartialWorker::start(partials));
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
        self.lane.name("translate")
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
    fn start(&mut self, out: Emitter) -> Result<()> {
        self.out = Some(out);
        if self.lane.opens_at_start() {
            return self.open();
        }
        Ok(())
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        let Packet::Transcript(t) = packet else {
            return Ok(());
        };
        if self.partials.is_none() {
            self.open()?;
        }
        let (Some(partials), Some(out)) = (&self.partials, &self.out) else {
            return Err(not_started());
        };
        if let Some(text) = self.translated_before(&t) {
            out.emit(translation(&t, &self.finals.target, text));
            return Ok(());
        }
        if !t.segment.is_final {
            partials.send(t);
            return Ok(());
        }
        let underway = partials.final_started(t.segment.id);
        let target = self.finals.target.clone();
        let whole = self.last_call < FAST_CALL;
        let (finals, last_call) = (&mut self.finals, &mut self.last_call);
        let mut translate = |text: &str| {
            let began = Instant::now();
            let translated = finals.translate(text, source(&t), Some(out));
            *last_call = began.elapsed();
            translated
        };
        let translated = if whole {
            translate(&t.text)
        } else {
            let id = t.segment.id;
            self.clauses
                .translate_final(id, &t.text, self.separator, translate)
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
        drop(underway);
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

    /// Counts its calls; answers with the text in capitals.
    struct Counting(Arc<std::sync::atomic::AtomicUsize>);
    impl Provider for Counting {
        fn descriptor(&self) -> &Descriptor {
            unimplemented!()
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
        let node = TranslateNode::new(
            vec![(translator, Job::default())],
            "id".into(),
            PLANNED,
            Lane::A,
        );
        let mut graph = crate::graph::GraphBuilder::default();
        graph.root(Box::new(node)).unwrap();
        let reports = Arc::new(Mutex::new(Vec::new()));
        let log = reports.clone();
        let graph = graph
            .start(Arc::new(move |body| {
                if let EventBody::Failed { node, error } = body {
                    lock(&log).push((node, error));
                }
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
            language: Some("en".into()),
            text: "hello".into(),
        };
        graph.input().emit(Packet::Transcript(Arc::new(partial)));
        let waited = Instant::now();
        while lock(&reports).is_empty() && waited.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(graph);
        let error = Error::Graph("partial translation panicked".into());
        assert_eq!(*lock(&reports), [("translate".to_owned(), error)]);
    }

    #[test]
    fn a_final_told_again_with_its_speaker_is_not_translated_twice() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let translator: Arc<dyn Translator> = Arc::new(Counting(calls.clone()));
        let node = TranslateNode::new(
            vec![(translator, Job::default())],
            "id".into(),
            PLANNED,
            Lane::A,
        );
        let mut graph = crate::graph::GraphBuilder::default();
        let translate = graph.root(Box::new(node)).unwrap();
        let sink = Translations(Arc::default());
        let got = sink.0.clone();
        graph
            .add_from(Box::new(sink), &[translate.output(0)])
            .unwrap();
        let graph = graph.start(Arc::new(|_| {})).unwrap();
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
            language: Some("en".into()),
            text: "hello there".into(),
        };
        let mut again = first.clone();
        again.segment.revision = 1;
        again.segment.speaker = Some(Speaker::Person { number: 2 });
        for t in [&first, &again] {
            graph.input().emit(Packet::Transcript(Arc::new(t.clone())));
        }
        drop(graph);
        let got = lock(&got);
        assert_eq!(calls.load(Relaxed), 1);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[1].text, "HELLO THERE");
        assert_eq!(got[1].segment, again.segment);
    }
}
