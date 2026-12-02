use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Relaxed},
};

use crate::{
    Result,
    domain::*,
    graph::{Emitter, Node, QueuePolicy},
    ports::*,
};

/// One policy for every event a session delivers: a sink's first failure is passed on to be
/// reported, later ones are not, and the sink keeps receiving events, since one such as history
/// on a full disk may recover. A failing sink never stops the others or the captions.
pub(crate) struct ReportOnce {
    sink: Arc<dyn EventSink>,
    failed: AtomicBool,
}

impl ReportOnce {
    pub(crate) fn new(sink: Arc<dyn EventSink>) -> Self {
        Self {
            sink,
            failed: AtomicBool::new(false),
        }
    }
}

impl EventSink for ReportOnce {
    fn accept(&self, event: &SessionEvent) -> Result<()> {
        match self.sink.accept(event) {
            Err(e) if !self.failed.swap(true, Relaxed) => Err(e),
            // Reported the first time.
            _ => Ok(()),
        }
    }
}

pub struct SinkNode {
    sink: Arc<dyn EventSink>,
    session: SessionId,
    out: Option<Emitter>,
}

impl SinkNode {
    /// `sink` reports its failures once (`ReportOnce`).
    pub fn new(sink: Arc<dyn EventSink>, session: SessionId) -> Self {
        Self {
            sink,
            session,
            out: None,
        }
    }
}

impl Node for SinkNode {
    fn name(&self) -> String {
        "sink".into()
    }
    fn accepts(&self) -> &'static [PacketKind] {
        &[PacketKind::Transcript, PacketKind::Translation]
    }
    fn emits(&self) -> &'static [PacketKind] {
        &[]
    }
    fn queue(&self) -> QueuePolicy {
        QueuePolicy::Coalesce
    }
    fn start(&mut self, out: Emitter) -> Result<()> {
        self.out = Some(out);
        Ok(())
    }
    fn handle(&mut self, packet: Packet) -> Result<()> {
        let body = match packet {
            Packet::Audio(_) | Packet::Talkers(_) => return Ok(()),
            Packet::Transcript(p) => EventBody::Transcript((*p).clone()),
            Packet::Translation(p) => EventBody::Translation((*p).clone()),
        };
        let event = SessionEvent {
            schema: EVENT_SCHEMA,
            session: self.session,
            body,
        };
        if let (Err(e), Some(out)) = (self.sink.accept(&event), &self.out) {
            out.report(e);
        }
        Ok(())
    }
}
