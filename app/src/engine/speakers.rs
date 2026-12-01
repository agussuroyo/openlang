//! The speaker model download: one at a time, in the background, paused or cancelled from the island.

use std::sync::{
    Mutex, MutexGuard, PoisonError,
    atomic::{AtomicBool, Ordering::SeqCst},
};

use openlang_core::{
    Error, Result,
    ports::{Halt, HaltFlag},
};

use super::Download;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum State {
    #[default]
    Idle,
    Fetching,
    /// How far it got. A new Start does not go on with it by itself.
    Paused(f32),
}

/// What to do about speaker models that are missing.
#[derive(Debug, PartialEq)]
pub enum Missing {
    /// Start the download thread.
    Fetch,
    /// It already runs.
    Fetching,
    Paused(f32),
}

#[derive(Default)]
pub struct SpeakerDownload {
    state: Mutex<State>,
    halt: HaltFlag,
    /// Set when the running session went without speakers because their models were missing.
    waiting: AtomicBool,
}

impl SpeakerDownload {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The flag the running download reads.
    pub fn halt_flag(&self) -> &HaltFlag {
        &self.halt
    }

    pub fn is_fetching(&self) -> bool {
        *self.state() == State::Fetching
    }

    /// Asked when the models are missing. A `Fetch` answer means the caller starts the download.
    pub fn when_missing(&self) -> Missing {
        let mut state = self.state();
        match *state {
            State::Fetching => Missing::Fetching,
            State::Paused(progress) => Missing::Paused(progress),
            State::Idle => {
                *state = State::Fetching;
                self.halt.clear();
                Missing::Fetch
            }
        }
    }

    /// Pause or Cancel from the island. True when the caller must start a download that throws
    /// the paused part away: it sees the Cancel before it begins.
    pub fn halt(&self, halt: Halt) -> bool {
        let mut state = self.state();
        match (*state, halt) {
            (State::Fetching, _) => {
                self.halt.ask(halt);
                false
            }
            (State::Paused(_), Halt::Cancel) => {
                *state = State::Fetching;
                self.halt.ask(Halt::Cancel);
                true
            }
            _ => false,
        }
    }

    /// Forgets a pause, so the next `when_missing` downloads again.
    pub fn resume(&self) {
        let mut state = self.state();
        if let State::Paused(_) = *state {
            *state = State::Idle;
        }
    }

    /// The download thread ended with `fetched`, at `reached` of the whole.
    pub fn finished(&self, fetched: &Result<()>, reached: f32) {
        *self.state() = match fetched {
            Err(Error::Paused(_)) => State::Paused(reached),
            _ => State::Idle,
        };
    }

    /// Notes whether the session about to open goes without speakers while `missing` checks
    /// (and starts) their download; returns that answer.
    pub fn wait_for(&self, tells_apart: bool, missing: impl FnOnce() -> bool) -> bool {
        // Set before the check, so a download ending meanwhile still reopens this session.
        self.waiting.store(tells_apart, SeqCst);
        let waiting = tells_apart && missing();
        self.waiting.store(waiting, SeqCst);
        waiting
    }

    pub fn is_waiting(&self) -> bool {
        self.waiting.load(SeqCst)
    }
}

impl Download {
    pub fn speakers(progress: f32, error: Option<Error>, paused: bool) -> Self {
        Self {
            name: "speaker models".into(),
            progress,
            error,
            paused,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paused() -> Result<()> {
        Err(Error::Paused("speakers".into()))
    }

    #[test]
    fn only_one_download_runs() {
        let d = SpeakerDownload::default();
        assert_eq!(d.when_missing(), Missing::Fetch);
        assert!(d.is_fetching());
        assert_eq!(d.when_missing(), Missing::Fetching);
        d.finished(&Ok(()), 1.0);
        assert!(!d.is_fetching());
    }

    #[test]
    fn a_pause_keeps_how_far_it_got_until_resumed() {
        let d = SpeakerDownload::default();
        d.when_missing();
        assert!(!d.halt(Halt::Pause));
        assert_eq!(d.halt_flag().get(), Some(Halt::Pause));
        d.finished(&paused(), 0.4);
        assert_eq!(d.when_missing(), Missing::Paused(0.4));
        assert!(!d.halt(Halt::Pause));
        d.resume();
        assert_eq!(d.when_missing(), Missing::Fetch);
        assert_eq!(d.halt_flag().get(), None);
    }

    #[test]
    fn a_cancel_of_a_paused_download_throws_it_away() {
        let d = SpeakerDownload::default();
        d.when_missing();
        d.finished(&paused(), 0.4);
        assert!(d.halt(Halt::Cancel));
        assert!(d.is_fetching());
        assert_eq!(d.halt_flag().get(), Some(Halt::Cancel));
        d.finished(&Err(Error::Cancelled("speakers".into())), 0.0);
        assert_eq!(d.when_missing(), Missing::Fetch);
    }

    #[test]
    fn halting_nothing_does_nothing() {
        let d = SpeakerDownload::default();
        assert!(!d.halt(Halt::Cancel));
        assert!(!d.halt(Halt::Pause));
        assert_eq!(d.halt_flag().get(), None);
        d.resume();
        assert!(!d.is_fetching());
    }

    #[test]
    fn a_session_waits_only_while_models_are_missing() {
        let d = SpeakerDownload::default();
        assert!(d.wait_for(true, || true));
        assert!(d.is_waiting());
        assert!(!d.wait_for(true, || false));
        assert!(!d.is_waiting());
        assert!(!d.wait_for(false, || panic!("not asked without a speaker stage")));
    }
}
