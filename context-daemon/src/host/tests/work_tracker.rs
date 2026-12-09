use std::time::{
    Duration,
    Instant,
};

use context_api::{
    command::Command,
    types::SavePolicy,
};

use crate::{
    host::work_tracker::WorkTracker,
    ops::read::ReadSignal,
    work::{
        Event,
        Kind,
        Models,
        Phase,
        Work,
        WorkContext,
    },
};

#[test]
fn read_create_plan_can_be_replaced_only_before_progress() {
    let work = Work::for_command_with_context(
        &Command::Read {
            graph: "g".into(),
            inputs: vec![],
            split: Default::default(),
            create: true,
            save: SavePolicy::Defer,
            steps: false,
        },
        WorkContext::default(),
    );
    let now = Instant::now();
    let mut tracker = WorkTracker::new(work, now, Models::default());
    tracker.reconcile_read_create(false, Some(128));
    assert_eq!(tracker.current_phase(), Some(Phase::Loading));
    tracker.load_ready(None, now);
    tracker.update(Event::Read(&ReadSignal::Resolving), now);

    tracker.reconcile_read_create(false, None);
    let resolved = ReadSignal::Resolved { bytes: 4 };
    let finished_at = now + Duration::from_secs(1);
    tracker.update(Event::Read(&resolved), finished_at);
    assert_eq!(tracker.current_phase(), Some(Phase::Reading));

    tracker.reconcile_read_create(false, None);
    let samples = tracker.finish(finished_at, true);
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0].kind, Kind::Resolve);
}
