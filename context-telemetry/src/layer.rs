//! Route tracing notifications to sinks on their actual parent span chain.

use std::{
    any::TypeId,
    sync::{
        Arc,
        RwLock,
        atomic::{
            AtomicU8,
            AtomicU64,
            AtomicUsize,
            Ordering,
        },
    },
};

use smallvec::SmallVec;
use tracing::{
    Event,
    Level,
    Metadata,
    Span,
    Subscriber,
    dispatcher,
    span::{
        Attributes,
        Id,
    },
    subscriber::Interest as CallsiteInterest,
};
use tracing_subscriber::{
    Layer,
    Registry,
    filter::Filtered,
    layer::{
        Context,
        Filter,
    },
    registry::{
        LookupSpan,
        SpanRef,
    },
};

use crate::{
    Interest,
    Record,
    RecordKind,
    Sink,
    TelemetryError,
    fields::FieldVisitor,
};

/// Install once on a tracing registry.
pub struct SinkLayer<S = Registry>(Filtered<RoutingLayer, Admission, S>);

impl<S> SinkLayer<S> {
    pub fn new() -> Self {
        let state = Arc::new(RoutingState::default());
        Self(Filtered::new(RoutingLayer(state.clone()), Admission(state)))
    }
}

impl<S> Default for SinkLayer<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> Layer<S> for SinkLayer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a> + 'static,
{
    fn on_layer(
        &mut self,
        subscriber: &mut S,
    ) {
        self.0.on_layer(subscriber);
    }

    fn register_callsite(
        &self,
        metadata: &'static Metadata<'static>,
    ) -> CallsiteInterest {
        self.0.register_callsite(metadata)
    }

    fn enabled(
        &self,
        metadata: &Metadata<'_>,
        cx: Context<'_, S>,
    ) -> bool {
        self.0.enabled(metadata, cx)
    }

    fn event_enabled(
        &self,
        event: &Event<'_>,
        cx: Context<'_, S>,
    ) -> bool {
        self.0.event_enabled(event, cx)
    }

    fn on_new_span(
        &self,
        attrs: &Attributes<'_>,
        id: &Id,
        cx: Context<'_, S>,
    ) {
        self.0.on_new_span(attrs, id, cx);
    }

    fn on_event(
        &self,
        event: &Event<'_>,
        cx: Context<'_, S>,
    ) {
        self.0.on_event(event, cx);
    }

    fn on_enter(
        &self,
        id: &Id,
        cx: Context<'_, S>,
    ) {
        self.0.on_enter(id, cx);
    }

    fn on_exit(
        &self,
        id: &Id,
        cx: Context<'_, S>,
    ) {
        self.0.on_exit(id, cx);
    }

    fn on_close(
        &self,
        id: Id,
        cx: Context<'_, S>,
    ) {
        self.0.on_close(id, cx);
    }

    unsafe fn downcast_raw(
        &self,
        id: TypeId,
    ) -> Option<*const ()> {
        if id == TypeId::of::<Self>() {
            return Some(self as *const Self as *const ());
        }
        // Preserve Filtered's per-layer marker and the router's downcast.
        unsafe { self.0.downcast_raw(id) }
    }
}

#[derive(Default)]
struct RoutingState {
    attached_spans: AtomicUsize,
    span_sinks: AtomicUsize,
    max_event_level: AtomicU8,
    wildcard_level: AtomicU8,
    target_mask: AtomicU64,
    name_mask: AtomicU64,
    active: RwLock<ActiveInterests>,
}

#[derive(Default)]
struct ActiveInterests {
    entries: Vec<(Interest, usize)>,
}

fn level_rank(level: Level) -> u8 {
    match level {
        Level::ERROR => 1,
        Level::WARN => 2,
        Level::INFO => 3,
        Level::DEBUG => 4,
        Level::TRACE => 5,
    }
}

fn str_bit(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    1u64 << ((hash ^ (hash >> 32)) & 63)
}

impl ActiveInterests {
    fn matches(
        &self,
        metadata: &Metadata<'_>,
    ) -> bool {
        self.entries
            .iter()
            .any(|(interest, _)| interest.matches(metadata))
    }

