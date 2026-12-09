use std::time::Instant;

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
    let kinds = |tracker: &WorkTracker| -> Vec<Kind> {
        tracker.work().phases().iter().map(|phase| phase.kind).collect()
    };
    let planned = kinds(&tracker);
    assert_eq!(planned, [Kind::Load, Kind::Read]);

    tracker.reconcile_read_create(false, None);
    assert_eq!(kinds(&tracker), planned);
    assert_eq!(tracker.current_phase(), Some(Phase::Reading));
    tracker.update(Event::Read(&ReadSignal::Items { items: vec![] }), now);
    tracker.reconcile_read_create(false, None);
    assert_eq!(kinds(&tracker), planned);
}
