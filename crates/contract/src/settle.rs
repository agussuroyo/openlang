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
