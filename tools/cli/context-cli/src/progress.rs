//! The stderr feedback of a command, shared by one-shot commands and the
//! shell: the progress line of large reads (a [`ProgressTracker`] fed by
//! `ReadProgress` events) and the wait line of a request queued behind a
//! lock (`wait` events, with or without an estimate). On a terminal a
//! ticker thread redraws one line every [`TICK`], so elapsed time and
//! spinner advance during long steps; otherwise each new wait is printed
//! as a line of its own and progress is not shown.

use std::{
    io::Write,
    sync::{
        Arc,
        Condvar,
        Mutex,
        MutexGuard,
    },
    thread::JoinHandle,
    time::{
        Duration,
        Instant,
    },
};

use context_api::{
    Eta,
    Event,
    EventSink,
    ProgressPhase,
    ProgressSnapshot,
    ProgressTracker,
    ReadPlan,
    TenantKind,
    WaitHolder,
    WaitReason,
};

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

/// Forwards events that belong to no request (the daemon starting, a file
/// lock in process) to the display of the command that runs.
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

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

type Output = Arc<Mutex<Box<dyn Write + Send>>>;

/// Mapped `(request, input, request chars)` of every event (tests).
#[cfg(test)]
pub(crate) type Trace = Arc<Mutex<Vec<(Option<u64>, usize, usize)>>>;

/// A line layout taking the (possibly shortened) label.
type Layout<'a> = Box<dyn Fn(&str) -> String + 'a>;

