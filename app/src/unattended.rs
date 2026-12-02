//! Errors no window can show, such as a window call the system refused or an event sent while
//! the app closes. They go to stderr, as the app's other unattended errors do.

use std::fmt::Display;

/// Writes why `what` failed, when it did.
pub fn report(what: &str, result: Result<(), impl Display>) {
    if let Err(e) = result {
        eprintln!("{what}: {e}");
    }
}
