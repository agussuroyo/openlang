//! What the tests of the nodes share: a node run on the test's thread, and fakes.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

use crate::{
    Error, Result,
    domain::*,
    graph::{Node, Probe},
    ports::*,
    sync::lock,
};

/// Implements `Provider` for a fake named `$id`, found `$location` (on this computer by default).
macro_rules! fake_provider {
    ($t:ty, $id:literal) => {
        fake_provider!($t, $id, |_| $crate::ports::Location::OnDevice);
    };
    ($t:ty, $id:literal, $location:expr) => {
        impl $crate::ports::Provider for $t {
            fn descriptor(&self) -> &$crate::ports::Descriptor {
                static DESCRIPTOR: $crate::ports::Descriptor = $crate::ports::Descriptor {
                    id: $id,
                    name: $id,
                    summary: "",
                    fields: Vec::new(),
                };
                &DESCRIPTOR
            }
            fn location(&self, _: &$crate::ports::Options) -> $crate::ports::Location {
                let location: fn(&Self) -> $crate::ports::Location = $location;
                location(self)
            }
        }
    };
}
pub(crate) use fake_provider;

/// A node started on the test's thread. What it emits waits in `probe`, what it reports in
/// `reports`.
pub(crate) struct Driven<N> {
    pub(crate) node: N,
    pub(crate) probe: Probe,
    reports: Arc<Mutex<Vec<EventBody>>>,
}

impl<N: Node> Driven<N> {
    pub(crate) fn start(mut node: N) -> Self {
        let reports = Arc::new(Mutex::new(Vec::new()));
        let log = reports.clone();
        let (probe, out) = Probe::new(1, Arc::new(move |body| lock(&log).push(body)));
        node.start(out).expect("the node starts");
        Self {
            node,
            probe,
            reports,
        }
    }

    pub(crate) fn handle(&mut self, packet: Packet) {
        self.node.handle(packet).expect("the node handles it");
    }

    /// What the node told so far: failures and arrivals.
    pub(crate) fn reports(&self) -> Vec<EventBody> {
        lock(&self.reports).clone()
    }

    /// The errors the node reported so far.
    pub(crate) fn failures(&self) -> Vec<Error> {
        self.reports()
            .into_iter()
            .filter_map(|body| match body {
                EventBody::Failed { error, .. } => Some(error),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn translations(&self) -> Vec<Translation> {
        self.probe
            .take(0)
            .into_iter()
            .filter_map(|p| match p {
                Packet::Translation(t) => Some((*t).clone()),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn transcripts(&self) -> Vec<Transcript> {
        self.probe
            .take(0)
            .into_iter()
            .filter_map(|p| match p {
                Packet::Transcript(t) => Some((*t).clone()),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn audio(&self) -> Vec<AudioChunk> {
        self.probe
            .take(0)
            .into_iter()
            .filter_map(|p| match p {
                Packet::Audio(c) => Some((*c).clone()),
                _ => None,
            })
            .collect()
    }
}

/// Runs an audio node on `audio`, 16 kHz from 2 s on, in chunks of 700 samples. Returns what it
/// reported and what it sent on.
pub(crate) fn run_audio<N: Node>(node: N, audio: &[f32]) -> (Vec<Error>, Vec<AudioChunk>) {
    let mut node = Driven::start(node);
    for (i, part) in audio.chunks(700).enumerate() {
        node.handle(Packet::Audio(Arc::new(AudioChunk {
            format: AudioFormat::SPEECH,
            samples: part.to_vec(),
            at: Duration::from_secs(2) + speech_duration(i * 700),
            speech: None,
        })));
    }
    node.node.finish().expect("the node finishes");
    (node.failures(), node.audio())
}

/// A transcript of `text` in English, in segment `id`.
pub(crate) fn transcript(id: SegmentId, text: &str, is_final: bool) -> Packet {
    Packet::Transcript(Arc::new(Transcript {
        segment: Segment {
            id,
            revision: 0,
            origin: Origin::System,
            speaker: None,
            start: Duration::ZERO,
            end: Duration::from_secs(1),
            is_final,
        },
        language: Some("en-US".into()),
        text: text.into(),
    }))
}

pub(crate) fn job() -> Job {
    Job {
        source: Some("en-US".into()),
        target: "id".into(),
        options: Options::default(),
    }
}

/// Answers `name:text` at once, and remembers every text it was asked and how often it was
/// opened.
#[derive(Clone, Default)]
pub(crate) struct Echo {
    pub(crate) name: &'static str,
    pub(crate) online: bool,
    pub(crate) asked: Arc<Mutex<Vec<String>>>,
    pub(crate) opens: Arc<AtomicUsize>,
}

fake_provider!(Echo, "echo", |echo| if echo.online {
    Location::Network
} else {
    Location::OnDevice
});

impl Echo {
    pub(crate) fn named(name: &'static str) -> Self {
        Self {
            name,
            ..Self::default()
        }
    }

    pub(crate) fn asked(&self) -> Vec<String> {
        lock(&self.asked).clone()
    }

    pub(crate) fn opens(&self) -> usize {
        self.opens.load(SeqCst)
    }
}

impl Translator for Echo {
    fn open(&self, _: &Job) -> Result<Box<dyn TranslatorSession>> {
        self.opens.fetch_add(1, SeqCst);
        Ok(Box::new(self.clone()))
    }
}

impl TranslatorSession for Echo {
    fn translate(&mut self, text: &str, _: &str) -> Result<String> {
        lock(&self.asked).push(text.to_owned());
        Ok(format!("{}:{text}", self.name))
    }
}
