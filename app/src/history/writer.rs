//! Saves each finished line of a session on its own thread, so captions never wait for the disk.

use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use openlang_core::{
    Error, Result,
    domain::{EventBody, SessionEvent},
    ports::EventSink,
    utterance::{Line, Utterances},
};

use super::store::{Entry, Store, now_ms};
use crate::lock::lock;

/// How often lines waiting for a translation are checked.
const CHECK: Duration = Duration::from_secs(1);

pub struct Writer {
    events: mpsc::Sender<EventBody>,
    /// The last line that could not be saved, told with the next event the session hands over.
    failed: Arc<Mutex<Option<Error>>>,
}

impl Writer {
    /// Saves into the conversation `file`, which a session reopened for the same conversation
    /// keeps. Lines are saved only while `saving` says so, asked per line. `saved` hears every
    /// line once it is on disk, with the file it went to.
    pub fn start(
        store: Store,
        file: u64,
        saving: impl Fn() -> bool + Send + 'static,
        saved: impl Fn(u64, &Entry) + Send + 'static,
    ) -> Self {
        let (events, inbox) = mpsc::channel();
        let opened_at = now_ms();
        let failed = Arc::new(Mutex::new(None));
        let failing = failed.clone();
        std::thread::spawn(move || {
            Session {
                store,
                saved,
                failed: failing,
                saving: Box::new(saving),
                file,
                opened_at,
                clock: Instant::now(),
                lines: Utterances::default(),
            }
            .run(&inbox);
        });
        Self { events, failed }
    }
}

impl EventSink for Writer {
    fn accept(&self, event: &SessionEvent) -> Result<()> {
        let wanted = match &event.body {
            EventBody::Transcript(t) => t.segment.is_final,
            EventBody::Translation(t) => t.segment.is_final,
            EventBody::Started(_) | EventBody::Ended { .. } => true,
            _ => false,
        };
        if wanted {
            // Unbounded, so it never blocks; a send fails only once the thread is gone.
            let _ = self.events.send(event.body.clone());
        }
        lock(&self.failed).take().map_or(Ok(()), Err)
    }
}

struct Session<F> {
    store: Store,
    saved: F,
    failed: Arc<Mutex<Option<Error>>>,
    saving: Box<dyn Fn() -> bool + Send>,
    file: u64,
    /// When `clock` started, in milliseconds since 1970.
    opened_at: u64,
    clock: Instant,
    lines: Utterances,
}

impl<F: Fn(u64, &Entry)> Session<F> {
    fn run(mut self, inbox: &mpsc::Receiver<EventBody>) {
        loop {
            match inbox.recv_timeout(CHECK) {
                Ok(EventBody::Started(info)) => {
                    self.lines = Utterances::new(info.told_apart);
                }
                Ok(EventBody::Ended { .. }) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(body) => {
                    let line = self.lines.accept(&body, self.clock.elapsed());
                    line.into_iter().for_each(|l| self.save(l));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            let late = self.lines.due(self.clock.elapsed());
            late.into_iter().for_each(|l| self.save(l));
        }
        let rest = self.lines.drain();
        rest.into_iter().for_each(|l| self.save(l));
    }

    fn save(&mut self, line: Line) {
        if !(self.saving)() {
            return;
        }
        let entry = Entry {
            at: self.opened_at + line.at.as_millis() as u64,
            speaker: line.speaker,
            language: line.language,
            text: line.text,
            translation: line.translation,
        };
        match self.store.append(self.file, &entry) {
            Ok(()) => (self.saved)(self.file, &entry),
            Err(e) => *lock(&self.failed) = Some(e),
        }
    }
}
