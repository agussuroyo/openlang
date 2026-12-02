use std::sync::Mutex;

use super::*;
use crate::testing::{Driven, Echo, fake_provider, job, transcript};

/// A `TranslateNode` over `chain` on a manual clock, started on the test's thread and warmed up.
fn translating(
    chain: Vec<(Arc<dyn Translator>, Job)>,
    partial_interval: Duration,
) -> (Driven<TranslateNode>, Clock) {
    let clock = Clock::manual();
    let node = TranslateNode::timed(chain, "id".into(), partial_interval, Lane::A, clock.clone());
    let node = Driven::start(node);
    // The partial worker opens its translator before the first words.
    settle(&clock);
    (node, clock)
}

/// Waits until the partial worker has nothing left to do, without moving time.
fn settle(clock: &Clock) {
    clock.advance_to(clock.now());
}

fn texts(node: &Driven<TranslateNode>) -> Vec<String> {
    node.translations().into_iter().map(|t| t.text).collect()
}

/// Says `text` as a final and returns its translation.
fn said_finally(node: &mut Driven<TranslateNode>, text: &str) -> String {
    node.handle(transcript(SegmentId::new(), text, true));
    let [translation] = &texts(node)[..] else {
        panic!("not one translation")
    };
    translation.clone()
}

struct Panicking;
fake_provider!(Panicking, "panicking");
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
    let (mut node, clock) = translating(vec![(Arc::new(Panicking), job())], Duration::ZERO);
    node.handle(transcript(SegmentId::new(), "hello", false));
    settle(&clock);
    let error = Error::Graph("partial translation panicked".into());
    assert_eq!(node.failures(), [error]);
}

#[test]
fn a_final_told_again_with_its_speaker_is_not_translated_twice() {
    let echo = Echo::named("echo");
    let (mut node, _clock) = translating(vec![(Arc::new(echo.clone()), job())], Duration::ZERO);
    let first = transcript(SegmentId::new(), "hello there", true);
    let Packet::Transcript(said) = &first else {
        unreachable!()
    };
    let mut again = (**said).clone();
    again.segment.revision = 1;
    again.segment.speaker = Some(Speaker::Person { number: 2 });
    node.handle(first.clone());
    node.handle(Packet::Transcript(Arc::new(again.clone())));
    let got = node.translations();
    assert_eq!(echo.asked(), ["hello there"]);
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[1].text, "echo:hello there");
    assert_eq!(got[1].segment, again.segment);
}

#[test]
fn a_final_does_not_hold_back_the_next_partial() {
    let echo: Arc<dyn Translator> = Arc::new(Echo::named("echo"));
    let (mut node, clock) = translating(vec![(echo, job())], Duration::from_secs(5));
    let began = clock.now();
    let (one, two) = (SegmentId::new(), SegmentId::new());
    node.handle(transcript(one, "one", false));
    settle(&clock);
    node.handle(transcript(one, "one", true));
    node.handle(transcript(two, "two", false));
    settle(&clock);
    assert_eq!(texts(&node), ["echo:one", "echo:one", "echo:two"]);
    // Without a final in between, the next partial waits for the interval.
    node.handle(transcript(two, "two three", false));
    settle(&clock);
    assert!(texts(&node).is_empty());
    assert_eq!(clock.now(), began);
}

#[test]
fn a_partial_tells_which_translated_clauses_settled() {
    let echo: Arc<dyn Translator> = Arc::new(Echo::named("echo"));
    let (mut node, clock) = translating(vec![(echo, job())], Duration::ZERO);
    let id = SegmentId::new();
    let settled = |node: &Driven<TranslateNode>| {
        let got = node.translations();
        got.iter()
            .map(|t| t.text[..t.settled].to_owned())
            .collect::<Vec<_>>()
    };
    node.handle(transcript(id, "Hello there, my", false));
    settle(&clock);
    assert_eq!(settled(&node), [""], "nothing agreed yet");
    node.handle(transcript(id, "Hello there, my friend", false));
    settle(&clock);
    assert_eq!(settled(&node), ["echo:Hello there,"]);
    node.handle(transcript(id, "Hello there, my friend.", true));
    let final_ = &node.translations()[0];
    assert_eq!(final_.settled, final_.text.len());
}

