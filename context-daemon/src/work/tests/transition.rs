use std::time::{
    Duration,
    Instant,
};

use context_api::{
    command::Command,
    types::{
        Input,
        SavePolicy,
    },
};

use crate::{
    host::work_tracker::WorkTracker,
    ops::read::ReadSignal,
};

use super::super::{
    Event,
    Fixed,
    Kind,
    Models,
    Phase,
    Progress,
    Sample,
    Work,
    WorkContext,
    apply,
    remaining,
    start,
};
use super::{
    signal,
    train,
};

struct Run {
    work: Work,
    models: Models,
    progress: Progress,
    start: Instant,
}

impl Run {
    fn new(work: Work) -> Self {
        let at = Instant::now();
        let progress = start(&work, at);
        Self { work, models: Models::default(), progress, start: at }
    }

    fn event(
        &mut self,
        seconds: u64,
        event: Event<'_>,
    ) -> Vec<Sample> {
        let (progress, samples) = apply(
            &self.work,
            std::mem::take(&mut self.progress),
            &self.models,
            event,
            self.start + Duration::from_secs(seconds),
        );
        self.progress = progress;
        samples
    }

    fn remaining(
        &self,
        seconds: u64,
    ) -> Duration {
        remaining(
            &self.work,
            &self.progress,
            &self.models,
            self.start + Duration::from_secs(seconds),
        )
    }

    fn kind(&self) -> Option<Kind> {
        self.progress.current(&self.work).map(|phase| phase.kind)
    }
}

fn read_plan(
    create: bool,
    save: SavePolicy,
) -> Work {
    Work::for_command_with_context(
        &Command::Read {
            graph: "g".into(),
            inputs: vec![Input::Text { text: "text".into(), label: None }],
            split: Default::default(),
            create,
            save,
            steps: false,
        },
        WorkContext::default(),
    )
}

fn complete(phase: Fixed) -> Event<'static> {
    Event::CompleteFixed { phase, size: None, elapsed: Duration::from_secs(1) }
}

#[test]
fn loader_and_waiter_advance_once_only_the_loader_measures() {
    for loader in [true, false] {
        let mut run = Run::new(Work::lease(false, 128));
        let measured = loader.then_some((128, Duration::from_secs(2)));
        assert_eq!(run.kind(), Some(Kind::Load));
        assert!(run.event(1, Event::BeginFixed(Fixed::Open)).is_empty());
        assert_eq!(run.kind(), Some(Kind::Load));
        let samples = run.event(2, Event::LoadReady { measured });
        let expected = if loader {
            Sample::new(Kind::Load, 128.0, Duration::from_secs(2))
        } else {
            None
        };
        assert_eq!(samples, expected.into_iter().collect::<Vec<_>>());
        assert_eq!(run.kind(), Some(Kind::Open));
        assert!(run.event(3, Event::LoadReady { measured }).is_empty());
        assert_eq!(run.kind(), Some(Kind::Open));

        train(&mut run.models, Kind::Open, 1.0, 10.0);
        let waiting = run.remaining(8);
        assert_eq!(run.remaining(2), waiting);
        run.event(8, Event::BeginFixed(Fixed::Open));
        let begun = run.remaining(8);
        assert_eq!(begun, waiting);
        let before_duplicate = run.remaining(9);
        assert!(before_duplicate < begun);
        run.event(9, Event::BeginFixed(Fixed::Open));
        assert_eq!(run.remaining(9), before_duplicate);
        assert_eq!(run.event(10, complete(Fixed::Open))[0].kind, Kind::Open);
        assert!(run.event(11, complete(Fixed::Open)).is_empty());
        assert_eq!(run.kind(), None);
    }
}

#[test]
fn reader_transitions_use_slots_even_with_repeated_running_labels() {
    let mut work = read_plan(true, SavePolicy::Defer);
    work.phases[2].phase = Phase::Running;
    let mut run = Run::new(work);
    train(&mut run.models, Kind::Read, 4.0, 10.0);
    let resolving = ReadSignal::Resolving;
    let resolved = ReadSignal::Resolved { bytes: 4 };
    let created = ReadSignal::Created;
    let items = ReadSignal::Items { items: vec![("one".into(), 4)] };
    let item = ReadSignal::Item { index: 0 };
    run.event(0, Event::Read(&resolving));
    run.event(1, Event::Read(&resolving));
    let resolve = run.event(1, Event::Read(&resolved));
    assert_eq!(
        resolve,
        Sample::new(Kind::Resolve, 4.0, Duration::from_secs(1)).into_iter().collect::<Vec<_>>(),
    );
    assert_eq!(run.kind(), Some(Kind::ReadCreate));
    assert!(run.event(2, Event::Read(&resolved)).is_empty());
    assert_eq!(run.event(3, Event::Read(&created))[0].kind, Kind::ReadCreate);
    assert_eq!(run.kind(), Some(Kind::Read));
    assert!(run.event(4, Event::Read(&created)).is_empty());
    run.event(4, Event::Read(&items));
    run.event(4, Event::Read(&item));
    let before = run.remaining(5);
    assert!(run.event(5, Event::Read(&item)).is_empty());
    assert_eq!(run.remaining(5), before);
    let chars = ReadSignal::Chars { done: 3 };
    run.event(5, Event::Read(&chars));
    assert!(run.remaining(5) < before);
    assert_eq!(run.kind(), Some(Kind::Read));
    let samples = run.event(6, Event::Finish);
    assert_eq!(samples[0].kind, Kind::Read);
    assert!(run.event(7, Event::Finish).is_empty());
    assert!(run.event(8, Event::Read(&created)).is_empty());
    assert_eq!(run.remaining(8), Duration::ZERO);
}

