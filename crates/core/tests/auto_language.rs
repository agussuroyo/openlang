use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{Receiver, channel},
    },
    thread,
    time::{Duration, Instant},
};

use openlang_core::{
    Error, Result,
    auto_language::{AutoLanguage, Detection, needs_detector},
    domain::*,
    ports::*,
};

const RATE: usize = openlang_core::domain::SPEECH_RATE;

fn descriptor() -> Descriptor {
    Descriptor {
        id: "fake",
        name: "fake",
        summary: "",
        fields: vec![],
    }
}

macro_rules! provider {
    ($t:ty, $detects:expr) => {
        impl Provider for $t {
            fn descriptor(&self) -> &Descriptor {
                &self.descriptor
            }
            fn location(&self, _: &Options) -> Location {
                Location::OnDevice
            }
            fn languages(&self) -> Languages {
                Languages {
                    tags: vec!["en-US".into(), "id-ID".into()],
                    can_detect: $detects,
                }
            }
        }
    };
}

/// Records which language each session opened with and how much audio it got.
struct Stt {
    descriptor: Descriptor,
    opened: Arc<Mutex<Vec<(String, usize)>>>,
    /// `prepare` waits until the test lets it go; `None` means nothing to download.
    download: Option<Mutex<Receiver<()>>>,
    downloaded: AtomicBool,
    /// How long a session takes to say its last words.
    last_words: Duration,
}
impl Provider for Stt {
    fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }
    fn location(&self, _: &Options) -> Location {
        Location::OnDevice
    }
    fn languages(&self) -> Languages {
        Languages {
            tags: vec!["en-US".into(), "id-ID".into()],
            can_detect: false,
        }
    }
    fn readiness(&self, _: &Job) -> Readiness {
        match self.download {
            Some(_) if !self.downloaded.load(SeqCst) => Readiness::NeedsDownload { bytes: None },
            _ => Readiness::Ready,
        }
    }
    fn prepare(&self, _: &Job, _: &Progress) -> Result<()> {
        let Some(gate) = &self.download else {
            return Ok(());
        };
        let wait = Duration::from_secs(10);
        match gate.lock().unwrap().recv_timeout(wait) {
            Ok(()) => {
                self.downloaded.store(true, SeqCst);
                Ok(())
            }
            Err(_) => Err(Error::Graph("the download was never let go".into())),
        }
    }
}
impl SpeechToText for Stt {
    fn open(&self, job: &Job, out: SttOutput) -> Result<Box<dyn SttSession>> {
        let mut opened = self.opened.lock().unwrap();
        opened.push((job.source.clone().unwrap(), 0));
        Ok(Box::new(Session {
            last_words: self.last_words,
            index: opened.len() - 1,
            opened: self.opened.clone(),
            out,
        }))
    }
}
struct Session {
    last_words: Duration,
    index: usize,
    opened: Arc<Mutex<Vec<(String, usize)>>>,
    out: SttOutput,
}
impl SttSession for Session {
    fn push(&mut self, chunk: &AudioChunk) -> Result<()> {
        self.opened.lock().unwrap()[self.index].1 += chunk.samples.len();
        (self.out)(Ok(SttUpdate {
            text: "word".into(),
            language: None,
            start: Duration::ZERO,
            end: Duration::from_secs(1),
            is_final: true,
        }));
        Ok(())
    }
    /// Says its last words a little later, as a real recognizer does.
    fn finish(&mut self) -> Result<()> {
        thread::sleep(self.last_words);
        (self.out)(Ok(SttUpdate {
            text: "last".into(),
            language: None,
            start: Duration::ZERO,
            end: Duration::from_secs(1),
            is_final: true,
        }));
        Ok(())
    }
}

