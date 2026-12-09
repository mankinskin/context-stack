use std::time::Duration;

use context_api::{
    command::Command,
    types::{Input, SavePolicy},
};

use super::{CostCurve, defaults};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Load,
    Save,
    Resolve,
    Read,
    Search,
    Vertex,
    Render,
    Info,
    Inputs,
    List,
    New,
    Delete,
    Open,
    Close,
    Validate,
    Create,
    ReadCreate,
    Import,
    Export,
    ListLogs,
    GetLog,
    QueryLog,
    AnalyzeLog,
    SearchLogs,
    DeleteLog,
    DeleteLogs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Loading,
    Running,
    Resolving,
    Reading,
    Saving,
}

#[derive(Debug, Clone)]
pub(crate) enum WorkSize {
    Exact(f64),
    ReadInputs(Vec<ReadInputSize>),
    /// Suffix sums of admission-time input byte estimates, ending in zero.
    ResolveInputs(Vec<f64>),
    /// Input bytes for estimating the final file of a newly created graph.
    NewGraphSave(f64),
    /// Fallback when an existing graph's file size is unavailable.
    DefaultPrior(f64),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ReadInputSize {
    Chars(f64),
    /// File bytes are an upper bound on UTF-8 character count.
    FileByteUpperBound(u64),
}

impl WorkSize {
    fn units(&self, prior: f64) -> f64 {
        match self {
            Self::Exact(value) => value.max(0.0),
            Self::ReadInputs(values) => values.iter().map(|size| match size {
                ReadInputSize::Chars(chars) => *chars,
                ReadInputSize::FileByteUpperBound(bytes) => *bytes as f64,
            }).sum(),
            Self::ResolveInputs(suffix) => suffix.first().copied().unwrap_or(0.0),
            Self::NewGraphSave(bytes) => super::new_graph::estimate(*bytes),
            Self::DefaultPrior(count) => prior * count,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PhaseWork {
    pub(crate) phase: Phase,
    pub(crate) kind: Kind,
    pub(crate) size: WorkSize,
}

impl PhaseWork {
    pub(crate) fn sample_size(&self) -> f64 {
        let (_, _, prior) = defaults::parameters(self.kind);
        self.size.units(prior)
    }

    pub(crate) fn resolution_total(&self, input: usize, completed: u64, size: u64) -> f64 {
        let remaining = match &self.size {
            WorkSize::ResolveInputs(suffix) => suffix
                .get(input.saturating_add(1))
                .copied()
                .unwrap_or(0.0),
            _ => 0.0,
        };
        completed as f64 + size as f64 + remaining
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Work {
    pub(crate) phases: Vec<PhaseWork>,
    load_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct WorkContext {
    pub(crate) graph_loaded: bool,
    pub(crate) graph_bytes: Option<u64>,
    pub(crate) file_input_sizes: Vec<u64>,
    pub(crate) save_on_write: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Models {
    curves: std::collections::HashMap<Kind, CostCurve>,
}

impl Models {
    #[cfg(test)]
    pub(crate) fn sample_count(&self, kind: Kind) -> usize {
        self.curves.get(&kind).map_or(0, CostCurve::sample_count)
    }

    pub(crate) fn curve(&self, kind: Kind) -> CostCurve {
        self.curves.get(&kind).cloned().unwrap_or_else(|| {
            let (c, p, _) = defaults::parameters(kind);
            CostCurve::new(
                c,
                p,
                if kind == Kind::Read {
                    (1.0, 3.5)
                } else {
                    (0.0, 3.5)
                },
            )
        })
    }

    pub(crate) fn observe(&mut self, kind: Kind, size: f64, seconds: f64) {
        let (c, p, _) = defaults::parameters(kind);
        self.curves
            .entry(kind)
            .or_insert_with(|| {
                CostCurve::new(
                    c,
                    p,
                    if kind == Kind::Read {
                        (1.0, 3.5)
                    } else {
                        (0.0, 3.5)
                    },
                )
            })
            .observe(size, seconds);
    }

    fn estimate_phase(&self, phase: &PhaseWork) -> Duration {
        seconds_to_duration(self.predict_phase(phase))
    }

    pub(crate) fn predict_phase(&self, phase: &PhaseWork) -> f64 {
        let (_, _, prior) = defaults::parameters(phase.kind);
        if phase.kind == Kind::Read {
            if let WorkSize::ReadInputs(sizes) = &phase.size {
                let curve = self.curve(Kind::Read);
                return sizes.iter().map(|size| {
                    let units = match size {
                        ReadInputSize::Chars(chars) => *chars,
                        ReadInputSize::FileByteUpperBound(bytes) => *bytes as f64,
                    };
                    curve.predict(units)
                }).sum();
            }
        }
        let units = phase.size.units(prior);
        self.curve(phase.kind).predict(units)
    }
}

impl Work {
    pub(crate) fn single(phase: Phase, kind: Kind, size: f64) -> Self {
        Self {
            phases: vec![PhaseWork {
                phase,
                kind,
                size: WorkSize::Exact(size),
            }],
            load_bytes: None,
        }
    }

    pub(crate) fn lease(graph_loaded: bool, graph_bytes: u64) -> Self {
        let mut phases = Vec::with_capacity(if graph_loaded { 1 } else { 2 });
        if !graph_loaded {
            phases.extend(Self::load(false, graph_bytes).phases);
        }
        phases.push(PhaseWork {
            phase: Phase::Running,
            kind: Kind::Open,
            size: WorkSize::Exact(1.0),
        });
        Self { phases, load_bytes: Some(graph_bytes) }
    }

    pub(crate) fn load(graph_loaded: bool, graph_bytes: u64) -> Self {
        let phases = if graph_loaded {
            Vec::new()
        } else {
            vec![PhaseWork {
                phase: Phase::Loading,
                kind: Kind::Load,
                size: WorkSize::Exact(graph_bytes as f64),
            }]
        };
        Self { phases, load_bytes: Some(graph_bytes) }
    }

    pub(crate) fn for_command(command: &Command, file_bytes: u64) -> Self {
        Self::for_command_with_context(
            command,
            WorkContext {
                graph_loaded: false,
                graph_bytes: Some(file_bytes),
                file_input_sizes: Vec::new(),
                save_on_write: true,
            },
        )
    }

    pub(crate) fn for_command_with_context(command: &Command, context: WorkContext) -> Self {
        let mut phases = Vec::new();
        let needs_load = matches!(
            command,
            Command::Search { .. }
                | Command::Vertex { .. }
                | Command::Inputs { .. }
                | Command::Validate { .. }
                | Command::Render { .. }
                | Command::Export { .. }
                | Command::Read { .. }
                | Command::Save { .. }
        );
        if needs_load
            && !context.graph_loaded
            && let Some(bytes) = context.graph_bytes
        {
            phases.push(PhaseWork {
                phase: Phase::Loading,
                kind: Kind::Load,
                size: WorkSize::Exact(bytes as f64),
            });
        }

        let mut push = |phase, kind, size| phases.push(PhaseWork { phase, kind, size });
        match command {
            Command::Read { inputs, save, create, .. } => {
                let resolution = resolution_size(inputs, &context.file_input_sizes);
                let input_bytes = resolution.units(0.0);
                push(Phase::Resolving, Kind::Resolve, resolution);
                if *create && context.graph_bytes.is_none() {
                    push(Phase::Running, Kind::ReadCreate, WorkSize::Exact(1.0));
                }
                push(
                    Phase::Reading,
                    Kind::Read,
                    input_size(inputs, &context.file_input_sizes),
                );
                if save_wanted(*save, context.save_on_write) {
                    let size = if *create {
                        super::new_graph::save_size(
                            context.graph_loaded, context.graph_bytes, input_bytes,
                        )
                    } else {
                        graph_size(context.graph_bytes)
                    };
                    push(Phase::Saving, Kind::Save, size);
                }
            }
            Command::Create { inputs, .. } => {
                let resolution = resolution_size(inputs, &context.file_input_sizes);
                let input_bytes = resolution.units(0.0);
                push(Phase::Resolving, Kind::Resolve, resolution);
                push(Phase::Running, Kind::Create, WorkSize::Exact(1.0));
                push(
                    Phase::Reading,
                    Kind::Read,
                    input_size(inputs, &context.file_input_sizes),
                );
                push(
                    Phase::Saving,
                    Kind::Save,
                    WorkSize::NewGraphSave(input_bytes),
                );
            }
            Command::Save { .. } => {
                push(Phase::Saving, Kind::Save, graph_size(context.graph_bytes))
            }
            Command::Close { save, .. } => {
                push(Phase::Running, Kind::Close, WorkSize::Exact(1.0));
                if *save {
                    push(Phase::Saving, Kind::Save, graph_size(context.graph_bytes));
                }
            }
            Command::List => push(Phase::Running, Kind::List, WorkSize::Exact(1.0)),
            Command::New { .. } => push(Phase::Running, Kind::New, WorkSize::Exact(1.0)),
            Command::Info { .. } => push(Phase::Running, Kind::Info, WorkSize::Exact(1.0)),
            Command::Delete { .. } => push(Phase::Running, Kind::Delete, WorkSize::Exact(1.0)),
            Command::Search { query, .. } => push(
                Phase::Running,
                Kind::Search,
                WorkSize::Exact(query.chars().count() as f64),
            ),
            Command::Vertex { .. } => push(Phase::Running, Kind::Vertex, WorkSize::Exact(1.0)),
            Command::Inputs { .. } => push(Phase::Running, Kind::Inputs, WorkSize::Exact(1.0)),
            Command::Validate { .. } => push(
                Phase::Running,
                Kind::Validate,
                graph_size(context.graph_bytes),
            ),
            Command::Render { depth, .. } => push(
                Phase::Running,
                Kind::Render,
                WorkSize::Exact(depth.unwrap_or(1) as f64),
            ),
            Command::Export { .. } => push(
                Phase::Running,
                Kind::Export,
                graph_size(context.graph_bytes),
            ),
            Command::Import { data, .. } => {
                let bytes = match data {
                    context_api::types::ImportData::Native { base64 } => base64.len() as f64,
                    context_api::types::ImportData::InterchangeV3 { document } => {
                        document.len() as f64
                    }
                };
                push(Phase::Running, Kind::Import, WorkSize::Exact(bytes));
            }
            #[cfg(feature = "logs")]
            Command::ListLogs { .. } => push(Phase::Running, Kind::ListLogs, WorkSize::Exact(1.0)),
            #[cfg(feature = "logs")]
            Command::GetLog { .. } => push(Phase::Running, Kind::GetLog, WorkSize::Exact(1.0)),
            #[cfg(feature = "logs")]
            Command::QueryLog { query, .. } => push(
                Phase::Running,
                Kind::QueryLog,
                WorkSize::Exact(query.len() as f64),
            ),
            #[cfg(feature = "logs")]
            Command::AnalyzeLog { .. } => {
                push(Phase::Running, Kind::AnalyzeLog, WorkSize::Exact(1.0))
            }
            #[cfg(feature = "logs")]
            Command::SearchLogs { query, .. } => push(
                Phase::Running,
                Kind::SearchLogs,
                WorkSize::Exact(query.len() as f64),
            ),
            #[cfg(feature = "logs")]
            Command::DeleteLog { .. } => {
                push(Phase::Running, Kind::DeleteLog, WorkSize::Exact(1.0))
            }
            #[cfg(feature = "logs")]
            Command::DeleteLogs { .. } => {
                push(Phase::Running, Kind::DeleteLogs, WorkSize::Exact(1.0))
            }
        }
        Self {
            phases,
            load_bytes: if needs_load { context.graph_bytes } else { None },
        }
    }

    pub(crate) fn reconcile_load(&mut self, graph_loaded: bool) {
        let Some(bytes) = self.load_bytes else {
            return;
        };
        let has_load = self.phases.first().is_some_and(|phase| phase.phase == Phase::Loading);
        match (graph_loaded, has_load) {
            (true, true) => { self.phases.remove(0); }
            (false, false) => self.phases.insert(0, PhaseWork {
                phase: Phase::Loading,
                kind: Kind::Load,
                size: WorkSize::Exact(bytes as f64),
            }),
            _ => {}
        }
    }

    pub(crate) fn reconcile_read_create(&mut self, graph_loaded: bool, graph_bytes: Option<u64>) {
        self.phases
            .retain(|phase| phase.phase != Phase::Loading && phase.kind != Kind::ReadCreate);
        self.load_bytes = graph_bytes;
        if !graph_loaded && let Some(bytes) = graph_bytes {
            self.phases.insert(
                0,
                PhaseWork {
                    phase: Phase::Loading,
                    kind: Kind::Load,
                    size: WorkSize::Exact(bytes as f64),
                },
            );
        }
        if !graph_loaded && graph_bytes.is_none()
            && let Some(reading) = self.phases.iter().position(|phase| phase.kind == Kind::Read)
        {
            self.phases.insert(
                reading,
                PhaseWork {
                    phase: Phase::Running,
                    kind: Kind::ReadCreate,
                    size: WorkSize::Exact(1.0),
                },
            );
        }
        self.reconcile_create_save(graph_loaded, graph_bytes);
    }

    pub(crate) fn estimate(&self, models: &Models) -> Duration {
        self.phases.iter().fold(Duration::ZERO, |total, phase| {
            total.saturating_add(models.estimate_phase(phase))
        })
    }
}

fn input_size(inputs: &[Input], file_sizes: &[u64]) -> WorkSize {
    let mut files = file_sizes.iter();
    let sizes = inputs
        .iter()
        .map(|input| match input {
            Input::Text { text, .. } => ReadInputSize::Chars(text.chars().count() as f64),
            Input::File { .. } => ReadInputSize::FileByteUpperBound(
                *files.next().expect("each file input has a checked size"),
            ),
        })
        .collect();
    assert_eq!(files.next(), None, "file size hints match file inputs");
    WorkSize::ReadInputs(sizes)
}

fn resolution_size(inputs: &[Input], file_sizes: &[u64]) -> WorkSize {
    let mut files = file_sizes.iter();
    let mut suffix: Vec<f64> = inputs.iter().map(|input| match input {
        Input::Text { text, .. } => text.len() as f64,
        Input::File { .. } => *files.next().expect("each file input has a checked size") as f64,
    }).collect();
    assert_eq!(files.next(), None, "file size hints match file inputs");
    suffix.push(0.0);
    for i in (0..inputs.len()).rev() {
        suffix[i] += suffix[i + 1];
    }
    WorkSize::ResolveInputs(suffix)
}

pub(super) fn graph_size(bytes: Option<u64>) -> WorkSize {
    bytes.map_or(WorkSize::DefaultPrior(1.0), |bytes| {
        WorkSize::Exact(bytes as f64)
    })
}

fn save_wanted(policy: SavePolicy, save_on_write: bool) -> bool {
    match policy {
        SavePolicy::Now => true,
        SavePolicy::Defer => false,
        SavePolicy::Auto => save_on_write,
    }
}

pub(crate) fn seconds_to_duration(seconds: f64) -> Duration {
    assert!(!seconds.is_nan(), "work estimate became NaN");
    if seconds <= 0.0 {
        return Duration::ZERO;
    }
    Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX)
}