#[test]
fn close_with_save_skips_close_and_only_save_completes() {
    let mut run = Run::new(Work::for_command(
        &Command::Close { graph: "g".into(), save: true },
        128,
    ));
    train(&mut run.models, Kind::Save, 128.0, 10.0);
    assert_eq!(run.kind(), Some(Kind::Close));
    assert!(run.event(1, Event::CloseSaving).is_empty());
    let before_duplicate = run.remaining(2);
    assert!(run.event(2, Event::CloseSaving).is_empty());
    assert_eq!(run.remaining(2), before_duplicate);
    assert!(run.event(2, complete(Fixed::Close)).is_empty());
    assert_eq!(run.kind(), Some(Kind::Save));
    assert_eq!(run.event(3, complete(Fixed::Save))[0].kind, Kind::Save);
    assert!(run.event(4, complete(Fixed::Save)).is_empty());
    assert_eq!(run.remaining(4), Duration::ZERO);
}

#[test]
fn explicit_save_completes_once_after_readiness() {
    let mut run = Run::new(Work::for_command(&Command::Save { graph: "g".into() }, 128));
    assert!(run.event(1, complete(Fixed::Save)).is_empty());
    run.event(1, Event::LoadReady { measured: None });
    assert!(run.event(2, complete(Fixed::Save)).is_empty());
    run.event(2, Event::BeginFixed(Fixed::Save));
    let elapsed = Duration::from_secs(1);
    let samples = run.event(3, Event::CompleteFixed {
        phase: Fixed::Save,
        size: Some(256.0),
        elapsed,
    });
    assert_eq!(&samples, &[Sample { kind: Kind::Save, size: 256.0, elapsed }]);
    assert!(run.event(4, complete(Fixed::Save)).is_empty());
    assert!(run.event(5, Event::Finish).is_empty());
    assert_eq!(run.remaining(5), Duration::ZERO);
}

#[test]
fn resolve_credit_and_elapsed_time_do_not_increase_eta_at_fixed_total() {
    let mut run = Run::new(read_plan(false, SavePolicy::Defer));
    train(&mut run.models, Kind::Resolve, 20_000.0, 2.0);
    run.event(0, Event::Read(&ReadSignal::Resolving));
    let progress = |copied| ReadSignal::ResolutionProgress {
        input: 0,
        completed: 0,
        size: 20_000,
        copied,
    };
    run.event(1, Event::Read(&progress(5_000)));
    let credited = run.remaining(1);
    assert!(run.remaining(30) <= credited);
    let before = run.remaining(30);
    run.event(30, Event::Read(&progress(6_000)));
    assert!(run.remaining(30) < before);
    let before_duplicate = run.remaining(31);
    run.event(31, Event::Read(&progress(5_000)));
    assert_eq!(run.remaining(31), before_duplicate);
}

#[test]
fn finish_without_saving_flushes_last_item_only_on_success() {
    for success in [true, false] {
        let work = read_plan(false, SavePolicy::Now);
        let start = Instant::now();
        let mut tracker = WorkTracker::new(work, start, Models::default());
        signal(&mut tracker, &ReadSignal::Resolving, start);
        let at = start + Duration::from_secs(1);
        signal(&mut tracker, &ReadSignal::Resolved { bytes: 4 }, at);
        signal(&mut tracker, &ReadSignal::Items { items: vec![("item".into(), 4)] }, at);
        signal(&mut tracker, &ReadSignal::Item { index: 0 }, at);
        let end = at + Duration::from_secs(1);
        signal(&mut tracker, &ReadSignal::Chars { done: 4 }, end);
        let samples = tracker.finish(end, success);
        let kinds: Vec<_> = samples.into_iter().map(|sample| sample.kind).collect();
        assert_eq!(kinds, if success { vec![Kind::Resolve, Kind::Read] } else { vec![] });
        assert!(tracker.finish(end, true).is_empty());
        assert_eq!(tracker.remaining(end), Duration::ZERO);
    }
}

#[test]
fn read_samples_do_not_recalibrate_the_current_request() {
    let work = Work::single(Phase::Reading, Kind::Read, 200.0);
    let start = Instant::now();
    let mut models = Models::default();
    train(&mut models, Kind::Read, 100.0, 1.0);
    let mut tracker = WorkTracker::new(work, start, models.clone());
    signal(
        &mut tracker,
        &ReadSignal::Items { items: vec![("first".into(), 100), ("second".into(), 100)] },
        start,
    );
    signal(&mut tracker, &ReadSignal::Item { index: 0 }, start);
    let next = start + Duration::from_secs(5);
    let pending_second = tracker.remaining(next);
    signal(&mut tracker, &ReadSignal::Item { index: 1 }, next);
    assert_eq!(tracker.remaining(next), pending_second);
    let end = next + Duration::from_secs(5);
    signal(&mut tracker, &ReadSignal::Saving, end);
    signal(&mut tracker, &ReadSignal::Saving, end + Duration::from_secs(1));
    let samples = tracker.finish(end + Duration::from_secs(1), true);
    assert_eq!(samples.len(), 2);
    assert_eq!(models.sample_count(Kind::Read), 1);
    models.train(samples);
    assert_eq!(models.sample_count(Kind::Read), 3);
}