/// What the display shows besides read progress.
#[derive(Default)]
struct WaitState {
    /// The current wait, drawn instead of the progress line.
    current: Option<String>,
    /// The last wait printed as a line (line mode).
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
                let mut wait = lock(&wait);
                if !live && text.is_some() && wait.printed != text {
                    let mut out = lock(&out);
                    let _ = writeln!(out, "{}", text.as_deref().unwrap_or_default());
                    let _ = out.flush();
                    wait.printed = text.clone();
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

/// Who a request waits for: `mcp:chat-2`, `pid 4711`, or `an anonymous
/// client`.
pub fn holder_text(holder: &WaitHolder) -> String {
    let kind = |kind: Option<TenantKind>| match kind {
        Some(TenantKind::Mcp) => "mcp",
        Some(TenantKind::McpHttp) => "mcp-http",
        Some(TenantKind::Cli) => "cli",
        Some(TenantKind::Shell) => "shell",
        Some(TenantKind::Viewer) => "viewer",
        Some(TenantKind::Unknown) | None => "client",
    };
    match (&holder.tenant, holder.pid) {
        (Some(name), _) => format!("{}:{name}", kind(holder.kind)),
        (None, Some(pid)) => format!("pid {pid}"),
        (None, None) => "an anonymous client".into(),
    }
}

/// The wait line of a `wait` event (§5.8 of the daemon plan): `waiting for
/// test: write by mcp:chat-2 (~1m 10s left), 1 ahead`; without an estimate
/// the time is omitted (`waiting for test: write by mcp:chat-2, 1 ahead`).
pub fn wait_text(event: &Event) -> Option<String> {
    let Event::Wait {
        graph,
        reason,
        holder,
        position,
        eta_ms,
        ..
    } = event
    else {
        return None;
    };
    let eta = eta_ms
        .map(|ms| format!(" ({} left)", approx(Duration::from_millis(ms))))
        .unwrap_or_default();
    let by = |prefix: &str| {
        holder
            .as_ref()
            .map(|holder| format!(" {prefix} {}", holder_text(holder)))
            .unwrap_or_default()
    };
    let what = match reason {
        WaitReason::DaemonStart => return Some(format!("waiting for the daemon to start{eta}")),
        WaitReason::WriterQueue => format!("write{}", by("by")),
        WaitReason::ExclusiveLease => format!("exclusive lease{}", by("of")),
        WaitReason::LeaseUpgrade => "running requests".into(),
        WaitReason::Loading => "loading".into(),
        WaitReason::Closing => "closing".into(),
        WaitReason::FileLock => format!("file lock{}", by("held by")),
        WaitReason::Unknown => "busy".into(),
    };
    let ahead = if *position > 0 {
        format!(", {position} ahead")
    } else {
        String::new()
    };
    Some(format!("waiting for {graph}: {what}{eta}{ahead}"))
}

/// Length of the full bar.
const BAR_WIDTH: usize = 20;
/// The bar is dropped rather than drawn shorter than this.
const MIN_BAR: usize = 5;
/// Labels are not shortened below this before less important parts go.
const MIN_LABEL: usize = 8;
/// Chars of the widest ETA text (`estimating…`).
const ETA_WIDTH: usize = 11;

/// One progress line of at most `width` chars (§5 of the read progress
/// plan). Parts go in this order when the line is too wide: the bar
/// shrinks, then is dropped; then the label is shortened in the middle;
/// then the char counts, the elapsed time and the wide spacing go.
pub fn render_line(
    snapshot: &ProgressSnapshot,
    spinner: char,
    width: usize,
) -> String {
    let done = number(snapshot.done);
    let elapsed = elapsed(snapshot.elapsed);
    let line = match snapshot.phase {
        ProgressPhase::Saving | ProgressPhase::Finishing => {
            let what = if snapshot.phase == ProgressPhase::Saving {
                "saving graph…"
            } else {
                "finishing…"
            };
            [
                format!("{spinner} {what}  {done} chars  {elapsed}"),
                format!("{spinner} {what}  {elapsed}"),
                format!("{spinner} {what}"),
            ]
            .into_iter()
            .find(|line| line.chars().count() <= width)
        },
        ProgressPhase::Reading => reading_line(snapshot, spinner, &done, &elapsed, width),
    };
    line.unwrap_or_else(|| format!("{spinner} …"))
        .chars()
        .take(width)
        .collect()
}

fn reading_line(
    snapshot: &ProgressSnapshot,
    spinner: char,
    done: &str,
    elapsed: &str,
    width: usize,
) -> Option<String> {
    let prefix = match snapshot.input {
        Some(input) if snapshot.inputs > 1 =>
            format!("{}/{} ", input + 1, snapshot.inputs),
        _ => String::new(),
    };
    let label = snapshot.label.as_deref().unwrap_or("reading");
    let percent = snapshot.percent();
    let counts = format!("{done}/{} chars", number(snapshot.total));
    let eta = match snapshot.eta {
        Eta::Estimating => "estimating…".to_string(),
        Eta::Stalled => "?".to_string(),
        Eta::Remaining(remaining) => approx(remaining),
    };
    // The bar's width is chosen with the fields of varying length at their
    // widest, so it stays the same while the counts, time and ETA change.
    let total = number(snapshot.total);
    let widest = format!(
        "{}/{total} chars  {:>7}  ETA {:ETA_WIDTH$}",
        " ".repeat(total.chars().count()),
        "",
        ""
    );
    let (prefix, counts, eta) = (&prefix, &counts, &eta);
    let with_bar = |bar: usize, fields: &str| {
        let filled = bar_fill(snapshot.done, snapshot.total, bar);
        let bar = format!("{}{}", "#".repeat(filled), "-".repeat(bar - filled));
        format!("{spinner} {prefix}{label}  [{bar}] {percent:>3}%  {fields}")
    };
    let fields = format!("{counts}  {elapsed}  ETA {eta}");
    let without_bar: [Layout<'_>; 3] = [
        Box::new(|label| format!("{spinner} {prefix}{label}  {percent}%  {counts}  {elapsed}  ETA {eta}")),
        Box::new(|label| format!("{spinner} {prefix}{label}  {percent}%  {elapsed}  ETA {eta}")),
        Box::new(|label| format!("{spinner} {prefix}{label} {percent}% ETA {eta}")),
    ];
    let fits = |line: &String| line.chars().count() <= width;
    for bar in (MIN_BAR..=BAR_WIDTH).rev() {
        if fits(&with_bar(bar, &widest)) {
            return Some(with_bar(bar, &fields));
        }
    }
    for layout in &without_bar {
        let line = layout(label);
        if fits(&line) {
            return Some(line);
        }
    }
    let room = |layout: &dyn Fn(&str) -> String| width.checked_sub(layout("").chars().count());
    for layout in &without_bar {
        if let Some(room) = room(layout.as_ref())
            && room >= MIN_LABEL
        {
            return Some(layout(&shorten_middle(label, room)));
        }
    }
    let compact = &without_bar[2];
    room(compact.as_ref())
        .filter(|&room| room > 0)
        .map(|room| compact(&shorten_middle(label, room)))
}

/// `#` cells of a `width` bar; full only when everything is read.
fn bar_fill(
    done: usize,
    total: usize,
    width: usize,
) -> usize {
    if total == 0 || done >= total {
        return if total == 0 { 0 } else { width };
    }
    let filled = (done as f64 / total as f64 * width as f64).round() as usize;
    filled.min(width - 1)
}

/// `text` shortened to `max` chars by replacing its middle with `…`
/// (keeping more of the end, where file extensions and numbers are).
fn shorten_middle(
    text: &str,
    max: usize,
) -> String {
    let len = text.chars().count();
    if len <= max {
        return text.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let keep = max - 1;
    let head = keep / 3;
    let tail = keep - head;
    let mut out: String = text.chars().take(head).collect();
    out.push('…');
    out.extend(text.chars().skip(len - tail));
    out
}

/// `1234567` → `1 234 567`.
fn number(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(digit);
    }
    out
}

/// Elapsed time: `0m 12s`, `6m 18s`, `1h 05m`.
fn elapsed(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, secs % 3600 / 60)
    }
}

