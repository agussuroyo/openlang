use std::{path::PathBuf, sync::Mutex};

use openlang_core::{Error, Result, domain::SessionEvent, ports::SecretStore, registry::Registry};

use super::*;
use crate::settings::Changes;

/// Remembers what the engine told the desktop.
#[derive(Default)]
struct Recorded {
    statuses: Mutex<Vec<Status>>,
    saved: Mutex<Vec<Settings>>,
    changed: Mutex<Vec<Changes>>,
    hotkeys: Mutex<Vec<(String, String)>>,
    /// Shortcuts another app owns.
    taken: Vec<&'static str>,
}

impl Shell for Recorded {
    fn status(&self, status: &Status) {
        lock(&self.statuses).push(status.clone());
    }
    fn download(&self, _: &Option<Download>) {}
    fn session(&self, _: &SessionEvent) -> Result<()> {
        Ok(())
    }
    fn saved(&self, _: u64, _: &history::Entry) {}
    fn replace_hotkey(&self, old: &str, new: &str) -> Result<()> {
        if self.taken.contains(&new) {
            return Err(Error::Config(format!("{new} is taken")));
        }
        lock(&self.hotkeys).push((old.into(), new.into()));
        Ok(())
    }
    fn settings_saved(&self, settings: &Settings) {
        lock(&self.saved).push(settings.clone());
    }
    fn settings_changed(&self, _: &Settings, changes: Changes) {
        lock(&self.changed).push(changes);
    }
}

struct NoSecrets;

impl SecretStore for NoSecrets {
    fn get(&self, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
    fn set(&self, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
}

/// An engine with no modules, its files in a folder of its own.
fn engine(name: &str, shell: Arc<Recorded>) -> (Shared, PathBuf) {
    let dir = std::env::temp_dir().join(format!("openlang-engine-{}-{name}", std::process::id()));
    let engine = Engine::new(
        shell,
        Registry::default(),
        SettingsFile(dir.join("settings.json")),
        Box::new(NoSecrets),
        history::Store::new(dir.join("history")),
    );
    (engine, dir)
}

#[test]
fn a_start_that_cannot_open_says_why_and_stop_goes_back_to_idle() {
    let shell = Arc::new(Recorded::default());
    let (engine, dir) = engine("start", shell.clone());
    let started = engine.start();
    engine.toggle();
    engine.stop();
    let _ = std::fs::remove_dir_all(dir);

    let no_source = Error::Config("no audio source selected".into());
    assert_eq!(started, Err(no_source.clone()));
    let failed = Status::Error { error: no_source };
    assert_eq!(
        *lock(&shell.statuses),
        [
            Status::Starting,
            failed.clone(),
            // Nothing runs, so the shortcut starts again.
            Status::Starting,
            failed,
            Status::Idle
        ]
    );
    assert_eq!(engine.status(), Status::Idle);
}

#[test]
fn a_change_is_saved_announced_and_then_applied() {
    let shell = Arc::new(Recorded::default());
    let (engine, dir) = engine("change", shell.clone());
    engine.update(|s| s.subtitle.backdrop = false).unwrap();
    engine.update(|s| s.subtitle.backdrop = false).unwrap();
    let saved = SettingsFile(dir.join("settings.json")).load(&Registry::default());
    let _ = std::fs::remove_dir_all(dir);

    assert!(!saved.subtitle.backdrop);
    assert_eq!(
        lock(&shell.saved).len(),
        1,
        "an unchanged result announces nothing"
    );
    let changed = lock(&shell.changed);
    assert_eq!(changed.len(), 1);
    assert!(changed[0].backdrop && !changed[0].pipeline);
}

#[test]
fn a_shortcut_another_app_owns_is_not_saved() {
    let shell = Arc::new(Recorded {
        taken: vec!["Ctrl+Alt+KeyT"],
        ..Recorded::default()
    });
    let (engine, dir) = engine("hotkey", shell.clone());
    let taken = engine.update(|s| s.hotkey = "Ctrl+Alt+KeyT".into());
    engine
        .update(|s| s.hotkey = "Ctrl+Alt+KeyY".into())
        .unwrap();
    let _ = std::fs::remove_dir_all(dir);

    assert!(taken.is_err());
    assert_eq!(engine.settings().hotkey, "Ctrl+Alt+KeyY");
    assert_eq!(
        *lock(&shell.hotkeys),
        [(crate::hotkey::DEFAULT.into(), "Ctrl+Alt+KeyY".into())]
    );
}
