//! Typed processing graph. Every node runs on its own thread behind its own queue, so a slow or
//! broken branch cannot hold back the others.

use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crate::{
    Error, Result,
    domain::{Packet, PacketKind},
};

pub trait Node: Send {
    fn name(&self) -> String;
    fn accepts(&self) -> &'static [PacketKind];
    fn emits(&self) -> &'static [PacketKind];

    fn queue(&self) -> QueuePolicy {
        QueuePolicy::Block(256)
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

    /// Partial packets are held back, and replaced by newer ones, until this moment.
    fn ready_at(&self) -> Option<Instant> {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuePolicy {
    /// Slows the producer down when full. Nothing is lost.
    Block(usize),
    /// A newer partial replaces the queued partial of the same segment. Finals are never lost.
    Coalesce,
}

pub type Reporter = Arc<dyn Fn(&str, Error) + Send + Sync>;

struct QueueState {
    items: VecDeque<Packet>,
    open_inputs: usize,
}

struct Queue {
    policy: QueuePolicy,
    state: Mutex<QueueState>,
    changed: Condvar,
    cancelled: Arc<AtomicBool>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Queue {
    fn push(&self, packet: Packet) {
        let mut s = lock(&self.state);
        match self.policy {
            QueuePolicy::Block(capacity) => {
                while s.items.len() >= capacity && !self.cancelled.load(SeqCst) {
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

    fn pop(&self, ready_at: Option<Instant>) -> Option<Packet> {
        let mut s = lock(&self.state);
        loop {
            if self.cancelled.load(SeqCst) {
                return None;
            }
            let wait = match s.items.front() {
                Some(front) if front.is_partial() && s.open_inputs > 0 => {
                    ready_at.and_then(|at| at.checked_duration_since(Instant::now()))
                }
                Some(_) => None,
                None if s.open_inputs == 0 => return None,
                None => {
                    s = self.changed.wait(s).unwrap_or_else(PoisonError::into_inner);
                    continue;
                }
            };
            match wait.filter(|d| !d.is_zero()) {
                Some(d) => {
                    s = self
                        .changed
                        .wait_timeout(s, d)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
                None => {
                    let packet = s.items.pop_front();
                    self.changed.notify_all();
                    return packet;
                }
            }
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
    /// Sends on the first output.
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
        (self.reporter)(&self.name, error);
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
        const EVERY: &[PacketKind] = &[
            PacketKind::Audio,
            PacketKind::Talkers,
            PacketKind::Transcript,
            PacketKind::Translation,
        ];
        let queues: Vec<Arc<Queue>> = (0..outputs)
            .map(|_| {
                Arc::new(Queue {
                    policy: QueuePolicy::Block(usize::MAX),
                    state: Mutex::new(QueueState {
                        items: VecDeque::new(),
                        open_inputs: 1,
                    }),
                    changed: Condvar::new(),
                    cancelled: Arc::default(),
                })
            })
            .collect();
        let targets = queues.iter().enumerate().map(|(output, queue)| Target {
            output,
            accepts: EVERY,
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
    /// Adds a node fed by the first output of `from`.
    pub fn add(&mut self, node: Box<dyn Node>, from: &[NodeId]) -> Result<NodeId> {
        let ports: Vec<Port> = from.iter().map(|&id| id.into()).collect();
        self.add_from(node, &ports)
    }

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

    /// Starts every node. If one fails to start, nothing keeps running.
    pub fn start(mut self, reporter: Reporter) -> Result<Graph> {
        if self.slots.is_empty() {
            return Err(Error::Graph("empty graph".into()));
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let queues: Vec<Arc<Queue>> = self
            .slots
            .iter()
            .map(|s| {
                Arc::new(Queue {
                    policy: s.node.queue(),
                    state: Mutex::new(QueueState {
                        items: VecDeque::new(),
                        open_inputs: s.inputs,
                    }),
                    changed: Condvar::new(),
                    cancelled: cancelled.clone(),
                })
            })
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
        for slot in &mut self.slots {
            let out = emitter(slot.node.name(), &slot.targets);
            if let Err(e) = slot.node.start(out.clone()) {
                cancelled.store(true, SeqCst);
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
    while let Some(packet) = queue.pop(if alive { node.ready_at() } else { None }) {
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
    /// Each node's name and thread.
    threads: Vec<(String, JoinHandle<()>)>,
    cancelled: Arc<AtomicBool>,
    closed: bool,
}

impl Graph {
    pub fn input(&self) -> Emitter {
        self.input.clone()
    }

    /// Lets every queued packet and every final segment through, then stops.
    pub fn finish(mut self) {
        self.close();
    }

    /// Like `finish`, but a node that does not return in time is left behind and its output
    /// discarded. Returns the names of the nodes left behind.
    pub fn finish_within(mut self, limit: Duration) -> Vec<String> {
        self.closed = true;
        self.input.close();
        let deadline = Instant::now() + limit;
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

    /// Stops as soon as the running calls return. Queued packets are discarded.
    pub fn cancel(mut self) {
        self.wake_cancelled();
        self.close();
    }

    fn close(&mut self) {
        if !std::mem::replace(&mut self.closed, true) {
            self.input.close();
        }
        for (_, thread) in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Drop for Graph {
    fn drop(&mut self) {
        self.close();
    }
}
