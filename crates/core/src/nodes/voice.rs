use std::{sync::Arc, time::Duration};

use super::{not_started, started};
use crate::{
    Result,
    domain::*,
    graph::{Emitter, Node},
    ports::*,
    voice::{Framer, Heard},
};

/// Marks each frame of speech audio with its chance of speech, for every recognizer after it.
pub struct VoiceNode {
    detector: Option<Arc<dyn VoiceDetector>>,
    marker: Option<Marker>,
    out: Option<Emitter>,
}

impl VoiceNode {
    /// Without a detector, loudness decides.
    pub fn new(detector: Option<Arc<dyn VoiceDetector>>) -> Self {
        Self {
            detector,
            marker: None,
            out: None,
        }
    }

    fn send(&self, marked: Vec<Arc<AudioChunk>>) -> Result<()> {
        let out = started(&self.out)?;
        for chunk in marked {
            out.emit(Packet::Audio(chunk));
        }
        Ok(())
    }

    fn marker(&mut self) -> Result<&mut Marker> {
        self.marker.as_mut().ok_or_else(not_started)
    }
}

impl Node for VoiceNode {
    fn name(&self) -> String {
        "voice".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn start(&mut self, out: Emitter) -> Result<()> {
        self.marker = Some(Marker::open(self.detector.as_ref(), out.clone()));
        self.out = Some(out);
        Ok(())
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        if let Packet::Audio(chunk) = packet {
            let marked = self.marker()?.push(&chunk);
            self.send(marked)?;
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        let marked = self.marker()?.flush();
        self.send(marked)
    }
}

/// Cuts speech audio into `voice::FRAME`s, each with its chance of speech. A detector that fails
/// to open or to hear is reported once; loudness decides after that.
pub(super) struct Marker {
    framer: Framer,
    /// Where the next frame sits in the session.
    at: Option<Duration>,
    out: Emitter,
}

impl Marker {
    pub(super) fn open(detector: Option<&Arc<dyn VoiceDetector>>, out: Emitter) -> Self {
        let framer = match detector.map(|d| d.open()) {
            Some(Ok(session)) => Framer::new(session),
            Some(Err(e)) => {
                out.report(e);
                Framer::energy()
            }
            None => Framer::energy(),
        };
        Self {
            framer,
            at: None,
            out,
        }
    }

    /// The frames whose chance of speech is known, which may lag `chunk` a few frames.
    pub(super) fn push(&mut self, chunk: &AudioChunk) -> Vec<Arc<AudioChunk>> {
        self.at.get_or_insert(chunk.at);
        let heard = self.framer.push(&chunk.samples);
        self.mark(heard)
    }

    /// As `push`, for exact silence: no speech, and the detector is not run on it.
    pub(super) fn silence(&mut self, chunk: &AudioChunk) -> Vec<Arc<AudioChunk>> {
        self.at.get_or_insert(chunk.at);
        let heard = self.framer.silence(&chunk.samples);
        self.mark(heard)
    }

    pub(super) fn flush(&mut self) -> Vec<Arc<AudioChunk>> {
        let heard = self.framer.flush();
        self.mark(heard)
    }

    fn mark(&mut self, heard: Result<Vec<Heard>>) -> Vec<Arc<AudioChunk>> {
        let heard = heard.unwrap_or_else(|e| {
            self.out.report(e);
            self.framer.fall_back()
        });
        heard
            .into_iter()
            .map(|(samples, chance)| {
                let at = self.at.unwrap_or_default();
                self.at = Some(at + speech_duration(samples.len()));
                Arc::new(AudioChunk {
                    format: AudioFormat::SPEECH,
                    samples,
                    at,
                    speech: Some(chance),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Error,
        testing::{fake_provider, run_audio},
        voice::FRAME,
    };

    /// Says every frame is 80 % speech, one frame late. Fails to open, or to hear once it heard
    /// `fails_after` frames.
    struct FakeVoice {
        opens: bool,
        fails_after: usize,
    }
    fake_provider!(FakeVoice, "voice");
    impl VoiceDetector for FakeVoice {
        fn open(&self) -> Result<Box<dyn VoiceSession>> {
            if !self.opens {
                return Err(Error::ModelMissing("voice".into()));
            }
            Ok(Box::new(FakeVoiceSession {
                heard: 0,
                answered: 0,
                fails_after: self.fails_after,
            }))
        }
    }
    struct FakeVoiceSession {
        heard: usize,
        answered: usize,
        fails_after: usize,
    }
    impl VoiceSession for FakeVoiceSession {
        fn hear(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
            self.heard += samples.len() / FRAME;
            if self.heard > self.fails_after {
                return Err(Error::Provider("voice broke".into()));
            }
            let due = self.heard.saturating_sub(1);
            let answers = vec![0.8; due - self.answered];
            self.answered = due;
            Ok(answers)
        }
        fn flush(&mut self) -> Result<Vec<f32>> {
            let answers = vec![0.8; self.heard - self.answered];
            self.answered = self.heard;
            Ok(answers)
        }
    }

    /// Runs a `VoiceNode` on `audio`. Returns how many failures it reported and the marked
    /// chunks.
    fn hear(voice: Option<FakeVoice>, audio: &[f32]) -> (usize, Vec<AudioChunk>) {
        let detector = voice.map(|v| Arc::new(v) as Arc<dyn VoiceDetector>);
        let (failures, chunks) = run_audio(VoiceNode::new(detector), audio);
        (failures.len(), chunks)
    }

    fn voice(opens: bool, fails_after: usize) -> FakeVoice {
        FakeVoice { opens, fails_after }
    }

    /// Every sample once, in order, in frames, on one clock that starts where the audio started.
    fn whole(audio: &[f32], chunks: &[AudioChunk]) {
        let samples: Vec<f32> = chunks.iter().flat_map(|c| c.samples.clone()).collect();
        assert_eq!(samples, audio);
        assert!(
            chunks
                .iter()
                .all(|c| c.samples.len() <= FRAME && c.speech.is_some())
        );
        assert_eq!(chunks[0].at, Duration::from_secs(2));
        let frame = speech_duration(FRAME);
        assert!(chunks.windows(2).all(|w| w[1].at - w[0].at == frame));
    }

    #[test]
    fn every_frame_reaches_recognition_with_its_chance_of_speech() {
        let audio: Vec<f32> = (0..FRAME * 20 + 37)
            .map(|i| (i as f32 * 0.2).sin() * 0.3)
            .collect();
        let (failures, chunks) = hear(Some(voice(true, usize::MAX)), &audio);
        assert_eq!(failures, 0);
        whole(&audio, &chunks);
        assert!(chunks.iter().all(|c| c.speech == Some(0.8)));
    }

    #[test]
    fn a_broken_voice_detector_is_reported_once_and_loudness_takes_over() {
        let audio: Vec<f32> = (0..FRAME * 20)
            .map(|i| (i as f32 * 0.2).sin() * 0.3)
            .collect();
        let (failures, chunks) = hear(Some(voice(true, 6)), &audio);
        assert_eq!(failures, 1);
        whole(&audio, &chunks);
        assert_eq!(chunks.last().unwrap().speech, Some(1.0), "loud is speech");
        let (failures, chunks) = hear(Some(voice(false, 0)), &audio);
        assert_eq!(failures, 1);
        whole(&audio, &chunks);
    }

    #[test]
    fn without_a_voice_detector_loudness_decides() {
        let audio = [vec![0.0005; FRAME * 4], vec![0.3; FRAME * 4]].concat();
        let (failures, chunks) = hear(None, &audio);
        assert_eq!(failures, 0);
        whole(&audio, &chunks);
        let chances: Vec<f32> = chunks.iter().filter_map(|c| c.speech).collect();
        assert_eq!(chances, [0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
    }
}
