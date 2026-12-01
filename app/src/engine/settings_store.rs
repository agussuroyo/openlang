//! The settings in memory and on disk.

use std::sync::{Mutex, MutexGuard, PoisonError};

use openlang_core::{Result, registry::Registry};

use crate::settings::{Settings, SettingsFile};

pub struct SettingsStore {
    file: SettingsFile,
    current: Mutex<Settings>,
    writing: Mutex<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SettingsStore {
    pub fn load(file: SettingsFile, registry: &Registry) -> Self {
        let current = Mutex::new(file.load(registry));
        Self {
            file,
            current,
            writing: Mutex::new(()),
        }
    }

    pub fn get(&self) -> Settings {
        lock(&self.current).clone()
    }

    pub fn read<T>(&self, f: impl FnOnce(&Settings) -> T) -> T {
        f(&lock(&self.current))
    }

    /// The only way to save. Held while a change is read, saved and announced, so a change built on
    /// what it read can never undo another made meanwhile, and windows hear changes in order.
    pub fn write(&self) -> Writing<'_> {
        Writing {
            store: self,
            _held: lock(&self.writing),
        }
    }
}

pub struct Writing<'a> {
    store: &'a SettingsStore,
    _held: MutexGuard<'a, ()>,
}

impl Writing<'_> {
    pub fn current(&self) -> Settings {
        self.store.get()
    }

    pub fn save(&self, new: &Settings) -> Result<()> {
        self.store.file.save(new)?;
        *lock(&self.store.current) = new.clone();
        Ok(())
    }
}
