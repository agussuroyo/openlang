//! Joins what was said, its translation and who said it into one finished line per segment.
//! Pure: the caller passes the time, so the waiting rule is tested without a clock.

use std::{collections::HashMap, time::Duration};

use crate::domain::{EventBody, SegmentId, Speaker, Transcript, Translation};

/// How long a final transcript waits for its translation before it is kept without one.
pub const WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// When the speech began, from the start of the session.
    pub at: Duration,
    pub speaker: Option<Speaker>,
    pub language: String,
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
}

impl Pending {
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
}

impl Utterances {
    /// Takes one event; returns the line it finished, if any. Partials are ignored.
    pub fn accept(&mut self, body: &EventBody, now: Duration) -> Option<Line> {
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
        let pending = self.entry(id, now);
        pending.speaker = t.segment.speaker.or(pending.speaker);
        pending.transcript = Some(t.clone());
        pending.since = now;
        self.finish(id)
    }

    fn translation(&mut self, t: &Translation, now: Duration) -> Option<Line> {
        let id = t.segment.id;
        let pending = self.entry(id, now);
        pending.speaker = t.segment.speaker.or(pending.speaker);
        pending.translation = Some(t.text.clone());
        self.finish(id)
    }

    /// The line, once both its words and their translation are here.
    fn finish(&mut self, id: SegmentId) -> Option<Line> {
        let p = self.pending.get(&id)?;
        if p.transcript.is_none() || p.translation.is_none() {
            return None;
        }
        self.pending.remove(&id)?.line()
    }

    fn entry(&mut self, id: SegmentId, now: Duration) -> &mut Pending {
        self.pending.entry(id).or_insert_with(|| Pending {
            since: now,
            ..Pending::default()
        })
    }

    /// Lines whose translation did not come within `WAIT`, oldest first. A translation whose
    /// transcript never came is dropped after the same wait.
    pub fn due(&mut self, now: Duration) -> Vec<Line> {
        let late: Vec<SegmentId> = self
            .pending
            .iter()
            .filter(|(_, p)| now.saturating_sub(p.since) >= WAIT)
            .map(|(id, _)| *id)
            .collect();
        let lines = late
            .into_iter()
            .filter_map(|id| self.pending.remove(&id)?.line())
            .collect();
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
    use crate::domain::{Origin, Segment};

    fn segment(id: SegmentId, is_final: bool, start: u64) -> Segment {
        Segment {
            id,
            revision: 0,
            origin: Origin::System,
            speaker: None,
            start: Duration::from_secs(start),
            end: Duration::from_secs(start + 1),
            is_final,
        }
    }

    fn said(id: SegmentId, text: &str, is_final: bool) -> EventBody {
        EventBody::Transcript(Transcript {
            segment: segment(id, is_final, 1),
            language: "en".into(),
            text: text.into(),
        })
    }

    fn translated(id: SegmentId, text: &str) -> EventBody {
        EventBody::Translation(Translation {
            segment: segment(id, true, 1),
            source: "en".into(),
            language: "id".into(),
            text: text.into(),
        })
    }

    const fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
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
        u.accept(&said(id, "Hello", true), secs(0));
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
}
