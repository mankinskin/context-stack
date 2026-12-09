use super::super::{
    CostCurve,
    Kind,
    Models,
};

#[test]
fn power_fit_recovers_synthetic_curve() {
    let mut curve = CostCurve::new(1.0, 1.0, (1.0, 3.5));
    for size in [10.0, 20.0, 40.0, 80.0, 160.0] {
        curve.observe(size, 0.003 * size.powf(1.7));
    }
    assert!((curve.c.ln() - 0.003_f64.ln()).abs() < 1e-10);
    assert!((curve.p - 1.7).abs() < 1e-10);
    assert!((curve.predict(100.0) / (0.003 * 100.0_f64.powf(1.7)) - 1.0).abs() < 1e-10);
}
#[test]
fn provisional_byte_models_avoid_orders_of_magnitude_error_on_fixture_holdout() {
    // Phase medians for the independently held-out deep_chains x8 graph.
    // These are a bounded regression, not a general ETA accuracy guarantee.
    let models = Models::default();
    for (kind, size, observed) in [
        (Kind::Validate, 12_273.0, 0.000806),
        (Kind::Export, 12_273.0, 0.001230),
        (Kind::Import, 6_588.0, 0.012662),
    ] {
        let estimate = models.curve(kind).predict(size);
        assert!(
            (observed / 3.0..=observed * 3.0).contains(&estimate),
            "{kind:?}: {estimate}s for observed {observed}s"
        );
    }
}
#[test]
fn bad_samples_and_zero_sizes_remain_finite() {
    let mut curve = CostCurve::new(1.0, 1.0, (1.0, 3.5));
    curve.observe(0.0, f64::NAN);
    curve.observe(10.0, -1.0);
    assert!(curve.predict(0.0).is_finite());
    assert!(curve.predict(1.0e20) > 86_400.0);
    assert!(curve.predict(f64::INFINITY).is_infinite());
}
#[test]
fn a_single_read_sample_respects_read_exponent_bounds() {
    let mut curve = CostCurve::new(0.2, 1.0, (1.0, 3.5));
    curve.observe(100.0, 4.0);
    assert!((1.0..=3.5).contains(&curve.p));
    assert_eq!(curve.p, 1.0);
}
#[test]
fn constant_size_fit_is_a_bounded_moving_average() {
    let mut curve = CostCurve::new(1.0, 3.5, (0.0, 3.5));
    for seconds in [1.0, 3.0, 5.0] {
        curve.observe(7.0, seconds);
    }
    assert_eq!(curve.p, 0.0);
    assert!((curve.predict(7.0) - 3.0).abs() < 1e-12);
    for _ in 0..300 {
        curve.observe(7.0, 2.0);
    }
    assert!(curve.sample_count() <= 256);
}
