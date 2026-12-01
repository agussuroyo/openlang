//! Time for nodes that decide by it, and the helper threads they wait for. Tests use a manual
//! clock that moves only once every helper is idle, so a busy machine changes nothing.

use std::{
    sync::mpsc::{
        Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError, channel, sync_channel,
    },
    time::Instant,
};

/// Real time, or in tests a manual one. Helper threads are spawned and fed through it, so the
/// manual clock knows when they are all idle.
#[derive(Clone, Default)]
pub(crate) struct Clock {
    #[cfg(test)]
    manual: Option<std::sync::Arc<manual::Manual>>,
}

/// Sends work to a helper thread.
pub(crate) struct Feed<T> {
    to: To<T>,
    #[cfg(test)]
    watch: Option<manual::Watch>,
}

enum To<T> {
    Unbounded(Sender<T>),
    Bounded(SyncSender<T>),
}

/// Where a helper thread waits for work.
pub(crate) struct Inbox<T> {
    from: Receiver<T>,
    #[cfg(test)]
    watch: Option<manual::Watch>,
}

impl Clock {
    pub(crate) fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(manual) = &self.manual {
            return manual.now();
        }
        Instant::now()
    }

    /// Runs `work` on a thread of its own.
    pub(crate) fn spawn(&self, work: impl FnOnce() + Send + 'static) {
        #[cfg(test)]
        let running = self.manual.as_ref().map(manual::Running::new);
        std::thread::spawn(move || {
            #[cfg(test)]
            let _running = running;
            work();
        });
    }

    /// Work for a helper thread.
    pub(crate) fn channel<T>(&self) -> (Feed<T>, Inbox<T>) {
        let (to, from) = channel();
        self.feed(To::Unbounded(to), from)
    }

    /// Work for a helper thread, of which at most `bound` waits.
    pub(crate) fn sync_channel<T>(&self, bound: usize) -> (Feed<T>, Inbox<T>) {
        let (to, from) = sync_channel(bound);
        self.feed(To::Bounded(to), from)
    }

    fn feed<T>(&self, to: To<T>, from: Receiver<T>) -> (Feed<T>, Inbox<T>) {
        #[cfg(test)]
        let watch = self.manual.as_ref().map(manual::Watch::new);
        let feed = Feed {
            to,
            #[cfg(test)]
            watch: watch.clone(),
        };
        let inbox = Inbox {
            from,
            #[cfg(test)]
            watch,
        };
        (feed, inbox)
    }

    /// Waits for an answer until `deadline`.
    pub(crate) fn recv_until<T>(
        &self,
        from: &Receiver<T>,
        deadline: Instant,
    ) -> Result<T, RecvTimeoutError> {
        #[cfg(test)]
        if let Some(manual) = &self.manual {
            return manual.recv_until(from, deadline);
        }
        from.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    }
}

impl<T> Feed<T> {
    /// Never waits: a bounded feed that is full gives the work back.
    pub(crate) fn send(&self, work: T) -> Result<(), TrySendError<T>> {
        #[cfg(test)]
        if let Some(watch) = &self.watch {
            return watch.send(|| self.to.send(work));
        }
        self.to.send(work)
    }
}

impl<T> To<T> {
    fn send(&self, work: T) -> Result<(), TrySendError<T>> {
        match self {
            Self::Unbounded(to) => to.send(work).map_err(|e| TrySendError::Disconnected(e.0)),
            Self::Bounded(to) => to.try_send(work),
        }
    }
}

/// A helper waiting for work wakes once its feed is gone, as when work is sent.
#[cfg(test)]
impl<T> Drop for Feed<T> {
    fn drop(&mut self) {
        if let Some(watch) = &self.watch {
            watch.closed();
        }
    }
}

impl<T> Inbox<T> {
    /// `None` once no more work can come.
    pub(crate) fn recv(&self) -> Option<T> {
        #[cfg(test)]
        if let Some(watch) = &self.watch {
            return watch.recv(&self.from);
        }
        self.from.recv().ok()
    }
}

#[cfg(test)]
impl Clock {
    /// A clock that stands still until the thread using the node waits.
    pub(crate) fn manual() -> Self {
        Self {
            manual: Some(Default::default()),
        }
    }

    fn manual_part(&self) -> &manual::Manual {
        self.manual.as_ref().expect("a manual clock")
    }

    /// A helper thread's work takes `length`.
    pub(crate) fn sleep(&self, length: std::time::Duration) {
        self.manual_part().sleep(length);
    }

    /// Moves to `at` while helper threads work; never back.
    pub(crate) fn advance_to(&self, at: Instant) {
        self.manual_part().wait_until(at, || false);
    }

    /// `seen` is told the time before it moves on, so what happened until then is dated.
    pub(crate) fn on_advance(&self, seen: impl FnMut(Instant) + Send + 'static) {
        self.manual_part().on_advance(Box::new(seen));
    }
}

#[cfg(test)]
mod manual {
    use std::{
        sync::{
            Arc, Condvar, Mutex, MutexGuard, PoisonError,
            atomic::{AtomicBool, Ordering::SeqCst},
            mpsc::{Receiver, RecvTimeoutError, TryRecvError},
        },
        time::{Duration, Instant},
    };

