use std::cell::RefCell;

type Actions = Vec<Box<dyn FnOnce()>>;

thread_local! {
    static DEFERRED: RefCell<Option<Actions>> = const { RefCell::new(None) };
}

/// Schedule work after an `emit!(deferred: ...)` finishes dispatching.
/// Returns false when the emitting callsite does not support deferral.
pub fn defer(action: impl FnOnce() + 'static) -> bool {
    DEFERRED.with_borrow_mut(|queue| {
        let Some(queue) = queue else { return false };
        queue.push(Box::new(action));
        true
    })
}

pub fn with_deferred(emit: impl FnOnce()) {
    struct Restore(Option<Actions>);

    impl Drop for Restore {
        fn drop(&mut self) {
            DEFERRED.replace(self.0.take());
        }
    }

    let restore = Restore(DEFERRED.replace(Some(Vec::new())));
    emit();
    let actions = DEFERRED.replace(None).unwrap_or_default();
    drop(restore);
    for action in actions {
        action();
    }
}
