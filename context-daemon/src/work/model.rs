use std::time::Duration;

use context_api::{
    command::Command,
    types::{
        Input,
        SavePolicy,
    },
};

use super::defaults;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Load,
    Save,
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
    Reading,
    Saving,
}

#[derive(Debug, Clone)]
pub(crate) enum WorkSize {
    Exact(f64),
    /// Chars of every sequence, exact since the host normalizes at admission.
    ReadInputs(Vec<f64>),
    /// Input size for estimating the final file of a newly created graph.
    NewGraphSave(f64),
    /// Fallback when an existing graph's file size is unavailable.
    DefaultPrior(f64),
}

impl WorkSize {
    fn units(&self, prior: f64) -> f64 {
        match self {
            Self::Exact(value) => value.max(0.0),
            Self::ReadInputs(values) => values.iter().sum(),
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
        self.size.units(defaults::parameters(self.kind).reference)
    }

    pub(super) fn read_inputs(&self) -> &[f64] {
        match &self.size {
            WorkSize::ReadInputs(inputs) => inputs,
            WorkSize::Exact(size) => std::slice::from_ref(size),
            _ => unreachable!("read work has exact input sizes"),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Work {
    pub(super) phases: Vec<PhaseWork>,
    pub(super) load_bytes: Option<u64>,
    pub(super) reader: Option<ReaderSlots>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ReaderSlots {
    pub(super) create: Option<usize>,
    pub(super) read: usize,
    pub(super) save: Option<usize>,
}

impl ReaderSlots {
    pub(super) fn new(
        prefix: usize,
        create: bool,
        save: bool,
    ) -> Self {
        let read = prefix + usize::from(create);
        Self {
            create: create.then_some(prefix),
            read,
            save: save.then_some(read + 1),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct WorkContext {
    pub(crate) graph_loaded: bool,
    pub(crate) graph_bytes: Option<u64>,
    pub(crate) save_on_write: bool,
}

pub(crate) fn needs_loaded_graph(command: &Command) -> bool {
    matches!(
        command,
        Command::Search { .. }
            | Command::Vertex { .. }
            | Command::Inputs { .. }
            | Command::Validate { .. }
            | Command::Render { .. }
            | Command::Export { .. }
            | Command::Read { .. }
            | Command::Save { .. }
    )
}

impl Work {
    #[cfg(test)]
    pub(crate) fn phases(&self) -> &[PhaseWork] {
        &self.phases
    }

    pub(crate) fn single(
        phase: Phase,
        kind: Kind,
        size: f64,
    ) -> Self {
        Self {
            phases: vec![PhaseWork {
                phase,
                kind,
                size: WorkSize::Exact(size),
            }],
            load_bytes: None,
            reader: if kind == Kind::Read {
                Some(ReaderSlots {
                    create: None,
                    read: 0,
                    save: None,
                })
            } else {
                None
            },
        }
    }

    pub(crate) fn lease(
        graph_loaded: bool,
        graph_bytes: u64,
    ) -> Self {
        let mut phases = Vec::with_capacity(if graph_loaded { 1 } else { 2 });
        if !graph_loaded {
            phases.extend(Self::load(false, graph_bytes).phases);
        }
        phases.push(PhaseWork {
            phase: Phase::Running,
            kind: Kind::Open,
            size: WorkSize::Exact(1.0),
        });
        Self {
            phases,
            load_bytes: Some(graph_bytes),
            reader: None,
        }
    }

    pub(crate) fn load(
        graph_loaded: bool,
        graph_bytes: u64,
    ) -> Self {
        let phases = if graph_loaded {
            Vec::new()
        } else {
            vec![load_phase(graph_bytes)]
        };
        Self {
            phases,
            load_bytes: Some(graph_bytes),
            reader: None,
        }
    }

    pub(crate) fn for_command(
        command: &Command,
        file_bytes: u64,
    ) -> Self {
        Self::for_command_with_context(
            command,
            WorkContext {
                graph_loaded: false,
                graph_bytes: Some(file_bytes),
                save_on_write: true,
            },
        )
    }

    pub(crate) fn for_command_with_context(
        command: &Command,
        context: WorkContext,
    ) -> Self {
        let mut phases = Vec::new();
        let needs_load = needs_loaded_graph(command);
        if needs_load
            && !context.graph_loaded
            && let Some(bytes) = context.graph_bytes
        {
            phases.push(load_phase(bytes));
        }

        let prefix = phases.len();
        let mut reader = None;
        let mut push = |phase, kind, size| phases.push(PhaseWork { phase, kind, size });
        match command {
            Command::Read { inputs, save, create, .. } => {
                let reading = input_size(inputs);
                let input_bytes = reading.units(0.0);
                let creates = *create && !context.graph_loaded && context.graph_bytes.is_none();
                let saves = save_wanted(*save, context.save_on_write);
                reader = Some(ReaderSlots::new(prefix, creates, saves));
                if creates {
                    push(Phase::Running, Kind::ReadCreate, WorkSize::Exact(1.0));
                }
                push(Phase::Reading, Kind::Read, reading);
                if saves {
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
                reader = Some(ReaderSlots::new(prefix, true, true));
                let reading = input_size(inputs);
                let input_bytes = reading.units(0.0);
                push(Phase::Running, Kind::Create, WorkSize::Exact(1.0));
                push(Phase::Reading, Kind::Read, reading);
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
            reader,
        }
    }

    pub(crate) fn reconcile_load(
        mut self,
        graph_loaded: bool,
    ) -> Self {
        let Some(bytes) = self.load_bytes else {
            return self;
        };
        let has_load = self.has_load();
        match (graph_loaded, has_load) {
            (true, true) => {
                self.phases.remove(0);
            }
            (false, false) => self.phases.insert(0, load_phase(bytes)),
            _ => {}
        }
        if graph_loaded == has_load {
            self.reader = self.reader.map(|slots| {
                ReaderSlots::new(
                    usize::from(!graph_loaded),
                    slots.create.is_some(),
                    slots.save.is_some(),
                )
            });
        }
        self
    }

    pub(super) fn has_load(&self) -> bool {
        self.phases.first().is_some_and(|phase| phase.kind == Kind::Load)
    }

    pub(crate) fn with_load(
        mut self,
        bytes: u64,
    ) -> Self {
        self.load_bytes = Some(bytes);
        if self.has_load() {
            self.phases[0] = load_phase(bytes);
        }
        self.reconcile_load(false)
    }
}

pub(super) fn load_phase(bytes: u64) -> PhaseWork {
    PhaseWork {
        phase: Phase::Loading,
        kind: Kind::Load,
        size: WorkSize::Exact(bytes as f64),
    }
}

fn input_size(inputs: &[Input]) -> WorkSize {
    WorkSize::ReadInputs(
        inputs
            .iter()
            .map(|input| match input {
                Input::Text { text, .. } => text.chars().count() as f64,
                // Rejected at admission; nothing to read.
                Input::File { .. } => 0.0,
            })
            .collect(),
    )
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
