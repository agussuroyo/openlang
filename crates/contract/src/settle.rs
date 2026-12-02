//! How long caption words stay dimmed, measured as the caption window shows them
//! (`ui/src/caption/steady.ts` and `subtitles.ts`).

use std::{collections::HashMap, time::Instant};

use openlang_core::{
    domain::{Segment, SegmentId},
    settle::{settled_length, units},
};

/// One caption line: the segment's latest partial, to agree with.
#[derive(Default)]
struct Slot {
    previous: String,
    /// How much of `previous` is shown settled.
    shown: usize,
    /// When the unit at each place was first shown, and when it settled.
    first: Vec<Instant>,
    settled: Vec<Option<Instant>>,
    /// The words shown solid, by place, and the text they were shown in.
    solid: Vec<Option<(String, String)>>,
    /// Each solid word that later changed: what it was shown in, and what replaced it, and
    /// whether a solid word of the original line had changed by then.
    changed: Vec<(String, bool)>,
}

impl Slot {
    /// Words settle where two revisions agree only when `agree`, as the original line does.
    /// `rewritten` tells that a solid word of the segment's original line changed.
    fn write(
        &mut self,
        text: &str,
        is_final: bool,
        fixed: usize,
        agree: bool,
        rewritten: bool,
        at: Instant,
    ) {
        let again = !is_final && text == self.previous;
        let until = if is_final {
            text.len()
        } else if again {
            fixed.max(self.shown)
        } else if agree {
            fixed.max(settled_length(&self.previous, text))
        } else {
            fixed
        };
        if again && until == self.shown {
            return;
        }
        self.previous = if is_final { String::new() } else { text.into() };
        self.shown = until;
        let words = units(text);
        for (i, solid) in self.solid.iter_mut().enumerate() {
            if let Some((word, shown)) = solid
                && words.get(i).is_none_or(|(_, now)| now != word)
            {
                let change = format!("{word:?} of {shown:?} became {text:?}");
                self.changed.push((change, rewritten));
                *solid = None;
            }
        }
        for (i, (end, word)) in words.into_iter().enumerate() {
            if self.first.len() <= i {
                self.first.push(at);
                self.settled.push(None);
                self.solid.push(None);
            }
            if end <= until {
                self.settled[i].get_or_insert(at);
                self.solid[i].get_or_insert_with(|| (word, text.into()));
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
    /// `fixed` is how much of `text` (in bytes) the engine will not change.
    pub(crate) fn arrive(
        &mut self,
        segment: &Segment,
        kind: usize,
        text: &str,
        fixed: usize,
        at: Instant,
    ) {
        let rewritten = self.slots[0]
            .get(&segment.id)
            .is_some_and(|original| !original.changed.is_empty());
        self.slots[kind].entry(segment.id).or_default().write(
            text,
            segment.is_final,
            fixed,
            kind == 0,
            rewritten,
            at,
        );
    }

    /// For each word shown in `kind`'s lines, from when it was first shown to when it settled.
    pub(crate) fn unsettled(&self, kind: usize) -> Vec<std::time::Duration> {
        self.slots[kind]
            .values()
            .flat_map(|s| s.first.iter().zip(&s.settled))
            .filter_map(|(shown, settled)| Some(settled.as_ref()?.duration_since(*shown)))
            .collect()
    }

    /// Every word shown solid in `kind`'s lines whose text later changed, after a solid word of
    /// the same segment's original line changed or not, as `rewritten` says.
    pub(crate) fn changed(&self, kind: usize, rewritten: bool) -> Vec<String> {
        self.slots[kind]
            .values()
            .flat_map(|s| &s.changed)
            .filter(|(_, after)| *after == rewritten)
            .map(|(change, _)| change.clone())
            .collect()
    }
}
