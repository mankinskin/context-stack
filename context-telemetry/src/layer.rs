//! Route tracing notifications to sinks on their actual parent span chain.

use std::{
    any::TypeId,
    sync::{
        Arc,
        Mutex,
        atomic::{
            AtomicUsize,
            Ordering,
        },
    },
};

use tracing::{
    Event,
    Metadata,
    Span,
    Subscriber,
    callsite::rebuild_interest_cache,
    dispatcher::{
        self,
        Dispatch,
        WeakDispatch,
    },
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
    transition: Mutex<()>,
}

struct Attachment {
    interest: Interest,
    sink: Arc<dyn Sink>,
}

struct SpanSinks {
    dispatch: WeakDispatch,
    attachments: Vec<Attachment>,
}

fn refresh_callsites(dispatch: &Dispatch) {
    // With just one registered subscriber, tracing rebuilds against the
    // calling thread's default, which need not be the span's subscriber.
    dispatcher::with_default(dispatch, || {
        if sinks_available() {
            rebuild_interest_cache();
        }
    });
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
        let _transition = layer.0.transition.lock().unwrap();
        let mut extensions = span.extensions_mut();
        let attachment = Attachment { interest, sink };
        if let Some(sinks) = extensions.get_mut::<SpanSinks>() {
            sinks.attachments.push(attachment);
            return Ok(());
        }
        extensions.insert(SpanSinks {
            dispatch: dispatch.downgrade(),
            attachments: vec![attachment],
        });
        drop(extensions);
        if layer.0.attached_spans.fetch_add(1, Ordering::AcqRel) == 0 {
            refresh_callsites(dispatch);
        }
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
        } else if self.0.attached_spans.load(Ordering::Acquire) != 0 {
            CallsiteInterest::sometimes()
        } else {
            CallsiteInterest::never()
        }
    }

    fn enabled(
        &self,
        metadata: &Metadata<'_>,
        _: &Context<'_, S>,
    ) -> bool {
        // The parent is not known until on_event, and may be outside the
        // emitting thread's current span.
        metadata.is_span() || self.0.attached_spans.load(Ordering::Acquire) != 0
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
        let _transition = self.0.transition.lock().unwrap();
        if self.0.attached_spans.fetch_sub(1, Ordering::AcqRel) == 1
            && let Some(dispatch) = sinks.dispatch.upgrade()
        {
            refresh_callsites(&dispatch);
        }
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
        if self.0.attached_spans.load(Ordering::Acquire) == 0 {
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
    let mut sinks = Vec::new();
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
