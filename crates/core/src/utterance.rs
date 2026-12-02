//! Joins what was said, its translation and who said it into one finished line per segment.
//! Pure: the caller passes the time, so the waiting rule is tested without a clock.

use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};

use crate::domain::{
    EventBody, Origin, SPEAKER_LATE, Segment, SegmentId, Speaker, Transcript, Translation,
};

/// How long a final transcript waits for its translation before it is kept without one.
const WAIT: Duration = Duration::from_secs(5);
/// How long a line with words and translation waits for its speaker when its voice is told apart:
/// a voice is known only after some of its speech, and the final is told again once it is, up
/// to `SPEAKER_LATE` after it ended. A shorter wait wrote the line before its speaker came.
const SPEAKER_WAIT: Duration = SPEAKER_LATE;
/// Finished segments remembered, so words told again never make a second line.
const FINISHED_KEPT: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// When the speech began, from the start of the session.
    pub at: Duration,
    pub speaker: Option<Speaker>,
    pub language: Option<String>,
    pub text: String,
    pub translation: Option<String>,
}

/// What is known of one segment so far.
#[derive(Default)]
struct Pending {
    transcript: Option<Transcript>,
    translation: Option<String>,
    speaker: Option<Speaker>,
    since: Duration,
    /// Its voice is told apart, so a speaker may still come.
    speaker_may_come: bool,
}

impl Pending {
    fn complete(&self, now: Duration) -> bool {
        let speaker_settled = self.speaker.is_some()
            || !self.speaker_may_come
            || now.saturating_sub(self.since) >= SPEAKER_WAIT;
        self.transcript.is_some() && self.translation.is_some() && speaker_settled
    }

    fn line(self) -> Option<Line> {
        let t = self.transcript?;
        Some(Line {
            at: t.segment.start,
            speaker: self.speaker,
            language: t.language,
            text: t.text,
            translation: self.translation,
        })
    }
}

#[derive(Default)]
pub struct Utterances {
    pending: HashMap<SegmentId, Pending>,
    finished: VecDeque<SegmentId>,
    /// Sources whose lines wait for a speaker; without any, every line finishes at once.
    told_apart: Vec<Origin>,
}

impl Utterances {
    /// Lines from `told_apart` wait up to `SPEAKER_WAIT` for a speaker; `SessionInfo::told_apart`.
    pub fn new(told_apart: Vec<Origin>) -> Self {
        Self {
            told_apart,
            ..Self::default()
        }
    }

    /// Takes one event; returns the line it finished, if any. Partials and what comes again
    /// about a finished line are ignored.
    pub fn accept(&mut self, body: &EventBody, now: Duration) -> Option<Line> {
        let id = match body {
            EventBody::Transcript(t) => t.segment.id,
            EventBody::Translation(t) => t.segment.id,
            _ => return None,
        };
        if self.finished.contains(&id) {
            return None;
        }
        match body {
            EventBody::Transcript(t) if t.segment.is_final => self.transcript(t, now),
            EventBody::Translation(t) if t.segment.is_final => self.translation(t, now),
            _ => None,
        }
    }

    fn transcript(&mut self, t: &Transcript, now: Duration) -> Option<Line> {
        if t.text.trim().is_empty() {
            return None;
        }
        let id = t.segment.id;
        let pending = self.entry(&t.segment, now);
        pending.speaker = t.segment.speaker.or(pending.speaker);
        if pending.transcript.is_none() {
            pending.since = now;
        }
        pending.transcript = Some(t.clone());
        self.finish(id, now)
    }

    fn translation(&mut self, t: &Translation, now: Duration) -> Option<Line> {
        let id = t.segment.id;
        let pending = self.entry(&t.segment, now);
        pending.speaker = t.segment.speaker.or(pending.speaker);
        pending.translation = Some(t.text.clone());
        self.finish(id, now)
    }

    /// The line, once its words, their translation and its speaker are here, or the speaker
    /// was waited for long enough.
    fn finish(&mut self, id: SegmentId, now: Duration) -> Option<Line> {
        let p = self.pending.get(&id)?;
        if !p.complete(now) {
            return None;
        }
        self.take(id)
    }

