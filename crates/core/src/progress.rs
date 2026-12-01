//! How far a download is, and whether someone asked it to stop.

use std::sync::atomic::{AtomicU8, Ordering::SeqCst};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    /// Stop and keep what was downloaded, to go on later.
    Pause,
    /// Stop and throw away what was downloaded.
    Cancel,
}

const GO: u8 = 0;
const PAUSE: u8 = 1;
const CANCEL: u8 = 2;

/// Set by whoever controls a download, read by the download itself.
#[derive(Debug, Default)]
pub struct HaltFlag(AtomicU8);

impl HaltFlag {
    /// A Cancel stays until `clear`: a Pause asked after it never keeps what it throws away.
    pub fn ask(&self, halt: Halt) {
        let value = match halt {
            Halt::Pause => PAUSE,
            Halt::Cancel => CANCEL,
        };
        self.0.fetch_max(value, SeqCst);
    }

    pub fn clear(&self) {
        self.0.store(GO, SeqCst);
    }

    pub fn get(&self) -> Option<Halt> {
        match self.0.load(SeqCst) {
            PAUSE => Some(Halt::Pause),
            CANCEL => Some(Halt::Cancel),
            _ => None,
        }
    }
}

pub struct Progress<'a> {
    report: &'a dyn Fn(f32),
    halt: Option<&'a HaltFlag>,
}

impl<'a> Progress<'a> {
    pub fn new(report: &'a dyn Fn(f32), halt: &'a HaltFlag) -> Self {
        Self {
            report,
            halt: Some(halt),
        }
    }

    /// Reports nothing and is never halted.
    pub fn silent() -> Progress<'static> {
        Progress {
            report: &|_| {},
            halt: None,
        }
    }

    /// From 0 to 1.
    pub fn report(&self, done: f32) {
        (self.report)(done);
    }

    pub fn halt(&self) -> Option<Halt> {
        self.halt.and_then(HaltFlag::get)
    }

    /// Runs `work` with a progress that fills `share` of this one from `start`, halted alike.
    pub fn part<T>(&self, start: f32, share: f32, work: impl FnOnce(&Progress) -> T) -> T {
        let report = |done: f32| self.report(start + done * share);
        work(&Progress {
            report: &report,
            halt: self.halt,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flag_says_what_was_asked_until_cleared() {
        let flag = HaltFlag::default();
        let progress = Progress::new(&|_| {}, &flag);
        assert_eq!(progress.halt(), None);
        flag.ask(Halt::Pause);
        assert_eq!(progress.halt(), Some(Halt::Pause));
        flag.ask(Halt::Cancel);
        assert_eq!(progress.halt(), Some(Halt::Cancel));
        flag.ask(Halt::Pause);
        assert_eq!(progress.halt(), Some(Halt::Cancel));
        flag.clear();
        assert_eq!(progress.halt(), None);
        assert_eq!(Progress::silent().halt(), None);
        progress.part(0.5, 0.5, |part| assert_eq!(part.halt(), None));
    }

    #[test]
    fn a_part_fills_its_share() {
        let last = std::cell::Cell::new(0.0);
        let report = |done| last.set(done);
        let flag = HaltFlag::default();
        flag.ask(Halt::Pause);
        let progress = Progress::new(&report, &flag);
        progress.part(0.25, 0.5, |part| {
            part.report(0.5);
            assert_eq!(part.halt(), Some(Halt::Pause));
        });
        assert_eq!(last.get(), 0.5);
    }
}