    use crate::graph::lock;

    /// Helpers that do not go idle this long in real time hang the test.
    const HANG: Duration = Duration::from_secs(30);

    type Seen = Box<dyn FnMut(Instant) + Send>;

    pub(super) struct Manual {
        began: Instant,
        state: Mutex<State>,
        changed: Condvar,
    }

    #[derive(Default)]
    struct State {
        now: Duration,
        /// Helper threads neither asleep nor waiting for work.
        running: usize,
        /// When each sleeping helper wakes.
        sleepers: Vec<Duration>,
        seen: Option<Seen>,
    }

    impl Default for Manual {
        fn default() -> Self {
            Self {
                began: Instant::now(),
                state: Mutex::default(),
                changed: Condvar::new(),
            }
        }
    }

    /// Counts its thread as running until it ends.
    pub(super) struct Running(Arc<Manual>);

    impl Running {
        pub(super) fn new(manual: &Arc<Manual>) -> Self {
            manual.state().running += 1;
            Self(manual.clone())
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.0.state().running -= 1;
            self.0.changed.notify_all();
        }
    }

    /// One helper's work: while it waits for work it is idle, until work is sent.
    #[derive(Clone)]
    pub(super) struct Watch {
        manual: Arc<Manual>,
        waiting: Arc<AtomicBool>,
    }

    impl Watch {
        pub(super) fn new(manual: &Arc<Manual>) -> Self {
            Self {
                manual: manual.clone(),
                waiting: Arc::default(),
            }
        }

        pub(super) fn send<E>(&self, send: impl FnOnce() -> Result<(), E>) -> Result<(), E> {
            let mut state = self.manual.state();
            let sent = send();
            if sent.is_ok() {
                self.wake(&mut state);
            }
            sent
        }

        pub(super) fn closed(&self) {
            self.wake(&mut self.manual.state());
        }

        /// The helper runs from now, before it wakes, so time waits for it.
        fn wake(&self, state: &mut State) {
            if self.waiting.swap(false, SeqCst) {
                state.running += 1;
            }
        }

        pub(super) fn recv<T>(&self, from: &Receiver<T>) -> Option<T> {
            {
                let mut state = self.manual.state();
                match from.try_recv() {
                    Ok(work) => return Some(work),
                    Err(TryRecvError::Disconnected) => return None,
                    Err(TryRecvError::Empty) => {}
                }
                self.waiting.store(true, SeqCst);
                state.running -= 1;
                self.manual.changed.notify_all();
            }
            from.recv().ok()
        }
    }

    impl Manual {
        fn state(&self) -> MutexGuard<'_, State> {
            lock(&self.state)
        }

        pub(super) fn now(&self) -> Instant {
            self.began + self.state().now
        }

        pub(super) fn sleep(&self, length: Duration) {
            if length.is_zero() {
                return;
            }
            let mut state = self.state();
            let wake = state.now + length;
            state.sleepers.push(wake);
            state.running -= 1;
            self.changed.notify_all();
            while state.now < wake {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }

        pub(super) fn recv_until<T>(
            &self,
            from: &Receiver<T>,
            deadline: Instant,
        ) -> Result<T, RecvTimeoutError> {
            let mut answer = Err(RecvTimeoutError::Timeout);
            self.wait_until(deadline, || {
                answer = from.try_recv().map_err(|e| match e {
                    TryRecvError::Empty => RecvTimeoutError::Timeout,
                    TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
                });
                !matches!(answer, Err(RecvTimeoutError::Timeout))
            });
            answer
        }

        /// Each time every helper is idle, `look` runs; once it found what it waits for, or
        /// at `deadline`, this returns. Otherwise time moves to the next sleeper that wakes.
        pub(super) fn wait_until(&self, deadline: Instant, mut look: impl FnMut() -> bool) {
            let deadline = deadline.saturating_duration_since(self.began);
            loop {
                self.idle();
                if look() {
                    return;
                }
                let mut state = self.state();
                if state.now >= deadline {
                    return;
                }
                let next = state.sleepers.iter().copied().fold(deadline, Duration::min);
                let mut seen = state.seen.take();
                let now = self.began + state.now;
                drop(state);
                if let Some(seen) = &mut seen {
                    seen(now);
                }
                let mut state = self.state();
                state.seen = seen;
                state.now = next;
                let sleeping = state.sleepers.len();
                state.sleepers.retain(|wake| *wake > next);
                state.running += sleeping - state.sleepers.len();
                self.changed.notify_all();
            }
        }

        pub(super) fn on_advance(&self, seen: Seen) {
            self.state().seen = Some(seen);
        }

        /// Waits until every helper sleeps, waits for work or ended.
        fn idle(&self) {
            let mut state = self.state();
            while state.running > 0 {
                let (next, waited) = self
                    .changed
                    .wait_timeout(state, HANG)
                    .unwrap_or_else(PoisonError::into_inner);
                assert!(!waited.timed_out(), "a helper thread never went idle");
                state = next;
            }
        }
    }
}
