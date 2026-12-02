//! Typed processing graph. Every node runs on its own thread behind its own queue, so a slow or
//! broken branch cannot hold back the others.

use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crate::{
    Error, Result,
    domain::{EventBody, Packet, PacketKind},
    sync::lock,
};

pub trait Node: Send {
    fn name(&self) -> String;
    fn accepts(&self) -> &'static [PacketKind];
    fn emits(&self) -> &'static [PacketKind];

    fn queue(&self) -> QueuePolicy {
        QueuePolicy::Block
    }

    /// The emitter may be cloned and used from any thread until `finish` returns.
    fn start(&mut self, _out: Emitter) -> Result<()> {
        Ok(())
    }

    /// An error stops this node only. Report recoverable problems with `Emitter::report`.
    fn handle(&mut self, packet: Packet) -> Result<()>;

    /// Must return only after every remaining output has been emitted.
    fn finish(&mut self) -> Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuePolicy {
    /// Slows the producer down once `BLOCK_CAPACITY` packets wait. Nothing is lost.
    Block,
    /// A newer partial replaces the queued partial of the same segment. Finals are never lost.
    Coalesce,
}

/// Packets a `Block` queue holds before its producer waits.
const BLOCK_CAPACITY: usize = 256;

/// Hears what nodes tell the session: a `Failed` or an `Arrived` event.
pub type Reporter = Arc<dyn Fn(EventBody) + Send + Sync>;

struct QueueState {
    items: VecDeque<Packet>,
    open_inputs: usize,
}

struct Queue {
    policy: QueuePolicy,
    capacity: usize,
    state: Mutex<QueueState>,
    changed: Condvar,
    cancelled: Arc<AtomicBool>,
}

impl Queue {
    fn new(policy: QueuePolicy, open_inputs: usize, cancelled: Arc<AtomicBool>) -> Arc<Self> {
        Arc::new(Self {
            policy,
            capacity: BLOCK_CAPACITY,
            state: Mutex::new(QueueState {
                items: VecDeque::new(),
                open_inputs,
            }),
            changed: Condvar::new(),
            cancelled,
        })
    }

    fn push(&self, packet: Packet) {
        let mut s = lock(&self.state);
        match self.policy {
            QueuePolicy::Block => {
                while s.items.len() >= self.capacity && !self.cancelled.load(SeqCst) {
                    s = self.changed.wait(s).unwrap_or_else(PoisonError::into_inner);
                }
            }
            QueuePolicy::Coalesce => {
                let id = packet.segment().map(|x| x.id);
                s.items.retain(|old| {
                    !(old.kind() == packet.kind()
                        && old.is_partial()
                        && old.segment().map(|x| x.id) == id)
                });
            }
        }
        if !self.cancelled.load(SeqCst) {
            s.items.push_back(packet);
        }
        self.changed.notify_all();
    }

    fn close_input(&self) {
        lock(&self.state).open_inputs -= 1;
        self.changed.notify_all();
    }

