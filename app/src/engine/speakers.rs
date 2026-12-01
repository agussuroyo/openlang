//! The speaker model download: one at a time, in the background, paused or cancelled from the island.

use std::sync::{
    Mutex, MutexGuard,
    atomic::{AtomicBool, Ordering::SeqCst},
};

use openlang_core::{
    Error, Result,
    domain::Speakers,
    ports::{Halt, HaltFlag},
};

use super::Download;
use crate::lock::lock;

/// Each download remembers the level whose models it fetches, so a Cancel throws away that part
/// even after the settings changed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum State {
    #[default]
    Idle,
    Fetching(Speakers),
    /// How far it got. A new Start does not go on with it by itself.
    Paused {
        level: Speakers,
        progress: f32,
    },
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
        lock(&self.state)
    }

    /// The flag the running download reads.
    pub fn halt_flag(&self) -> &HaltFlag {
        &self.halt
    }

    pub fn is_fetching(&self) -> bool {
        matches!(*self.state(), State::Fetching(_))
    }

    /// Asked when the models of `level` are missing. A `Fetch` answer means the caller starts
    /// their download.
    pub fn when_missing(&self, level: Speakers) -> Missing {
        let mut state = self.state();
        match *state {
            State::Fetching(_) => Missing::Fetching,
            State::Paused { progress, .. } => Missing::Paused(progress),
            State::Idle => {
                *state = State::Fetching(level);
                self.halt.clear();
                Missing::Fetch
            }
        }
    }

    /// Pause or Cancel from the island. The level whose paused download the caller must start
    /// again to throw its part away: it sees the Cancel before it begins.
    pub fn halt(&self, halt: Halt) -> Option<Speakers> {
        let mut state = self.state();
        match (*state, halt) {
            (State::Fetching(_), _) => {
                self.halt.ask(halt);
                None
            }
            (State::Paused { level, .. }, Halt::Cancel) => {
                *state = State::Fetching(level);
                self.halt.ask(Halt::Cancel);
                Some(level)
            }
            _ => None,
        }
    }

    /// Forgets a pause, so the next `when_missing` downloads again.
    pub fn resume(&self) {
        let mut state = self.state();
        if let State::Paused { .. } = *state {
            *state = State::Idle;
        }
    }

    /// The download thread ended with `fetched`, at `reached` of the whole. A Cancel asked while
    /// it was pausing returns the level whose download the caller starts again to throw it away.
    pub fn finished(&self, fetched: &Result<()>, reached: f32) -> Option<Speakers> {
        let mut state = self.state();
        let (State::Fetching(level), Err(Error::Paused(_))) = (*state, fetched) else {
            *state = State::Idle;
            return None;
        };
        if self.halt.get() == Some(Halt::Cancel) {
            return Some(level);
        }
        *state = State::Paused {
            level,
            progress: reached,
        };
        None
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

    /// The session that went without speakers ended, so their arrival reopens nothing.
    pub fn stop_waiting(&self) {
        self.waiting.store(false, SeqCst);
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
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Fetch);
        assert!(d.is_fetching());
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Fetching);
        d.finished(&Ok(()), 1.0);
        assert!(!d.is_fetching());
    }

    #[test]
    fn a_pause_keeps_how_far_it_got_until_resumed() {
        let d = SpeakerDownload::default();
        d.when_missing(Speakers::Labels);
        assert_eq!(d.halt(Halt::Pause), None);
        assert_eq!(d.halt_flag().get(), Some(Halt::Pause));
        d.finished(&paused(), 0.4);
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Paused(0.4));
        assert_eq!(d.halt(Halt::Pause), None);
        d.resume();
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Fetch);
        assert_eq!(d.halt_flag().get(), None);
    }

    #[test]
    fn a_cancel_of_a_paused_download_throws_away_the_level_that_paused() {
        let d = SpeakerDownload::default();
        d.when_missing(Speakers::Separate);
        d.finished(&paused(), 0.4);
        assert_eq!(d.halt(Halt::Cancel), Some(Speakers::Separate));
        assert!(d.is_fetching());
        assert_eq!(d.halt_flag().get(), Some(Halt::Cancel));
        d.finished(&Err(Error::Cancelled("speakers".into())), 0.0);
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Fetch);
    }

    #[test]
    fn a_cancel_while_pausing_still_throws_the_part_away() {
        let d = SpeakerDownload::default();
        d.when_missing(Speakers::Separate);
        d.halt(Halt::Pause);
        d.halt(Halt::Cancel);
        assert_eq!(d.finished(&paused(), 0.4), Some(Speakers::Separate));
        assert!(d.is_fetching());
        assert_eq!(d.halt_flag().get(), Some(Halt::Cancel));
    }

    #[test]
    fn halting_nothing_does_nothing() {
        let d = SpeakerDownload::default();
        assert_eq!(d.halt(Halt::Cancel), None);
        assert_eq!(d.halt(Halt::Pause), None);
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
