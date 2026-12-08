//! The stderr feedback of a command, shared by one-shot commands and the
//! shell: the progress line of large reads (a [`ProgressTracker`] fed by
//! `ReadProgress` events) and the wait line of a request queued behind a
//! lock (`wait` events, with or without an estimate). On a terminal a
//! ticker thread redraws one line every [`TICK`], so elapsed time and
//! spinner advance during long steps; otherwise each new wait is printed
//! as a line of its own and progress is not shown.

mod line;
#[cfg(test)]
mod tests;

use std::{
    io::Write,
    sync::{
        Arc,
        Condvar,
        Mutex,
    },
    thread::JoinHandle,
    time::{
        Duration,
        Instant,
    },
};

use context_api::{
    Event,
    EventSink,
    ProgressTracker,
    ReadPlan,
    util::sync::lock,
    wait_text,
};

use self::line::render_line;
#[cfg(test)]
use context_api::ProgressSnapshot;

/// Read inputs of at least this many bytes (all inputs together) show
/// progress.
pub const PROGRESS_THRESHOLD: usize = 1_000;

/// Redraw interval of the line.
const TICK: Duration = Duration::from_millis(200);

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Clears the current terminal line.
pub const CLEAR: &str = "\r\x1b[K";

/// Whether a command with `input_bytes` of read input shows progress.
pub fn enabled(
    quiet: bool,
    input_bytes: usize,
    stderr_tty: bool,
) -> bool {
    !quiet && stderr_tty && input_bytes >= PROGRESS_THRESHOLD
}

/// The feedback of one command on stderr: redrawn in place on a terminal
/// (the progress line only if `reading`), else waits as lines; nothing when
/// `quiet`.
pub fn display(
    quiet: bool,
    plan: Option<ReadPlan>,
    reading: bool,
) -> Option<ProgressDisplay> {
    use std::io::IsTerminal;
    if quiet {
        None
    } else if std::io::stderr().is_terminal() {
        Some(ProgressDisplay::live(plan, reading, Box::new(std::io::stderr()), terminal_width()))
    } else {
        Some(ProgressDisplay::lines(Box::new(std::io::stderr())))
    }
}

/// Forwards events that belong to no request (the daemon starting) to the
/// display of the command that runs.
#[derive(Clone, Default)]
pub struct Relay(Arc<Mutex<Option<EventSink>>>);

impl Relay {
    pub fn sink(&self) -> EventSink {
        let target = self.0.clone();
        Arc::new(move |event: &Event| {
            let sink = lock(&target).clone();
            if let Some(sink) = sink {
                sink(event);
            }
        })
    }

    pub fn set(
        &self,
        sink: Option<EventSink>,
    ) {
        *lock(&self.0) = sink;
    }
}

/// The terminal width from `COLUMNS`, else 80.
pub fn terminal_width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|columns| columns.trim().parse().ok())
        .filter(|&columns: &usize| columns > 0)
        .unwrap_or(80)
}

type Output = Arc<Mutex<Box<dyn Write + Send>>>;

/// Mapped `(request, input, request chars)` of every event (tests).
#[cfg(test)]
pub(crate) type Trace = Arc<Mutex<Vec<(Option<u64>, usize, usize)>>>;


/// What the display shows besides read progress.
#[derive(Default)]
struct WaitState {
    /// The current wait, drawn instead of the progress line.
    current: Option<String>,
    /// The last wait printed as a line (line mode), without its estimate's
    /// value: an estimate counting down is not a new wait.
    printed: Option<String>,
}

/// The progress and wait line of one command, until
/// [`ProgressDisplay::finish`].
pub struct ProgressDisplay {
    tracker: Arc<Mutex<ProgressTracker>>,
    out: Output,
    stop: Arc<(Mutex<bool>, Condvar)>,
    ticker: Option<JoinHandle<()>>,
    wait: Arc<Mutex<WaitState>>,
    /// Redrawn in place (a terminal); else waits are printed as lines.
    live: bool,
    /// Something was drawn in place, so the line is cleared at the end.
    drawn: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(test)]
    pub(crate) trace: Trace,
}

impl ProgressDisplay {
    /// Start drawing to `out` (stderr) at `width` columns; `plan` gives
    /// labels and totals before the first event.
    #[cfg(test)]
    pub fn start(
        plan: Option<ReadPlan>,
        out: Box<dyn Write + Send>,
        width: usize,
    ) -> Self {
        Self::live(plan, true, out, width)
    }