/// Holds unfinished speech, any text ending in "...", until the test drops the gate's feed.
struct HeldOnPartials(Arc<Mutex<Inbox<()>>>);
fake_provider!(HeldOnPartials, "slow");
impl Translator for HeldOnPartials {
    fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
        Ok(Box::new(HeldSession(self.0.clone())))
    }
}
struct HeldSession(Arc<Mutex<Inbox<()>>>);
impl TranslatorSession for HeldSession {
    fn translate(&mut self, text: &str, _: &str) -> Result<String> {
        if text.ends_with("...") {
            lock(&self.0).recv();
        }
        Ok(format!("slow:{text}"))
    }
}

/// A `TranslateNode` whose translator holds partials, and the feed whose drop lets them go.
fn translate_holding_partials() -> (Driven<TranslateNode>, Clock, Feed<()>) {
    let clock = Clock::manual();
    let (release, gate) = clock.channel();
    let translator = HeldOnPartials(Arc::new(Mutex::new(gate)));
    let node = TranslateNode::timed(
        vec![(Arc::new(translator), job())],
        "id".into(),
        Duration::ZERO,
        Lane::A,
        clock.clone(),
    );
    (Driven::start(node), clock, release)
}

#[test]
fn a_final_is_not_held_back_by_a_slow_partial() {
    let (mut node, clock, release) = translate_holding_partials();
    node.handle(transcript(SegmentId::new(), "one...", false));
    settle(&clock);
    node.handle(transcript(SegmentId::new(), "two", true));
    // Comes while the partial is still held.
    assert_eq!(texts(&node), ["slow:two"]);
    drop(release);
}

#[test]
fn a_late_partial_never_replaces_its_final() {
    let (mut node, clock, release) = translate_holding_partials();
    let id = SegmentId::new();
    node.handle(transcript(id, "one...", false));
    settle(&clock);
    node.handle(transcript(id, "one two", true));
    assert_eq!(texts(&node), ["slow:one two"]);
    drop(release);
    settle(&clock);
    assert!(texts(&node).is_empty(), "the late partial was dropped");
    node.handle(transcript(SegmentId::new(), "three", false));
    settle(&clock);
    assert_eq!(texts(&node), ["slow:three"]);
}

/// Takes `took` per call, and remembers every text it was asked.
#[derive(Clone)]
struct Timed {
    took: Duration,
    clock: Clock,
    asked: Arc<Mutex<Vec<String>>>,
}
fake_provider!(Timed, "timed");
impl Translator for Timed {
    fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
        Ok(Box::new(self.clone()))
    }
}
impl TranslatorSession for Timed {
    fn translate(&mut self, text: &str, _: &str) -> Result<String> {
        self.clock.sleep(self.took);
        lock(&self.asked).push(text.to_owned());
        Ok(text.to_owned())
    }
}

/// What a translator taking `took` per call is asked for the finals of two sentences, each
/// after its partials.
fn asked_for_finals(took: Duration) -> [Vec<String>; 2] {
    let clock = Clock::manual();
    let asked = Arc::default();
    let translator = Timed {
        took,
        clock: clock.clone(),
        asked: Arc::clone(&asked),
    };
    let node = TranslateNode::timed(
        vec![(Arc::new(translator), job())],
        "id".into(),
        Duration::ZERO,
        Lane::A,
        clock.clone(),
    );
    let mut node = Driven::start(node);
    let mut say = |partials: &[&str], end: &str| {
        let id = SegmentId::new();
        for partial in partials {
            node.handle(transcript(id, partial, false));
            clock.advance_to(clock.now() + Duration::from_secs(5));
        }
        lock(&asked).clear();
        node.handle(transcript(id, end, true));
        lock(&asked).clone()
    };
    [
        say(&["Hello, th"], "Hello, there"),
        say(&["Bye, no", "Bye, now, so"], "Bye, now, so long."),
    ]
}

#[test]
fn a_fast_translator_translates_what_did_not_settle_in_one_call() {
    // As measured: Apple's low-latency translation about 30 ms a call, high fidelity 0.5 s.
    let fast = asked_for_finals(Duration::from_millis(30));
    let slow = asked_for_finals(Duration::from_millis(500));
    // Its speed is not known yet: the final reuses the clause its partial translated.
    assert_eq!(fast[0], ["there"]);
    // "Bye," settled and stays as it was shown.
    assert_eq!(fast[1], ["now, so long."]);
    assert_eq!(slow, [["there"], ["so long."]]);
}

/// Its model is missing until `arrived`, as while a model downloads.
#[derive(Default)]
struct Downloading {
    arrived: Arc<Mutex<bool>>,
}
fake_provider!(Downloading, "local");
impl Translator for Downloading {
    fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
        if !*lock(&self.arrived) {
            return Err(Error::ModelMissing("downloading".into()));
        }
        Ok(Box::new(Echo::named("local")))
    }
}