    fn take(&mut self, id: SegmentId) -> Option<Line> {
        let line = self.pending.remove(&id)?.line()?;
        self.finished.push_back(id);
        if self.finished.len() > FINISHED_KEPT {
            self.finished.pop_front();
        }
        Some(line)
    }

    fn entry(&mut self, segment: &Segment, now: Duration) -> &mut Pending {
        let speaker_may_come = self.told_apart.contains(&segment.origin);
        self.pending.entry(segment.id).or_insert_with(|| Pending {
            since: now,
            speaker_may_come,
            ..Pending::default()
        })
    }

    /// Lines whose speaker or translation did not come in time, oldest first: a speaker within
    /// `SPEAKER_WAIT`, a translation within `WAIT`. A translation whose transcript never came is
    /// dropped after the same wait.
    pub fn due(&mut self, now: Duration) -> Vec<Line> {
        let late: Vec<SegmentId> = self
            .pending
            .iter()
            .filter(|(_, p)| p.complete(now) || now.saturating_sub(p.since) >= WAIT)
            .map(|(id, _)| *id)
            .collect();
        let lines = late.into_iter().filter_map(|id| self.take(id)).collect();
        sorted(lines)
    }

    /// Every line still waiting, oldest first, for when the session ends.
    pub fn drain(&mut self) -> Vec<Line> {
        let lines = self.pending.drain().filter_map(|(_, p)| p.line()).collect();
        sorted(lines)
    }
}

