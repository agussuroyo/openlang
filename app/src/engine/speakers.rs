//! The speaker model download: one at a time, in the background, paused or cancelled from the island.
//! A session that needs the models opens without them and reopens once they are here.

use std::{
    cell::Cell,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};

use openlang_core::{
    Error, Result,
    domain::Speakers,
    ports::{Halt, HaltFlag, Job, Progress},
};

use super::{Download, Engine};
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

    /// Notes whether the running session waits for the models; only then does their arrival
    /// reopen it.
    pub fn wait(&self, waiting: bool) {
        self.waiting.store(waiting, SeqCst);
    }

    pub fn is_waiting(&self) -> bool {
        self.waiting.load(SeqCst)
    }
}

impl Engine {
    /// The level the session about to open runs with: `Off` while the models of `level` download,
    /// which then reopens it. Never waited for: captions start unlabelled.
    pub(super) fn speakers_ready(&self, tells_apart: bool, level: Speakers) -> Speakers {
        if !tells_apart {
            self.forget_failed_download();
        }
        // Set before the check, so a download ending meanwhile still reopens this session.
        self.speakers.wait(tells_apart);
        let missing = tells_apart && self.fetch_missing_speakers(level);
        self.speakers.wait(missing);
        if missing { Speakers::Off } else { level }
    }

    /// Starts, or shows the paused, download of the speaker models of `level` while one is missing.
    /// True until they are all here.
    fn fetch_missing_speakers(&self, level: Speakers) -> bool {
        let missing = self
            .registry
            .speaker_models(level)
            .into_iter()
            .any(|model| model.readiness(&Job::default()).needs_download());
        if !missing {
            self.forget_failed_download();
            return false;
        }
        match self.speakers.when_missing(level) {
            Missing::Fetch => self.spawn_speaker_download(level),
            Missing::Fetching => {}
            Missing::Paused(progress) => {
                self.show_download(Some(Download::speakers(progress, None, true)));
            }
        }
        true
    }

    /// A failed speaker download shown earlier no longer matters.
    fn forget_failed_download(&self) {
        if !self.speakers.is_fetching() {
            self.show_download(None);
        }
    }

    /// Runs the download `SpeakerDownload` just allowed on its own thread.
    fn spawn_speaker_download(&self, level: Speakers) {
        let Some(engine) = self.this.upgrade() else {
            return;
        };
        std::thread::spawn(move || engine.download_speakers(level));
    }

    pub(super) fn halt_speakers_download(&self, halt: Halt) {
        if let Some(level) = self.speakers.halt(halt) {
            self.spawn_speaker_download(level);
        }
    }

    pub(super) fn resume_speakers_download(&self) {
        self.speakers.resume();
        self.fetch_missing_speakers(self.settings().speakers);
    }

    fn show_download(&self, download: Option<Download>) {
        self.shell.download(&download);
    }

    /// Reopens the running session with its speakers, when it went without them and the
    /// settings still want the models that are now here. The history goes on in the same file.
    /// A level changed during the download fetches its own models first.
    fn join_speakers(&self) -> Result<()> {
        let level = self.settings().speakers;
        if level == Speakers::Off || !self.speakers.is_waiting() {
            return Ok(());
        }
        if self.fetch_missing_speakers(level) {
            return Ok(());
        }
        self.reopen()
    }

    /// Downloads the speaker models, then reopens a running session so its speaker stage joins.
    fn download_speakers(&self, level: Speakers) {
        let models = self.registry.speaker_models(level);
        let shown = Cell::new(0.0);
        let shown_percent = Cell::new(None);
        // One percent for all models, sent only when it moves.
        let show = |progress: f32| {
            shown.set(progress);
            let percent = (progress * 100.0) as u32;
            if shown_percent.replace(Some(percent)) == Some(percent) {
                return;
            }
            self.show_download(Some(Download::speakers(progress, None, false)));
        };
        let progress = Progress::new(&show, self.speakers.halt_flag());
        let share = 1.0 / models.len().max(1) as f32;
        let fetched = models.iter().enumerate().try_for_each(|(done, model)| {
            progress.part(done as f32 * share, share, |part| {
                model.ensure(&Job::default(), part)
            })
        });
        if let Some(level) = self.speakers.finished(&fetched, shown.get()) {
            self.spawn_speaker_download(level);
            return;
        }
        match fetched {
            Ok(()) => {
                self.show_download(None);
                // A failed start is already visible as a status.
                let _ = self.join_speakers();
            }
            Err(Error::Paused(_)) => {
                self.show_download(Some(Download::speakers(shown.get(), None, true)));
            }
            Err(Error::Cancelled(_)) => self.show_download(None),
            Err(error) => self.show_download(Some(Download::speakers(0.0, Some(error), false))),
        }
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

    /// What the download under way is told, through the progress it reports to.
    fn told(d: &SpeakerDownload) -> Option<Halt> {
        Progress::new(&|_| {}, d.halt_flag()).halt()
    }

    #[test]
    fn only_one_download_runs() {
        let d = SpeakerDownload::default();
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Fetch);
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Fetching);
        d.finished(&Ok(()), 1.0);
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Fetch);
    }

    #[test]
    fn a_pause_keeps_how_far_it_got_until_resumed() {
        let d = SpeakerDownload::default();
        d.when_missing(Speakers::Labels);
        assert_eq!(d.halt(Halt::Pause), None);
        assert_eq!(told(&d), Some(Halt::Pause));
        d.finished(&paused(), 0.4);
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Paused(0.4));
        assert_eq!(d.halt(Halt::Pause), None);
        d.resume();
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Fetch);
        assert_eq!(told(&d), None);
    }

    #[test]
    fn a_cancel_of_a_paused_download_throws_away_the_level_that_paused() {
        let d = SpeakerDownload::default();
        d.when_missing(Speakers::Separate);
        d.finished(&paused(), 0.4);
        assert_eq!(d.halt(Halt::Cancel), Some(Speakers::Separate));
        assert_eq!(told(&d), Some(Halt::Cancel));
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Fetching);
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
        assert_eq!(told(&d), Some(Halt::Cancel));
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Fetching);
    }

    #[test]
    fn halting_nothing_does_nothing() {
        let d = SpeakerDownload::default();
        assert_eq!(d.halt(Halt::Cancel), None);
        assert_eq!(d.halt(Halt::Pause), None);
        assert_eq!(told(&d), None);
        d.resume();
        assert_eq!(d.when_missing(Speakers::Labels), Missing::Fetch);
    }
}
