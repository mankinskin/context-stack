//! The stderr feedback of a command, shared by one-shot commands and the
//! shell: the text of the daemon's last `progress` event ([`ProgressView`],
//! counted down by the client's clock only). On a terminal a ticker thread
//! redraws one line every [`TICK`], so the time left and the spinner
//! advance between events (a request that is not blocked is shown only for
//! large reads); otherwise a request that is blocked or waits for the
//! daemon prints one line per blocking reason.

#[cfg(test)]
mod tests;

use std::{
    io::Write,
    sync::{
        Arc,
        Condvar,
        Mutex,
        atomic::{
            AtomicBool,
            Ordering,
        },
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
    ProgressView,
    WaitHolder,
    WaitReason,
    display::progress_text,
    event::ProgressPhase,
    util::sync::lock,
};

/// Read inputs of at least this many bytes (all inputs together) show
/// progress.
pub const PROGRESS_THRESHOLD: usize = 1_000;

/// Redraw interval of the line.
#[cfg(not(test))]
const TICK: Duration = Duration::from_millis(200);
#[cfg(test)]
const TICK: Duration = Duration::from_millis(20);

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
/// (a request that is not blocked only if `reading`), else blocked and
/// starting phases as lines; nothing when `quiet`.
pub fn display(
    quiet: bool,
    reading: bool,
) -> Option<ProgressDisplay> {
    use std::io::IsTerminal;
    if quiet {
        None
    } else if std::io::stderr().is_terminal() {
        Some(ProgressDisplay::live(reading, Box::new(std::io::stderr()), terminal_width()))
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

/// What makes a new line in line mode: the phase and the blocking reason
/// with its holder (not the position or the countdown).
type LineKey = (ProgressPhase, Option<(WaitReason, Option<WaitHolder>)>);

#[derive(Default)]
struct Shown {
    view: Option<ProgressView>,
    /// The last line printed in line mode.
    printed: Option<LineKey>,
}

fn line_key(view: &ProgressView) -> LineKey {
    (
        view.phase,
        view.blocked
            .as_ref()
            .map(|blocked| (blocked.reason, blocked.holder.clone())),
    )
}

/// The progress line of one command, until [`ProgressDisplay::finish`].
pub struct ProgressDisplay {
    shown: Arc<Mutex<Shown>>,
    out: Output,
    stop: Arc<(Mutex<bool>, Condvar)>,
    ticker: Option<JoinHandle<()>>,
    /// Redrawn in place (a terminal); else phase changes are printed as
    /// lines.
    live: bool,
    /// Something was drawn in place, so the line is cleared at the end.
    drawn: Arc<AtomicBool>,
}

impl ProgressDisplay {
    /// Start drawing to `out` (stderr) at `width` columns.
    #[cfg(test)]
    pub fn start(
        out: Box<dyn Write + Send>,
        width: usize,
    ) -> Self {
        Self::live(true, out, width)
    }

    /// Redraw in place: the last `progress` event while the request is
    /// blocked or the daemon starts, and in any phase if `reading`.
    pub fn live(
        reading: bool,
        out: Box<dyn Write + Send>,
        width: usize,
    ) -> Self {
        let mut display = Self::new(out, true);
        let (shown, out, stop, drawn) = (
            display.shown.clone(),
            display.out.clone(),
            display.stop.clone(),
            display.drawn.clone(),
        );
        display.ticker = Some(std::thread::spawn(move || {
            let (stopped, wake) = &*stop;
            let mut frame = 0;
            let mut stopped = lock(stopped);
            while !*stopped {
                let spinner = SPINNER[frame % SPINNER.len()];
                let view = lock(&shown).view.clone().filter(|view| {
                    reading || matches!(view.phase, ProgressPhase::Blocked | ProgressPhase::Starting)
                });
                let mut out = lock(&out);
                match view {
                    Some(view) => {
                        let text = progress_text(&view, Instant::now());
                        let line: String = format!("{spinner} {text}").chars().take(width).collect();
                        let _ = write!(out, "{CLEAR}{line}");
                        drawn.store(true, Ordering::SeqCst);
                    },
                    None if drawn.load(Ordering::SeqCst) => {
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
        }));
        display
    }

    /// Print each `starting` or blocking reason as a line of its own (not a
    /// terminal); other phases are not shown.
    pub fn lines(out: Box<dyn Write + Send>) -> Self {
        Self::new(out, false)
    }

    fn new(
        out: Box<dyn Write + Send>,
        live: bool,
    ) -> Self {
        Self {
            shown: Default::default(),
            out: Arc::new(Mutex::new(out)),
            stop: Arc::new((Mutex::new(false), Condvar::new())),
            ticker: None,
            live,
            drawn: Default::default(),
        }
    }

    /// A sink showing the `progress` events of the observed request.
    pub fn sink(&self) -> EventSink {
        let (shown, out, live) = (self.shown.clone(), self.out.clone(), self.live);
        Arc::new(move |event: &Event| {
            let now = Instant::now();
            let Some(view) = ProgressView::new(event, now) else {
                return;
            };
            let mut shown = lock(&shown);
            let key = line_key(&view);
            if !live
                && shown.printed.as_ref() != Some(&key)
                && matches!(view.phase, ProgressPhase::Blocked | ProgressPhase::Starting)
            {
                let mut out = lock(&out);
                let _ = writeln!(out, "{}", progress_text(&view, now));
                let _ = out.flush();
            }
            shown.printed = Some(key);
            shown.view = Some(view);
        })
    }

    /// The daemon is reached: drop the `starting` line (no event ends it).
    pub fn connected(&self) {
        let mut shown = lock(&self.shown);
        if shown.view.as_ref().is_some_and(|view| view.phase == ProgressPhase::Starting) {
            shown.view = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn view(&self) -> Option<ProgressView> {
        lock(&self.shown).view.clone()
    }

    fn stop(&mut self) {
        let Some(ticker) = self.ticker.take() else {
            return;
        };
        *lock(&self.stop.0) = true;
        self.stop.1.notify_all();
        let _ = ticker.join();
        if self.drawn.load(Ordering::SeqCst) {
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
