use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use super::started;
use crate::{
    Error, Result,
    auto_language::{AutoLanguage, Detection, needs_detector},
    domain::*,
    graph::{Emitter, Node},
    ports::*,
    timeline::Timeline,
};

/// Who talked is kept this long, for finals that come late.
const REMEMBER: Duration = Duration::from_secs(60);

/// Gives provider updates a stable identity, so no provider has to manage segments itself.
struct Segmenter {
    id: SegmentId,
    revision: u32,
    origin: Origin,
    language: String,
    offset: Option<Duration>,
    /// Text of the last partial, to close the segment when its final comes back empty.
    last: String,
    talk: Timeline,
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
        let (start, end) = (offset + u.start, offset + u.end);
        let t = Transcript {
            segment: Segment {
                id: self.id,
                revision: self.revision,
                origin: self.origin,
                speaker: Speaker::of(self.origin).or_else(|| self.talk.who(start, end)),
                start,
                end,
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
    /// The speaker the recognizer was last told about, and from when.
    told: Option<(Duration, Speaker)>,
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
            talk: Timeline::default(),
        };
        Self {
            providers,
            detection,
            segmenter: Arc::new(Mutex::new(segmenter)),
            session: None,
            out: None,
            push_failed: false,
            told: None,
        }
    }

    fn segmenter(&self) -> std::sync::MutexGuard<'_, Segmenter> {
        self.segmenter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Remembers who talks, and tells the recognizer when someone else starts.
    fn hear_talkers(&mut self, said: Arc<Talkers>) {
        let (from, first) = (said.from, said.talkers.first().map(|t| t.speaker));
        let offset = {
            let mut segmenter = self.segmenter();
            segmenter.talk.forget(said.to.saturating_sub(REMEMBER));
            segmenter.talk.insert(said);
            segmenter.offset
        };
        let (Some(speaker), Some(offset), Some(session)) = (first, offset, &mut self.session)
        else {
            return;
        };
        if self
            .told
            .is_some_and(|(at, told)| told == speaker || from <= at)
        {
            return;
        }
        self.told = Some((from, speaker));
        session.talker(from.saturating_sub(offset), speaker);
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
        &[PacketKind::Audio, PacketKind::Talkers]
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
        let chunk = match packet {
            Packet::Audio(chunk) => chunk,
            Packet::Talkers(said) => {
                self.hear_talkers(said);
                return Ok(());
            }
            _ => return Ok(()),
        };
        self.segmenter().offset.get_or_insert(chunk.at);
        let Some(session) = &mut self.session else {
            return Ok(());
        };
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
