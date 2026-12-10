use std::{
    collections::HashMap,
    sync::{
        Arc,
        Mutex,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
};

use context_api::{
    ApiError,
    ObserveToken,
    util::sync::lock,
};

use super::{
    Delivery,
    Observer,
};
use crate::host::Host;

/// Live observers the host holds at once.
const MAX_OBSERVERS: usize = 1024;

pub(super) struct Slot {
    pub(super) sink: Observer,
    ended: AtomicBool,
}

/// The subscribers of single requests' `progress`, by the token that names
/// the request. An entry ends with its [`RequestObserver`] or with the
/// request, whichever comes first.
#[derive(Default)]
pub(super) struct Observers(Mutex<HashMap<ObserveToken, Arc<Slot>>>);

impl Observers {
    pub(super) fn get(
        &self,
        token: &ObserveToken,
    ) -> Option<Arc<Slot>> {
        lock(&self.0).get(token).filter(|slot| !slot.ended.load(Ordering::Acquire)).cloned()
    }

    /// The request ended.
    pub(super) fn end(
        &self,
        token: &ObserveToken,
    ) {
        if let Some(slot) = lock(&self.0).remove(token) {
            slot.ended.store(true, Ordering::Release);
        }
    }

    fn remove_slot(
        &self,
        token: &ObserveToken,
        slot: &Arc<Slot>,
    ) {
        slot.ended.store(true, Ordering::Release);
        let mut observers = lock(&self.0);
        if observers.get(token).is_some_and(|current| Arc::ptr_eq(current, slot)) {
            observers.remove(token);
        }
    }
}

/// Held by the subscriber of one request's `progress` (see
/// [`Host::observe_request`]); dropping it ends the subscription.
pub struct RequestObserver {
    delivery: Arc<Delivery>,
    token: ObserveToken,
    slot: Arc<Slot>,
}

impl RequestObserver {
    /// Whether the subscription still exists: it ends with its request.
    pub fn is_live(&self) -> bool {
        !self.slot.ended.load(Ordering::Acquire)
    }
}

impl Drop for RequestObserver {
    fn drop(&mut self) {
        self.delivery.observers.remove_slot(&self.token, &self.slot);
    }
}

impl Host {
    /// Subscribe `sink` to the `progress` events of the request that carries
    /// `token` ([`ExecOptions::observe`](crate::ExecOptions::observe)):
    /// before it starts, or while it runs (it then gets the next event, at
    /// most a second later). Those events go to this sink only, not to the
    /// tenant's channels. No thread is started: the sink runs on the
    /// request's or the timer's thread, under that request's delivery lock
    /// (events of a request stay in order), and, like
    /// [`ExecOptions::on_event`](crate::ExecOptions::on_event), must not
    /// block or call back into the host; a queue with `try_send` fits. The
    /// host holds at most 1024 observers; the caller limits its own, and has
    /// checked that its subscriber may query.
    pub fn observe_request(
        &self,
        token: ObserveToken,
        sink: Observer,
    ) -> Result<RequestObserver, ApiError> {
        let delivery = self.inner.delivery.clone();
        let slot = Arc::new(Slot { sink, ended: AtomicBool::new(false) });
        let mut observers = lock(&delivery.observers.0);
        if observers.len() >= MAX_OBSERVERS {
            return Err(ApiError::InvalidInput(format!(
                "the daemon already has {MAX_OBSERVERS} request observers; try again later"
            )));
        }
        match observers.entry(token.clone()) {
            std::collections::hash_map::Entry::Occupied(_) =>
                return Err(ApiError::InvalidInput("that observe token is already in use".into())),
            std::collections::hash_map::Entry::Vacant(vacant) => {
                vacant.insert(slot.clone());
            },
        }
        drop(observers);
        Ok(RequestObserver { delivery, token, slot })
    }
}
