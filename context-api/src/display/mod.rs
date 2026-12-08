//! Text for people: durations, waits, holders. One place for every
//! client's display text.

pub mod holder;
pub mod time;
pub mod wait;

pub use self::{
    holder::holder_text,
    time::duration_text,
    wait::wait_text,
};
