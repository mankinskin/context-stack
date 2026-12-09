use std::{
    borrow::Cow,
    collections::HashMap,
    time::Duration,
};

use super::{
    CostCurve,
    Kind,
    defaults,
    model::{
        PhaseWork,
        WorkSize,
    },
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Sample {
    pub(crate) kind: Kind,
    pub(crate) size: f64,
    pub(crate) elapsed: Duration,
}

impl Sample {
    pub(crate) fn new(
        kind: Kind,
        size: f64,
        elapsed: Duration,
    ) -> Option<Self> {
        (size.is_finite() && size > 0.0 && !elapsed.is_zero())
            .then_some(Self { kind, size, elapsed })
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Models {
    curves: HashMap<Kind, CostCurve>,
}

impl Models {
    #[cfg(test)]
    pub(crate) fn sample_count(
        &self,
        kind: Kind,
    ) -> usize {
        self.curves.get(&kind).map_or(0, CostCurve::sample_count)
    }

    pub(crate) fn curve(
        &self,
        kind: Kind,
    ) -> Cow<'_, CostCurve> {
        self.curves.get(&kind).map_or_else(
            || Cow::Owned(defaults::parameters(kind).curve()),
            Cow::Borrowed,
        )
    }

    pub(crate) fn train(&mut self,
        samples: impl IntoIterator<Item = Sample>,
    ) {
        for Sample { kind, size, elapsed } in samples {
            if Sample::new(kind, size, elapsed).is_some() {
                let curve = self.curves.remove(&kind)
                    .unwrap_or_else(|| defaults::parameters(kind).curve());
                self.curves.insert(kind, curve.fitted(size, elapsed.as_secs_f64()));
            }
        }
    }

    pub(crate) fn predict_phase(
        &self,
        phase: &PhaseWork,
    ) -> f64 {
        let curve = self.curve(phase.kind);
        if let (Kind::Read, WorkSize::ReadInputs(sizes)) = (phase.kind, &phase.size) {
            return sizes.iter().map(|size| curve.predict(size.units())).sum();
        }
        curve.predict(phase.sample_size())
    }
}
