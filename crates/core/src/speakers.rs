//! Turns speaker vectors into who is talking: online clustering, one running mean per voice.

use std::{sync::Arc, time::Duration};

use crate::domain::Speaker;

/// A vector this close (cosine) to a voice's mean is that voice. Measured on CAM++ 1.5 s
/// windows: the same voice 0.63 to 0.82, different voices 0.02 to 0.50.
pub const JOIN: f32 = 0.55;
/// Voices told apart in one session.
pub const MOST: usize = 8;
/// Shorter speech never makes a new voice: its vector is too unsure.
pub const NEW_VOICE: Duration = Duration::from_secs(1);

struct Voice {
    speaker: Speaker,
    /// Mean of the unit vectors heard; shared with whoever needs the voice's print.
    mean: Arc<Vec<f32>>,
    heard: u32,
}

/// The voices of one session, numbered in the order first heard.
#[derive(Default)]
pub struct Voices {
    voices: Vec<Voice>,
}

impl Voices {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts with voices already known, such as ones remembered from earlier sessions.
    pub fn seeded(known: Vec<(Speaker, Vec<f32>)>) -> Self {
        let voices = known
            .into_iter()
            .map(|(speaker, print)| Voice {
                speaker,
                mean: Arc::new(unit(&print)),
                heard: 1,
            })
            .collect();
        Self { voices }
    }

    /// Who `vector` belongs to, from `length` of speech. `None` when it is unsure: a voice not
    /// heard before, from too little speech.
    pub fn hear(&mut self, vector: &[f32], length: Duration) -> Option<Speaker> {
        let vector = unit(vector);
        let best = self
            .voices
            .iter()
            .enumerate()
            .map(|(i, v)| (i, cosine(&v.mean, &vector)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((i, similarity)) = best
            && (similarity >= JOIN || self.voices.len() >= MOST)
        {
            return Some(self.join(i, &vector));
        }
        if length < NEW_VOICE {
            return None;
        }
        let speaker = Speaker::Person {
            number: self.next_number(),
        };
        self.voices.push(Voice {
            speaker,
            mean: Arc::new(vector),
            heard: 1,
        });
        Some(speaker)
    }

    /// The voice's mean vector.
    pub fn print(&self, speaker: Speaker) -> Option<Arc<Vec<f32>>> {
        self.voices
            .iter()
            .find(|v| v.speaker == speaker)
            .map(|v| v.mean.clone())
    }

    fn join(&mut self, i: usize, vector: &[f32]) -> Speaker {
        let voice = &mut self.voices[i];
        voice.heard += 1;
        let weight = 1.0 / voice.heard as f32;
        for (m, v) in Arc::make_mut(&mut voice.mean).iter_mut().zip(vector) {
            *m += (v - *m) * weight;
        }
        voice.speaker
    }

    fn next_number(&self) -> u8 {
        let highest = self.voices.iter().filter_map(|v| match v.speaker {
            Speaker::Person { number } => Some(number),
            Speaker::You => None,
        });
        highest.max().unwrap_or(0) + 1
    }
}

fn unit(vector: &[f32]) -> Vec<f32> {
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm == 0.0 {
        return vector.to_vec();
    }
    vector.iter().map(|x| x / norm).collect()
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    let both = norm(a) * norm(b);
    if both == 0.0 { 0.0 } else { dot / both }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_millis(1500);
    const SHORT: Duration = Duration::from_millis(600);

    fn person(number: u8) -> Option<Speaker> {
        Some(Speaker::Person { number })
    }

    /// Unit vector along axis `axis`, turned towards the next axis by `turn` (cosine `1 - turn`).
    fn voice(axis: usize, turn: f32) -> Vec<f32> {
        let mut v = vec![0.0; 20];
        v[axis] = 1.0 - turn;
        v[axis + 1] = (1.0 - (1.0 - turn).powi(2)).sqrt();
        v
    }

    #[test]
    fn the_same_voice_joins_and_a_new_one_is_numbered_next() {
        let mut voices = Voices::new();
        assert_eq!(voices.hear(&voice(0, 0.0), LONG), person(1));
        // Cosine 0.7: the same voice heard again.
        assert_eq!(voices.hear(&voice(0, 0.3), LONG), person(1));
        assert_eq!(voices.hear(&voice(4, 0.0), LONG), person(2));
        assert_eq!(voices.hear(&voice(0, 0.1), SHORT), person(1));
        assert_eq!(voices.hear(&voice(4, 0.2), LONG), person(2));
    }

    #[test]
    fn short_speech_never_makes_a_new_voice() {
        let mut voices = Voices::new();
        assert_eq!(voices.hear(&voice(0, 0.0), SHORT), None);
        assert_eq!(voices.hear(&voice(0, 0.0), LONG), person(1));
        assert_eq!(voices.hear(&voice(4, 0.0), SHORT), None);
    }

    #[test]
    fn a_different_voice_below_the_threshold_splits() {
        let mut voices = Voices::new();
        voices.hear(&voice(0, 0.0), LONG);
        // Cosine 0.5, the top of what different voices measured.
        assert_eq!(voices.hear(&voice(0, 0.5), LONG), person(2));
    }

    #[test]
    fn at_most_eight_voices_then_the_closest() {
        let mut voices = Voices::new();
        for i in 0..MOST {
            assert_eq!(voices.hear(&voice(i * 2, 0.0), LONG), person(i as u8 + 1));
        }
        // Cosine 0.4 to the eighth voice, 0 to the others.
        let mut ninth = vec![0.0; 20];
        ninth[2 * MOST - 2] = 0.4;
        ninth[2 * MOST] = 0.9;
        assert_eq!(voices.hear(&ninth, LONG), person(MOST as u8));
    }

    #[test]
    fn known_voices_keep_their_numbers_and_new_ones_follow() {
        let mut voices = Voices::seeded(vec![(Speaker::Person { number: 3 }, voice(0, 0.0))]);
        assert_eq!(voices.hear(&voice(0, 0.2), LONG), person(3));
        assert_eq!(voices.hear(&voice(6, 0.0), LONG), person(4));
    }

    #[test]
    fn the_print_follows_the_mean_and_old_prints_stay_as_they_were() {
        let mut voices = Voices::new();
        voices.hear(&voice(0, 0.0), LONG);
        let before = voices.print(Speaker::Person { number: 1 }).unwrap();
        voices.hear(&voice(0, 0.3), LONG);
        let after = voices.print(Speaker::Person { number: 1 }).unwrap();
        assert_eq!(before[0], 1.0);
        assert!(after[0] < 1.0 && after[1] > 0.0);
        assert!(voices.print(Speaker::Person { number: 2 }).is_none());
    }
}
