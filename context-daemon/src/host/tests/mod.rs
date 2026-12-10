use std::{
    sync::{
        Arc,
        Condvar,
        Mutex,
        atomic::{
            AtomicBool,
            Ordering,
        },
        mpsc,
    },
    thread,
    time::{
        Duration,
        Instant,
    },
};

use super::{
    Caller,
    ExecOptions,
    Host,
    HostConfig,
    Reaped,
    Registration,
    TenantId,
    admission::{
        AdmitQuery,
        AdmitRequest,
        LeaseAction,
    },
    clock::{
        Clock,
        HostTiming,
    },
    guards::RunGuard,
    state::millis,
};
use context_api::{
    PROTOCOL_VERSION,
    command::{
        Command,
        CommandResult,
        Request,
    },
    control::{
        ControlReply,
        DaemonInfo,
        LeaseInfo,
        LeaseMode,
        TenantKind,
        WaitHolder,
        WaitReason,
    },
    error::{
        ApiError,
        ErrorKind,
        ErrorResponse,
    },
    event::{
        Event,
        EventSink,
        ReadPhase,
    },
    progress::ETA_ANCHOR_TOLERANCE,
    types::{
        Input,
        SavePolicy,
        Split,
    },
};

use crate::{
    graphs::GraphsConfig,
    store::{
        GraphStore,
        OpenMode,
    },
};

mod concurrent;
mod delivery;
mod inputs;
mod leases;
mod lifecycle;
mod list;
mod observe;
mod progress;
mod queue;
#[cfg(unix)]
mod read_create_metadata;
mod read_create_race;
mod read_progress;
mod tenants;
mod training;

/// Upper bound of every synchronization in these tests.
const TIMEOUT: Duration = Duration::from_secs(30);
const LEASE_IDLE: Duration = Duration::from_secs(600);
const EXCLUSIVE_IDLE: Duration = Duration::from_secs(300);
const GRAPH_IDLE: Duration = Duration::from_secs(60);

/// Time that moves only when a test says so.
struct ManualClock {
    base: Instant,
    offset: Mutex<Duration>,
}

impl ManualClock {
    fn advance(
        &self,
        by: Duration,
    ) {
        *self.offset.lock().unwrap() += by;
    }

    fn set(
        &self,
        offset: Duration,
    ) {
        *self.offset.lock().unwrap() = offset;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.base + *self.offset.lock().unwrap()
    }

    fn unix_ms(&self) -> u64 {
        1_800_000_000_000 + millis(*self.offset.lock().unwrap())
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    clock: Arc<ManualClock>,
    host: Host,
}

fn fixture() -> Fixture {
    fixture_with_progress(Duration::from_secs(1))
}

fn fixture_with_progress(progress: Duration) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock {
        base: Instant::now(),
        offset: Mutex::new(Duration::ZERO),
    });
    let mut config = HostConfig::new(DaemonInfo {
        version: "0.0.0".into(),
        protocol: PROTOCOL_VERSION,
        pid: std::process::id(),
        started_at: 0,
        binary_replaced: false,
    });
    config.timing = HostTiming {
        lease_idle: LEASE_IDLE,
        exclusive_idle: EXCLUSIVE_IDLE,
        graph_idle: GRAPH_IDLE,
        poll: Duration::from_millis(2),
        // The test clock stands still while a test waits for an event.
        wait_events: Duration::ZERO,
        progress,
    };
    let host = Host::with_clock(GraphsConfig::new(dir.path()), config, clock.clone());
    Fixture { dir, clock, host }
}

fn noop() -> EventSink {
    Arc::new(|_: &Event| {})
}

fn search(graph: &str) -> Command {
    Command::Search {
        graph: graph.into(),
        query: "ab".into(),
        view: Default::default(),
        limits: Default::default(),
    }
}

fn read(
    graph: &str,
    texts: &[String],
) -> Command {
    Command::Read {
        graph: graph.into(),
        inputs: texts
            .iter()
            .map(|text| Input::Text {
                text: text.clone(),
                label: None,
            })
            .collect(),
        split: Split::None,
        create: false,
        save: SavePolicy::Auto,
        steps: false,
    }
}

impl Fixture {
    fn tenant(
        &self,
        name: &str,
    ) -> (TenantId, Registration) {
        let registration = self.host.hello(name, TenantKind::Mcp, 1, PROTOCOL_VERSION).unwrap();
        (registration.tenant, registration)
    }

    fn run(
        &self,
        caller: Caller,
        command: Command,
    ) -> Result<CommandResult, ErrorResponse> {
        self.host.execute(caller, Request::new(command), &ExecOptions::default()).into_result()
    }

    fn create(
        &self,
        graph: &str,
    ) {
        self.run(Caller::Anonymous, Command::New { graph: graph.into(), overwrite: false }).unwrap();
        self.run(Caller::Anonymous, read(graph, &["abcabd".into()])).unwrap();
    }

    fn loaded(&self) -> Vec<String> {
        self.host.graphs().open_graphs()
    }

    fn leases(
        &self,
        graph: &str,
    ) -> Vec<LeaseInfo> {
        self.host
            .graph_status()
            .into_iter()
            .find(|status| status.graph == graph)
            .map(|status| status.leases)
            .unwrap_or_default()
    }

