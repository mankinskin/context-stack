//! Per-graph work estimates and per-request progress tracking.

mod curve;
mod defaults;
mod model;
mod new_graph;
mod tracker;

pub(crate) use curve::CostCurve;
pub(crate) use model::{Kind, Models, Phase, Work, WorkContext};
pub(crate) use tracker::WorkTracker;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod resolution_tests;
#[cfg(test)]
mod live_resolution_tests;
#[cfg(test)]
mod new_graph_tests;
