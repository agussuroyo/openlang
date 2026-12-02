use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use super::{Lane, started};
use crate::{
    Error, Result,
    auto_language::{AutoLanguage, Detection, needs_detector},
    domain::*,
    graph::{Emitter, Node},
    ports::*,
    sync::lock,
    timeline::Timeline,
};

/// Who talked is kept this long, for finals that come late.
const REMEMBER: Duration = Duration::from_secs(60);
/// A final is told again with its speaker when who talked becomes known within this long after
/// it ended: a voice is known only after some of its speech (`SPEAKER_LATE`). The 2 s more keep
/// a final for who talked that arrives after a later final.
const RELABEL: Duration = SPEAKER_LATE.saturating_add(Duration::from_secs(2));

/// Gives provider updates a stable identity, so no provider has to manage segments itself.
struct Segmenter {
    id: SegmentId,
    revision: u32,
    origin: Origin,
    /// The language asked for; `None` for Auto.
    language: Option<String>,
    offset: Option<Duration>,
    /// Text of the last partial, to close the segment when its final comes back empty.
    last: String,
    talk: Timeline,
    /// Recent finals whose speaker comes from `talk`, as last emitted.
    finals: VecDeque<Transcript>,
}

impl Segmenter {
    fn new(origin: Origin, language: Option<String>) -> Self {
        Self {
            id: SegmentId::new(),
            revision: 0,
            origin,
            language,
            offset: None,
            last: String::new(),
            talk: Timeline::default(),
            finals: VecDeque::new(),
        }
    }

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
        let known = Speaker::of(self.origin);
        let t = Transcript {
            segment: Segment {
                id: self.id,
                revision: self.revision,
                origin: self.origin,
                speaker: known.or_else(|| self.talk.who(start, end)),
                start,
                end,
                is_final: u.is_final,
            },
            language: u.language.or_else(|| self.language.clone()),
            text: u.text,
        };
        self.revision += 1;
        if u.is_final && known.is_none() {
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
    lane: Lane,
    /// Opens on the first sound instead of at start: lane B until it first talks.
    lazy: bool,
}

impl SttNode {
    /// Providers are tried in order until one opens. `detection` serves those that cannot detect.
    pub fn new(
        providers: Vec<(Arc<dyn SpeechToText>, Job)>,
        detection: Option<Detection>,
        origin: Origin,
        lane: Lane,
    ) -> Self {
        let language = providers.first().and_then(|(_, j)| j.source.clone());
        let segmenter = Segmenter::new(origin, language);
        Self {
            providers,
            detection,
            segmenter: Arc::new(Mutex::new(segmenter)),
            session: None,
            out: None,
            push_failed: false,
            told: None,
            output: None,
            lane,
            lazy: !lane.opens_at_start(),
        }
    }

