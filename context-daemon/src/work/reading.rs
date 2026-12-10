use std::time::Instant;

use super::{
    CostCurve,
    Kind,
    Sample,
};

#[derive(Debug, Default)]
pub(super) struct Reading {
    next: usize,
    item: Option<Item>,
}

#[derive(Debug)]
struct Item {
    index: usize,
    size: usize,
    done: usize,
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
    pub(super) fn amount(
        &self,
        items: &[f64],
    ) -> (u64, u64, Option<usize>) {
        let index = self.item.as_ref().map(|item| item.index);
        let done = items[..index.unwrap_or(self.next)].iter().sum::<f64>() as u64
            + self.item.as_ref().map_or(0, |item| item.done as u64);
        let total = items.iter().sum::<f64>() as u64;
        let item = index.or_else(|| {
            items.iter().enumerate().skip(self.next)
                .find_map(|(index, size)| (*size > 0.0).then_some(index))
        });
        (done, total, item)
    }

    pub(super) fn start_item(
        &mut self,
        index: usize,
        items: &[f64],
        curve: &CostCurve,
        now: Instant,
    ) -> Option<Sample> {
        let size = *items.get(index)? as usize;
        if index < self.next || size == 0 {
            return None;
        }
        let sample = self.sample(now);
        self.next = index + 1;
        self.item = Some(Item {
            index,
            size,
            done: 0,
            started: now,
            credited_at: now,
            remaining_at_credit: curve.predict(size as f64),
        });
        sample
    }

    pub(super) fn credit(
        &mut self,
        index: usize,
        done: usize,
        curve: &CostCurve,
        now: Instant,
    ) {
        if let Some(item) = &mut self.item
            && index == item.index
        {
            let done = done.min(item.size);
            if done <= item.done {
                return;
            }
            item.done = done;
            let prediction = curve.predict(item.size as f64) - curve.predict(item.done as f64);
            let anchor = now.max(item.credited_at);
            item.remaining_at_credit = item.remaining(anchor).min(prediction.max(0.0));
            item.credited_at = anchor;
        }
    }

    pub(super) fn end_item(
        &mut self,
        index: usize,
        now: Instant,
    ) -> Option<Sample> {
        if self.item.as_ref().is_some_and(|item| item.index == index) {
            return self.item.take().and_then(|item| item.sample(now));
        }
        None
    }

    pub(super) fn sample(
        &self,
        now: Instant,
    ) -> Option<Sample> {
        self.item.as_ref().and_then(|item| item.sample(now))
    }

    pub(super) fn remaining(
        &self,
        items: &[f64],
        curve: &CostCurve,
        now: Instant,
    ) -> f64 {
        let current = self.item.as_ref().map_or(0.0, |item| item.remaining(now));
        let pending = items.iter().skip(self.next).map(|&size| curve.predict(size));
        current + pending.sum::<f64>()
    }
}
