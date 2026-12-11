//! Per-graph work estimates and per-request progress tracking.

mod curve;
mod defaults;
mod model;
mod models;
mod new_graph;
mod reading;
mod tracker;
mod transition;

pub(crate) use curve::CostCurve;
pub(crate) use model::{
    Kind,
    Phase,
    Work,
    WorkContext,
    needs_loaded_graph,
};
pub(crate) use models::{
    Models,
    Sample,
};
pub(crate) use tracker::WorkTracker;
pub(crate) use transition::{
    Event,
    Fixed,
    Progress,
    apply,
    loading_remaining,
    remaining,
    start,
};

#[cfg(test)]
mod tests;
