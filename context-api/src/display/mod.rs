//! Text for people: durations, amounts, progress, waits, holders. One place
//! for every client's display text.

pub mod amount;
pub mod holder;
pub mod progress;
pub mod time;
pub mod wait;

pub use self::{
    amount::amount_text,
    holder::holder_text,
    progress::progress_text,
    time::duration_text,
    wait::wait_text,
};
