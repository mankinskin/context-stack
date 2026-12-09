//! Per-graph work estimates and per-request progress tracking.

mod curve;
mod defaults;
mod model;
mod new_graph;
mod tracker;

pub(crate) use curve::CostCurve;
pub(crate) use model::{
    Kind,
    Models,
    Phase,
    Work,
    WorkContext,
    needs_loaded_graph,
};
pub(crate) use tracker::WorkTracker;

#[cfg(test)]
mod tests;
