//! Raises the calling thread above the rest, so voice separation keeps up with real time.

/// Best effort: a system that refuses, such as Linux without the right, leaves it as it was.
pub fn raise() {
    #[cfg(target_os = "macos")]
    // SAFETY: changes only the calling thread's own class.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: changes only the calling thread's own niceness.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, -10);
    }
    #[cfg(windows)]
    // SAFETY: the pseudo handle of the calling thread needs no closing.
    unsafe {
        use windows_sys::Win32::System::Threading::*;
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}
