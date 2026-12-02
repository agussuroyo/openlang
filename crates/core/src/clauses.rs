//! Speech translated clause by clause: a complete clause is translated once, so each new partial
//! costs only its last, still growing clause, and the final only what changed.

use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
};

use crate::{Result, domain::SegmentId, graph::lock, language::ends_clause};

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

/// Clause translations of the latest segments, shared by their partials and their final.
#[derive(Default)]
pub struct Clauses {
    segments: Mutex<VecDeque<(SegmentId, HashMap<String, String>)>>,
}

impl Clauses {
    /// Translates unfinished `text` of `segment`, reusing every run of clauses already
    /// translated by an earlier call, the longest first. Translating happens outside the lock, so
    /// callers never wait for each other.
    ///
    /// Each call to a translator costs a fixed overhead. Unfinished speech still pays it per
    /// missing clause, and keeps each one, so the next partial can reuse it.
    pub fn translate_partial(
        &self,
        segment: SegmentId,
        text: &str,
        separator: &str,
        mut translate: impl FnMut(&str) -> Result<String>,
    ) -> Result<String> {
        let parts = self
            .plan(segment, text, false)
            .into_iter()
            .map(|part| match part {
                Part::Known(known) => Ok(known),
                Part::Ask(clause) => {
                    let translated = translate(clause)?;
                    self.put(segment, clause, &translated);
                    Ok(translated)
                }
            });
        Ok(parts.collect::<Result<Vec<_>>>()?.join(separator))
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
            .plan(segment, text, true)
            .into_iter()
            .map(|part| match part {
                Part::Known(known) => Ok(known),
                Part::Ask(run) => translate(run),
            });
        Ok(parts.collect::<Result<Vec<_>>>()?.join(separator))
    }

    /// What to ask the translator for: each run of clauses already known, the longest first, and
    /// the rest, with missing clauses that follow each other joined when `join_missing`.
    fn plan<'a>(&self, segment: SegmentId, text: &'a str, join_missing: bool) -> Vec<Part<'a>> {
        let clauses = split(text);
        let mut plan = Vec::new();
        let mut i = 0;
        while i < clauses.len() {
            let known = (i..clauses.len()).rev().find_map(|j| {
                let run = span(text, clauses[i], clauses[j]);
                self.get(segment, run).map(|known| (j, known))
            });
            match (known, plan.last_mut()) {
                (Some((j, known)), _) => {
                    plan.push(Part::Known(known));
                    i = j;
                }
                (None, Some(Part::Ask(asked))) if join_missing => {
                    *asked = span(text, asked, clauses[i]);
                }
                (None, _) => plan.push(Part::Ask(clauses[i])),
            }
            i += 1;
        }
        plan
    }

    fn get(&self, segment: SegmentId, clause: &str) -> Option<String> {
        let segments = lock(&self.segments);
        let (_, known) = segments.iter().find(|(id, _)| *id == segment)?;
        known.get(&key(clause)).cloned()
    }

    fn put(&self, segment: SegmentId, clause: &str, translated: &str) {
        let mut segments = lock(&self.segments);
        if !segments.iter().any(|(id, _)| *id == segment) {
            if segments.len() == RECENT_SEGMENTS {
                segments.pop_front();
            }
            segments.push_back((segment, HashMap::new()));
        }
        if let Some((_, known)) = segments.iter_mut().find(|(id, _)| *id == segment) {
            known.insert(key(clause), translated.to_owned());
        }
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
        c.translate_partial(id, "Listeners, imagine", " ", upper)
            .unwrap();
        let out = c
            .translate_partial(id, "Listeners, imagine a friend", " ", upper)
            .unwrap();
        assert_eq!(out, "LISTENERS, IMAGINE A FRIEND");
        assert_eq!(
            *asked.borrow(),
            ["Listeners,", "imagine", "imagine a friend"]
        );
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
        c.translate_partial(id, "Hello there, my friend, how", " ", same)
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
        c.translate_partial(id, "one, two, three", " ", same)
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
            c.translate_partial(id, partial, " ", same).unwrap();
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
        c.translate_partial(SegmentId::new(), "Hello, friend", " ", count)
            .unwrap();
        c.translate_partial(SegmentId::new(), "Hello, friend", " ", count)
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
            c.translate_partial(*id, "Hi.", " ", count).unwrap();
        }
        *asked.borrow_mut() = 0;
        c.translate_partial(ids[RECENT_SEGMENTS], "Hi.", " ", count)
            .unwrap();
        assert_eq!(*asked.borrow(), 0, "the newest segment is known");
        c.translate_partial(ids[0], "Hi.", " ", count).unwrap();
        assert_eq!(*asked.borrow(), 1, "the oldest segment was forgotten");
    }

    #[test]
    fn clauses_are_joined_by_the_separator() {
        let c = Clauses::default();
        let out = c
            .translate_partial(SegmentId::new(), "Yes, no", "", |s| Ok(s.to_owned()))
            .unwrap();
        assert_eq!(out, "Yes,no");
    }
}
