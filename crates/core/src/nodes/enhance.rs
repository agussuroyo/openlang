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
        let format = self.enhancer.format();
        let at = self.at.unwrap_or_default();
        self.at = Some(
            at + Duration::from_secs_f64(samples.len() as f64 / f64::from(format.sample_rate)),
        );
        started(&self.out)?.emit(Packet::Audio(Arc::new(AudioChunk {
            format,
            samples,
            at,
            segment: None,
            speech: None,
        })));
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
