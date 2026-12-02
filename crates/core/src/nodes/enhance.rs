use std::{collections::VecDeque, sync::Arc, time::Duration};

use super::started;
use crate::{
    Result,
    domain::*,
    graph::{Emitter, Node},
    ports::*,
};

/// Lifts voices out of music and effects. A failing enhancer is reported once; the audio then
/// passes as it came.
pub struct EnhanceNode {
    enhancer: Arc<dyn Enhancer>,
    session: Option<Box<dyn EnhanceSession>>,
    /// Audio given to the session and not returned yet, sent on as it came if the session fails.
    held: VecDeque<f32>,
    /// Where the next sample sits in the session.
    at: Option<Duration>,
    out: Option<Emitter>,
}

impl EnhanceNode {
    pub fn new(enhancer: Arc<dyn Enhancer>) -> Self {
        Self {
            enhancer,
            session: None,
            held: VecDeque::new(),
            at: None,
            out: None,
        }
    }

    fn send(&mut self, samples: Vec<f32>) -> Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        let chunk = AudioChunk {
            format: self.enhancer.format(),
            samples,
            at: self.at.unwrap_or_default(),
            speech: None,
        };
        self.at = Some(chunk.end());
        started(&self.out)?.emit(Packet::Audio(Arc::new(chunk)));
        Ok(())
    }

    /// The enhanced audio, or after a failure, which is reported once, the audio it still held
    /// and then all audio as it came.
    fn lift(
        &mut self,
        result: impl FnOnce(&mut dyn EnhanceSession) -> Result<Vec<f32>>,
        raw: &[f32],
    ) -> Result<Vec<f32>> {
        let Some(session) = self.session.as_deref_mut() else {
            return Ok(raw.to_vec());
        };
        self.held.extend(raw);
        match result(session) {
            Ok(samples) => {
                self.held.drain(..samples.len().min(self.held.len()));
                Ok(samples)
            }
            Err(e) => {
                self.session = None;
                started(&self.out)?.report(e);
                Ok(self.held.drain(..).collect())
            }
        }
    }
}

impl Node for EnhanceNode {
    fn name(&self) -> String {
        "enhance".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[PacketKind::Audio]
    }
    fn start(&mut self, out: Emitter) -> Result<()> {
        match self.enhancer.open() {
            Ok(session) => self.session = Some(session),
            Err(e) => out.report(e),
        }
        self.out = Some(out);
        Ok(())
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        if let Packet::Audio(chunk) = packet {
            self.at.get_or_insert(chunk.at);
            let samples = self.lift(|s| s.process(&chunk.samples), &chunk.samples)?;
            self.send(samples)?;
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        let rest = self.lift(|s| s.flush(), &[])?;
        self.send(rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Error,
        testing::{fake_provider, run_audio},
    };

    /// Halves the audio and answers 100 samples late; fails to open, or once it heard
    /// `fails_after` samples.
    struct FakeEnhancer {
        opens: bool,
        fails_after: usize,
    }
    fake_provider!(FakeEnhancer, "enhancer");
    impl Enhancer for FakeEnhancer {
        fn format(&self) -> AudioFormat {
            AudioFormat::SPEECH
        }
        fn open(&self) -> Result<Box<dyn EnhanceSession>> {
            if !self.opens {
                return Err(Error::Provider("no model".into()));
            }
            Ok(Box::new(FakeLift {
                held: vec![0.0; 100],
                skip: 100,
                heard: 0,
                fails_after: self.fails_after,
            }))
        }
    }
    struct FakeLift {
        held: Vec<f32>,
        skip: usize,
        heard: usize,
        fails_after: usize,
    }
    impl EnhanceSession for FakeLift {
        fn process(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
            self.heard += samples.len();
            if self.heard > self.fails_after {
                return Err(Error::Provider("enhancer broke".into()));
            }
            self.held.extend(samples.iter().map(|s| s / 2.0));
            let out: Vec<f32> = self.held.drain(..samples.len()).collect();
            let drop = self.skip.min(out.len());
            self.skip -= drop;
            Ok(out[drop..].to_vec())
        }
        fn flush(&mut self) -> Result<Vec<f32>> {
            Ok(std::mem::take(&mut self.held))
        }
    }

    /// Runs an `EnhanceNode` on `audio`. Returns how many failures it reported and the audio it
    /// sent on.
    fn enhance(opens: bool, fails_after: usize, audio: &[f32]) -> (usize, Vec<AudioChunk>) {
        let enhancer = Arc::new(FakeEnhancer { opens, fails_after });
        let (failures, chunks) = run_audio(EnhanceNode::new(enhancer), audio);
        (failures.len(), chunks)
    }

    fn joined(chunks: &[AudioChunk]) -> Vec<f32> {
        chunks.iter().flat_map(|c| c.samples.clone()).collect()
    }

    #[test]
    fn enhanced_audio_comes_out_whole_and_on_the_session_clock() {
        let audio: Vec<f32> = (0..5_000).map(|i| i as f32).collect();
        let (failures, chunks) = enhance(true, usize::MAX, &audio);
        assert_eq!(failures, 0);
        let halved: Vec<f32> = audio.iter().map(|s| s / 2.0).collect();
        assert_eq!(joined(&chunks), halved);
        assert_eq!(chunks[0].at, Duration::from_secs(2));
    }

    #[test]
    fn a_broken_enhancer_is_reported_once_and_the_audio_goes_on() {
        let audio: Vec<f32> = (0..5_000).map(|i| i as f32).collect();
        let (failures, chunks) = enhance(true, 2_000, &audio);
        assert_eq!(failures, 1);
        let out = joined(&chunks);
        // Chunks of 700: the enhancer answered 1,300 of the first 1,400 samples, then failed
        // while holding the last 100 of them.
        let halved: Vec<f32> = audio[..1_300].iter().map(|s| s / 2.0).collect();
        assert_eq!(
            out,
            [&halved[..], &audio[1_300..]].concat(),
            "nothing lost or doubled"
        );
        assert_eq!(
            chunks.last().unwrap().at,
            Duration::from_secs(2) + speech_duration(4_900)
        );
        let (failures, chunks) = enhance(false, 0, &audio);
        assert_eq!(failures, 1);
        assert_eq!(joined(&chunks), audio);
    }
}