    fn lease(
        &self,
        tenant: TenantId,
        mode: LeaseMode,
    ) -> ControlReply {
        self.host.lease(tenant, "g", mode, None, &ExecOptions::default()).unwrap()
    }

    fn file_lock_free(
        &self,
        graph: &str,
    ) -> bool {
        GraphStore::new(self.dir.path()).open(graph, OpenMode::Exclusive).is_ok()
    }
}

/// The events of one request; tests wait for conditions on them.
#[derive(Clone, Default)]
struct Recorder(Arc<(Mutex<Vec<Event>>, Condvar)>);

impl Recorder {
    fn opts(&self) -> ExecOptions {
        let recorder = self.clone();
        ExecOptions {
            wait_ms: None,
            observe: None,
            on_event: Some(Arc::new(move |event: &Event| {
                recorder.0.0.lock().unwrap().push(event.clone());
                recorder.0.1.notify_all();
            })),
        }
    }

    /// The events once `done` holds for them.
    fn wait_for(
        &self,
        done: impl Fn(&[Event]) -> bool,
    ) -> Vec<Event> {
        let (events, changed) = &*self.0;
        let (events, timeout) = changed
            .wait_timeout_while(events.lock().unwrap(), TIMEOUT, |events| !done(events))
            .unwrap();
        assert!(!timeout.timed_out(), "{:?}", *events);
        events.clone()
    }

    fn events(&self) -> Vec<Event> {
        self.0.0.lock().unwrap().clone()
    }
}

fn waits(events: &[Event]) -> Vec<(WaitReason, usize, Option<u64>, Option<WaitHolder>)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Wait {
                reason,
                position,
                eta_ms,
                holder,
                ..
            } => Some((*reason, *position, *eta_ms, holder.clone())),
            _ => None,
        })
        .collect()
}

/// The last wait event ended with `wait_end`.
fn ended(events: &[Event]) -> bool {
    let last_wait = events.iter().rposition(|e| matches!(e, Event::Wait { .. }));
    let end = events.iter().rposition(|e| matches!(e, Event::WaitEnd { .. }));
    matches!((last_wait, end), (Some(wait), Some(end)) if end > wait)
}

fn assert_eta(
    eta_ms: Option<u64>,
    expected: Duration,
) {
    let eta = eta_ms.expect("an estimate") as f64;
    let expected = millis(expected) as f64;
    assert!(
        (eta - expected).abs() <= ETA_ANCHOR_TOLERANCE * expected,
        "eta {eta} ms, expected {expected} ms"
    );
}

/// Holds a read at each of its progress events until the test lets it
/// go on.
struct Stepper {
    events: Mutex<mpsc::Receiver<Event>>,
    go: mpsc::Sender<()>,
    free: Arc<AtomicBool>,
    sink: EventSink,
}

fn stepper() -> Stepper {
    timed_stepper(None)
}

/// A stepper that also sets the test clock to the time the read
/// reaches each event at `chars_per_sec`, so every progress sample lies
/// on one rate.
fn timed_stepper(clock: Option<(Arc<ManualClock>, u64)>) -> Stepper {
    let (events_tx, events) = mpsc::channel();
    let (go, go_rx) = mpsc::channel::<()>();
    let (events_tx, go_rx) = (Mutex::new(events_tx), Mutex::new(go_rx));
    let free = Arc::new(AtomicBool::new(false));
    let released = free.clone();
    let sink: EventSink = Arc::new(move |event: &Event| {
        let reading = matches!(event, Event::ReadProgress { phase: Some(ReadPhase::Reading) | None, .. });
        if !reading || released.load(Ordering::SeqCst) {
            return;
        }
        if let (Some((clock, rate)), Event::ReadProgress { request_chars: Some(chars), .. }) = (&clock, event) {
            clock.set(Duration::from_millis(*chars as u64 * 1000 / rate));
        }
        let _ = events_tx.lock().unwrap().send(event.clone());
        let _ = go_rx.lock().unwrap().recv();
    });
    Stepper {
        events: Mutex::new(events),
        go,
        free,
        sink,
    }
}

impl Stepper {
    fn opts(&self) -> ExecOptions {
        ExecOptions {
            wait_ms: None,
            observe: None,
            on_event: Some(self.sink.clone()),
        }
    }

    /// The event the read is held at.
    fn next(&self) -> Event {
        self.events.lock().unwrap().recv_timeout(TIMEOUT).expect("a progress event")
    }

    /// Let the read go on to its next event.
    fn step(&self) -> Event {
        self.go.send(()).unwrap();
        self.next()
    }

    /// Let the read go on to the start of input `input`.
    fn step_to_input(
        &self,
        input: usize,
    ) -> Event {
        loop {
            let event = self.step();
            if matches!(event, Event::ReadProgress { input: i, chars: 0, .. } if i == input) {
                return event;
            }
        }
    }

    fn finish(&self) {
        self.free.store(true, Ordering::SeqCst);
        let _ = self.go.send(());
    }

    /// Lets the read run free when dropped, so a failed assertion in a
    /// thread scope does not wait for a held read forever.
    fn release_on_drop(&self) -> Release<'_> {
        Release(self)
    }
}

struct Release<'a>(&'a Stepper);

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.0.finish();
    }
}
