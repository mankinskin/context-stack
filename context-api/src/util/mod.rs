//! Small helpers shared by the library and the tools: atomic file
//! replacement, poison-tolerant locking, the reader's split, time
//! formatting and the unix user id.

pub mod file;
pub mod split;
pub mod sync;
pub mod time;
pub mod unix;
