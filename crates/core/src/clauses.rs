//! Speech translated clause by clause: a complete clause is translated once, so each new partial
//! costs only its last, still growing clause, and the final only what changed. A growing clause
//! is cut after words that settled, so their translation settles too instead of changing with
//! every word that follows (a target language that orders words differently rewrites it).

use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
};

use crate::{Result, domain::SegmentId, language::ends_clause, settle::units, sync::lock};

/// Recent segments a translate node remembers: their clause translations here, and in
/// `TranslateNode` the finals ended and their translations. It must cover every final that can
/// still be told again with its speaker (`RELABEL` in `nodes/stt.rs`, finals a pause apart) and
/// every segment whose final may still be on its way.
pub(crate) const RECENT_SEGMENTS: usize = 16;

/// A translation already known, or text to ask the translator for.
enum Part<'a> {
    Known(String),
    Ask(&'a str),
}

/// Words of a growing clause that settled make a piece of their own once there are this many
/// (characters in text without spaces): translated once, their translation settles with them.
/// Fewer words translate too poorly alone.
const CUT_WORDS: usize = 4;

/// What one segment's partials translated.
struct Known {
    segment: SegmentId,
    /// Translations by clause, or run of clauses or pieces, known by its words.
    translated: HashMap<String, String>,
    /// Where unfinished speech is cut inside a clause: after how many words, and those words.
    cuts: Vec<(usize, String)>,
}

/// Clause translations of the latest segments, shared by their partials and their final.
#[derive(Default)]
pub struct Clauses {
    segments: Mutex<VecDeque<Known>>,
}

impl Clauses {
    /// Translates unfinished `text` of `segment`, reusing every run of clauses already
    /// translated by an earlier call, the longest first. Translating happens outside the lock, so
    /// callers never wait for each other.
    ///
    /// Each call to a translator costs a fixed overhead. Unfinished speech still pays it per
    /// missing clause, and keeps each one, so the next partial can reuse it.
    ///
    /// Returns the translation and how much of it (in bytes) has settled: the translations of
    /// the leading complete clauses and pieces within the first `settled` bytes of `text`, which
    /// the next partial reuses as they are.
    pub fn translate_partial(
        &self,
        segment: SegmentId,
        text: &str,
        settled: usize,
        separator: &str,
        mut translate: impl FnMut(&str) -> Result<String>,
    ) -> Result<(String, usize)> {
        let mut out = String::new();
        let mut fixed = 0;
        let mut steady = true;
        let pieces = self.pieces(segment, text, settled);
        for (part, end) in self.plan(segment, text, &pieces, false) {
            let translated = match part {
                Part::Known(known) => known,
                Part::Ask(clause) => {
                    let translated = translate(clause)?;
                    self.put(segment, clause, &translated);
                    translated
                }
            };
            if !out.is_empty() {
                out.push_str(separator);
            }
            out.push_str(&translated);
            let complete = end < text.trim_end().len() || ends_clause(&text[..end]);
            steady &= complete && end <= settled;
            if steady {
                fixed = out.len();
            }
        }
        Ok((out, fixed))
    }

    /// Like `translate_partial`, for the final of `segment`. A final has no next partial, so its
    /// missing clauses that follow each other go in one call, and nothing is kept.
    pub fn translate_final(
        &self,
        segment: SegmentId,
        text: &str,
        separator: &str,
        mut translate: impl FnMut(&str) -> Result<String>,
    ) -> Result<String> {
        let parts = self
            .plan(segment, text, &split(text), true)
            .into_iter()
            .map(|(part, _)| match part {
                Part::Known(known) => Ok(known),
                Part::Ask(run) => translate(run),
            });
        Ok(parts.collect::<Result<Vec<_>>>()?.join(separator))
    }

