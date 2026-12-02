//! Settles the spoken language from detector answers, for Auto language and for recognizers
//! that detect by themselves.

use crate::{domain::SPEECH_RATE, language::same_tag, ports::Detected};

/// How much speech one detection hears: enough to trust its answer.
pub const WINDOW: usize = SPEECH_RATE * 3;

/// Opening needs one sure answer; switching needs the same new answer twice.
const FIRST: Vote = Vote {
    confidence: 0.5,
    times: 1,
};
const SWITCH: Vote = Vote {
    confidence: 0.6,
    times: 2,
};

struct Vote {
    confidence: f32,
    times: u32,
}

/// Settles the spoken language from detector answers: one sure answer sets it, and switching
/// to another needs the same new answer twice. `T` marks where each answer was heard.
#[derive(Debug)]
pub struct Votes<T> {
    current: Option<String>,
    /// `current` was confirmed by a sure answer, so a switch needs more.
    settled: bool,
    /// A new language, its answers so far, and where its first answer was heard.
    candidate: Option<(String, u32, T)>,
}

/// What one answer decided.
#[derive(Debug, PartialEq)]
pub enum Verdict<T> {
    /// Nothing changes yet.
    Wait,
    /// The answer agrees with the current language.
    Agreed,
    /// Switch to this language, first heard at `T`.
    Switch(String, T),
}

impl<T> Default for Votes<T> {
    fn default() -> Self {
        Self {
            current: None,
            settled: false,
            candidate: None,
        }
    }
}

impl<T: Copy> Votes<T> {
    /// The settled language, or the guess before it.
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    pub fn settled(&self) -> bool {
        self.settled
    }

    /// Starts from a guess, such as the language heard last time: one sure answer replaces it.
    pub fn guess(&mut self, language: String) {
        self.current = Some(language);
        self.settled = false;
        self.candidate = None;
    }

    /// A switch failed, so the language is again `language`, the one before it. With none, the
    /// next sure answer sets it, as at the start.
    pub fn back_to(&mut self, language: Option<String>) {
        self.settled = language.is_some();
        self.current = language;
        self.candidate = None;
    }

    pub fn hear(&mut self, found: &Detected, at: T) -> Verdict<T> {
        let rule = if self.settled { SWITCH } else { FIRST };
        if found.confidence < rule.confidence {
            self.candidate = None;
            return Verdict::Wait;
        }
        if self.current().is_some_and(|c| same_tag(c, &found.language)) {
            self.candidate = None;
            self.settled = true;
            return Verdict::Agreed;
        }
        let (times, first) = match &self.candidate {
            Some((language, times, first)) if same_tag(language, &found.language) => {
                (times + 1, *first)
            }
            _ => (1, at),
        };
        if times < rule.times {
            self.candidate = Some((found.language.clone(), times, first));
            return Verdict::Wait;
        }
        self.candidate = None;
        self.current = Some(found.language.clone());
        self.settled = true;
        Verdict::Switch(found.language.clone(), first)
    }

    pub fn pending(&self) -> bool {
        self.candidate.is_some()
    }

    pub fn clear(&mut self) {
        self.candidate = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(language: &str, confidence: f32) -> Detected {
        Detected {
            language: language.into(),
            confidence,
        }
    }

    #[test]
    fn one_sure_answer_sets_the_language_and_a_switch_needs_two() {
        let mut votes = Votes::default();
        assert_eq!(votes.hear(&found("ms", 0.4), 0), Verdict::Wait);
        assert_eq!(
            votes.hear(&found("id", 0.7), 1),
            Verdict::Switch("id".into(), 1)
        );
        assert_eq!((votes.current(), votes.settled()), (Some("id"), true));
        assert_eq!(votes.hear(&found("id", 0.9), 2), Verdict::Agreed);
        // A neighbouring language once, even sure, does not move a settled one.
        assert_eq!(votes.hear(&found("ms", 0.8), 3), Verdict::Wait);
        assert!(votes.pending());
        // An unsure answer in between starts the count again.
        assert_eq!(votes.hear(&found("ms", 0.3), 4), Verdict::Wait);
        assert!(!votes.pending());
        assert_eq!(votes.hear(&found("en", 0.8), 5), Verdict::Wait);
        assert_eq!(
            votes.hear(&found("en", 0.8), 6),
            Verdict::Switch("en".into(), 5)
        );
    }
}