/// Gives scripted answers, one per detection.
struct Detector {
    descriptor: Descriptor,
    answers: Vec<(&'static str, f32)>,
    detections: Arc<Mutex<usize>>,
}
provider!(Detector, true);
impl LanguageDetector for Detector {
    fn open(&self, allowed: Vec<String>) -> Result<Box<dyn DetectorSession>> {
        assert_eq!(allowed, ["en", "id"]);
        Ok(Box::new(Script(
            self.answers.clone().into_iter(),
            self.detections.clone(),
        )))
    }
}
struct Script(std::vec::IntoIter<(&'static str, f32)>, Arc<Mutex<usize>>);
impl DetectorSession for Script {
    fn detect(&mut self, _: &[f32]) -> Result<Option<Detected>> {
        *self.1.lock().unwrap() += 1;
        let answer = self.0.next();
        assert!(answer.is_none_or(|(language, _)| language != "panic"));
        Ok(answer.map(|(language, confidence)| Detected {
            language: language.into(),
            confidence,
        }))
    }
}

struct Run {
    auto: AutoLanguage,
    opened: Arc<Mutex<Vec<(String, usize)>>>,
    heard: Arc<Mutex<Vec<SttUpdate>>>,
    errors: Arc<Mutex<Vec<Error>>>,
    detections: Arc<Mutex<usize>>,
    second: u64,
}

fn run(answers: Vec<(&'static str, f32)>) -> Run {
    run_with(answers, None, Duration::from_millis(50), None)
}

/// Heard `hint` last time.
fn run_hinted(answers: Vec<(&'static str, f32)>, hint: &str) -> Run {
    run_with(answers, None, Duration::from_millis(50), Some(hint.into()))
}

fn run_with(
    answers: Vec<(&'static str, f32)>,
    download: Option<Mutex<Receiver<()>>>,
    last_words: Duration,
    hint: Option<String>,
) -> Run {
    let opened = Arc::new(Mutex::default());
    let heard = Arc::new(Mutex::new(Vec::new()));
    let detections = Arc::new(Mutex::new(0));
    let errors = Arc::new(Mutex::new(Vec::new()));
    let (sink, failures) = (heard.clone(), errors.clone());
    let out: SttOutput = Arc::new(move |update| match update {
        Ok(u) => sink.lock().unwrap().push(u),
        Err(e) => failures.lock().unwrap().push(e),
    });
    let stt = Arc::new(Stt {
        descriptor: descriptor(),
        opened: opened.clone(),
        download,
        downloaded: AtomicBool::new(false),
        last_words,
    });
    let detection = Detection {
        detector: Arc::new(Detector {
            descriptor: descriptor(),
            answers,
            detections: detections.clone(),
        }),
        hint,
    };
    let auto = AutoLanguage::open(stt, Job::default(), &detection, out).unwrap();
    Run {
        auto,
        opened,
        heard,
        errors,
        detections,
        second: 0,
    }
}

impl Run {
    /// Pushes one second of audio per step and gives the detector time to answer.
    fn speak(&mut self, seconds: u64) {
        for _ in 0..seconds {
            let chunk = AudioChunk {
                format: AudioFormat::SPEECH,
                samples: vec![0.1; RATE],
                at: Duration::from_secs(self.second),
                segment: None,
                speech: None,
            };
            self.auto.push(&chunk).unwrap();
            self.second += 1;
            thread::sleep(Duration::from_millis(30));
        }
    }

    fn opened(&self) -> Vec<(String, usize)> {
        self.opened.lock().unwrap().clone()
    }
}

#[test]
fn only_auto_on_a_recognizer_that_cannot_detect_needs_the_detector() {
    let stt = Stt {
        descriptor: descriptor(),
        opened: Arc::default(),
        download: None,
        downloaded: AtomicBool::new(false),
        last_words: Duration::ZERO,
    };
    assert!(needs_detector(&stt, &Job::default()));
    let chosen = Job {
        source: Some("en-US".into()),
        ..Job::default()
    };
    assert!(!needs_detector(&stt, &chosen));
}

#[test]
fn opens_in_the_detected_language_without_losing_the_first_words() {
    let mut r = run(vec![("id", 0.9)]);
    r.speak(5);
    let opened = r.opened();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].0, "id");
    // The detector answered on second 3; seconds 0 to 4 all reached the recognizer.
    assert_eq!(opened[0].1, RATE * 5);
    let heard = r.heard.lock().unwrap();
    assert!(heard.iter().all(|u| u.language.as_deref() == Some("id")));
    assert_eq!(heard[0].start, Duration::ZERO);
}

#[test]
fn switches_only_after_two_sure_answers_in_a_row() {
    let mut r = run(vec![
        ("id", 0.9),
        ("en", 0.9),
        ("id", 0.9),
        ("en", 0.9),
        ("en", 0.9),
    ]);
    r.speak(17);
    r.auto.finish().unwrap();
    let opened = r.opened();
    let languages: Vec<&str> = opened.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(languages, ["id", "en"]);
    let heard = r.heard.lock().unwrap();
    let last = heard.last().unwrap();
    assert_eq!(last.language.as_deref(), Some("en"));
    // The new recognizer starts later in the session, so its times move with it.
    assert!(last.start > Duration::from_secs(5));
}

#[test]
fn a_new_language_is_heard_from_the_first_window_that_voted_for_it() {
    let mut r = run(vec![("id", 0.9), ("en", 0.9), ("en", 0.9)]);
    r.speak(11);
    r.auto.finish().unwrap();
    let opened = r.opened();
    let heard = r.heard.lock().unwrap();
    // Where the first window that voted "en" began.
    let began = heard.last().unwrap().start.as_secs() as usize;
    assert!(began > 0, "{heard:?}");
    let [(old, old_heard), (new, new_heard)] = &opened[..] else {
        panic!("{opened:?}")
    };
    assert_eq!((old.as_str(), new.as_str()), ("id", "en"));
    // "en" heard everything from there again; "id" kept hearing past it, so no audio waited.
    assert_eq!(*new_heard, RATE * (11 - began));
    assert!(*old_heard > RATE * began, "{opened:?}");
}

#[test]
fn a_replaced_recognizer_says_its_last_words_before_the_new_one_speaks() {
    let mut r = run(vec![("id", 0.9), ("en", 0.9), ("en", 0.9)]);
    r.speak(11);
    r.auto.finish().unwrap();
    let heard = r.heard.lock().unwrap();
    let languages: Vec<&str> = heard.iter().filter_map(|u| u.language.as_deref()).collect();
    let first = languages.iter().position(|l| *l == "en").unwrap();
    assert!(
        languages[first..].iter().all(|l| *l == "en"),
        "{languages:?}"
    );
    assert_eq!(heard[first - 1].text, "last");
}

#[test]
fn a_recognizer_that_never_finishes_cannot_hold_up_the_new_language() {
    let mut r = run_with(
        vec![("id", 0.9), ("en", 0.9), ("en", 0.9)],
        None,
        Duration::from_secs(60),
        None,
    );
    r.speak(11);
    let new_language = || {
        let heard = r.heard.lock().unwrap();
        heard.iter().any(|u| u.language.as_deref() == Some("en"))
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while !new_language() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(new_language(), "the new language was held");
    let heard = r.heard.lock().unwrap();
    assert!(
        heard.iter().all(|u| u.text != "last"),
        "late words were dropped"
    );
}

#[test]
fn a_slow_download_never_holds_up_the_audio() {
    // The download lasts until it is let go: a push that waited for it would never end.
    let (let_go, gate) = channel();
    let mut r = run_with(
        vec![("id", 0.9)],
        Some(Mutex::new(gate)),
        Duration::from_millis(50),
        None,
    );
    r.speak(8);
    assert!(r.opened().is_empty());
    let_go.send(()).unwrap();
    // Stopping waits for the recognizer, which then hears everything that was said.
    r.auto.finish().unwrap();
    assert_eq!(r.opened(), [("id".into(), RATE * 8)]);
}

/// How many detections `answers` lead to in 15 s of speech.
fn detections(answers: Vec<(&'static str, f32)>, hint: Option<&str>) -> usize {
    let mut r = run_with(
        answers,
        None,
        Duration::from_millis(50),
        hint.map(Into::into),
    );
    r.speak(15);
    *r.detections.lock().unwrap()
}

#[test]
fn detects_less_often_once_the_language_is_known() {
    let known = detections(vec![("id", 0.9); 20], None);
    let unknown = detections(vec![("id", 0.3); 20], None);
    assert!(known * 2 < unknown, "known {known}, unknown {unknown}");
}

#[test]
fn a_detector_that_stops_is_reported_once() {
    let mut r = run(vec![("panic", 0.9)]);
    r.speak(6);
    let stopped = Error::Graph("language detection stopped".into());
    assert_eq!(*r.errors.lock().unwrap(), [stopped]);
}

#[test]
fn unsure_answers_are_ignored() {
    let mut r = run(vec![("id", 0.3), ("en", 0.4)]);
    r.speak(6);
    assert!(r.opened().is_empty());
}

#[test]
fn stops_at_once_when_nobody_spoke() {
    let mut r = run(vec![]);
    r.speak(1);
    let started = Instant::now();
    r.auto.finish().unwrap();
    // Nothing is opening, so stopping never waits the opening limit of 3 s.
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn starts_in_the_language_heard_last_time_before_any_detection() {
    let mut r = run_hinted(vec![("en", 0.9)], "en-US");
    r.speak(2);
    assert_eq!(
        *r.detections.lock().unwrap(),
        0,
        "too little speech to detect"
    );
    let opened = r.opened();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].0, "en");
    assert!(!r.heard.lock().unwrap().is_empty());
    // The detector agrees, so nothing is opened again.
    r.speak(3);
    assert_eq!(r.opened().len(), 1);
}

#[test]
fn one_sure_answer_replaces_a_wrong_hint_from_the_first_word() {
    let mut r = run_hinted(vec![("id", 0.9)], "en");
    r.speak(5);
    r.auto.finish().unwrap();
    let opened = r.opened();
    let languages: Vec<&str> = opened.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(languages, ["en", "id"]);
    assert_eq!(opened[1].1, RATE * 5, "\"id\" heard everything again");
}

#[test]
fn a_confirmed_hint_is_detected_less_often() {
    let confirmed = detections(vec![("en", 0.9); 20], Some("en"));
    let unsure = detections(vec![("en", 0.3); 20], Some("en"));
    assert!(
        confirmed * 2 < unsure,
        "confirmed {confirmed}, unsure {unsure}"
    );
}

#[test]
fn a_hint_the_recognizer_cannot_hear_is_ignored() {
    let mut r = run_hinted(vec![], "fr");
    r.speak(2);
    assert!(r.opened().is_empty());
}

fn found(language: &str, confidence: f32) -> Detected {
    Detected {
        language: language.into(),
        confidence,
    }
}

#[test]
fn one_sure_answer_sets_the_language_and_a_switch_needs_two() {
    use openlang_core::auto_language::{Verdict, Votes};
    let mut votes = Votes::new();
    assert_eq!(votes.hear(&found("ms", 0.4), 0), Verdict::Wait);
    assert_eq!(
        votes.hear(&found("id", 0.7), 1),
        Verdict::Switch("id".into(), 1)
    );
    assert_eq!((votes.current(), votes.settled()), (Some("id"), true));
    assert_eq!(votes.hear(&found("id", 0.9), 2), Verdict::Agreed);
    // A neighbouring language once, even sure, does not move a settled one.
    assert_eq!(votes.hear(&found("ms", 0.8), 3), Verdict::Wait);
    assert!(votes.pending());
    // An unsure answer in between starts the count again.
    assert_eq!(votes.hear(&found("ms", 0.3), 4), Verdict::Wait);
    assert!(!votes.pending());
    assert_eq!(votes.hear(&found("en", 0.8), 5), Verdict::Wait);
    assert_eq!(
        votes.hear(&found("en", 0.8), 6),
        Verdict::Switch("en".into(), 5)
    );
}