    /// What to ask the translator for: each run of clauses already known, the longest first, and
    /// the rest, with missing clauses that follow each other joined when `join_missing`. Each part
    /// comes with where its source ends in `text`.
    fn plan<'a>(
        &self,
        segment: SegmentId,
        text: &'a str,
        clauses: &[&'a str],
        join_missing: bool,
    ) -> Vec<(Part<'a>, usize)> {
        let end = |clause: &str| clause.as_ptr() as usize - text.as_ptr() as usize + clause.len();
        let mut plan = Vec::new();
        let mut i = 0;
        while i < clauses.len() {
            let known = (i..clauses.len()).rev().find_map(|j| {
                let run = span(text, clauses[i], clauses[j]);
                self.get(segment, run).map(|known| (j, known))
            });
            match (known, plan.last_mut()) {
                (Some((j, known)), _) => {
                    plan.push((Part::Known(known), end(clauses[j])));
                    i = j;
                }
                (None, Some((Part::Ask(asked), until))) if join_missing => {
                    *asked = span(text, asked, clauses[i]);
                    *until = end(clauses[i]);
                }
                (None, _) => plan.push((Part::Ask(clauses[i]), end(clauses[i]))),
            }
            i += 1;
        }
        plan
    }

    /// The clauses of unfinished `text`, with the growing one cut after words that settled
    /// (within its first `settled` bytes), so they keep their translation while it grows. A cut
    /// stays while the words before it stay the same.
    fn pieces<'a>(&self, segment: SegmentId, text: &'a str, settled: usize) -> Vec<&'a str> {
        let words = units(text);
        let said = |n: usize| {
            words[..n]
                .iter()
                .map(|(_, w)| w.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut segments = lock(&self.segments);
        let known = Self::entry(&mut segments, segment);
        let kept = known
            .cuts
            .iter()
            .take_while(|(n, before)| *n < words.len() && said(*n) == *before)
            .count();
        known.cuts.truncate(kept);
        let agreed = words.iter().take_while(|(end, _)| *end <= settled).count();
        let clause_start = (0..agreed)
            .rev()
            .find(|&i| ends_clause(&text[..words[i].0]))
            .map_or(0, |i| i + 1);
        let from = known.cuts.last().map_or(0, |(n, _)| *n).max(clause_start);
        if agreed < words.len() && agreed >= from + CUT_WORDS {
            known.cuts.push((agreed, said(agreed)));
        }
        let mut cuts = known.cuts.iter().map(|(n, _)| words[*n - 1].0).peekable();
        let mut pieces = Vec::new();
        for clause in split(text) {
            let mut rest = clause;
            let end = |part: &str| part.as_ptr() as usize - text.as_ptr() as usize + part.len();
            let start = end(clause) - clause.len();
            while let Some(&cut) = cuts.peek() {
                if cut <= start {
                    cuts.next();
                    continue;
                }
                if cut >= end(clause) {
                    break;
                }
                let at = cut - (end(rest) - rest.len());
                pieces.push(rest[..at].trim());
                rest = rest[at..].trim();
                cuts.next();
            }
            pieces.push(rest);
        }
        pieces
    }

    /// The translations of `segment`, remembered from now on as one of the latest.
    fn entry(segments: &mut VecDeque<Known>, segment: SegmentId) -> &mut Known {
        let at = match segments.iter().position(|k| k.segment == segment) {
            Some(at) => at,
            None => {
                if segments.len() == RECENT_SEGMENTS {
                    segments.pop_front();
                }
                segments.push_back(Known {
                    segment,
                    translated: HashMap::new(),
                    cuts: Vec::new(),
                });
                segments.len() - 1
            }
        };
        &mut segments[at]
    }

    fn get(&self, segment: SegmentId, clause: &str) -> Option<String> {
        let segments = lock(&self.segments);
        let known = segments.iter().find(|k| k.segment == segment)?;
        known.translated.get(&key(clause)).cloned()
    }

    fn put(&self, segment: SegmentId, clause: &str, translated: &str) {
        let mut segments = lock(&self.segments);
        let known = Self::entry(&mut segments, segment);
        known.translated.insert(key(clause), translated.to_owned());
    }
}

/// Clauses end at punctuation followed by a space, or at full-width punctuation, which Chinese
/// and Japanese write without one. The last clause may still be growing.
fn split(text: &str) -> Vec<&str> {
    let mut clauses = Vec::new();
    let mut from = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let end = i + c.len_utf8();
        let next_is_space = chars.peek().is_some_and(|(_, n)| n.is_whitespace());
        if ends_clause(&text[i..end]) && (next_is_space || !c.is_ascii()) {
            clauses.push(text[from..end].trim());
            from = end;
        }
    }
    clauses.push(text[from..].trim());
    clauses.retain(|c| !c.is_empty());
    clauses
}