fn sorted(mut lines: Vec<Line>) -> Vec<Line> {
    lines.sort_by_key(|l| l.at);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(id: SegmentId, is_final: bool, start: u64) -> Segment {
        Segment {
            id,
            revision: 0,
            origin: Origin::System,
            speaker: Some(Speaker::Person { number: 1 }),
            start: Duration::from_secs(start),
            end: Duration::from_secs(start + 1),
            is_final,
        }
    }

    fn said(id: SegmentId, text: &str, is_final: bool) -> EventBody {
        EventBody::Transcript(Transcript {
            segment: segment(id, is_final, 1),
            language: Some("en".into()),
            text: text.into(),
        })
    }

    fn translated(id: SegmentId, text: &str) -> EventBody {
        EventBody::Translation(Translation {
            segment: segment(id, true, 1),
            source: "en".into(),
            language: "id".into(),
            text: text.into(),
            settled: text.encode_utf16().count(),
        })
    }

    /// The same event, about a voice not known yet.
    fn unknown(mut body: EventBody) -> EventBody {
        match &mut body {
            EventBody::Transcript(t) => t.segment.speaker = None,
            EventBody::Translation(t) => t.segment.speaker = None,
            _ => {}
        }
        body
    }

    const fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    /// A session that tells the voices of system audio apart.
    fn telling_apart() -> Utterances {
        Utterances::new(vec![Origin::System])
    }

    #[test]
    fn a_line_is_finished_when_its_translation_arrives() {
        let mut u = Utterances::default();
        let id = SegmentId::new();
        assert_eq!(u.accept(&said(id, "Hello", false), secs(0)), None);
        assert_eq!(u.accept(&said(id, "Hello there", true), secs(1)), None);
        let line = u.accept(&translated(id, "Halo"), secs(2)).unwrap();
        assert_eq!(line.text, "Hello there");
        assert_eq!(line.translation.as_deref(), Some("Halo"));
        assert_eq!(line.at, secs(1));
        assert!(u.drain().is_empty());
    }

    #[test]
    fn a_translation_before_its_transcript_still_joins() {
        let mut u = Utterances::default();
        let id = SegmentId::new();
        assert_eq!(u.accept(&translated(id, "Halo"), secs(0)), None);
        let line = u.accept(&said(id, "Hello", true), secs(0)).unwrap();
        assert_eq!(line.translation.as_deref(), Some("Halo"));
    }

    #[test]
    fn without_a_translation_the_line_is_kept_after_the_wait() {
        let mut u = Utterances::default();
        let id = SegmentId::new();
        u.accept(&said(id, "Hello", true), secs(10));
        assert!(u.due(secs(14)).is_empty());
        let lines = u.due(secs(15));
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].translation, None);
        assert!(u.due(secs(30)).is_empty());
    }

    #[test]
    fn a_lone_translation_is_dropped_after_the_wait() {
        let mut u = Utterances::default();
        u.accept(&translated(SegmentId::new(), "Halo"), secs(0));
        assert!(u.due(secs(5)).is_empty());
        assert!(u.drain().is_empty());
    }

    #[test]
    fn the_speaker_comes_from_whichever_part_knows_it() {
        let mut u = Utterances::default();
        let id = SegmentId::new();
        u.accept(&unknown(said(id, "Hello", true)), secs(0));
        let mut heard = translated(id, "Halo");
        if let EventBody::Translation(t) = &mut heard {
            t.segment.speaker = Some(Speaker::Person { number: 2 });
        }
        let line = u.accept(&heard, secs(0)).unwrap();
        assert_eq!(line.speaker, Some(Speaker::Person { number: 2 }));
    }

    #[test]
    fn empty_speech_makes_no_line_and_the_end_keeps_the_rest_in_order() {
        let mut u = Utterances::default();
        u.accept(&said(SegmentId::new(), "  ", true), secs(0));
        let late = SegmentId::new();
        let mut early = said(SegmentId::new(), "First", true);
        if let EventBody::Transcript(t) = &mut early {
            t.segment.start = secs(0);
        }
        u.accept(&said(late, "Second", true), secs(0));
        u.accept(&early, secs(0));
        let lines = u.drain();
        assert_eq!(
            lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            ["First", "Second"]
        );
    }

    #[test]
    fn a_line_waits_for_its_speaker_told_again_and_is_never_doubled() {
        let mut u = telling_apart();
        let id = SegmentId::new();
        assert_eq!(u.accept(&unknown(said(id, "Hello", true)), secs(0)), None);
        assert_eq!(u.accept(&unknown(translated(id, "Halo")), secs(0)), None);
        let line = u.accept(&said(id, "Hello", true), secs(1)).unwrap();
        assert_eq!(line.speaker, Some(Speaker::Person { number: 1 }));
        assert_eq!(line.at, secs(1));
        assert_eq!(u.accept(&said(id, "Hello", true), secs(1)), None);
        assert_eq!(u.accept(&translated(id, "Halo"), secs(1)), None);
        assert!(u.drain().is_empty());
    }

    #[test]
    fn a_speaker_not_known_in_time_is_left_out() {
        let mut u = telling_apart();
        let id = SegmentId::new();
        u.accept(&unknown(said(id, "Hello", true)), secs(10));
        u.accept(&unknown(translated(id, "Halo")), secs(10));
        let due = secs(10) + SPEAKER_WAIT;
        assert!(u.due(due - Duration::from_millis(1)).is_empty());
        let lines = u.due(due);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].speaker, None);
        assert_eq!(u.accept(&said(id, "Hello", true), due + secs(1)), None);
        assert!(u.drain().is_empty());
    }

    #[test]
    fn without_telling_voices_apart_a_line_never_waits_for_a_speaker() {
        let mut u = Utterances::default();
        let id = SegmentId::new();
        u.accept(&unknown(said(id, "Hello", true)), secs(0));
        let line = u.accept(&unknown(translated(id, "Halo")), secs(0)).unwrap();
        assert_eq!(line.speaker, None);
    }

    #[test]
    fn a_source_not_told_apart_never_waits_for_a_speaker() {
        let mut u = Utterances::new(vec![Origin::Microphone]);
        let id = SegmentId::new();
        u.accept(&unknown(said(id, "Hello", true)), secs(0));
        assert!(
            u.accept(&unknown(translated(id, "Halo")), secs(0))
                .is_some()
        );
    }

    #[test]
    fn a_line_whose_speaker_is_known_finishes_at_once() {
        let mut u = telling_apart();
        let id = SegmentId::new();
        u.accept(&said(id, "Hello", true), secs(0));
        let line = u.accept(&translated(id, "Halo"), secs(0)).unwrap();
        assert_eq!(line.speaker, Some(Speaker::Person { number: 1 }));
    }
}
