use std::{
    collections::VecDeque,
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
/// A final is told again with its speaker when who talked becomes known within this long after
/// it ended: a voice is known only after some of its speech.
const RELABEL: Duration = Duration::from_secs(5);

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
    /// Recent finals whose speaker comes from `talk`, as last emitted.
    finals: VecDeque<Transcript>,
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
        if u.is_final && Speaker::of(self.origin).is_none() {
            self.forget_finals(end);
            self.finals.push_back(t.clone());
        }
        if u.is_final {
            self.id = SegmentId::new();
            self.revision = 0;
            self.last.clear();
        } else {
            self.last.clone_from(&t.text);
        }
        t
    }

    fn forget_finals(&mut self, now: Duration) {
        self.finals.retain(|t| t.segment.end + RELABEL > now);
    }

    /// Recent finals whose speaker `talk` now tells differently, as the next revision of each.
    fn relabel(&mut self, known_until: Duration) -> Vec<Transcript> {
        self.forget_finals(known_until);
        let mut changed = Vec::new();
        for t in &mut self.finals {
            let speaker = self.talk.who(t.segment.start, t.segment.end);
            if speaker.is_none() || speaker == t.segment.speaker {
                continue;
            }
            t.segment.speaker = speaker;
            t.segment.revision += 1;
            changed.push(t.clone());
        }
        changed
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
    output: Option<SttOutput>,
    /// Opens on the first sound instead of at start.
    lazy: bool,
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
            finals: VecDeque::new(),
        };
        Self {
            providers,
            detection,
            segmenter: Arc::new(Mutex::new(segmenter)),
            session: None,
            out: None,
            push_failed: false,
            told: None,
            output: None,
            lazy: false,
        }
    }

    /// Opens on the first sound, so a lane silent until two voices talk at once costs nothing
    /// before.
    pub fn lazy(mut self) -> Self {
        self.lazy = true;
        self
    }

    fn segmenter(&self) -> std::sync::MutexGuard<'_, Segmenter> {
        self.segmenter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Remembers who talks, tells again the recent finals it names a speaker for, and tells
    /// the recognizer when someone else starts.
    fn hear_talkers(&mut self, said: Arc<Talkers>) -> Result<()> {
        let (from, to) = (said.from, said.to);
        let first = said.talkers.first().map(|t| t.speaker);
        let offset = {
            let mut segmenter = self.segmenter();
            segmenter.talk.forget(to.saturating_sub(REMEMBER));
            segmenter.talk.insert(said);
            let out = started(&self.out)?;
            for t in segmenter.relabel(to) {
                out.emit(Packet::Transcript(Arc::new(t)));
            }
            segmenter.offset
        };
        let (Some(speaker), Some(offset), Some(session)) = (first, offset, &mut self.session)
        else {
            return Ok(());
        };
        if self
            .told
            .is_some_and(|(at, told)| told == speaker || from <= at)
        {
            return Ok(());
        }
        self.told = Some((from, speaker));
        session.talker(from.saturating_sub(offset), speaker);
        Ok(())
    }

    /// Tries providers in order until one opens; each failure is reported.
    fn open_first(&mut self) -> Result<()> {
        let out = started(&self.out)?.clone();
        let output = self
            .output
            .clone()
            .ok_or_else(|| Error::Graph("node used before start".into()))?;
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
        self.output = Some(output);
        if self.lazy {
            return Ok(());
        }
        self.open_first()
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        let chunk = match packet {
            Packet::Audio(chunk) => chunk,
            Packet::Talkers(said) => return self.hear_talkers(said),
            _ => return Ok(()),
        };
        if self.lazy && chunk.samples.iter().any(|s| *s != 0.0) {
            self.lazy = false;
            // Already reported; the lane then stays without a recognizer.
            let _ = self.open_first();
        }
        let Some(session) = &mut self.session else {
            return Ok(());
        };
        // Times from the recognizer start at the first audio it heard.
        let segmenter = self.segmenter.lock();
        segmenter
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

#[cfg(test)]
mod tests {
    use super::*;

    fn segmenter() -> Segmenter {
        Segmenter {
            id: SegmentId::new(),
            revision: 0,
            origin: Origin::System,
            language: "en".into(),
            offset: Some(Duration::ZERO),
            last: String::new(),
            talk: Timeline::default(),
            finals: VecDeque::new(),
        }
    }

    fn update(text: &str, from: u64, to: u64) -> SttUpdate {
        SttUpdate {
            text: text.into(),
            language: None,
            start: Duration::from_secs(from),
            end: Duration::from_secs(to),
            is_final: true,
        }
    }

    fn talks(from: u64, to: u64, number: u8) -> Arc<Talkers> {
        Arc::new(Talkers {
            from: Duration::from_secs(from),
            to: Duration::from_secs(to),
            talkers: vec![Talker {
                speaker: Speaker::Person { number },
                enrollment: Arc::default(),
            }],
        })
    }

    #[test]
    fn a_final_is_told_again_once_its_voice_is_known() {
        let mut s = segmenter();
        let old = s.transcript(update("long ago", 0, 1));
        let first = s.transcript(update("hi", 10, 11));
        assert_eq!(first.segment.speaker, None);
        s.talk.insert(talks(0, 12, 1));
        let again = s.relabel(Duration::from_secs(12));
        let [again] = &again[..] else {
            panic!("{again:?}")
        };
        assert_ne!(old.segment.id, again.segment.id);
        assert_eq!(again.segment.id, first.segment.id);
        assert_eq!(again.segment.revision, first.segment.revision + 1);
        assert_eq!(again.segment.speaker, Some(Speaker::Person { number: 1 }));
        assert_eq!(again.text, "hi");
        assert!(s.relabel(Duration::from_secs(12)).is_empty());
        s.talk.insert(talks(9, 13, 2));
        let changed = s.relabel(Duration::from_secs(13));
        assert_eq!(
            changed[0].segment.speaker,
            Some(Speaker::Person { number: 2 })
        );
    }
}