/// Unfinished speech often comes without the punctuation and capitals its final gets, so a clause
/// is known by its words alone.
fn key(clause: &str) -> String {
    let words: String = clause
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    words
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The part of `text` from the start of `first` to the end of `last`, both slices of it.
fn span<'a>(text: &'a str, first: &str, last: &str) -> &'a str {
    let offset = |part: &str| part.as_ptr() as usize - text.as_ptr() as usize;
    &text[offset(first)..offset(last) + last.len()]
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn splits_after_punctuation_only() {
        assert_eq!(
            split("Listeners, imagine a friend asks. Would you"),
            ["Listeners,", "imagine a friend asks.", "Would you"]
        );
        assert_eq!(split("3.5 million, so"), ["3.5 million,", "so"]);
        assert_eq!(split("Done."), ["Done."]);
        assert_eq!(
            split("今日は会議があります。プロジェクトの予算について"),
            ["今日は会議があります。", "プロジェクトの予算について"]
        );
        assert_eq!(split("你好，我们开始吧"), ["你好，", "我们开始吧"]);
        assert!(split("  ").is_empty());
    }

    #[test]
    fn a_complete_clause_is_translated_once() {
        let asked = RefCell::new(Vec::new());
        let upper = |s: &str| {
            asked.borrow_mut().push(s.to_owned());
            Ok(s.to_uppercase())
        };
        let c = Clauses::default();
        let id = SegmentId::new();
        c.translate_partial(id, "Listeners, imagine", 0, " ", upper)
            .unwrap();
        let out = c
            .translate_partial(id, "Listeners, imagine a friend", 0, " ", upper)
            .unwrap()
            .0;
        assert_eq!(out, "LISTENERS, IMAGINE A FRIEND");
        assert_eq!(
            *asked.borrow(),
            ["Listeners,", "imagine", "imagine a friend"]
        );
    }

    #[test]
    fn only_complete_clauses_whose_words_settled_are_settled() {
        let c = Clauses::default();
        let id = SegmentId::new();
        let upper = |s: &str| Ok(s.to_uppercase());
        let text = "Hello there, my friend, how";
        let settled = |words: &str| {
            c.translate_partial(id, text, words.len(), " ", upper)
                .unwrap()
        };
        assert_eq!(settled("Hello"), ("HELLO THERE, MY FRIEND, HOW".into(), 0));
        assert_eq!(settled("Hello there,").1, "HELLO THERE,".len());
        assert_eq!(
            settled("Hello there, my friend,").1,
            "HELLO THERE, MY FRIEND,".len()
        );
        // The last clause may still grow.
        assert_eq!(settled(text).1, "HELLO THERE, MY FRIEND,".len());
        let done = "Hello there.";
        let whole = c
            .translate_partial(id, done, done.len(), " ", upper)
            .unwrap();
        assert_eq!(whole.1, done.len());
    }

    #[test]
    fn a_growing_clause_is_cut_after_enough_settled_words() {
        let asked = RefCell::new(Vec::new());
        let upper = |s: &str| {
            asked.borrow_mut().push(s.to_owned());
            Ok(s.to_uppercase())
        };
        let c = Clauses::default();
        let id = SegmentId::new();
        let partial = |text: &str, settled: &str| {
            c.translate_partial(id, text, settled.len(), " ", upper)
                .unwrap()
        };
        partial("one two three four five six", "");
        let six = "one two three four five six";
        let (text, settled) = partial("One two three four five six seven", six);
        assert_eq!(text, "ONE TWO THREE FOUR FIVE SIX SEVEN");
        assert_eq!(settled, six.len());
        // Too few settled words since the cut for another one.
        let (_, settled) = partial(
            "one two three four five six seven eight",
            "one two three four five six seven",
        );
        assert_eq!(settled, six.len());
        assert_eq!(asked.borrow()[1..], ["seven", "seven eight"]);
        // Words before the cut changed: the cut goes.
        let (_, settled) = partial("one two three four five sticks seven eight", "");
        assert_eq!(settled, 0);
    }

    #[test]
    fn the_final_reuses_its_partials_and_translates_only_what_changed() {
        let asked = RefCell::new(Vec::new());
        let same = |s: &str| {
            asked.borrow_mut().push(s.to_owned());
            Ok(s.to_owned())
        };
        let c = Clauses::default();
        let id = SegmentId::new();
        c.translate_partial(id, "Hello there, my friend, how", 0, " ", same)
            .unwrap();
        asked.borrow_mut().clear();
        let out = c
            .translate_final(id, "Hello there, my friend, how are you?", " ", same)
            .unwrap();
        assert_eq!(out, "Hello there, my friend, how are you?");
        assert_eq!(*asked.borrow(), ["how are you?"]);
    }

    #[test]
    fn missing_clauses_of_a_final_that_follow_each_other_go_in_one_call() {
        let asked = RefCell::new(Vec::new());
        let same = |s: &str| {
            asked.borrow_mut().push(s.to_owned());
            Ok(s.to_owned())
        };
        let c = Clauses::default();
        let id = SegmentId::new();
        c.translate_partial(id, "one, two, three", 0, " ", same)
            .unwrap();
        asked.borrow_mut().clear();
        let out = c
            .translate_final(id, "Zero, one, two, three, four,  five.", " ", same)
            .unwrap();
        // "three" was heard without its comma, and is the same clause.
        assert_eq!(out, "Zero, one, two, three four,  five.");
        assert_eq!(*asked.borrow(), ["Zero,", "four,  five."]);
    }

    #[test]
    fn a_final_reuses_unpunctuated_partials_that_span_its_clauses() {
        let asked = RefCell::new(Vec::new());
        let same = |s: &str| {
            asked.borrow_mut().push(s.to_owned());
            Ok(s.to_owned())
        };
        let c = Clauses::default();
        let id = SegmentId::new();
        for partial in [
            "we chose the park because it",
            "we chose the park because it was sunny",
            "we chose the park because it was sunny so",
        ] {
            c.translate_partial(id, partial, 0, " ", same).unwrap();
        }
        asked.borrow_mut().clear();
        let out = c
            .translate_final(
                id,
                "We chose the park, because it was sunny. So nice.",
                " ",
                same,
            )
            .unwrap();
        assert_eq!(out, "we chose the park because it was sunny So nice.");
        assert_eq!(*asked.borrow(), ["So nice."]);
    }

    #[test]
    fn clauses_of_another_segment_are_not_reused() {
        let asked = RefCell::new(0);
        let count = |s: &str| {
            *asked.borrow_mut() += 1;
            Ok(s.to_owned())
        };
        let c = Clauses::default();
        c.translate_partial(SegmentId::new(), "Hello, friend", 0, " ", count)
            .unwrap();
        c.translate_partial(SegmentId::new(), "Hello, friend", 0, " ", count)
            .unwrap();
        assert_eq!(*asked.borrow(), 4);
    }

    #[test]
    fn only_the_latest_segments_are_kept() {
        let asked = RefCell::new(0);
        let count = |s: &str| {
            *asked.borrow_mut() += 1;
            Ok(s.to_owned())
        };
        let c = Clauses::default();
        let ids: Vec<_> = (0..=RECENT_SEGMENTS).map(|_| SegmentId::new()).collect();
        for id in &ids {
            c.translate_partial(*id, "Hi.", 0, " ", count).unwrap();
        }
        *asked.borrow_mut() = 0;
        c.translate_partial(ids[RECENT_SEGMENTS], "Hi.", 0, " ", count)
            .unwrap();
        assert_eq!(*asked.borrow(), 0, "the newest segment is known");
        c.translate_partial(ids[0], "Hi.", 0, " ", count).unwrap();
        assert_eq!(*asked.borrow(), 1, "the oldest segment was forgotten");
    }

    #[test]
    fn clauses_are_joined_by_the_separator() {
        let c = Clauses::default();
        let out = c
            .translate_partial(SegmentId::new(), "Yes, no", 0, "", |s| Ok(s.to_owned()))
            .unwrap()
            .0;
        assert_eq!(out, "Yes,no");
    }
}
