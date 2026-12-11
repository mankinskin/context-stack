use std::{
    sync::{
        Arc,
        atomic::{
            AtomicBool,
            AtomicU64,
            Ordering,
        },
        mpsc::{
            SyncSender,
            TrySendError,
            sync_channel,
        },
    },
    thread,
};

use context_api::event::Event;

use super::{
    Observer,
    send,
};

const CAPACITY: usize = 64;

/// One slow subscriber cannot hold up an emitter or another subscriber.
#[derive(Clone)]
pub(in crate::host) struct EventChannel {
    events: SyncSender<Event>,
    skipped: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
}

impl EventChannel {
    pub(in crate::host) fn new(sink: Observer) -> std::io::Result<Self> {
        Self::with_capacity(sink, CAPACITY)
    }

    pub(in crate::host) fn with_capacity(
        sink: Observer,
        capacity: usize,
    ) -> std::io::Result<Self> {
        let (events, queued) = sync_channel(capacity);
        let skipped = Arc::new(AtomicU64::new(0));
        let dropped = skipped.clone();
        let closed = Arc::new(AtomicBool::new(false));
        let receiver_closed = closed.clone();
        thread::Builder::new().name("host-events".into()).spawn(move || {
            while let Ok(event) = queued.recv() {
                if receiver_closed.load(Ordering::Acquire) {
                    return;
                }
                let skipped = dropped.swap(0, Ordering::Relaxed);
                if skipped > 0 {
                    send(&sink, &Event::Lagged { skipped });
                }
                send(&sink, &event);
            }
        })?;
        Ok(Self { events, skipped, closed })
    }

    pub(in crate::host) fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    pub(in crate::host) fn push(
        &self,
        event: &Event,
    ) {
        if !self.closed.load(Ordering::Acquire)
            && matches!(self.events.try_send(event.clone()), Err(TrySendError::Full(_)))
        {
            self.skipped.fetch_add(1, Ordering::Relaxed);
        }
    }
}
