//! Speech translated clause by clause: a complete clause is translated once, so each new partial
//! costs only its last, still growing clause, and the final only what changed. The translations
//! of leading complete clauses whose words settled are shown solid, and every later partial and
//! the final start with them exactly, so solid words never change while the words they translate
//! stay. A growing clause is never cut: a few words translated alone read badly, and the final
//! would have to keep them.

use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
};

use crate::{
    Result,
    domain::SegmentId,
    language::{ends_clause, ends_sentence},
    sync::lock,
};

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

/// A leading clause, or run of clauses, whose translation was shown solid.
struct Settled {
    /// Its words, as `words` tells them.
    words: Vec<String>,
    translated: String,
}

/// What one segment's partials translated.
struct Known {
    segment: SegmentId,
    /// Translations by clause, or run of clauses, known by its words.
    translated: HashMap<String, String>,
    /// The translations shown solid, in order from the start.
    settled: Vec<Settled>,
}

/// How the final of a segment translates what its partials did not settle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rest {
    /// In one call, for the best wording.
    Whole,
    /// Reusing every clause a partial translated, so a slow translator is asked less.
    Reuse,
}

/// Clause translations of the latest segments, shared by their partials and their final.
#[derive(Default)]
pub struct Clauses {
    segments: Mutex<VecDeque<Known>>,
}

impl Clauses {
    /// Translates unfinished `text` of `segment`: the translations already settled, then every
    /// run of clauses translated by an earlier call, the longest first, then the rest. Translating
    /// happens outside the lock, so callers never wait for each other.
    ///
    /// Each call to a translator costs a fixed overhead. Unfinished speech still pays it per
    /// missing clause, and keeps each one, so the next partial can reuse it.
    ///
    /// Returns the translation and how much of it (in bytes) has settled: the translations of
    /// the leading complete clauses within the first `settled` bytes of `text`. Every later
    /// translation of `segment` starts with them, as long as its text starts with their words.
    pub fn translate_partial(
        &self,
        segment: SegmentId,
        text: &str,
        settled: usize,
        separator: &str,
        mut translate: impl FnMut(&str) -> Result<String>,
    ) -> Result<(String, usize)> {
        let (mut out, rest) = self.settled(segment, text, separator);
        let mut fixed = out.len();
        let mut steady = true;
        let offset = text.len() - rest.len();
        for (part, end) in self.plan(segment, rest, &split(rest), false) {
            let translated = match part {
                Part::Known(known) => known,
                Part::Ask(clause) => {
                    let translated = clause_end(clause, translate(clause)?, separator);
                    self.put(segment, clause, &translated);
                    translated
                }
            };
            let complete = end < rest.trim_end().len() || ends_clause(&rest[..end]);
            steady = steady
                && complete
                && offset + end <= settled
                && self.settle(segment, &text[..offset + end], &translated);
            if !out.is_empty() {
                out.push_str(separator);
            }
            out.push_str(&translated);
            if steady {
                fixed = out.len();
            }
        }
        Ok((out, fixed))
    }

    /// Like `translate_partial`, for the final of `segment`: it starts with the translations its
    /// partials settled, and translates the rest as `rest` says. Nothing is kept.
    pub fn translate_final(
        &self,
        segment: SegmentId,
        text: &str,
        separator: &str,
        rest: Rest,
        mut translate: impl FnMut(&str) -> Result<String>,
    ) -> Result<String> {
        let (settled, text) = self.settled(segment, text, separator);
        let mut parts = Vec::new();
        if !settled.is_empty() {
            parts.push(settled);
        }
        if !text.is_empty() {
            match rest {
                Rest::Whole => parts.push(translate(text)?),
                Rest::Reuse => {
                    for (part, _) in self.plan(segment, text, &split(text), true) {
                        parts.push(match part {
                            Part::Known(known) => known,
                            Part::Ask(run) => translate(run)?,
                        });
                    }
                }
            }
        }
        Ok(parts.join(separator))
    }

    /// The settled translations `text` still starts with, joined by `separator` as they were
    /// shown, and the text after their words. Settled translations whose words `text` no longer
    /// starts with are forgotten. Each ends as its words now end in `text`: a partial often ends
    /// with a full stop where the speaker goes on, and its final has a comma there.
    fn settled<'a>(&self, segment: SegmentId, text: &'a str, separator: &str) -> (String, &'a str) {
        let said = words(text);
        let mut segments = lock(&self.segments);
        let known = Self::entry(&mut segments, segment);
        let mut at = 0;
        let kept = known
            .settled
            .iter()
            .take_while(|s| {
                let agree = said
                    .get(at..at + s.words.len())
                    .is_some_and(|same| same.iter().map(|(_, w)| w).eq(&s.words));
                at += s.words.len();
                agree
            })
            .count();
        known.settled.truncate(kept);
        let mut parts = Vec::new();
        let mut rest = text;
        let mut at = 0;
        for settled in &known.settled {
            at += settled.words.len();
            rest = after(text, said[at - 1].0);
            let source = text[..text.len() - rest.len()].trim_end();
            parts.push(clause_end(source, settled.translated.clone(), separator));
        }
        (parts.join(separator), rest)
    }

    /// Settles `translated`, the translation of the words of `said` after those already
    /// settled. Text without words cannot be told again, so it does not settle.
    fn settle(&self, segment: SegmentId, said: &str, translated: &str) -> bool {
        let mut segments = lock(&self.segments);
        let known = Self::entry(&mut segments, segment);
        let before: usize = known.settled.iter().map(|s| s.words.len()).sum();
        let words: Vec<String> = words(said)
            .into_iter()
            .skip(before)
            .map(|(_, w)| w)
            .collect();
        if words.is_empty() {
            return false;
        }
        known.settled.push(Settled {
            words,
            translated: translated.to_owned(),
        });
        true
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
                    settled: Vec::new(),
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

/// A clause translated alone often comes back as a sentence: a full stop or exclamation mark at
/// its end becomes the source's clause mark, as a script with spaces (`separator`) or without
/// writes it, so the sentence reads on. A question mark stays: the translator heard a question.
fn clause_end(source: &str, mut translated: String, separator: &str) -> String {
    let Some(mark) = source.trim_end().chars().next_back() else {
        return translated;
    };
    let stops = ['.', '!', '。', '！'];
    if ends_sentence(source) || !ends_clause(source) || !translated.trim_end().ends_with(stops) {
        return translated;
    }
    let mark = match (mark, separator.is_empty()) {
        ('，' | '、', false) => ',',
        ('；', false) => ';',
        ('：', false) => ':',
        (',', true) => '，',
        (';', true) => '；',
        (':', true) => '：',
        (mark, _) => mark,
    };
    let end = translated.trim_end().len();
    let last = translated[..end]
        .chars()
        .next_back()
        .map_or(0, char::len_utf8);
    translated.replace_range(end - last.., &mark.to_string());
    translated
}

/// The words of `text`, each with where it ends: its letters and digits in lowercase, as `key`
/// tells them apart, so a new comma or capital is the same word.
fn words(text: &str) -> Vec<(usize, String)> {
    let mut words = Vec::new();
    let mut word = String::new();
    for (at, c) in text.char_indices() {
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        } else if !word.is_empty() {
            words.push((at, std::mem::take(&mut word)));
        }
    }
    if !word.is_empty() {
        words.push((text.len(), word));
    }
    words
}

