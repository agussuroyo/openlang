//! How long caption words stay dimmed, measured as the caption window shows them
//! (`ui/src/caption/steady.ts` and `subtitles.ts`).

use std::{collections::HashMap, time::Instant};

use openlang_core::domain::{Segment, SegmentId};

/// The units a line settles by, each with where it ends in the text: words compared by their
/// letters and digits in lowercase, so a new comma or capital is the same word; characters as
/// written in text without spaces (Chinese, Japanese).
fn units(text: &str) -> Vec<(usize, String)> {
    if !text.contains(char::is_whitespace) {
        return text
            .char_indices()
            .map(|(at, c)| (at + c.len_utf8(), c.to_string()))
            .collect();
    }
    text.split_whitespace()
        .map(|w| {
            let end = w.as_ptr() as usize - text.as_ptr() as usize + w.len();
            let key = w
                .chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect();
            (end, key)
        })
        .collect()
}

/// How much of `next` (in bytes) the previous revision already said, in whole units.
pub fn settled_length(previous: &str, next: &str) -> usize {
    let agreed = units(previous)
        .into_iter()
        .zip(units(next))
        .take_while(|(a, b)| a.1 == b.1)
        .count();
    agreed.checked_sub(1).map_or(0, |last| units(next)[last].0)
}

/// One caption line: the segment's latest partial, to agree with.
#[derive(Default)]
struct Slot {
    previous: String,
    /// When the unit at each place was first shown, and when it settled.
    shown: Vec<Instant>,
    settled: Vec<Option<Instant>>,
}

impl Slot {
    fn write(&mut self, text: &str, is_final: bool, fixed: usize, at: Instant) {
        if !is_final && text == self.previous {
            return;
        }
        let until = if is_final {
            text.len()
        } else {
            fixed.max(settled_length(&self.previous, text))
        };
        self.previous = if is_final { String::new() } else { text.into() };
        for (i, (end, _)) in units(text).iter().enumerate() {
            if self.shown.len() <= i {
                self.shown.push(at);
                self.settled.push(None);
            }
            if *end <= until {
                self.settled[i].get_or_insert(at);
            }
        }
    }
}

/// Plays transcripts (`kind` 0) and translations (1) into the caption's lines, as they arrive.
#[derive(Default)]
pub(crate) struct Caption {
    slots: [HashMap<SegmentId, Slot>; 2],
}

impl Caption {
    pub(crate) fn arrive(&mut self, segment: &Segment, kind: usize, text: &str, at: Instant) {
        self.slots[kind]
            .entry(segment.id)
            .or_default()
            .write(text, segment.is_final, 0, at);
    }

    /// For each word shown in `kind`'s lines, from when it was first shown to when it settled.
    pub(crate) fn unsettled(&self, kind: usize) -> Vec<std::time::Duration> {
        self.slots[kind]
            .values()
            .flat_map(|s| s.shown.iter().zip(&s.settled))
            .filter_map(|(shown, settled)| Some(settled.as_ref()?.duration_since(*shown)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_settle_once_two_revisions_agree_whatever_their_case_and_commas() {
        assert_eq!(settled_length("", "hello there"), 0);
        assert_eq!(settled_length("hello there", "Hello, there friend"), 12);
        assert_eq!(settled_length("hello the", "hello there"), 5);
        assert_eq!(settled_length("你好", "你好吗"), "你好".len());
    }
}
