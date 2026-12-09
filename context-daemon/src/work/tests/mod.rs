mod curve;
mod live_resolution;
mod new_graph;
mod plan;
mod resolution;
mod tracker;
mod transition;

use std::time::{
    Duration,
    Instant,
};

use crate::{
    host::work_tracker::WorkTracker,
    ops::read::ReadSignal,
};

use super::{
    Event,
    Kind,
    Models,
    Sample,
};

fn train(
    models: &mut Models,
    kind: Kind,
    size: f64,
    seconds: f64,
) {
    models.train(Sample::new(kind, size, Duration::from_secs_f64(seconds)));
}

fn signal(
    tracker: &mut WorkTracker,
    signal: &ReadSignal,
    now: Instant,
) {
    tracker.update(Event::Read(signal), now);
}
