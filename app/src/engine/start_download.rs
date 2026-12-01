//! The download a Start waits for: Stop, Pause and Cancel reach the Start under way, and a paused
//! download is kept exactly as it paused, so Cancel throws away that part and no other.

use std::sync::{Arc, Mutex, MutexGuard};

use openlang_core::ports::{Halt, HaltFlag, Job, Provider};

use crate::lock::lock;

/// The download that paused, with the job it was asked for.
pub struct Paused {
    pub provider: Arc<dyn Provider>,
    pub job: Job,
    pub name: String,
    pub progress: f32,
}

/// How a Start's download ended.
#[derive(Debug, PartialEq)]
pub enum Ended {
    /// Nothing halted it.
    Went,
    /// A Stop came during the Start. A paused part is kept for the next Start.
    Stopped,
    /// A Cancel came while the download paused; `take_paused` hands it over to throw away.
    Cancelled,
    /// Paused by a Pause: it waits to be resumed or cancelled.
    Paused { name: String, progress: f32 },
}

#[derive(Default)]
struct State {
    /// Counts the Stops people asked for.
    stops: u64,
    /// The flag of the Start under way. Each Start has its own, so a halt is never lost to the
    /// next Start clearing it.
    running: Option<Arc<HaltFlag>>,
    paused: Option<Paused>,
}

#[derive(Default)]
pub struct StartDownload(Mutex<State>);

impl StartDownload {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.0)
    }

    /// Read before the session lock is taken, so a Stop asked while a Start waits for it counts.
    pub fn stops(&self) -> u64 {
        self.state().stops
    }

    /// A Stop: the download under way pauses, so its Start lets go of the session.
    pub fn stop(&self) {
        let mut state = self.state();
        state.stops += 1;
        state.paused = None;
        if let Some(halt) = &state.running {
            halt.ask(Halt::Pause);
        }
    }

    /// The flag of a new Start, or `None` when a Stop came after `stops`. Forgets a pause: the
    /// Start prepares again from the settings.
    pub fn begin(&self, stops: u64) -> Option<Arc<HaltFlag>> {
        let mut state = self.state();
        if state.stops != stops {
            return None;
        }
        state.paused = None;
        let halt = Arc::new(HaltFlag::default());
        state.running = Some(halt.clone());
        Some(halt)
    }

    /// Notes the download that just paused.
    pub fn pause(&self, paused: Paused) {
        self.state().paused = Some(paused);
    }

    /// Ends the Start that began after `stops`.
    pub fn end(&self, stops: u64) -> Ended {
        let mut state = self.state();
        let halt = state.running.take().and_then(|halt| halt.get());
        if halt == Some(Halt::Cancel) && state.paused.is_some() {
            return Ended::Cancelled;
        }
        if state.stops != stops {
            state.paused = None;
            return Ended::Stopped;
        }
        match &state.paused {
            Some(paused) => Ended::Paused {
                name: paused.name.clone(),
                progress: paused.progress,
            },
            None => Ended::Went,
        }
    }

    /// Pause or Cancel from the island. True when a paused download waits for this Cancel: the
    /// caller then throws it away with `take_paused`.
    pub fn halt(&self, halt: Halt) -> bool {
        let state = self.state();
        if let Some(running) = &state.running {
            running.ask(halt);
            return false;
        }
        halt == Halt::Cancel && state.paused.is_some()
    }

    pub fn take_paused(&self) -> Option<Paused> {
        self.state().paused.take()
    }
}

#[cfg(test)]
mod tests {
    use openlang_core::ports::{Descriptor, Location, Options};

    use super::*;

    struct Model;

    impl Provider for Model {
        fn descriptor(&self) -> &Descriptor {
            unimplemented!()
        }
        fn location(&self, _: &Options) -> Location {
            Location::OnDevice
        }
    }

    fn paused(progress: f32) -> Paused {
        Paused {
            provider: Arc::new(Model),
            job: Job::default(),
            name: "model".into(),
            progress,
        }
    }

    #[test]
    fn a_pause_is_kept_as_it_paused() {
        let d = StartDownload::default();
        let stops = d.stops();
        let halt = d.begin(stops).unwrap();
        assert!(!d.halt(Halt::Pause));
        assert_eq!(halt.get(), Some(Halt::Pause));
        d.pause(paused(0.4));
        let ended = d.end(stops);
        assert_eq!(
            ended,
            Ended::Paused {
                name: "model".into(),
                progress: 0.4
            }
        );
    }

    #[test]
    fn a_cancel_of_a_paused_download_hands_it_over() {
        let d = StartDownload::default();
        let stops = d.stops();
        d.begin(stops).unwrap();
        d.pause(paused(0.4));
        d.end(stops);
        assert!(!d.halt(Halt::Pause));
        assert!(d.halt(Halt::Cancel));
        assert_eq!(d.take_paused().unwrap().progress, 0.4);
        assert!(!d.halt(Halt::Cancel));
    }

    #[test]
    fn a_cancel_while_pausing_throws_the_part_away() {
        let d = StartDownload::default();
        let stops = d.stops();
        d.begin(stops).unwrap();
        d.halt(Halt::Pause);
        d.halt(Halt::Cancel);
        d.pause(paused(0.4));
        assert_eq!(d.end(stops), Ended::Cancelled);
        assert!(d.take_paused().is_some());
    }

    #[test]
    fn a_stop_before_the_start_began_is_not_lost() {
        let d = StartDownload::default();
        let stops = d.stops();
        d.stop();
        assert!(d.begin(stops).is_none());
    }

    #[test]
    fn a_stop_during_the_start_pauses_it_and_wins() {
        let d = StartDownload::default();
        let stops = d.stops();
        let halt = d.begin(stops).unwrap();
        d.stop();
        assert_eq!(halt.get(), Some(Halt::Pause));
        d.pause(paused(0.4));
        assert_eq!(d.end(stops), Ended::Stopped);
        assert!(d.take_paused().is_none());
    }

    #[test]
    fn each_start_has_its_own_flag() {
        let d = StartDownload::default();
        let first = d.begin(d.stops()).unwrap();
        d.halt(Halt::Cancel);
        d.end(d.stops());
        let second = d.begin(d.stops()).unwrap();
        assert_eq!(first.get(), Some(Halt::Cancel));
        assert_eq!(second.get(), None);
        assert_eq!(d.end(d.stops()), Ended::Went);
    }

    #[test]
    fn a_new_start_forgets_a_pause() {
        let d = StartDownload::default();
        let stops = d.stops();
        d.begin(stops).unwrap();
        d.pause(paused(0.4));
        d.end(stops);
        d.begin(stops).unwrap();
        assert!(d.take_paused().is_none());
    }
}
