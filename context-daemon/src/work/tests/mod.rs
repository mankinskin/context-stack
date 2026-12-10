mod curve;
mod new_graph;
mod plan;
mod tracker;
mod transition;

use std::time::Duration;

use super::{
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
