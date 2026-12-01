use std::sync::Arc;

use crate::{
    Result,
    domain::*,
    graph::{Node, QueuePolicy},
    ports::*,
};

pub struct SinkNode {
    sink: Arc<dyn EventSink>,
    session: SessionId,
}

impl SinkNode {
    pub fn new(sink: Arc<dyn EventSink>, session: SessionId) -> Self {
        Self { sink, session }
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
    fn handle(&mut self, packet: Packet) -> Result<()> {
        let body = match packet {
            Packet::Audio(_) | Packet::Talkers(_) => return Ok(()),
            Packet::Transcript(p) => EventBody::Transcript((*p).clone()),
            Packet::Translation(p) => EventBody::Translation((*p).clone()),
        };
        self.sink.accept(&SessionEvent {
            schema: EVENT_SCHEMA,
            session: self.session,
            body,
        })
    }
}