    /// Redraw in place: the wait line while a request waits, else the
    /// progress line if `reading`, else nothing.
    pub fn live(
        plan: Option<ReadPlan>,
        reading: bool,
        out: Box<dyn Write + Send>,
        width: usize,
    ) -> Self {
        let mut display = Self::new(plan, out, true);
        let ticker = {
            let (tracker, out, stop) = (display.tracker.clone(), display.out.clone(), display.stop.clone());
            let (wait, drawn) = (display.wait.clone(), display.drawn.clone());
            std::thread::spawn(move || {
                let (stopped, wake) = &*stop;
                let mut frame = 0;
                let mut stopped = lock(stopped);
                while !*stopped {
                    let spinner = SPINNER[frame % SPINNER.len()];
                    let waiting = lock(&wait).current.clone();
                    let line = match waiting {
                        Some(wait) => Some(format!("{spinner} {wait}").chars().take(width).collect()),
                        None if reading => {
                            let snapshot = lock(&tracker).snapshot(Instant::now());
                            Some(render_line(&snapshot, spinner, width))
                        },
                        None => None,
                    };
                    let mut out = lock(&out);
                    match line {
                        Some(line) => {
                            let _ = write!(out, "{CLEAR}{line}");
                            drawn.store(true, std::sync::atomic::Ordering::SeqCst);
                        },
                        None if drawn.load(std::sync::atomic::Ordering::SeqCst) => {
                            let _ = write!(out, "{CLEAR}");
                        },
                        None => {},
                    }
                    let _ = out.flush();
                    drop(out);
                    frame += 1;
                    stopped = wake
                        .wait_timeout(stopped, TICK)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            })
        };
        display.ticker = Some(ticker);
        display
    }

    /// Print each new wait as a line of its own (not a terminal); progress
    /// is not shown.
    pub fn lines(out: Box<dyn Write + Send>) -> Self {
        Self::new(None, out, false)
    }

    fn new(
        plan: Option<ReadPlan>,
        out: Box<dyn Write + Send>,
        live: bool,
    ) -> Self {
        let tracker = ProgressTracker::new(Instant::now());
        Self {
            tracker: Arc::new(Mutex::new(match plan {
                Some(plan) => tracker.with_plan(plan),
                None => tracker,
            })),
            out: Arc::new(Mutex::new(out)),
            stop: Arc::new((Mutex::new(false), Condvar::new())),
            ticker: None,
            wait: Default::default(),
            live,
            drawn: Default::default(),
            #[cfg(test)]
            trace: Default::default(),
        }
    }

    /// A sink folding the events of the observed request into the line.
    pub fn sink(&self) -> EventSink {
        self.offset_sink(0, 0)
    }

    /// A sink for the events of a batch group starting at item
    /// `item_offset` and char `char_offset` of the whole read.
    pub fn offset_sink(
        &self,
        item_offset: usize,
        char_offset: usize,
    ) -> EventSink {
        let tracker = self.tracker.clone();
        let (wait, out, live) = (self.wait.clone(), self.out.clone(), self.live);
        #[cfg(test)]
        let trace = self.trace.clone();
        Arc::new(move |event: &Event| match event {
            Event::Wait { .. } => {
                let text = wait_text(event);
                let key = wait_text(&without_eta_value(event));
                let mut wait = lock(&wait);
                if !live && text.is_some() && wait.printed != key {
                    let mut out = lock(&out);
                    let _ = writeln!(out, "{}", text.as_deref().unwrap_or_default());
                    let _ = out.flush();
                    wait.printed = key;
                }
                wait.current = text;
            },
            Event::WaitEnd { .. } => {
                let mut wait = lock(&wait);
                wait.current = None;
                wait.printed = None;
            },
            _ => {
                #[cfg(test)]
                record(&trace, event, item_offset, char_offset);
                lock(&tracker).update_offset(event, item_offset, char_offset, Instant::now());
            },
        })
    }

    /// `done_items` items with `done_chars` chars are complete.
    pub fn reconcile(
        &self,
        done_items: usize,
        done_chars: usize,
    ) {
        lock(&self.tracker).reconcile(done_items, done_chars, Instant::now());
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> ProgressSnapshot {
        lock(&self.tracker).snapshot(Instant::now())
    }

    fn stop(&mut self) {
        let Some(ticker) = self.ticker.take() else {
            return;
        };
        *lock(&self.stop.0) = true;
        self.stop.1.notify_all();
        let _ = ticker.join();
        if self.drawn.load(std::sync::atomic::Ordering::SeqCst) {
            let mut out = lock(&self.out);
            let _ = write!(out, "{CLEAR}");
            let _ = out.flush();
        }
    }

    /// Stop redrawing and clear the line.
    pub fn finish(mut self) {
        self.stop();
    }
}

impl Drop for ProgressDisplay {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
fn record(
    trace: &Trace,
    event: &Event,
    item_offset: usize,
    char_offset: usize,
) {
    if let Event::ReadProgress {
        request,
        input,
        chars,
        request_chars,
        ..
    } = event
    {
        lock(trace).push((
            *request,
            item_offset + input,
            char_offset + request_chars.unwrap_or(*chars),
        ));
    }
}

/// `event` with any estimate set to zero: equal for waits that differ only
/// in the estimate's value.
fn without_eta_value(event: &Event) -> Event {
    let mut event = event.clone();
    if let Event::Wait { eta_ms, .. } = &mut event {
        *eta_ms = eta_ms.map(|_| 0);
    }
    event
}
