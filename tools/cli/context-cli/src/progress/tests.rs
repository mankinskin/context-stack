use context_api::{
    Eta,
    ProgressPhase,
    ProgressSnapshot,
    WaitHolder,
    WaitReason,
};

use super::{
    line::{
        number,
        shorten_middle,
    },
    *,
};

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
            "⠹ notes.txt  [##########----------]  52%  260 000/500 000 chars  2m 10s  ETA 2m 05s",
        ),
        (
            reading((0, 1), "notes.txt", 0, 500_000, 12, Eta::Estimating),
            '⠋',
            "⠋ notes.txt  [--------------------]   0%  0/500 000 chars  12s  ETA estimating…",
        ),
        (
            reading((1, 5), "chapter-02.txt", 121_000, 400_000, 100, eta(241)),
            '⠸',
            "⠸ 2/5 chapter-02.txt  [######-------------]  30%  121 000/400 000 chars  1m 40s  ETA 4m 01s",
        ),
        (
            reading((2, 5), "chapter-03.txt", 196_400, 400_000, 182, Eta::Stalled),
            '⠼',
            "⠼ 3/5 chapter-03.txt  [#########----------]  49%  196 400/400 000 chars  3m 02s  ETA ?",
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
        let line = render_line(snapshot, '⠋', 90);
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
        "⠹ notes.txt  [####----]  52%  260 000/500 000 chars  2m 10s  ETA 2m 05s"
    );
    assert_eq!(lines[4], "⠴ saving graph…  400 000 chars  6m 18s");
    let lines: Vec<_> = examples()
        .iter()
        .map(|(snapshot, spinner, _)| render_line(snapshot, *spinner, 40))
        .collect();
    assert_eq!(lines[0], "⠹ notes.txt  52%  2m 10s  ETA 2m 05s");
    assert_eq!(lines[1], "⠋ notes.txt  0%  12s  ETA estimating…");
    assert_eq!(lines[2], "⠸ 2/5 chapter-02.txt 30% ETA 4m 01s");
    assert_eq!(lines[3], "⠼ 3/5 chapter-03.txt  49%  3m 02s  ETA ?");
    assert_eq!(lines[5], "⠦ finishing…  400 000 chars  6m 18s");
    let long = reading((1, 5), "a-very-long-chapter-name-02.txt", 121_000, 400_000, 100, eta(241));
    assert_eq!(render_line(&long, '⠹', 40), "⠹ 2/5 a-…02.txt  30%  1m 40s  ETA 4m 01s");
    assert_eq!(render_line(&long, '⠹', 30), "⠹ 2/5 a-…02.txt 30% ETA 4m 01s");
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
    assert_eq!(context_api::display::duration_text(Duration::from_secs(3_900)), "1h 05m 00s");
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
    // A counting-down estimate is the same wait.
    sink(&wait(WaitReason::WriterQueue, None, 1, Some(4_000)));
    sink(&wait(WaitReason::WriterQueue, None, 1, Some(3_000)));
    // A new position is a new wait.
    sink(&wait(WaitReason::WriterQueue, None, 0, Some(2_000)));
    sink(&Event::WaitEnd { request_id: Some(1), graph: "test".into() });
    display.finish();
    let output = String::from_utf8(lock(&buffer.0).clone()).unwrap();
    assert_eq!(
        output,
        "waiting for test: write, 1 ahead\nwaiting for test: write (5s left), 1 ahead\nwaiting for test: write (2s left)\n"
    );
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
