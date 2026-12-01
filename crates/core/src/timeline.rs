//! Who talked when in one lane, from the `Talkers` that follow its audio.

use std::{sync::Arc, time::Duration};

use crate::domain::{Speaker, Talker, Talkers};

struct Run {
    from: Duration,
    to: Duration,
    said: Arc<Talkers>,
}

#[derive(Default)]
pub struct Timeline {
    /// In time order, never overlapping.
    runs: Vec<Run>,
}

impl Timeline {
    /// What `said` tells replaces what is known about the same time.
    pub fn insert(&mut self, said: Arc<Talkers>) {
        let (from, to) = (said.from, said.to);
        if from >= to {
            return;
        }
        let mut kept = Vec::with_capacity(self.runs.len() + 2);
        for run in self.runs.drain(..) {
            if run.to <= from || run.from >= to {
                kept.push(run);
                continue;
            }
            if run.from < from {
                kept.push(Run {
                    to: from,
                    said: run.said.clone(),
                    ..run
                });
            }
            if run.to > to {
                kept.push(Run { from: to, ..run });
            }
        }
        kept.push(Run { from, to, said });
        kept.sort_by_key(|r| r.from);
        self.runs = kept;
    }

    /// Where what is known ends.
    pub fn until(&self) -> Option<Duration> {
        self.runs.last().map(|r| r.to)
    }

    /// Who talks at `at`, the one who talked first first.
    pub fn at(&self, at: Duration) -> &[Talker] {
        self.runs
            .iter()
            .find(|r| r.from <= at && at < r.to)
            .map_or(&[], |r| &r.said.talkers)
    }

    /// Who talked first for the most time between `from` and `to`.
    pub fn who(&self, from: Duration, to: Duration) -> Option<Speaker> {
        let mut heard: Vec<(Speaker, Duration)> = Vec::new();
        for run in &self.runs {
            let (Some(first), start, end) =
                (run.said.talkers.first(), run.from.max(from), run.to.min(to))
            else {
                continue;
            };
            if start >= end {
                continue;
            }
            match heard.iter_mut().find(|(s, _)| *s == first.speaker) {
                Some((_, time)) => *time += end - start,
                None => heard.push((first.speaker, end - start)),
            }
        }
        heard
            .into_iter()
            .max_by_key(|(_, time)| *time)
            .map(|(s, _)| s)
    }

    /// Drops what ended before `before`.
    pub fn forget(&mut self, before: Duration) {
        self.runs.retain(|r| r.to > before);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn person(number: u8) -> Speaker {
        Speaker::Person { number }
    }

    fn said(from: u64, to: u64, numbers: &[u8]) -> Arc<Talkers> {
        Arc::new(Talkers {
            from: ms(from),
            to: ms(to),
            talkers: numbers
                .iter()
                .map(|&n| Talker {
                    speaker: person(n),
                    enrollment: Arc::default(),
                })
                .collect(),
        })
    }

    fn speakers(t: &Timeline, at: u64) -> Vec<Speaker> {
        t.at(ms(at)).iter().map(|t| t.speaker).collect()
    }

    #[test]
    fn a_later_word_replaces_the_same_time() {
        let mut t = Timeline::default();
        t.insert(said(0, 1000, &[1]));
        t.insert(said(400, 600, &[1, 2]));
        assert_eq!(speakers(&t, 300), [person(1)]);
        assert_eq!(speakers(&t, 500), [person(1), person(2)]);
        assert_eq!(speakers(&t, 800), [person(1)]);
        assert_eq!(speakers(&t, 1000), []);
        assert_eq!(t.until(), Some(ms(1000)));
    }

    #[test]
    fn most_time_wins() {
        let mut t = Timeline::default();
        t.insert(said(0, 400, &[1]));
        t.insert(said(400, 1000, &[2, 1]));
        t.insert(said(1000, 1200, &[]));
        assert_eq!(t.who(ms(0), ms(1200)), Some(person(2)));
        assert_eq!(t.who(ms(0), ms(500)), Some(person(1)));
        assert_eq!(t.who(ms(1000), ms(1200)), None);
    }

    #[test]
    fn forgets_what_ended_before() {
        let mut t = Timeline::default();
        t.insert(said(0, 400, &[1]));
        t.insert(said(400, 800, &[2]));
        t.forget(ms(400));
        assert_eq!(t.who(ms(0), ms(800)), Some(person(2)));
    }
}
