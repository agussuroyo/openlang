//! Which words of unfinished speech have settled: two revisions in a row agree on them. The
//! caption dims the rest (`ui/src/caption/steady.ts` holds the same rule).

use crate::domain::SegmentId;

/// The units a text settles by, each with where it ends: words compared by their letters and
/// digits in lowercase, so a new comma or capital is the same word; characters as written in
/// text without spaces (Chinese, Japanese).
pub fn units(text: &str) -> Vec<(usize, String)> {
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
    let next = units(next);
    let agreed = units(previous)
        .into_iter()
        .zip(&next)
        .take_while(|(a, b)| a.1 == b.1)
        .count();
    agreed.checked_sub(1).map_or(0, |last| next[last].0)
}

/// The revisions of one segment's unfinished text, one after another.
#[derive(Default)]
pub(crate) struct Agreement {
    last: Option<(SegmentId, String, usize)>,
}

impl Agreement {
    /// How much of `text`, the newest revision of `segment`, has settled. The same text again is
    /// the same revision, not a second one agreeing.
    pub(crate) fn settled(&mut self, segment: SegmentId, text: &str) -> usize {
        let settled = match &self.last {
            Some((id, last, settled)) if *id == segment && last == text => return *settled,
            Some((id, last, _)) if *id == segment => settled_length(last, text),
            _ => 0,
        };
        self.last = Some((segment, text.to_owned(), settled));
        settled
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

    #[test]
    fn agreement_is_per_segment_and_a_repeat_is_no_second_revision() {
        let mut a = Agreement::default();
        let (one, two) = (SegmentId::new(), SegmentId::new());
        assert_eq!(a.settled(one, "hello there"), 0);
        assert_eq!(a.settled(one, "hello there"), 0);
        assert_eq!(a.settled(one, "hello there friend"), 11);
        assert_eq!(a.settled(one, "hello there friend"), 11);
        assert_eq!(a.settled(two, "hello there friend"), 0);
    }
}
