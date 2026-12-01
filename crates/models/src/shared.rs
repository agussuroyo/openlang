//! Loaded models shared by every session while any holds one, and let go after.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};

use openlang_core::Result;

enum Slot<V> {
    Loading,
    Held(Weak<V>),
}

/// Loaded models by key. A load runs outside the lock, so other keys never wait for it, and
/// one key is never loaded twice at once: a second caller waits for the first.
pub struct Shared<K, V> {
    slots: Mutex<Vec<(K, Slot<V>)>>,
    loaded: Condvar,
}

impl<K, V> Default for Shared<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> Shared<K, V> {
    pub const fn new() -> Self {
        Self {
            slots: Mutex::new(Vec::new()),
            loaded: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<(K, Slot<V>)>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<K: PartialEq + Clone, V> Shared<K, V> {
    /// The model of `key` someone still holds, or a new one from `load`.
    pub fn get(&self, key: &K, load: impl FnOnce() -> Result<Arc<V>>) -> Result<Arc<V>> {
        let mut slots = self.lock();
        loop {
            slots.retain(
                |(_, slot)| !matches!(slot, Slot::Held(model) if model.strong_count() == 0),
            );
            match slots.iter().find(|(k, _)| k == key).map(|(_, slot)| slot) {
                Some(Slot::Loading) => {
                    slots = self
                        .loaded
                        .wait(slots)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                Some(Slot::Held(model)) => match model.upgrade() {
                    Some(model) => return Ok(model),
                    None => slots.retain(|(k, _)| k != key),
                },
                None => break,
            }
        }
        slots.push((key.clone(), Slot::Loading));
        drop(slots);
        let mut loading = Loading {
            shared: self,
            key,
            model: Weak::new(),
        };
        let model = load()?;
        loading.model = Arc::downgrade(&model);
        Ok(model)
    }
}

/// Ends its key's load even when it failed or panicked, so callers waiting for it go on.
struct Loading<'a, K: PartialEq, V> {
    shared: &'a Shared<K, V>,
    key: &'a K,
    model: Weak<V>,
}

impl<K: PartialEq, V> Drop for Loading<'_, K, V> {
    fn drop(&mut self) {
        let mut slots = self.shared.lock();
        if let Some((_, slot)) = slots.iter_mut().find(|(k, _)| k == self.key) {
            *slot = Slot::Held(std::mem::take(&mut self.model));
        }
        drop(slots);
        self.shared.loaded.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering::SeqCst},
            mpsc,
        },
        thread,
        time::Duration,
    };

    use openlang_core::Error;

    use super::*;

    #[test]
    fn a_model_is_shared_while_held_and_let_go_after() {
        let shared = Shared::new();
        let loads = AtomicUsize::new(0);
        let load = || Ok(Arc::new(loads.fetch_add(1, SeqCst)));
        let first = shared.get(&"a", load).unwrap();
        let second = shared.get(&"a", load).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        drop((first, second));
        assert_eq!(*shared.get(&"a", load).unwrap(), 1);
        assert_eq!(loads.load(SeqCst), 2);
    }

    #[test]
    fn one_key_loads_once_while_another_loads_meanwhile() {
        let shared = Shared::new();
        let loads = AtomicUsize::new(0);
        let (started, loading) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        // Held until "other" loaded: a lock kept during a load would make this wait fail.
        let slow = || {
            loads.fetch_add(1, SeqCst);
            started.send(()).unwrap();
            let waited = gate.lock().unwrap().recv_timeout(Duration::from_secs(5));
            waited.expect("another key could not load meanwhile");
            Ok(Arc::new("slow"))
        };
        let models = thread::scope(|s| {
            let first = s.spawn(|| shared.get(&"slow", slow));
            let second = s.spawn(|| shared.get(&"slow", slow));
            loading.recv().unwrap();
            let other = shared.get(&"other", || Ok(Arc::new("other"))).unwrap();
            assert_eq!(*other, "other");
            release.send(()).unwrap();
            [first.join().unwrap(), second.join().unwrap()]
        });
        let [first, second] = models.map(Result::unwrap);
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(loads.load(SeqCst), 1);
    }

    #[test]
    fn a_failed_load_lets_the_next_caller_try_again() {
        let shared: Shared<&str, u8> = Shared::new();
        let failed = shared.get(&"a", || Err(Error::Provider("no".into())));
        assert!(failed.is_err());
        assert_eq!(*shared.get(&"a", || Ok(Arc::new(1))).unwrap(), 1);
    }
}
