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
        ProgressPhase,
    },
    types::{
        Input,
        SavePolicy,
        Split,
    },
};
use context_telemetry::Signal;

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
mod tenants;
mod training;

/// Upper bound of every synchronization in these tests.
const TIMEOUT: Duration = Duration::from_secs(30);
const LEASE_IDLE: Duration = Duration::from_secs(600);
const EXCLUSIVE_IDLE: Duration = Duration::from_secs(300);
const GRAPH_IDLE: Duration = Duration::from_secs(60);
const ETA_TOLERANCE: f64 = 0.1;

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

}

fn waits(events: &[Event]) -> Vec<(WaitReason, usize, Option<u64>, Option<WaitHolder>)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Progress {
                phase: ProgressPhase::Blocked,
                remaining_ms,
                blocked: Some(blocked),
                ..
            } => Some((blocked.reason, blocked.position, Some(*remaining_ms), blocked.holder.clone())),
            _ => None,
        })
        .collect()
}

fn assert_eta(
    eta_ms: Option<u64>,
    expected: Duration,
) {
    let eta = eta_ms.expect("an estimate") as f64;
    let expected = millis(expected) as f64;
    assert!(
        (eta - expected).abs() <= ETA_TOLERANCE * expected,
        "eta {eta} ms, expected {expected} ms"
    );
}

/// Holds a read at each sequence boundary until the test lets it go on.
struct Stepper {
    events: Mutex<mpsc::Receiver<usize>>,
    go: mpsc::Sender<()>,
    free: Arc<AtomicBool>,
}

fn stepper(host: &Host) -> Stepper {
    timed_stepper(host, None)
}

fn timed_stepper(
    host: &Host,
    clock: Option<(Arc<ManualClock>, u64)>,
) -> Stepper {
    let (events_tx, events) = mpsc::channel();
    let (go, go_rx) = mpsc::channel::<()>();
    let go_rx = Mutex::new(go_rx);
    let free = Arc::new(AtomicBool::new(false));
    let released = free.clone();
    let sink = context_telemetry::from_fn(move |record| {
        if let (Some((clock, rate)), Some(step)) =
            (&clock, context_read::ReadStep::decode(record))
        {
            clock.set(Duration::from_millis(step.root as u64 * 1000 / rate));
        }
        if let Some(sequence) = context_read::ReadSequence::decode(record)
            && !released.load(Ordering::SeqCst)
        {
            let _ = events_tx.send(sequence.sequence);
            let _ = go_rx.lock().unwrap().recv();
        }
    });
    context_telemetry::attach(
        host.span(),
        context_telemetry::Interest {
            targets: &["context::read"],
            names: &[
                context_read::ReadStep::NAME,
                context_read::ReadSequence::NAME,
            ],
            level: tracing::Level::TRACE,
            spans: false,
        },
        Arc::new(sink),
    )
    .unwrap();
    Stepper {
        events: Mutex::new(events),
        go,
        free,
    }
}

impl Stepper {
    fn opts(&self) -> ExecOptions {
        ExecOptions::default()
    }

    fn next(&self) -> usize {
        self.events.lock().unwrap().recv_timeout(TIMEOUT).expect("a read sequence")
    }

    fn step(&self) -> usize {
        self.go.send(()).unwrap();
        self.next()
    }

    fn step_to_input(
        &self,
        input: usize,
    ) -> usize {
        loop {
            let sequence = self.step();
            if sequence == input {
                return sequence;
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
