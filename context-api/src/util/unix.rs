//! The unix user id.

/// The uid of this process (`0` where there are no uids).
#[cfg(unix)]
pub fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// The uid of this process (`0` where there are no uids).
#[cfg(not(unix))]
pub fn current_uid() -> u32 {
    0
}