    /// Remembers who talks, tells again the recent finals it names a speaker for, and tells
    /// the recognizer when someone else starts.
    fn hear_talkers(&mut self, said: Arc<Talkers>) -> Result<()> {
        let (from, to) = (said.from, said.to);
        let first = said.talkers.first().map(|t| t.speaker);
        let offset = {
            let mut segmenter = lock(&self.segmenter);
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
        let output = started(&self.output)?.clone();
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
        self.lane.name("stt")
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
                let mut s = lock(&segmenter);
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
        if self.lazy && !chunk.is_silence() {
            self.lazy = false;
            // Already reported; the lane then stays without a recognizer.
            let _ = self.open_first();
        }
        let Some(session) = &mut self.session else {
            return Ok(());
        };
        // Times from the recognizer start at the first audio it heard.
        lock(&self.segmenter).offset.get_or_insert(chunk.at);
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
    use crate::testing::{Driven, fake_provider, job};

    fn said(text: &str, is_final: bool, from: u64, to: u64) -> SttUpdate {
        SttUpdate {
            text: text.into(),
            language: None,
            start: Duration::from_secs(from),
            end: Duration::from_secs(to),
            is_final,
        }
    }

    /// Says the updates scripted for each push, or fails a push scripted as `None`; says
    /// "hello world" as its final at the end.
    #[derive(Clone)]
    struct Scripted(Vec<Option<Vec<SttUpdate>>>);
    fake_provider!(Scripted, "scripted");
    impl SpeechToText for Scripted {
        fn open(&self, _: &Job, out: SttOutput) -> Result<Box<dyn SttSession>> {
            Ok(Box::new(ScriptedSession {
                script: self.0.clone().into_iter(),
                out,
            }))
        }
    }
    struct ScriptedSession {
        script: std::vec::IntoIter<Option<Vec<SttUpdate>>>,
        out: SttOutput,
    }
    impl SttSession for ScriptedSession {
        fn push(&mut self, _: &AudioChunk) -> Result<()> {
            match self.script.next() {
                Some(None) => return Err(Error::Provider("bad chunk".into())),
                Some(Some(updates)) => updates.into_iter().for_each(|u| (self.out)(Ok(u))),
                None => {}
            }
            Ok(())
        }
        fn finish(&mut self) -> Result<()> {
            (self.out)(Ok(said("hello world", true, 0, 1)));
            Ok(())
        }
    }

    /// An `SttNode` over `script`, started on the test's thread.
    fn recognizing(script: Vec<Option<Vec<SttUpdate>>>) -> Driven<SttNode> {
        let stt: Arc<dyn SpeechToText> = Arc::new(Scripted(script));
        Driven::start(SttNode::new(
            vec![(stt, job())],
            None,
            Origin::System,
            Lane::A,
        ))
    }

    fn audio() -> Packet {
        Packet::Audio(Arc::new(AudioChunk {
            format: AudioFormat::SPEECH,
            samples: vec![0.1; 160],
            at: Duration::ZERO,
            speech: None,
        }))
    }

    #[test]
    fn an_empty_final_closes_the_shown_line_and_the_next_one_starts_fresh() {
        let mut stt = recognizing(vec![Some(vec![
            said("hello", false, 0, 1),
            said(" ", true, 0, 1),
            said("", true, 0, 1),
            said("again", false, 0, 1),
        ])]);
        stt.handle(audio());
        stt.node.finish().unwrap();
        let t = stt.transcripts();
        let texts: Vec<_> = t
            .iter()
            .map(|t| (t.text.as_str(), t.segment.is_final))
            .collect();
        assert_eq!(
            texts,
            [
                ("hello", false),
                ("hello", true),
                ("again", false),
                ("hello world", true)
            ]
        );
        assert_eq!(t[0].segment.id, t[1].segment.id);
        assert_ne!(t[1].segment.id, t[2].segment.id);
        assert_eq!(t[2].segment.id, t[3].segment.id);
    }

    #[test]
    fn each_run_of_failed_pushes_is_reported_once_and_recognition_goes_on() {
        let mut stt = recognizing(vec![None, None, Some(vec![]), None, Some(vec![])]);
        for _ in 0..5 {
            stt.handle(audio());
        }
        stt.node.finish().unwrap();
        let bad = Error::Provider("bad chunk".into());
        assert_eq!(stt.failures(), [bad.clone(), bad]);
        let last = stt.transcripts().pop().map(|t| t.text);
        assert_eq!(last.as_deref(), Some("hello world"));
    }

    fn talks(from: u64, to: u64, number: u8) -> Packet {
        Packet::Talkers(Arc::new(Talkers {
            from: Duration::from_secs(from),
            to: Duration::from_secs(to),
            talkers: vec![Talker {
                speaker: Speaker::Person { number },
                enrollment: Arc::default(),
            }],
        }))
    }

    #[test]
    fn a_final_is_told_again_once_its_voice_is_known() {
        let mut stt = recognizing(vec![Some(vec![
            said("long ago", true, 0, 1),
            said("hi", true, 10, 11),
        ])]);
        stt.handle(audio());
        let [old, first] = &stt.transcripts()[..] else {
            panic!("two finals")
        };
        assert_eq!(first.segment.speaker, None);
        stt.handle(talks(0, 12, 1));
        let again = stt.transcripts();
        let [again] = &again[..] else {
            panic!("{again:?}")
        };
        assert_ne!(old.segment.id, again.segment.id);
        assert_eq!(again.segment.id, first.segment.id);
        assert_eq!(again.segment.revision, first.segment.revision + 1);
        assert_eq!(again.segment.speaker, Some(Speaker::Person { number: 1 }));
        assert_eq!(again.text, "hi");
        stt.handle(talks(0, 12, 1));
        assert!(stt.transcripts().is_empty());
        stt.handle(talks(9, 13, 2));
        let changed = stt.transcripts();
        assert_eq!(
            changed[0].segment.speaker,
            Some(Speaker::Person { number: 2 })
        );
    }
}
