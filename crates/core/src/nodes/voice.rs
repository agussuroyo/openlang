use std::{sync::Arc, time::Duration};

use super::started;
use crate::{
    Error, Result,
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
        self.marker
            .as_mut()
            .ok_or_else(|| Error::Graph("node used before start".into()))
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
    /// Without a detector, loudness decides.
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

    /// Every frame still waiting.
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
                    segment: None,
                    speech: Some(chance),
                })
            })
            .collect()
    }
}
