use super::{
    CostCurve,
    Kind,
};

/// Rough bootstrap parameters from phase measurements; see the step 4.2
/// results for boundaries, units, holdouts, and limitations. The unknown-size
/// priors are still unmeasured.
/// The live per-item tracker stayed within 82% relative error while at least
/// one second remained, and within one second absolute near completion; this
/// is a fixture bound, not a guarantee for future reads.
pub(super) struct Defaults {
    pub(super) c: f64,
    pub(super) p: f64,
    pub(super) bounds: (f64, f64),
    pub(super) reference: f64,
}

impl Defaults {
    pub(super) fn curve(&self) -> CostCurve {
        CostCurve::new(self.c, self.p, self.bounds)
    }
}

pub(super) fn parameters(kind: Kind) -> Defaults {
    let (c, p): (f64, f64) = match kind {
        Kind::Validate => (4.88785e-7, 0.88008),
        Kind::Export => (5.24170e-7, 0.91102),
        // The current import phase includes parsing, graph creation and saves.
        Kind::Import => (4.22660e-5, 0.65041),
        Kind::Load => (3.98632e-7, 0.94823),
        Kind::Save => (2.22088e-4, 0.31275),
        Kind::Resolve => (1.00675e-6, 0.631453),
        Kind::Read => (2.0794e-4, 1.0),
        Kind::Search => (3.15857e-4, 0.0),
        Kind::Vertex => (3.06074e-4, 0.0),
        Kind::Render => (2.87439e-4, 0.0),
        Kind::Info => (2.06503e-4, 0.0),
        Kind::Inputs => (1.90475e-4, 0.0),
        Kind::List => (3.23629e-4, 0.0),
        Kind::New => (3.39211e-3, 0.0),
        Kind::Delete => (3.71734e-4, 0.0),
        Kind::Open => (4.944e-6, 0.0),
        Kind::Close => (3.02365e-5, 0.0),
        Kind::Create => (1.19294e-4, 0.0),
        Kind::ReadCreate => (2.68806e-3, 0.0),
        Kind::ListLogs => (1.80230e-3, 0.0),
        Kind::GetLog => (5.84847e-4, 0.0),
        Kind::QueryLog => (3.47124e-3, 0.0),
        Kind::AnalyzeLog => (5.81896e-4, 0.0),
        Kind::SearchLogs => (9.64575e-3, 0.0),
        Kind::DeleteLog => (3.06407e-4, 0.0),
        Kind::DeleteLogs => (3.31238e-4, 0.0),
    };
    let reference_workload_size = match kind {
        Kind::Read => 1_000_000.0,
        Kind::Load | Kind::Save | Kind::Resolve | Kind::Export | Kind::Import | Kind::Create => 1_000_000.0,
        Kind::Search | Kind::QueryLog | Kind::SearchLogs => 32.0,
        Kind::Render => 4.0,
        Kind::List => 100.0,
        _ => 1.0,
    };
    Defaults {
        c,
        p,
        bounds: if kind == Kind::Read {
            (1.0, 3.5)
        } else {
            (0.0, 3.5)
        },
        reference: reference_workload_size,
    }
}

#[cfg(test)]
#[test]
fn measured_bootstraps_are_in_scale_on_fixture_holdout() {
    let models = super::Models::default();
    for (kind, size, observed) in [
        (Kind::Load, 12_273.0, 0.001525),
        (Kind::Save, 12_273.0, 0.003753),
        (Kind::New, 1.0, 0.003291),
        (Kind::Create, 1.0, 0.000126),
        (Kind::ReadCreate, 1.0, 0.002809),
    ] {
        let estimate = models.curve(kind).predict(size);
        assert!(
            (observed / 2.1..=observed * 2.1).contains(&estimate),
            "{kind:?}: {estimate}s for measured {observed}s"
        );
    }
}