/// The text after a word that ends at `end`, without the punctuation that closes it.
fn after(text: &str, end: usize) -> &str {
    let rest = &text[end..];
    rest.trim_start_matches(|c: char| !c.is_alphanumeric() && !c.is_whitespace())
        .trim_start()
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
    fn a_growing_clause_is_not_cut() {
        let asked = RefCell::new(Vec::new());
        let upper = |s: &str| {
            asked.borrow_mut().push(s.to_owned());
            Ok(s.to_uppercase())
        };
        let c = Clauses::default();
        let id = SegmentId::new();
        let six = "one two three four five six";
        c.translate_partial(id, six, 0, " ", upper).unwrap();
        let (_, settled) = c
            .translate_partial(
                id,
                "one two three four five six seven",
                six.len(),
                " ",
                upper,
            )
            .unwrap();
        assert_eq!(settled, 0);
        assert_eq!(asked.borrow()[1..], ["one two three four five six seven"]);
    }

    #[test]
    fn what_settled_starts_every_later_translation_while_its_words_stay() {
        let c = Clauses::default();
        let id = SegmentId::new();
        let calls = RefCell::new(0);
        // Each call translates differently, as a translator given other context would.
        let changing = |s: &str| {
            *calls.borrow_mut() += 1;
            Ok(format!("{}{}", s.to_uppercase(), calls.borrow()))
        };
        let first = "Hello there, my";
        c.translate_partial(id, first, 0, " ", changing).unwrap();
        let (out, settled) = c
            .translate_partial(id, "Hello there, my friend", first.len(), " ", changing)
            .unwrap();
        let solid = out[..settled].to_owned();
        assert_eq!(solid, "HELLO THERE,1");
        // Heard without its comma, and its final translated whole: the solid words stay.
        let (out, _) = c
            .translate_partial(id, "hello there my friend how", 0, " ", changing)
            .unwrap();
        assert!(out.starts_with(&solid), "{out}");
        let out = c
            .translate_final(id, "Hello there, my friend.", " ", Rest::Whole, changing)
            .unwrap();
        assert_eq!(out, format!("{solid} MY FRIEND.{}", calls.borrow()));
        // Words that were solid changed: so does their translation.
        let out = c
            .translate_final(id, "Hello, their friend.", " ", Rest::Whole, changing)
            .unwrap();
        assert!(!out.starts_with(&solid), "{out}");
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
            .translate_final(
                id,
                "Hello there, my friend, how are you?",
                " ",
                Rest::Reuse,
                same,
            )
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
            .translate_final(
                id,
                "Zero, one, two, three, four,  five.",
                " ",
                Rest::Reuse,
                same,
            )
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
                Rest::Reuse,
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
    fn a_settled_translation_ends_as_its_words_now_end() {
        let c = Clauses::default();
        let id = SegmentId::new();
        let same = |s: &str| Ok(s.to_owned());
        c.translate_partial(id, "Almost. I", 0, " ", same).unwrap();
        let (out, settled) = c
            .translate_partial(id, "Almost. I still", "Almost.".len(), " ", same)
            .unwrap();
        assert_eq!(&out[..settled], "Almost.");
        let out = c
            .translate_final(id, "Almost, I still need them.", " ", Rest::Whole, same)
            .unwrap();
        assert_eq!(out, "Almost, I still need them.");
    }

    #[test]
    fn a_clause_translated_as_a_sentence_ends_as_a_clause() {
        let end = |source: &str, translated: &str, separator: &str| {
            clause_end(source, translated.to_owned(), separator)
        };
        assert_eq!(end("Listeners,", "Pendengar.", " "), "Pendengar,");
        assert_eq!(end("Hello there,", "你好。", ""), "你好，");
        assert_eq!(end("你好，", "Hello! ", " "), "Hello,");
        assert_eq!(end("Done.", "Selesai.", " "), "Selesai.");
        assert_eq!(end("would you,", "apakah Anda?", " "), "apakah Anda?");
        assert_eq!(end("growing", "tumbuh.", " "), "tumbuh.");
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
