//! Tells voices from everything else, so recognizers hear people and not soundtracks.
//!
//! The voice stage cuts speech audio (16 kHz mono) into `FRAME`s and asks a `VoiceSession` how
//! likely each one is speech. Without a detector, or once it failed, loudness decides (`Energy`).

use std::collections::VecDeque;

use crate::{Result, domain::SPEECH_RATE, ports::VoiceSession};

/// 32 ms at 16 kHz, the window voice detectors such as Silero work in.
pub const FRAME: usize = 512;
/// A frame this likely or more is speech.
pub const SPEAKING: f32 = 0.5;
/// A frame less likely than this is not speech. In between, the frame before decides, so a
/// voice fading between words is not cut.
const QUIET: f32 = 0.35;
/// Quieter than this is never speech, whatever the noise floor.
const FLOOR: f32 = 0.004;

/// Root mean square.
pub fn level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// At least one second of sound above silence.
pub fn has_speech(samples: &[f32]) -> bool {
    let (frames, _) = samples.as_chunks::<FRAME>();
    let loud = frames.iter().filter(|f| level(*f) > FLOOR).count();
    loud * FRAME >= SPEECH_RATE
}

/// Whether the latest frame is speech, from each frame's chance of speech.
#[derive(Debug, Default, Clone, Copy)]
pub struct Speaking(bool);

impl Speaking {
    pub fn hear(&mut self, chance: f32) -> bool {
        if chance >= SPEAKING {
            self.0 = true;
        } else if chance < QUIET {
            self.0 = false;
        }
        self.0
    }
}

/// Loud means this many times the noise floor's level: clearly above it.
const ABOVE_NOISE: f32 = 3.0;
/// Share of the way a quiet frame moves the noise floor towards its level, so the floor adapts
/// slowly.
const NOISE_FOLLOWS: f32 = 0.05;
/// The noise floor rises to the quietest frame of this stretch, so steady sound becomes
/// background.
const NOISE_WINDOW: usize = SPEECH_RATE * 3 / 2 / FRAME;

/// Loud is speech: what stands clearly above a slowly adapting noise floor. It cannot tell a
/// voice from music, so it serves only when no voice detector can.
#[derive(Debug)]
pub struct Energy {
    noise: f32,
    /// Levels of the latest frames, up to `NOISE_WINDOW`.
    recent: VecDeque<f32>,
}

impl Default for Energy {
    fn default() -> Self {
        Self {
            noise: FLOOR / 2.0,
            recent: VecDeque::with_capacity(NOISE_WINDOW + 1),
        }
    }
}

impl Energy {
    fn chance(&mut self, frame: &[f32]) -> f32 {
        let level = level(frame);
        let loud = level > (self.noise * ABOVE_NOISE).max(FLOOR);
        if !loud {
            self.noise += (level - self.noise) * NOISE_FOLLOWS;
        }
        self.recent.push_back(level);
        if self.recent.len() > NOISE_WINDOW {
            self.recent.pop_front();
            let quietest = self.recent.iter().copied().fold(f32::MAX, f32::min);
            self.noise = self.noise.max(quietest);
        }
        if loud { 1.0 } else { 0.0 }
    }
}

impl VoiceSession for Energy {
    fn hear(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        Ok(samples.chunks(FRAME).map(|f| self.chance(f)).collect())
    }
    fn flush(&mut self) -> Result<Vec<f32>> {
        Ok(Vec::new())
    }
    fn silence(&mut self, frames: usize) {
        for _ in 0..frames {
            self.chance(&[0.0; FRAME]);
        }
    }
}

/// A frame of audio and its chance of speech.
pub type Heard = (Vec<f32>, f32);

/// Feeds a voice session whole frames and pairs each frame with its answer, which may come a few
/// frames later.
pub struct Framer {
    session: Box<dyn VoiceSession>,
    /// Less than a frame, waiting for the rest.
    partial: Vec<f32>,
    /// Frames given to the session and not answered yet.
    asked: VecDeque<Vec<f32>>,
}

impl Framer {
    pub fn new(session: Box<dyn VoiceSession>) -> Self {
        Self {
            session,
            partial: Vec::new(),
            asked: VecDeque::new(),
        }
    }

    /// Loudness decides from now on.
    pub fn energy() -> Self {
        Self::new(Box::new(Energy::default()))
    }

    /// Frames whose chance of speech is known, in order. After an error, `fall_back` answers
    /// the frames this call took.
    pub fn push(&mut self, samples: &[f32]) -> Result<Vec<Heard>> {
        self.partial.extend_from_slice(samples);
        let whole = self.partial.len() / FRAME * FRAME;
        if whole == 0 {
            return Ok(Vec::new());
        }
        let frames: Vec<f32> = self.partial.drain(..whole).collect();
        self.asked.extend(frames.chunks(FRAME).map(<[f32]>::to_vec));
        let chances = self.session.hear(&frames)?;
        Ok(self.answer(chances))
    }

    /// The rest, the last frame shorter than `FRAME` when the audio ended inside one.
    pub fn flush(&mut self) -> Result<Vec<Heard>> {
        if !self.partial.is_empty() {
            let rest = std::mem::take(&mut self.partial);
            let mut padded = rest.clone();
            padded.resize(FRAME, 0.0);
            self.asked.push_back(rest);
            let mut chances = self.session.hear(&padded)?;
            chances.extend(self.session.flush()?);
            return Ok(self.answer(chances));
        }
        let chances = self.session.flush()?;
        Ok(self.answer(chances))
    }