fn cloud() -> Echo {
    Echo {
        online: true,
        ..Echo::named("cloud")
    }
}

#[test]
fn the_preferred_translator_answers_again_once_its_model_arrived() {
    let local = Downloading::default();
    let arrived = local.arrived.clone();
    let chain: Vec<(Arc<dyn Translator>, Job)> =
        vec![(Arc::new(local), job()), (Arc::new(cloud()), job())];
    let (mut node, _clock) = translating(chain, Duration::ZERO);
    assert_eq!(said_finally(&mut node, "one"), "cloud:one");
    *lock(&arrived) = true;
    assert_eq!(said_finally(&mut node, "two"), "local:two");
}

#[test]
fn a_translator_tells_once_that_its_missing_model_arrived() {
    let local = Downloading::default();
    let arrived = local.arrived.clone();
    let chain: Vec<(Arc<dyn Translator>, Job)> =
        vec![(Arc::new(local), job()), (Arc::new(cloud()), job())];
    let (mut node, _clock) = translating(chain, Duration::ZERO);
    said_finally(&mut node, "one");
    *lock(&arrived) = true;
    said_finally(&mut node, "two");
    said_finally(&mut node, "three");
    let told = node.reports();
    assert!(
        matches!(
            &told[..],
            [
                EventBody::Failed {
                    error: Error::ModelMissing(_),
                    ..
                },
                EventBody::Arrived { .. }
            ]
        ),
        "{told:?}"
    );
}

/// Waits for the user to install something, and counts how often it is asked.
#[derive(Default)]
struct WaitsForUser {
    opens: Arc<Mutex<usize>>,
}
fake_provider!(WaitsForUser, "waiting");
impl Translator for WaitsForUser {
    fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
        *lock(&self.opens) += 1;
        Err(Error::NeedsAction("install the language".into()))
    }
}

#[test]
fn a_translator_waiting_for_the_user_is_not_asked_every_sentence() {
    let waiting = WaitsForUser::default();
    let opens = waiting.opens.clone();
    let chain: Vec<(Arc<dyn Translator>, Job)> =
        vec![(Arc::new(waiting), job()), (Arc::new(cloud()), job())];
    let (mut node, _clock) = translating(chain, Duration::ZERO);
    assert_eq!(said_finally(&mut node, "one"), "cloud:one");
    let asked = *lock(&opens);
    assert_eq!(said_finally(&mut node, "two"), "cloud:two");
    assert_eq!(*lock(&opens), asked);
}

#[test]
fn a_fallback_stays_open_while_the_preferred_model_downloads() {
    let fallback = Echo::named("cloud");
    let chain: Vec<(Arc<dyn Translator>, Job)> = vec![
        (Arc::new(Downloading::default()), job()),
        (Arc::new(fallback.clone()), job()),
    ];
    let (mut node, _clock) = translating(chain, Duration::ZERO);
    for text in ["one", "two", "three"] {
        assert_eq!(said_finally(&mut node, text), format!("cloud:{text}"));
    }
    assert_eq!(fallback.opens(), 1);
}

/// Whether the third of three partials, said as soon as the one before it was translated, is
/// translated within `within` when the local model is missing and `fallback` answers.
fn third_partial_within(fallback: Echo, within: Duration) -> bool {
    let planned = Duration::from_millis(10);
    let chain: Vec<(Arc<dyn Translator>, Job)> = vec![
        (Arc::new(Downloading::default()), job()),
        (Arc::new(fallback), job()),
    ];
    let (mut node, clock) = translating(chain, planned);
    let id = SegmentId::new();
    for text in ["one", "one two"] {
        node.handle(transcript(id, text, false));
        clock.advance_to(clock.now() + planned);
        assert_eq!(node.translations().len(), 1);
    }
    node.handle(transcript(id, "one two three", false));
    clock.advance_to(clock.now() + within);
    let translated = node.translations().len() == 1;
    clock.advance_to(clock.now() + Duration::from_secs(60));
    assert_eq!(node.translations().len(), usize::from(!translated));
    translated
}

#[test]
fn an_online_fallback_for_partials_slows_the_next_partials() {
    let within = Duration::from_millis(100);
    assert!(third_partial_within(Echo::named("nearby"), within));
    // Each request to an online translator may cost money.
    assert!(!third_partial_within(cloud(), within));
}
