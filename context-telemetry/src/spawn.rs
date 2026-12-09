//! Propagate the dispatcher and a span to a named worker thread.

use std::{
    io,
    thread::{
        Builder,
        JoinHandle,
    },
};

use tracing::{
    Span,
    dispatcher,
};

/// Run the worker inside `span` on its dispatcher. A disabled span
/// has no dispatcher, so in that case the worker inherits the caller's.
pub fn spawn_in<T: Send + 'static>(
    span: Span,
    name: &str,
    stack: usize,
    f: impl FnOnce() -> T + Send + 'static,
) -> io::Result<JoinHandle<T>> {
    let dispatch = span
        .with_subscriber(|(_, dispatch)| dispatch.clone())
        .unwrap_or_else(|| dispatcher::get_default(Clone::clone));
    Builder::new()
        .name(name.to_owned())
        .stack_size(stack)
        .spawn(move || dispatcher::with_default(&dispatch, || span.in_scope(f)))
}
