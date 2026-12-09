use std::time::Instant;

use super::{
    CostCurve,
    Kind,
    Sample,
};

#[derive(Debug, Default)]
pub(super) struct Reading {
    items: Option<Vec<usize>>,
    done: usize,
    item: Option<Item>,
}

#[derive(Debug)]
struct Item {
    index: usize,
    size: usize,
    base_done: usize,
    started: Instant,
    credited_at: Instant,
    remaining_at_credit: f64,
}

impl Item {
    fn remaining(
        &self,
        now: Instant,
    ) -> f64 {
        (self.remaining_at_credit - now.saturating_duration_since(self.credited_at).as_secs_f64())
            .max(0.0)
    }

    fn sample(
        &self,
        now: Instant,
    ) -> Option<Sample> {
        Sample::new(
            Kind::Read,
            self.size as f64,
            now.saturating_duration_since(self.started),
        )
    }
}

impl Reading {
    pub(super) fn discover(
        mut self,
        items: &[(String, usize)],
    ) -> Self {
        if self.items.is_none() {
            self.items = Some(items.iter().map(|(_, size)| *size).collect());
        }
        self
    }

    pub(super) fn start_item(
        mut self,
        index: usize,
        curve: &CostCurve,
        now: Instant,
    ) -> (Self, Option<Sample>) {
        if self.item.as_ref().is_some_and(|item| index <= item.index) {
            return (self, None);
        }
        let Some(size) = self.items.as_ref().and_then(|items| items.get(index)).copied() else {
            return (self, None);
        };
        if size == 0 {
            return (self, None);
        }
        let sample = self.sample(now);
        self.item = Some(Item {
            index,
            size,
            base_done: self.done,
            started: now,
            credited_at: now,
            remaining_at_credit: curve.predict(size as f64),
        });
        (self, sample)
    }

    pub(super) fn credit(
        mut self,
        done: usize,
        curve: &CostCurve,
        now: Instant,
    ) -> Self {
        if let Some(item) = &mut self.item
            && done > self.done
        {
            self.done = done;
            let chars = done.saturating_sub(item.base_done).min(item.size);
            let prediction = curve.predict(item.size as f64) - curve.predict(chars as f64);
            let anchor = now.max(item.credited_at);
            item.remaining_at_credit = item.remaining(anchor).min(prediction.max(0.0));
            item.credited_at = anchor;
        }
        self
    }

    pub(super) fn sample(
        &self,
        now: Instant,
    ) -> Option<Sample> {
        self.item.as_ref().and_then(|item| item.sample(now))
    }

    pub(super) fn remaining(
        &self,
        curve: &CostCurve,
        now: Instant,
    ) -> Option<f64> {
        let items = self.items.as_ref()?;
        let (current, next) = self.item.as_ref()
            .map_or((0.0, 0), |item| (item.remaining(now), item.index + 1));
        let pending = items.iter().skip(next).map(|size| curve.predict(*size as f64));
        Some(current + pending.sum::<f64>())
    }
}
