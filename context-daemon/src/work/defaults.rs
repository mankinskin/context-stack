use super::{
    CostCurve,
    Kind,
};

/// Rough bootstrap from phase measurements on oracle fixtures in a debug build;
/// see 03 §5; not a calibration.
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
        Kind::Validate => (4.9e-7, 0.88),
        Kind::Export => (5.2e-7, 0.91),
        // The current import phase includes parsing, graph creation and saves.
        Kind::Import => (4.2e-5, 0.65),
        Kind::Load => (4.0e-7, 0.95),
        Kind::Save => (2.2e-4, 0.31),
        Kind::Resolve => (1.0e-6, 0.63),
        Kind::Read => (2.1e-4, 1.0),
        Kind::Search => (3.2e-4, 0.0),
        Kind::Vertex => (3.1e-4, 0.0),
        Kind::Render => (2.9e-4, 0.0),
        Kind::Info => (2.1e-4, 0.0),
        Kind::Inputs => (1.9e-4, 0.0),
        Kind::List => (3.2e-4, 0.0),
        Kind::New => (3.4e-3, 0.0),
        Kind::Delete => (3.7e-4, 0.0),
        Kind::Open => (4.9e-6, 0.0),
        Kind::Close => (3.0e-5, 0.0),
        Kind::Create => (1.2e-4, 0.0),
        Kind::ReadCreate => (2.7e-3, 0.0),
        Kind::ListLogs => (1.8e-3, 0.0),
        Kind::GetLog => (5.8e-4, 0.0),
        Kind::QueryLog => (3.5e-3, 0.0),
        Kind::AnalyzeLog => (5.8e-4, 0.0),
        Kind::SearchLogs => (9.6e-3, 0.0),
        Kind::DeleteLog => (3.1e-4, 0.0),
        Kind::DeleteLogs => (3.3e-4, 0.0),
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

