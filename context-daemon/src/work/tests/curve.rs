use std::time::Duration;

use super::super::{
    CostCurve,
    Kind,
    Models,
    Sample,
};

#[test]
fn power_fit_recovers_synthetic_curve() {
    let mut curve = CostCurve::new(1.0, 1.0, (1.0, 3.5));
    for size in [10.0, 20.0, 40.0, 80.0, 160.0] {
        curve = curve.fitted(size, 0.003 * size.powf(1.7));
    }
    assert!((curve.c.ln() - 0.003_f64.ln()).abs() < 1e-10);
    assert!((curve.p - 1.7).abs() < 1e-10);
    assert!((curve.predict(100.0) / (0.003 * 100.0_f64.powf(1.7)) - 1.0).abs() < 1e-10);
}
#[test]
fn every_default_prediction_is_positive_for_work_and_zero_for_no_work() {
    let models = Models::default();
    for kind in [
        Kind::Load,
        Kind::Save,
        Kind::Resolve,
        Kind::Read,
        Kind::Search,
        Kind::Vertex,
        Kind::Render,
        Kind::Info,
        Kind::Inputs,
        Kind::List,
        Kind::New,
        Kind::Delete,
        Kind::Open,
        Kind::Close,
        Kind::Validate,
        Kind::Create,
        Kind::ReadCreate,
        Kind::Import,
        Kind::Export,
        Kind::ListLogs,
        Kind::GetLog,
        Kind::QueryLog,
        Kind::AnalyzeLog,
        Kind::SearchLogs,
        Kind::DeleteLog,
        Kind::DeleteLogs,
    ] {
        let curve = models.curve(kind);
        let estimate = curve.predict(1.0);
        assert!(estimate.is_finite() && estimate > 0.0, "{kind:?}: {estimate}");
        assert_eq!(curve.predict(0.0), 0.0, "{kind:?}");
    }
}

#[test]
fn training_moves_predictions_towards_samples() {
    let mut models = Models::default();
    let kind = Kind::Search;
    let size = 32.0;
    let before = models.curve(kind).predict(size);
    let target = before * 10.0;
    models.train([
        Sample::new(kind, 16.0, Duration::from_secs_f64(target)).unwrap(),
        Sample::new(kind, 64.0, Duration::from_secs_f64(target)).unwrap(),
    ]);
    let after = models.curve(kind).predict(size);
    assert!(after > before);
    assert!((target - after).abs() < (target - before).abs());
}
#[test]
fn bad_samples_and_zero_sizes_remain_finite() {
    let curve = CostCurve::new(1.0, 1.0, (1.0, 3.5))
        .fitted(0.0, f64::NAN)
        .fitted(10.0, -1.0);
    assert!(curve.predict(0.0).is_finite());
    assert!(curve.predict(1.0e20) > 86_400.0);
    assert!(curve.predict(f64::INFINITY).is_infinite());
}
#[test]
fn a_single_read_sample_respects_read_exponent_bounds() {
    let curve = CostCurve::new(0.2, 1.0, (1.0, 3.5)).fitted(100.0, 4.0);
    assert!((1.0..=3.5).contains(&curve.p));
    assert_eq!(curve.p, 1.0);
}
#[test]
fn constant_size_fit_is_a_bounded_moving_average() {
    let mut curve = CostCurve::new(1.0, 3.5, (0.0, 3.5));
    for seconds in [1.0, 3.0, 5.0] {
        curve = curve.fitted(7.0, seconds);
    }
    assert_eq!(curve.p, 0.0);
    assert!((curve.predict(7.0) - 3.0).abs() < 1e-12);
    for _ in 0..300 {
        curve = curve.fitted(7.0, 2.0);
    }
    assert!(curve.sample_count() <= 256);
}