/// An estimate: below a minute in seconds (`~40s`); below an hour rounded
/// to 5 s, without the seconds when they round to 0 (`~2m 05s`, `~4m`);
/// above in hours and minutes (`~1h 05m`).
pub fn approx(duration: Duration) -> String {
    let secs = duration.as_secs_f64().round() as u64;
    if secs < 60 {
        return format!("~{secs}s");
    }
    let secs = (secs + 2) / 5 * 5;
    if secs < 3600 {
        return match secs % 60 {
            0 => format!("~{}m", secs / 60),
            s => format!("~{}m {s:02}s", secs / 60),
        };
    }
    let minutes = (secs + 30) / 60;
    format!("~{}h {:02}m", minutes / 60, minutes % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(
        phase: ProgressPhase,
        input: (usize, usize),
        label: &str,
        done: usize,
        total: usize,
        elapsed: u64,
        eta: Eta,
    ) -> ProgressSnapshot {
        ProgressSnapshot {
            phase,
            input: Some(input.0),
            inputs: input.1,
            label: Some(label.into()),
            done,
            total,
            elapsed: Duration::from_secs(elapsed),
            eta,
        }
    }

    fn reading(
        input: (usize, usize),
        label: &str,
        done: usize,
        total: usize,
        elapsed: u64,
        eta: Eta,
    ) -> ProgressSnapshot {
        snapshot(ProgressPhase::Reading, input, label, done, total, elapsed, eta)
    }

    fn eta(secs: u64) -> Eta {
        Eta::Remaining(Duration::from_secs(secs))
    }

    /// The §5 examples: snapshot, spinner and the line at 100 columns.
    fn examples() -> Vec<(ProgressSnapshot, char, &'static str)> {
        vec![
            (
                reading((0, 1), "notes.txt", 260_000, 500_000, 130, eta(125)),
                '⠹',
                "⠹ notes.txt  [##########----------]  52%  260 000/500 000 chars  2m 10s  ETA ~2m 05s",
            ),
            (
                reading((0, 1), "notes.txt", 0, 500_000, 12, Eta::Estimating),
                '⠋',
                "⠋ notes.txt  [--------------------]   0%  0/500 000 chars  0m 12s  ETA estimating…",
            ),
            (
                reading((1, 5), "chapter-02.txt", 121_000, 400_000, 100, eta(241)),
                '⠸',
                "⠸ 2/5 chapter-02.txt  [######--------------]  30%  121 000/400 000 chars  1m 40s  ETA ~4m",
            ),
            (
                reading((2, 5), "chapter-03.txt", 196_400, 400_000, 182, Eta::Stalled),
                '⠼',
                "⠼ 3/5 chapter-03.txt  [##########----------]  49%  196 400/400 000 chars  3m 02s  ETA ?",
            ),
            (
                snapshot(ProgressPhase::Saving, (4, 5), "chapter-05.txt", 400_000, 400_000, 378, eta(0)),
                '⠴',
                "⠴ saving graph…  400 000 chars  6m 18s",
            ),
            (
                snapshot(ProgressPhase::Finishing, (4, 5), "chapter-05.txt", 400_000, 400_000, 378, eta(0)),
                '⠦',
                "⠦ finishing…  400 000 chars  6m 18s",
            ),
        ]
    }

    #[test]
    fn threshold() {
        assert!(!enabled(false, 999, true));
        assert!(enabled(false, 1000, true));
        assert!(!enabled(true, 1000, true));
        assert!(!enabled(false, 1000, false));
    }

    #[test]
    fn renders_the_examples() {
        for (snapshot, spinner, line) in examples() {
            assert_eq!(render_line(&snapshot, spinner, 100), line);
        }
    }

    /// The bar keeps its width while counts, elapsed time and ETA change.
    #[test]
    fn bar_width_is_stable() {
        let bar = |snapshot: &ProgressSnapshot| {
            let line = render_line(snapshot, '⠋', 80);
            let start = line.find('[').expect("a bar");
            line[start..].find(']').unwrap()
        };
        let label = "/tmp/rp/big.txt";
        let widths: Vec<usize> = [
            reading((0, 1), label, 0, 39_852, 0, Eta::Estimating),
            reading((0, 1), label, 8_394, 39_852, 5, eta(19)),
            reading((0, 1), label, 12_359, 39_852, 15, eta(70)),
            reading((0, 1), label, 20_941, 39_852, 65, eta(160)),
            reading((0, 1), label, 30_000, 39_852, 610, Eta::Stalled),
            reading((0, 1), label, 39_000, 39_852, 3_700, eta(4_000)),
        ]
        .iter()
        .map(bar)
        .collect();
        assert!(widths.windows(2).all(|pair| pair[0] == pair[1]), "{widths:?}");
    }

    /// At 80 columns the bar shrinks; at 40 it is dropped and long labels
    /// are shortened in the middle. No line is wider than the terminal.
    #[test]
    fn narrow_terminals() {
        let lines: Vec<_> = examples()
            .iter()
            .map(|(snapshot, spinner, _)| render_line(snapshot, *spinner, 80))
            .collect();
        assert_eq!(
            lines[0],
            "⠹ notes.txt  [######-----]  52%  260 000/500 000 chars  2m 10s  ETA ~2m 05s"
        );
        assert_eq!(lines[4], "⠴ saving graph…  400 000 chars  6m 18s");
        let lines: Vec<_> = examples()
            .iter()
            .map(|(snapshot, spinner, _)| render_line(snapshot, *spinner, 40))
            .collect();
        assert_eq!(lines[0], "⠹ notes.txt  52%  2m 10s  ETA ~2m 05s");
        assert_eq!(lines[1], "⠋ notes.txt  0%  0m 12s  ETA estimating…");
        assert_eq!(lines[2], "⠸ 2/5 chapter-02.txt 30% ETA ~4m");
        assert_eq!(lines[3], "⠼ 3/5 chapter-03.txt  49%  3m 02s  ETA ?");
        assert_eq!(lines[5], "⠦ finishing…  400 000 chars  6m 18s");
        let long = reading((1, 5), "a-very-long-chapter-name-02.txt", 121_000, 400_000, 100, eta(241));
        assert_eq!(render_line(&long, '⠹', 40), "⠹ 2/5 a-v…e-02.txt  30%  1m 40s  ETA ~4m");
        assert_eq!(render_line(&long, '⠹', 30), "⠹ 2/5 a-v…e-02.txt 30% ETA ~4m");
        for width in [1, 5, 10, 20, 30, 40, 60, 80, 120] {
            for (snapshot, spinner, _) in examples().iter().chain([(long.clone(), '⠹', "")].iter()) {
                let line = render_line(snapshot, *spinner, width);
                assert!(line.chars().count() <= width, "{width}: {line}");
            }
        }
    }

    #[test]
    fn formats() {
        assert_eq!(number(0), "0");
        assert_eq!(number(999), "999");
        assert_eq!(number(1_000), "1 000");
        assert_eq!(number(1_234_567), "1 234 567");
        assert_eq!(elapsed(Duration::from_secs(3_900)), "1h 05m");
        assert_eq!(approx(Duration::from_secs(42)), "~42s");
        assert_eq!(approx(Duration::from_secs(62)), "~1m");
        assert_eq!(approx(Duration::from_secs(3_598)), "~1h 00m");
        assert_eq!(approx(Duration::from_secs(3_900)), "~1h 05m");
        assert_eq!(shorten_middle("äöüäöüäöü", 5), "ä…äöü");
    }

    fn wait(
        reason: WaitReason,
        holder: Option<WaitHolder>,
        position: usize,
        eta_ms: Option<u64>,
    ) -> Event {
        Event::Wait {
            request_id: Some(1),
            graph: "test".into(),
            reason,
            holder,
            position,
            eta_ms,
            since: 0,
        }
    }

    #[test]
    fn wait_lines_with_and_without_estimates() {
        let chat = WaitHolder {
            tenant: Some("chat-2".into()),
            kind: Some(TenantKind::Mcp),
            ..WaitHolder::default()
        };
        let text = |event: Event| wait_text(&event).unwrap();
        assert_eq!(
            text(wait(WaitReason::WriterQueue, Some(chat.clone()), 1, Some(70_000))),
            "waiting for test: write by mcp:chat-2 (~1m 10s left), 1 ahead"
        );
        assert_eq!(
            text(wait(WaitReason::WriterQueue, Some(chat), 1, None)),
            "waiting for test: write by mcp:chat-2, 1 ahead"
        );
        let pid = WaitHolder {
            pid: Some(4711),
            ..WaitHolder::default()
        };
        assert_eq!(
            text(wait(WaitReason::FileLock, Some(pid), 0, None)),
            "waiting for test: file lock held by pid 4711"
        );
        assert_eq!(
            text(wait(WaitReason::DaemonStart, None, 0, Some(9_000))),
            "waiting for the daemon to start (~9s left)"
        );
        assert_eq!(wait_text(&Event::WaitEnd { request_id: None, graph: "test".into() }), None);
    }

    /// Off a terminal every new wait is one line; repeats are not printed
    /// again, and nothing else is written.
    #[test]
    fn line_mode_prints_each_new_wait_once() {
        let buffer = Buffer::default();
        let display = ProgressDisplay::lines(Box::new(buffer.clone()));
        let sink = display.sink();
        let first = wait(WaitReason::WriterQueue, None, 1, None);
        sink(&first);
        sink(&first);
        sink(&wait(WaitReason::WriterQueue, None, 1, Some(5_000)));
        sink(&Event::WaitEnd { request_id: Some(1), graph: "test".into() });
        display.finish();
        let output = String::from_utf8(lock(&buffer.0).clone()).unwrap();
        assert_eq!(output, "waiting for test: write, 1 ahead\nwaiting for test: write (~5s left), 1 ahead\n");
    }

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl Write for Buffer {
        fn write(
            &mut self,
            buf: &[u8],
        ) -> std::io::Result<usize> {
            lock(&self.0).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn display_draws_until_finished() {
        let buffer = Buffer::default();
        let plan = context_api::plan_read(
            &[context_api::types::Input::Text {
                text: "abcdef".into(),
                label: Some("notes.txt".into()),
            }],
            context_api::types::Split::None,
        );
        let display = ProgressDisplay::start(plan, Box::new(buffer.clone()), 80);
        let sink = display.sink();
        sink(&Event::ReadProgress {
            graph: "g".into(),
            request: None,
            input: 0,
            chars: 3,
            total: 6,
            phase: None,
            label: Some("notes.txt".into()),
            inputs: Some(1),
            request_chars: Some(3),
            request_total: Some(6),
        });
        std::thread::sleep(TICK * 2);
        display.finish();
        let output = String::from_utf8(lock(&buffer.0).clone()).unwrap();
        assert!(output.contains("notes.txt"), "{output}");
        assert!(output.contains("3/6 chars"), "{output}");
        assert!(output.ends_with(CLEAR), "{output:?}");
        // The ticker has stopped: nothing is drawn after the clear.
        let len = lock(&buffer.0).len();
        std::thread::sleep(TICK * 2);
        assert_eq!(lock(&buffer.0).len(), len);
    }
}