    fn summary(&self) -> (usize, u8, u8, u64, u64) {
        let mut span_sinks = 0usize;
        let mut max_event_level = 0u8;
        let mut wildcard_level = 0u8;
        let mut target_mask = 0u64;
        let mut name_mask = 0u64;
        for &(interest, count) in &self.entries {
            if interest.spans {
                span_sinks += count;
            }
            let rank = level_rank(interest.level);
            if rank > max_event_level {
                max_event_level = rank;
            }
            if interest.targets.is_empty() && interest.names.is_empty() && rank > wildcard_level {
                wildcard_level = rank;
            }
            if interest.targets.is_empty() {
                target_mask = u64::MAX;
            } else {
                for &t in interest.targets {
                    target_mask |= str_bit(t);
                }
            }
            if interest.names.is_empty() {
                name_mask = u64::MAX;
            } else {
                for &n in interest.names {
                    name_mask |= str_bit(n);
                }
            }
        }
        (span_sinks, max_event_level, wildcard_level, target_mask, name_mask)
    }
}

impl RoutingState {
    fn sync_summary(
        &self,
        active: &ActiveInterests,
    ) {
        let (span_sinks, max_event_level, wildcard_level, target_mask, name_mask) = active.summary();
        self.span_sinks.store(span_sinks, Ordering::Release);
        self.target_mask.store(target_mask, Ordering::Release);
        self.name_mask.store(name_mask, Ordering::Release);
        self.wildcard_level.store(wildcard_level, Ordering::Release);
        self.max_event_level.store(max_event_level, Ordering::Release);
    }

