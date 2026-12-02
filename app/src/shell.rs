//! The engine's desktop: the windows, the shortcut and the blur behind subtitles.

use openlang_core::{
    Error, Result,
    domain::{EventBody, SessionEvent},
};
use tauri::AppHandle;

use crate::{
    engine::{Download, Shell, Status},
    events,
    history::{Entry, Saved},
    hotkey,
    settings::{Changes, Settings},
    unattended,
    windows::{self, Floating, HISTORY},
};

pub struct Desktop(pub AppHandle);

impl Shell for Desktop {
    fn status(&self, status: &Status) {
        unattended::report("status", events::STATUS.emit(&self.0, status));
    }

    fn download(&self, download: &Option<Download>) {
        let sent = events::DOWNLOAD.emit_to(&self.0, Floating::Island.label(), download);
        unattended::report("download", sent);
    }

    /// Words go to the caption, the rest to the island.
    fn session(&self, event: &SessionEvent) -> Result<()> {
        let target = match event.body {
            EventBody::Transcript(_) | EventBody::Translation(_) => Floating::Caption,
            _ => Floating::Island,
        };
        events::SESSION
            .emit_to(&self.0, target.label(), event)
            .map_err(|e| Error::Provider(format!("window: {e}")))
    }

    /// The history window, when open, shows each line as it is saved.
    fn saved(&self, file: u64, line: &Entry) {
        let saved = Saved {
            session: file.to_string(),
            line: line.clone(),
        };
        let sent = events::HISTORY_LINE.emit_to(&self.0, HISTORY.label, &saved);
        unattended::report("history line", sent);
    }

    fn replace_hotkey(&self, old: &str, new: &str) -> Result<()> {
        hotkey::replace(&self.0, Some(old), new)
    }

    fn settings_saved(&self, settings: &Settings) {
        unattended::report("settings", events::SETTINGS.emit(&self.0, settings));
    }

    fn settings_changed(&self, settings: &Settings, changes: Changes) {
        windows::arrange(&self.0, settings);
        // Each call adds or removes a native view, so only when the switch moved.
        if changes.backdrop {
            windows::backdrop(&self.0, settings.subtitle.backdrop);
        }
    }
}
