//! Graph file formats of the context stack: the `.ctx` codec ([`native`]),
//! the interchange export ([`export`]) and the import of both
//! ([`import`]).
//!
//! ```text
//! context-daemon ──► context-format ──► context-render ──► context-search · context-trace
//! ```
//!
//! Pure functions over bytes, strings and graphs: opening files, locking
//! and atomic replacement stay in the store.

mod base64;
pub mod export;
pub mod import;
pub mod native;

#[cfg(test)]
mod tests;

pub use self::{
    export::export,
    import::import,
};
