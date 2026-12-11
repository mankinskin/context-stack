use std::collections::VecDeque;

const MAX_SAMPLES: usize = 256;

/// Power-law model `time = c * size^p`, shared by every work kind.
#[derive(Debug, Clone)]
pub(crate) struct CostCurve {
    pub(crate) c: f64,
    pub(crate) p: f64,
    samples: VecDeque<(f64, f64)>,
    bounds: (f64, f64),
}

impl CostCurve {
    pub(crate) fn new(c: f64, p: f64, bounds: (f64, f64)) -> Self {
        assert!(c.is_finite() && c > 0.0 && p.is_finite());
        assert!(bounds.0.is_finite() && bounds.1.is_finite() && bounds.0 <= bounds.1);
        Self {
            c,
            p: p.clamp(bounds.0, bounds.1),
            samples: VecDeque::new(),
            bounds,
        }
    }

    pub(crate) fn predict(&self, size: f64) -> f64 {
        if size <= 0.0 {
            return 0.0;
        }
        self.c * size.powf(self.p)
    }

    /// Add a positive sample, refitting by least squares in log space.
    pub(crate) fn fitted(
        mut self,
        size: f64,
        seconds: f64,
    ) -> Self {
        if !size.is_finite() || size <= 0.0 || !seconds.is_finite() || seconds <= 0.0 {
            return self;
        }
        self.samples.push_back((size, seconds));
        if self.samples.len() > MAX_SAMPLES {
            self.samples.pop_front();
        }
        if self.samples.iter().all(|(x, _)| *x == size) {
            let n = self.samples.len() as f64;
            if self.bounds.0 == 0.0 {
                self.p = 0.0;
                self.c = self.samples.iter().map(|(_, t)| t / n).sum();
            } else {
                self.p = self.bounds.0;
                self.c = self
                    .samples
                    .iter()
                    .map(|(x, t)| t / n / x.powf(self.p))
                    .sum();
            }
            return self;
        }
        let points: Vec<_> = self
            .samples
            .iter()
            .map(|(x, t)| (x.ln(), t.ln()))
            .collect();
        let n = points.len() as f64;
        let (mx, my) = points
            .iter()
            .fold((0.0, 0.0), |(sx, sy), (x, y)| (sx + x / n, sy + y / n));
        let (sxy, sxx) = points.iter().fold((0.0, 0.0), |(xy, xx), (x, y)| {
            (xy + (x - mx) * (y - my), xx + (x - mx).powi(2))
        });
        if sxx > 0.0 {
            self.p = (sxy / sxx).clamp(self.bounds.0, self.bounds.1);
            let fitted = (my - self.p * mx).exp();
            self.c = if fitted.is_infinite() {
                f64::MAX
            } else if fitted == 0.0 {
                f64::MIN_POSITIVE
            } else {
                fitted
            };
        }
        self
    }

    #[cfg(test)]
    pub(super) fn sample_count(&self) -> usize {
        self.samples.len()
    }
}
