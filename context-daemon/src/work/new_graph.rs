use super::model::{
    Kind,
    Phase,
    PhaseWork,
    ReaderSlots,
    Work,
    WorkSize,
    graph_size,
    load_phase,
};

// Provisional bootstrap: split-none fixture graphs with 147–9,408 request
// bytes gave 17.2038 saved bytes per input byte; holdout errors reached 282%.
// The 211-byte empty-input floor is unmeasured and not a size bound.
const SAVE_BYTES_PER_INPUT_BYTE: f64 = 17.2038;
const EMPTY_GRAPH_BYTES: f64 = 211.0;

pub(super) fn estimate(input_bytes: f64) -> f64 {
    (input_bytes * SAVE_BYTES_PER_INPUT_BYTE)
        .max(EMPTY_GRAPH_BYTES)
        .min(u64::MAX as f64)
}

pub(super) fn save_size(
    loaded: bool,
    graph_bytes: Option<u64>,
    input_bytes: f64,
) -> WorkSize {
    if graph_bytes.is_some() || loaded {
        graph_size(graph_bytes)
    } else {
        WorkSize::NewGraphSave(input_bytes)
    }
}

impl Work {
    pub(crate) fn reconcile_read_create(
        &self,
        graph_loaded: bool,
        graph_bytes: Option<u64>,
    ) -> Self {
        let Some(slots) = self.reader else {
            return self.clone();
        };
        let Some(resolve) = slots.resolve.and_then(|index| self.phases.get(index)) else {
            return self.clone();
        };
        let mut phases = Vec::new();
        if !graph_loaded
            && let Some(bytes) = graph_bytes
        {
            phases.push(load_phase(bytes));
        }
        let creates = !graph_loaded && graph_bytes.is_none();
        let reader = ReaderSlots::new(phases.len(), creates, slots.save.is_some());
        phases.push(resolve.clone());
        if creates {
            phases.push(PhaseWork {
                phase: Phase::Running,
                kind: Kind::ReadCreate,
                size: WorkSize::Exact(1.0),
            });
        }
        phases.push(self.phases[slots.read].clone());
        if let Some(save) = slots.save {
            let mut saving = self.phases[save].clone();
            saving.size = save_size(graph_loaded, graph_bytes, resolve.sample_size());
            phases.push(saving);
        }
        Self {
            phases,
            load_bytes: graph_bytes,
            reader: Some(reader),
        }
    }
}