    /// As `push`, for exact silence, which is never speech: its whole frames are answered 0
    /// without the session hearing them, once the frames before are answered.
    pub fn silence(&mut self, samples: &[f32]) -> Result<Vec<Heard>> {
        if !self.partial.is_empty() || !samples.len().is_multiple_of(FRAME) {
            return self.push(samples);
        }
        let frames = samples.len() / FRAME;
        self.asked
            .extend(samples.chunks(FRAME).map(<[f32]>::to_vec));
        let mut chances = self.session.flush()?;
        self.session.silence(frames);
        chances.extend(std::iter::repeat_n(0.0, frames));
        Ok(self.answer(chances))
    }

    /// Replaces a failed session with `Energy`, which answers every frame still waiting.
    pub fn fall_back(&mut self) -> Vec<Heard> {
        let mut energy = Energy::default();
        let heard = self
            .asked
            .drain(..)
            .map(|frame| {
                let chance = energy.chance(&frame);
                (frame, chance)
            })
            .collect();
        self.session = Box::new(energy);
        heard
    }

    fn answer(&mut self, chances: Vec<f32>) -> Vec<Heard> {
        chances
            .into_iter()
            .map_while(|chance| Some((self.asked.pop_front()?, chance)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    /// Answers each frame two frames late, then fails once asked about `fail_at` frames.
    struct Late {
        heard: usize,
        answered: usize,
        fail_at: usize,
    }

    impl VoiceSession for Late {
        fn hear(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
            self.heard += samples.len() / FRAME;
            if self.heard >= self.fail_at {
                return Err(Error::Provider("broken".into()));
            }
            let due = self.heard.saturating_sub(2);
            let answers = vec![0.9; due - self.answered];
            self.answered = due;
            Ok(answers)
        }
        fn flush(&mut self) -> Result<Vec<f32>> {
            let answers = vec![0.9; self.heard - self.answered];
            self.answered = self.heard;
            Ok(answers)
        }
    }

    #[test]
    fn late_answers_meet_their_frames_and_flush_ends_the_audio() {
        let mut f = Framer::new(Box::new(Late {
            heard: 0,
            answered: 0,
            fail_at: usize::MAX,
        }));
        let audio: Vec<f32> = (0..FRAME * 5 + 100).map(|i| i as f32).collect();
        let mut heard = Vec::new();
        for part in audio.chunks(300) {
            heard.extend(f.push(part).unwrap());
        }
        assert_eq!(heard.len(), 3);
        heard.extend(f.flush().unwrap());
        let samples: Vec<f32> = heard.iter().flat_map(|(s, _)| s.clone()).collect();
        assert_eq!(samples, audio, "every sample once, in order, none added");
        assert!(heard.iter().all(|(_, c)| *c == 0.9));
    }

    #[test]
    fn a_failed_session_hands_its_frames_to_energy() {
        let mut f = Framer::new(Box::new(Late {
            heard: 0,
            answered: 0,
            fail_at: 4,
        }));
        let loud = vec![0.3; FRAME * 3];
        let heard = f.push(&loud).unwrap();
        assert_eq!(heard.len(), 1);
        assert!(f.push(&loud).is_err());
        let rest = f.fall_back();
        assert_eq!(rest.len(), 5, "the two waiting and the three just pushed");
        assert_eq!(f.push(&loud).unwrap().len(), 3, "energy answers at once");
    }

    #[test]
    fn exact_silence_is_answered_without_the_session_hearing_it() {
        // Hearing a fourth frame fails.
        let mut f = Framer::new(Box::new(Late {
            heard: 0,
            answered: 0,
            fail_at: 4,
        }));
        let loud = vec![0.3; FRAME * 3];
        let mut heard = f.push(&loud).unwrap();
        heard.extend(f.silence(&[0.0; FRAME * 10]).unwrap());
        let chances: Vec<f32> = heard.iter().map(|(_, c)| *c).collect();
        assert_eq!(chances, [[0.9; 3].as_slice(), &[0.0; 10]].concat());
        let samples: Vec<f32> = heard.iter().flat_map(|(s, _)| s.clone()).collect();
        assert_eq!(samples, [loud, vec![0.0; FRAME * 10]].concat());
        assert!(
            f.silence(&[0.0; FRAME + 100]).is_err(),
            "part of a frame is heard"
        );
    }

    #[test]
    fn speaking_holds_between_the_two_thresholds() {
        let mut s = Speaking::default();
        let heard: Vec<bool> = [0.4, 0.6, 0.4, 0.3, 0.4]
            .into_iter()
            .map(|c| s.hear(c))
            .collect();
        assert_eq!(heard, [false, true, true, false, false]);
    }

    #[test]
    fn speech_needs_one_loud_second() {
        let voice = |ms: usize| vec![0.3; SPEECH_RATE * ms / 1000];
        let silence = |ms: usize| vec![0.0005; SPEECH_RATE * ms / 1000];
        assert!(has_speech(&[silence(2000), voice(1100)].concat()));
        assert!(!has_speech(&[silence(2000), voice(900)].concat()));
    }
}
