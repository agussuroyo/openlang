use std::{sync::Arc, time::Duration};

use super::started;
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
    framer: Framer,
    /// Where the next frame sits in the session.
    at: Option<Duration>,
    out: Option<Emitter>,
}

impl VoiceNode {
    /// Without a detector, loudness decides.
    pub fn new(detector: Option<Arc<dyn VoiceDetector>>) -> Self {
        Self {
            detector,
            framer: Framer::energy(),
            at: None,
            out: None,
        }
    }

    fn send(&mut self, heard: Vec<Heard>) -> Result<()> {
        let out = started(&self.out)?;
        let rate = f64::from(AudioFormat::SPEECH.sample_rate);
        for (samples, chance) in heard {
            let at = self.at.unwrap_or_default();
            self.at = Some(at + Duration::from_secs_f64(samples.len() as f64 / rate));
            out.emit(Packet::Audio(Arc::new(AudioChunk {
                format: AudioFormat::SPEECH,
                samples,
                at,
                segment: None,
                speech: Some(chance),
            })));
        }
        Ok(())
    }

    /// A failed detector is reported once; loudness decides for the rest of the session.
    fn heard(&mut self, result: Result<Vec<Heard>>) -> Result<()> {
        let heard = match result {
            Ok(heard) => heard,
            Err(e) => {
                started(&self.out)?.report(e);
                self.framer.fall_back()
            }
        };
        self.send(heard)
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
        if let Some(detector) = &self.detector {
            match detector.open() {
                Ok(session) => self.framer = Framer::new(session),
                Err(e) => out.report(e),
            }
        }
        self.out = Some(out);
        Ok(())
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        if let Packet::Audio(chunk) = packet {
            self.at.get_or_insert(chunk.at);
            let heard = self.framer.push(&chunk.samples);
            self.heard(heard)?;
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        let heard = self.framer.flush();
        self.heard(heard)
    }
}
