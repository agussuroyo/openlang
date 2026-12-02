//! What the engine asks of the desktop around it: windows to tell, a shortcut to hold. The app's
//! is `crate::shell::Desktop`; tests use their own.

use openlang_core::{Result, domain::SessionEvent};

use super::{Download, Status};
use crate::{
    history::Entry,
    settings::{Changes, Settings},
};

pub trait Shell: Send + Sync {
    fn status(&self, status: &Status);
    /// How far a background download is; `None` once it is over.
    fn download(&self, download: &Option<Download>);
    /// An event of the running session.
    fn session(&self, event: &SessionEvent) -> Result<()>;
    /// A finished line went into the history file `file`.
    fn saved(&self, file: u64, line: &Entry);
    /// Listens to `new` instead of `old`; when `new` cannot be had, `old` keeps working.
    fn replace_hotkey(&self, old: &str, new: &str) -> Result<()>;
    /// Settings were just saved. Called under the settings lock, so windows hear changes in order.
    fn settings_saved(&self, settings: &Settings);
    /// After a change, outside the settings lock, with the newest settings.
    fn settings_changed(&self, settings: &Settings, changes: Changes);
}
