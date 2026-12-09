use super::model::{Kind, Work, WorkSize, graph_size};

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

pub(super) fn save_size(loaded: bool, graph_bytes: Option<u64>, input_bytes: f64) -> WorkSize {
    if graph_bytes.is_some() || loaded {
        graph_size(graph_bytes)
    } else {
        WorkSize::NewGraphSave(input_bytes)
    }
}

impl Work {
    pub(crate) fn reconcile_create_save(&mut self, loaded: bool, graph_bytes: Option<u64>) {
        let Some(input_bytes) = self
            .phases
            .iter()
            .find(|phase| phase.kind == Kind::Resolve)
            .map(|phase| phase.sample_size())
        else {
            return;
        };
        if let Some(saving) = self
            .phases
            .iter_mut()
            .find(|phase| phase.kind == Kind::Save)
        {
            saving.size = save_size(loaded, graph_bytes, input_bytes);
        }
    }

    pub(crate) fn resolved_save(&mut self, bytes: u64) {
        if let Some(saving) = self
            .phases
            .iter_mut()
            .find(|phase| phase.kind == Kind::Save)
            && let WorkSize::NewGraphSave(input_bytes) = &mut saving.size
        {
            *input_bytes = bytes as f64;
        }
    }
}