    fn add_interest(
        &self,
        interest: Interest,
        new_span: bool,
    ) {
        let mut active = self.active.write().unwrap_or_else(|e| e.into_inner());
        if let Some((_, count)) = active.entries.iter_mut().find(|(i, _)| *i == interest) {
            *count += 1;
        } else {
            active.entries.push((interest, 1));
        }
        self.sync_summary(&active);
        if new_span {
            self.attached_spans.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn remove_interests(
        &self,
        attachments: &[Attachment],
    ) {
        let mut active = self.active.write().unwrap_or_else(|e| e.into_inner());
        for attachment in attachments {
            if let Some(pos) = active
                .entries
                .iter()
                .position(|(i, _)| *i == attachment.interest)
            {
                if active.entries[pos].1 > 1 {
                    active.entries[pos].1 -= 1;
                } else {
                    active.entries.swap_remove(pos);
                }
            }
        }
        self.sync_summary(&active);
        self.attached_spans.fetch_sub(1, Ordering::AcqRel);
    }

    fn event_admitted(
        &self,
        metadata: &Metadata<'_>,
    ) -> bool {
        if self.attached_spans.load(Ordering::Acquire) == 0 {
            return false;
        }
        let rank = level_rank(*metadata.level());
        if rank > self.max_event_level.load(Ordering::Acquire) {
            return false;
        }
        if rank <= self.wildcard_level.load(Ordering::Acquire) {
            return true;
        }
        if (self.target_mask.load(Ordering::Acquire) & str_bit(metadata.target())) == 0 {
            return false;
        }
        if (self.name_mask.load(Ordering::Acquire) & str_bit(metadata.name())) == 0 {
            return false;
        }
        self.active
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .matches(metadata)
    }
}

struct Attachment {
    interest: Interest,
    sink: Arc<dyn Sink>,
}

struct SpanSinks {
    attachments: Vec<Attachment>,
}

/// Whether the current tracing dispatcher has a `SinkLayer`.
pub fn sinks_available() -> bool {
    dispatcher::get_default(|dispatch| dispatch.is::<RoutingLayer>())
}

/// Attach a sink until the span closes, using the span's own dispatcher.
pub fn attach(
    span: &Span,
    interest: Interest,
    sink: Arc<dyn Sink>,
) -> Result<(), TelemetryError> {
    span.with_subscriber(|(id, dispatch)| {
        let layer = dispatch.downcast_ref::<RoutingLayer>().ok_or(TelemetryError::MissingSinkLayer)?;
        let registry = dispatch.downcast_ref::<Registry>().ok_or(TelemetryError::MissingSinkLayer)?;
        let span = registry.span(id).ok_or(TelemetryError::DisabledSpan)?;
        let mut extensions = span.extensions_mut();
        let attachment = Attachment { interest, sink };
        let new_span = if let Some(sinks) = extensions.get_mut::<SpanSinks>() {
            sinks.attachments.push(attachment);
            false
        } else {
            extensions.insert(SpanSinks {
                attachments: vec![attachment],
            });
            true
        };
        drop(extensions);
        layer.0.add_interest(interest, new_span);
        Ok(())
    })
    .unwrap_or_else(|| {
        Err(if sinks_available() {
            TelemetryError::DisabledSpan
        } else {
            TelemetryError::MissingSinkLayer
        })
    })
}

struct Admission(Arc<RoutingState>);

impl<S> Filter<S> for Admission
where
    S: Subscriber,
{
    fn callsite_enabled(
        &self,
        metadata: &'static Metadata<'static>,
    ) -> CallsiteInterest {
        if metadata.is_span() {
            CallsiteInterest::always()
        } else {
            // Concurrent registrations and rebuilds can cache stale interest.
            // Check the active interest summary in `enabled` instead.
            CallsiteInterest::sometimes()
        }
    }

    fn enabled(
        &self,
        metadata: &Metadata<'_>,
        _: &Context<'_, S>,
    ) -> bool {
        // The parent is not known until on_event, and may be outside the
        // emitting thread's current span.
        metadata.is_span() || self.0.event_admitted(metadata)
    }
}

struct RoutingLayer(Arc<RoutingState>);

impl<S> Layer<S> for RoutingLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(
        &self,
        attrs: &Attributes<'_>,
        id: &Id,
        cx: Context<'_, S>,
    ) {
        self.span_record(RecordKind::SpanNew, id, &cx, |visitor| attrs.record(visitor));
    }

    fn on_event(
        &self,
        event: &Event<'_>,
        cx: Context<'_, S>,
    ) {
        let Some(span) = cx.event_span(event) else { return };
        let meta = event.metadata();
        dispatch_to_scope(&span, meta, || {
            let mut record = Record::new(RecordKind::Event, meta, Some(span.id().into_u64()));
            let mut visitor = FieldVisitor::default();
            event.record(&mut visitor);
            record.fields = visitor.0;
            record
        });
    }

    fn on_enter(
        &self,
        id: &Id,
        cx: Context<'_, S>,
    ) {
        self.span_record(RecordKind::Enter, id, &cx, |_| {});
    }

    fn on_exit(
        &self,
        id: &Id,
        cx: Context<'_, S>,
    ) {
        self.span_record(RecordKind::Exit, id, &cx, |_| {});
    }

    fn on_close(
        &self,
        id: Id,
        cx: Context<'_, S>,
    ) {
        self.span_record(RecordKind::SpanClose, &id, &cx, |_| {});
        let Some(span) = cx.span(&id) else { return };
        let Some(sinks) = span.extensions_mut().remove::<SpanSinks>() else { return };
        self.0.remove_interests(&sinks.attachments);
    }
}

impl RoutingLayer {
    fn span_record<S>(
        &self,
        kind: RecordKind,
        id: &Id,
        cx: &Context<'_, S>,
        visit: impl FnOnce(&mut FieldVisitor),
    ) where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        if self.0.span_sinks.load(Ordering::Acquire) == 0 {
            return;
        }
        let Some(span) = cx.span(id) else { return };
        let meta = span.metadata();
        dispatch_to_scope(&span, meta, || {
            let mut record = Record::new(kind, meta, Some(id.into_u64()));
            record.parent = span.parent().map(|parent| parent.id().into_u64());
            let mut visitor = FieldVisitor::default();
            visit(&mut visitor);
            record.fields = visitor.0;
            record
        });
    }
}

fn dispatch_to_scope<'a, S>(
    span: &SpanRef<'a, S>,
    metadata: &Metadata<'_>,
    build: impl FnOnce() -> Record,
) where
    S: LookupSpan<'a>,
{
    let mut sinks = SmallVec::<[Arc<dyn Sink>; 4]>::new();
    for ancestor in span.scope() {
        if let Some(attached) = ancestor.extensions().get::<SpanSinks>() {
            sinks.extend(
                attached.attachments.iter()
                    .filter(|attachment| attachment.interest.matches(metadata))
                    .map(|attachment| attachment.sink.clone()),
            );
        }
    }
    if !sinks.is_empty() {
        let record = build();
        for sink in sinks {
            sink.record(&record);
        }
    }
}
