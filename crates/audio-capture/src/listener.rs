//! A Core Audio property listener that lasts as long as its guard.

use cidre::{core_audio as ca, os};
use openlang_core::realtime::Invalidator;

/// Calls `callback` with its data whenever the property changes, until dropped.
pub struct Listener<T> {
    object: ca::Obj,
    address: ca::PropAddr,
    callback: ca::PropListenerFn<T>,
    data: *mut T,
}

// SAFETY: Core Audio objects are plain handles and the data is owned by this guard.
unsafe impl<T: Send + Sync> Send for Listener<T> {}

impl<T> Listener<T> {
    pub fn add(
        object: ca::Obj,
        address: ca::PropAddr,
        callback: ca::PropListenerFn<T>,
        data: T,
    ) -> os::Result<Self> {
        let data = Box::into_raw(Box::new(data));
        if let Err(e) = object.add_prop_listener(&address, callback, data) {
            // SAFETY: created above and never handed to Core Audio.
            drop(unsafe { Box::from_raw(data) });
            return Err(e);
        }
        Ok(Self {
            object,
            address,
            callback,
            data,
        })
    }
}

impl<T> Drop for Listener<T> {
    /// Data of a listener Core Audio would not remove is leaked, since it may still be called.
    fn drop(&mut self) {
        let removed = self
            .object
            .remove_prop_listener(&self.address, self.callback, self.data);
        if removed.is_ok() {
            // SAFETY: created by Box::into_raw and no longer reachable by Core Audio.
            drop(unsafe { Box::from_raw(self.data) });
        }
    }
}

/// Reopens the capture whenever the property changes.
pub fn invalidate_on_change(
    object: ca::Obj,
    address: ca::PropAddr,
    invalidator: Invalidator,
) -> os::Result<Listener<Invalidator>> {
    Listener::add(object, address, on_changed, invalidator)
}

extern "C-unwind" fn on_changed(
    _object: ca::Obj,
    _count: u32,
    _addresses: *const ca::PropAddr,
    invalidator: *mut Invalidator,
) -> os::Status {
    // SAFETY: the listener is removed before the invalidator is freed.
    if let Some(invalidator) = unsafe { invalidator.as_ref() } {
        invalidator.invalidate();
    }
    Default::default()
}
