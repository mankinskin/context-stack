//! Small helpers shared by the library and the tools: atomic file
//! replacement, poison-tolerant locking, time formatting and the unix user
//! id (the reader's split moved to `crate::input::split`).

pub mod file;
pub mod split;
pub mod sync;
pub mod time;
pub mod unix;