    fn pop(&self) -> Option<Packet> {
        let mut s = lock(&self.state);
        loop {
            if self.cancelled.load(SeqCst) {
                return None;
            }
            if let Some(packet) = s.items.pop_front() {
                self.changed.notify_all();
                return Some(packet);
            }
            if s.open_inputs == 0 {
                return None;
            }
            s = self.changed.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

struct Target {
    output: usize,
    accepts: &'static [PacketKind],
    queue: Arc<Queue>,
}

#[derive(Clone)]
pub struct Emitter {
    name: Arc<str>,
    targets: Arc<[Target]>,
    reporter: Reporter,
}

impl Emitter {
    pub fn emit(&self, packet: Packet) {
        self.emit_on(0, packet);
    }

    /// Sends to the nodes added on `output` of this one.
    pub fn emit_on(&self, output: usize, packet: Packet) {
        for target in self.targets.iter() {
            if target.output == output && target.accepts.contains(&packet.kind()) {
                target.queue.push(packet.clone());
            }
        }
    }

    pub fn report(&self, error: Error) {
        (self.reporter)(EventBody::Failed {
            node: self.name.to_string(),
            error,
        });
    }

    /// Tells that a model this node reported missing is there now.
    pub fn arrived(&self) {
        (self.reporter)(EventBody::Arrived {
            node: self.name.to_string(),
        });
    }

    fn close(&self) {
        for target in self.targets.iter() {
            target.queue.close_input();
        }
    }
}

/// Packets a node emitted, kept by output until taken, so a test can run the node on its own
/// thread.
#[cfg(test)]
pub(crate) struct Probe(Vec<Arc<Queue>>);

#[cfg(test)]
impl Probe {
    pub(crate) fn new(outputs: usize, reporter: Reporter) -> (Self, Emitter) {
        // Nobody takes from these queues until the test does, so they never fill.
        let queues: Vec<Arc<Queue>> = (0..outputs)
            .map(|_| {
                let mut queue = Queue::new(QueuePolicy::Block, 1, Arc::default());
                Arc::get_mut(&mut queue).expect("just made").capacity = usize::MAX;
                queue
            })
            .collect();
        let targets = queues.iter().enumerate().map(|(output, queue)| Target {
            output,
            accepts: &[
                PacketKind::Audio,
                PacketKind::Talkers,
                PacketKind::Transcript,
                PacketKind::Translation,
            ],
            queue: queue.clone(),
        });
        let out = Emitter {
            name: "probed".into(),
            targets: targets.collect(),
            reporter,
        };
        (Self(queues), out)
    }

    pub(crate) fn take(&self, output: usize) -> Vec<Packet> {
        lock(&self.0[output].state).items.drain(..).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeId(usize);

/// One output of a node; a node with several sends different packets on each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Port {
    node: NodeId,
    output: usize,
}

impl NodeId {
    pub fn output(self, output: usize) -> Port {
        Port { node: self, output }
    }
}

impl From<NodeId> for Port {
    fn from(node: NodeId) -> Self {
        node.output(0)
    }
}

struct Slot {
    node: Box<dyn Node>,
    /// Target node and the output it is fed from.
    targets: Vec<(usize, usize)>,
    inputs: usize,
}

#[derive(Default)]
pub struct GraphBuilder {
    slots: Vec<Slot>,
}

impl GraphBuilder {
    /// Adds a node fed by `from`. Because inputs must already exist, the graph cannot have cycles.
    pub fn add_from(&mut self, node: Box<dyn Node>, from: &[Port]) -> Result<NodeId> {
        if from.is_empty() {
            return Err(Error::Graph(format!("{} has no input", node.name())));
        }
        for port in from {
            let up = &self.slots[port.node.0].node;
            if !up.emits().iter().any(|k| node.accepts().contains(k)) {
                return Err(Error::Graph(format!(
                    "{} emits {:?} but {} accepts {:?}",
                    up.name(),
                    up.emits(),
                    node.name(),
                    node.accepts()
                )));
            }
        }
        let id = self.slots.len();
        for port in from {
            self.slots[port.node.0].targets.push((id, port.output));
        }
        self.slots.push(Slot {
            node,
            targets: vec![],
            inputs: from.len(),
        });
        Ok(NodeId(id))
    }

    /// Adds the node that receives packets from `Graph::input`.
    pub fn root(&mut self, node: Box<dyn Node>) -> Result<NodeId> {
        if !self.slots.is_empty() {
            return Err(Error::Graph("root must be added first".into()));
        }
        self.slots.push(Slot {
            node,
            targets: vec![],
            inputs: 1,
        });
        Ok(NodeId(0))
    }

    /// Starts every node. If one fails to start, nothing keeps running: the nodes already
    /// started are finished.
    pub fn start(mut self, reporter: Reporter) -> Result<Graph> {
        if self.slots.is_empty() {
            return Err(Error::Graph("empty graph".into()));
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let queues: Vec<Arc<Queue>> = self
            .slots
            .iter()
            .map(|s| Queue::new(s.node.queue(), s.inputs, cancelled.clone()))
            .collect();
        let accepts: Vec<_> = self.slots.iter().map(|s| s.node.accepts()).collect();
        let emitter = |name: String, targets: &[(usize, usize)]| Emitter {
            name: name.into(),
            targets: targets
                .iter()
                .map(|&(t, output)| Target {
                    output,
                    accepts: accepts[t],
                    queue: queues[t].clone(),
                })
                .collect(),
            reporter: reporter.clone(),
        };
        let input = emitter("input".into(), &[(0, 0)]);

        let mut emitters = Vec::new();
        for i in 0..self.slots.len() {
            let slot = &mut self.slots[i];
            let out = emitter(slot.node.name(), &slot.targets);
            if let Err(e) = slot.node.start(out.clone()) {
                cancelled.store(true, SeqCst);
                let started: Vec<_> = self.slots.drain(..i).map(|s| s.node).collect();
                finish_aside(started);
                return Err(e);
            }
            emitters.push(out);
        }

        let threads = self
            .slots
            .into_iter()
            .zip(emitters)
            .zip(&queues)
            .map(|((slot, out), queue)| {
                let queue = queue.clone();
                let name = slot.node.name();
                (
                    name,
                    std::thread::spawn(move || run(slot.node, out, &queue)),
                )
            })
            .collect();
        Ok(Graph {
            input,
            queues,
            threads,
            cancelled,
            closed: false,
        })
    }
}

/// Finishes `nodes` on a thread of their own, never waited for: a recognizer that heard nothing
/// may never finish, as Apple Speech does. What they emit goes nowhere, as the graph is
/// cancelled.
fn finish_aside(nodes: Vec<Box<dyn Node>>) {
    std::thread::spawn(move || {
        for mut node in nodes {
            // The failed start is what is reported.
            let _ = catch_unwind(AssertUnwindSafe(|| node.finish()));
        }
    });
}

fn run(mut node: Box<dyn Node>, out: Emitter, queue: &Queue) {
    let mut alive = true;
    let guarded = |node: &mut Box<dyn Node>, f: &mut dyn FnMut(&mut dyn Node) -> Result<()>| {
        let result = catch_unwind(AssertUnwindSafe(|| f(node.as_mut())))
            .unwrap_or_else(|_| Err(Error::Graph("node panicked".into())));
        if let Err(e) = result {
            out.report(e);
            return false;
        }
        true
    };
    while let Some(packet) = queue.pop() {
        if alive {
            let mut packet = Some(packet);
            alive = guarded(&mut node, &mut |n| match packet.take() {
                Some(p) => n.handle(p),
                None => Ok(()),
            });
        }
    }
    guarded(&mut node, &mut |n| n.finish());
    drop(node);
    out.close();
}

pub struct Graph {
    input: Emitter,
    queues: Vec<Arc<Queue>>,
    threads: Vec<(String, JoinHandle<()>)>,
    cancelled: Arc<AtomicBool>,
    closed: bool,
}

impl Graph {
    pub fn input(&self) -> Emitter {
        self.input.clone()
    }

    /// Lets every queued packet and every final segment through, then stops; dropping the graph
    /// does the same without a deadline. A node that has not returned by `deadline` is left
    /// behind and its output discarded. Returns the names of the nodes left behind.
    pub fn finish_by(mut self, deadline: Instant) -> Vec<String> {
        self.closed = true;
        self.input.close();
        let running = |threads: &[(String, JoinHandle<()>)]| {
            threads.iter().any(|(_, thread)| !thread.is_finished())
        };
        while Instant::now() < deadline && running(&self.threads) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let (finished, left): (Vec<_>, Vec<_>) = std::mem::take(&mut self.threads)
            .into_iter()
            .partition(|(_, thread)| thread.is_finished());
        if !left.is_empty() {
            self.wake_cancelled();
        }
        self.threads = finished;
        self.close();
        left.into_iter().map(|(name, _)| name).collect()
    }

    fn wake_cancelled(&self) {
        self.cancelled.store(true, SeqCst);
        for q in &self.queues {
            // Taking the lock first means a waiter cannot miss the wake-up.
            drop(lock(&q.state));
            q.changed.notify_all();
        }
    }

    fn close(&mut self) {
        if !std::mem::replace(&mut self.closed, true) {
            self.input.close();
        }
        for (_, thread) in self.threads.drain(..) {
            // `run` catches and reports a node's panics, so there is nothing left to tell.
            let _ = thread.join();
        }
    }
}

impl Drop for Graph {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::domain::{AudioChunk, AudioFormat};

    /// A node that does what its fields say.
    struct Fake {
        name: &'static str,
        accepts: &'static [PacketKind],
        emits: &'static [PacketKind],
        starts: bool,
        handle: fn(),
        finish: Box<dyn FnMut() + Send>,
    }

    impl Fake {
        fn new(name: &'static str, accepts: &'static [PacketKind]) -> Self {
            Self {
                name,
                accepts,
                emits: &[],
                starts: true,
                handle: || {},
                finish: Box::new(|| {}),
            }
        }
    }

    impl Node for Fake {
        fn name(&self) -> String {
            self.name.into()
        }
        fn accepts(&self) -> &'static [PacketKind] {
            self.accepts
        }
        fn emits(&self) -> &'static [PacketKind] {
            self.emits
        }
        fn start(&mut self, _: Emitter) -> Result<()> {
            if !self.starts {
                return Err(Error::Config("refused".into()));
            }
            Ok(())
        }
        fn handle(&mut self, _: Packet) -> Result<()> {
            (self.handle)();
            Ok(())
        }
        fn finish(&mut self) -> Result<()> {
            (self.finish)();
            Ok(())
        }
    }

    fn audio() -> Packet {
        Packet::Audio(Arc::new(AudioChunk {
            format: AudioFormat::SPEECH,
            samples: vec![],
            at: Duration::ZERO,
            speech: None,
        }))
    }

    #[test]
    fn incompatible_nodes_are_rejected() {
        // Turns translations into audio, as speech synthesis would.
        let voice = || Fake {
            emits: &[PacketKind::Audio],
            ..Fake::new("voice", &[PacketKind::Translation])
        };
        let mut g = GraphBuilder::default();
        let root = g.root(Box::new(voice())).unwrap();
        let err = g.add_from(Box::new(voice()), &[root.into()]);
        assert!(matches!(err, Err(Error::Graph(_))));
        let speaker = Fake::new("speaker", &[PacketKind::Audio]);
        g.add_from(Box::new(speaker), &[root.into()]).unwrap();
    }

    #[test]
    fn a_panicking_node_is_reported_and_contained() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let mut g = GraphBuilder::default();
        let panics = Fake {
            handle: || panic!("boom"),
            ..Fake::new("panics", &[PacketKind::Audio])
        };
        g.root(Box::new(panics)).unwrap();
        let graph = g
            .start(Arc::new(move |body| {
                if let EventBody::Failed { node, .. } = body {
                    lock(&log).push(node);
                }
            }))
            .unwrap();
        for _ in 0..300 {
            graph.input().emit(audio());
        }
        drop(graph);
        assert_eq!(*lock(&seen), ["panics"]);
    }

    #[test]
    fn a_stuck_provider_cannot_block_stop() {
        let mut g = GraphBuilder::default();
        let stuck = Fake {
            finish: Box::new(|| std::thread::sleep(Duration::from_secs(600))),
            ..Fake::new("stuck", &[PacketKind::Audio])
        };
        g.root(Box::new(stuck)).unwrap();
        let graph = g.start(Arc::new(|_| {})).unwrap();
        let t = Instant::now();
        assert_eq!(
            graph.finish_by(Instant::now() + Duration::from_millis(20)),
            ["stuck"]
        );
        // Guards against a hang: waiting for the node would take ten minutes.
        assert!(t.elapsed() < Duration::from_secs(60));
    }

    #[test]
    fn nodes_started_before_one_that_fails_to_start_are_finished() {
        let (tx, finished) = mpsc::channel();
        let mut g = GraphBuilder::default();
        let tells_finish = Fake {
            emits: &[PacketKind::Audio],
            finish: Box::new(move || {
                let _ = tx.send(());
            }),
            ..Fake::new("tells finish", &[PacketKind::Audio])
        };
        let root = g.root(Box::new(tells_finish)).unwrap();
        let refuses = Fake {
            starts: false,
            ..Fake::new("refuses", &[PacketKind::Audio])
        };
        g.add_from(Box::new(refuses), &[root.into()]).unwrap();
        assert!(g.start(Arc::new(|_| {})).is_err());
        finished.recv_timeout(Duration::from_secs(10)).unwrap();
    }
}
