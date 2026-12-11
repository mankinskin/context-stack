use context_api::{
    WaitHolder,
    WaitReason,
    event::{
        Amount,
        Blocked,
        ProgressUnit,
    },
};

use super::*;

fn progress(
    phase: ProgressPhase,
    remaining_ms: u64,
    amount: Option<Amount>,
    blocked: Option<Blocked>,
) -> Event {
    Event::Progress {
        request_id: Some(1),
        graph: "test".into(),
        phase,
        elapsed_ms: 0,
        remaining_ms,
        amount,
        item: None,
        blocked,
    }
}

fn blocked(
    holder: Option<WaitHolder>,
    position: usize,
) -> Event {
    let blocked = Blocked {
        reason: WaitReason::WriterQueue,
        holder,
        position,
    };
    progress(ProgressPhase::Blocked, 41_500, None, Some(blocked))
}

#[test]
fn threshold() {
    assert!(!enabled(false, 999, true));
    assert!(enabled(false, 1000, true));
    assert!(!enabled(true, 1000, true));
    assert!(!enabled(false, 1000, false));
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

impl Buffer {
    fn text(&self) -> String {
        String::from_utf8(lock(&self.0).clone()).unwrap()
    }
}

fn wait_for_text(
    buffer: &Buffer,
    mut ready: impl FnMut(&str) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(1);
    while !ready(&buffer.text()) {
        assert!(Instant::now() < deadline, "timed out waiting for progress output");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Off a terminal each blocking reason is one line (the text of the event);
/// the countdown, the position and repeats are not new, and phases of
/// running work print nothing.
#[test]
fn line_mode_prints_each_blocking_reason_once() {
    let buffer = Buffer::default();
    let display = ProgressDisplay::lines(Box::new(buffer.clone()));
    let sink = display.sink();
    let holder = WaitHolder {
        tenant: Some("chat-2".into()),
        ..WaitHolder::default()
    };
    sink(&blocked(Some(holder.clone()), 1));
    sink(&blocked(Some(holder.clone()), 1));
    sink(&blocked(Some(holder), 0));
    sink(&blocked(None, 0));
    let loading = Amount {
        done: 0,
        total: 24_000_000,
        unit: ProgressUnit::Bytes,
    };
    sink(&progress(ProgressPhase::Loading, 1_000, Some(loading), None));
    sink(&progress(ProgressPhase::Running, 0, None, None));
    sink(&progress(ProgressPhase::Starting, 5_000, None, None));
    sink(&Event::Lagged { skipped: 1 });
    display.finish();
    assert_eq!(
        buffer.text(),
        "blocked on test: write by client:chat-2 · 1 ahead · 41s left\n\
         blocked on test: write · 41s left\n\
         starting the daemon · 5s left\n"
    );
}

/// A live display draws the event's text, only blocked requests unless it
/// shows reads, and clears its line when finished.
#[test]
fn live_display_draws_until_finished() {
    let buffer = Buffer::default();
    let display = ProgressDisplay::start(Box::new(buffer.clone()), 80);
    display.sink()(&blocked(None, 1));
    wait_for_text(&buffer, |text| text.contains("blocked on test: write · 1 ahead · "));
    display.finish();
    let output = buffer.text();
    assert!(output.contains("blocked on test: write · 1 ahead · "), "{output}");
    assert!(output.contains(" left"), "{output}");
    assert!(output.ends_with(CLEAR), "{output:?}");
    let len = lock(&buffer.0).len();
    std::thread::sleep(TICK * 2);
    assert_eq!(lock(&buffer.0).len(), len);

    let buffer = Buffer::default();
    let display = ProgressDisplay::live(false, Box::new(buffer.clone()), 80);
    display.sink()(&progress(ProgressPhase::Running, 5_000, None, None));
    display.finish();
    assert_eq!(buffer.text(), "");
}

#[test]
fn the_starting_line_ends_when_connected() {
    let buffer = Buffer::default();
    let display = ProgressDisplay::start(Box::new(buffer.clone()), 80);
    display.sink()(&progress(ProgressPhase::Starting, 5_000, None, None));
    wait_for_text(&buffer, |text| text.contains("starting the daemon"));
    display.connected();
    wait_for_text(&buffer, |text| text.ends_with(CLEAR));
    let output = buffer.text();
    assert!(output.ends_with(CLEAR), "{output:?}");
    display.finish();
}
