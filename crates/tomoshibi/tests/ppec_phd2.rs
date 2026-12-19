//! PHD2's own tests of its Gaussian-process guider, ported: those in
//! `contributions/MPI_IS_gaussian_process/tests/gaussian_process/
//! gp_guider_test.cpp` and the replays of `guide_performance_test.cpp`,
//! with the datasets copied unchanged from that folder. Their licence is
//! in `LICENSES/PHD2-MPI-IS-GP.txt`.
//!
//! PHD2's tests read the clock but run fast enough that it hardly moves,
//! so here `now` stays at zero.

use tomoshibi::algorithm::gaussian_process::gp_guider::{
    GaussianProcessGuider, GpGuideParameters, GpHyperparameters,
};

const NOW: f64 = 0.0;
const TAU: f64 = 2.0 * std::f64::consts::PI;

/// `GPGTest`'s settings, with smooth learning off.
fn gpg() -> GaussianProcessGuider {
    let mut g = GaussianProcessGuider::new(
        GpGuideParameters {
            control_gain: 0.8,
            min_move: 0.2,
            prediction_gain: 1.0,
            min_periods_for_inference: 1.0,
            min_periods_for_period_estimation: 2.0,
            points_for_approximation: 100,
            compute_period: true,
            hyperparameters: GpHyperparameters {
                se0k_length_scale: 500.0,
                se0k_signal_variance: 10.0,
                pk_length_scale: 10.0,
                pk_signal_variance: 10.0,
                se1k_length_scale: 5.0,
                se1k_signal_variance: 1.0,
                pk_period_length: 100.0,
            },
        },
        NOW,
    );
    g.set_learning_rate(1.0);
    g
}

/// Eigen's `LinSpaced(n, lo, hi)`.
fn lin_spaced(n: usize, lo: f64, hi: f64) -> Vec<f64> {
    (0..n)
        .map(|i| lo + (hi - lo) * i as f64 / (n - 1) as f64)
        .collect()
}

fn sine(t: &[f64], amplitude: f64, period: f64) -> Vec<f64> {
    t.iter()
        .map(|t| amplitude * (t * TAU / period).sin())
        .collect()
}

fn inject(g: &mut GaussianProcessGuider, t: &[f64], measurements: &[f64], controls: &[f64]) {
    for i in 0..t.len() {
        g.inject_data_point(t[i], measurements[i], 100.0, controls[i], NOW);
    }
}

fn period(g: &GaussianProcessGuider) -> f64 {
    g.hyperparameters().pk_period_length
}

fn near(a: f64, b: f64, tol: f64) {
    assert!((a - b).abs() < tol, "{a} vs {b} (tolerance {tol})");
}

#[test]
fn simple_result_test() {
    let mut g = gpg();
    g.set_period_lengths_inference(0.0);
    near(g.deduce_result(3.0, NOW, None), 0.0, 1e-6);
    near(g.result(1.0, 2.0, 3.0, NOW, None), 0.8, 1e-6);
}

#[test]
fn period_identification_test() {
    let mut g = gpg();
    let t = lin_spaced(501, 0.0, 3000.0);
    let m = sine(&t, 50.0, 300.0);
    inject(&mut g, &t, &m, &vec![0.0; t.len()]);
    g.result(0.15, 2.0, 3.0, NOW, None);
    near(period(&g), 300.0, 1.0);
}

#[test]
fn min_move_test() {
    let mut g = gpg();
    g.set_period_lengths_inference(0.0);
    near(g.result(0.15, 2.0, 3.0, NOW, None), 0.0, 1e-6);
    g.reset(NOW);
    near(g.result(0.25, 2.0, 3.0, NOW, None), 0.25 * 0.8, 1e-6);
    g.reset(NOW);
    near(g.result(-0.15, 2.0, 3.0, NOW, None), 0.0, 1e-6);
    g.reset(NOW);
    near(g.result(-0.25, 2.0, 3.0, NOW, None), -0.25 * 0.8, 1e-6);
}

#[test]
fn gp_prediction_test() {
    let mut g = gpg();
    let max_time = 1500.0;
    let step = 3.0;
    let t = lin_spaced(601, 0.0, max_time);
    let m = sine(&t, 50.0, 300.0);
    let zeros = vec![0.0; t.len()];
    let p = sine(&[max_time, max_time + step], 50.0, 300.0);

    inject(&mut g, &t, &m, &zeros);
    near(
        g.result(0.15, 2.0, step, NOW, Some(max_time)),
        p[1] - p[0],
        2e-1,
    );
    g.reset(NOW);

    inject(&mut g, &t, &m, &zeros);
    near(
        g.result(0.25, 2.0, step, NOW, Some(max_time)),
        0.25 * 0.8 + p[1] - p[0],
        2e-1,
    );
}

#[test]
fn parameters_test() {
    let g = gpg();
    let p = g.parameters();
    near(p.control_gain, 0.8, 1e-6);
    near(p.min_periods_for_inference, 1.0, 1e-6);
    near(p.min_move, 0.2, 1e-6);
    let h = g.hyperparameters();
    near(h.se0k_length_scale, 500.0, 1e-6);
    near(h.se0k_signal_variance, 10.0, 1e-6);
    near(h.pk_length_scale, 10.0, 1e-6);
    near(h.pk_signal_variance, 10.0, 1e-6);
    near(h.se1k_length_scale, 5.0, 1e-6);
    near(h.se1k_signal_variance, 1.0, 1e-6);
    near(h.pk_period_length, 100.0, 1e-6);
    near(p.min_periods_for_period_estimation, 2.0, 1e-6);
    assert_eq!(p.points_for_approximation, 100);
    near(p.prediction_gain, 1.0, 1e-6);
    assert!(p.compute_period);
}

/// PHD2 sleeps 500 ms between calls; here the time is given.
#[test]
fn timer_test() {
    let mut g = gpg();
    g.result(1.0, 2.0, 3.0, 0.0, None);
    g.result(1.0, 2.0, 3.0, 0.5, None);
    let first = g.second_last_point().timestamp;
    g.result(1.0, 2.0, 3.0, 1.0, None);
    let second = g.second_last_point().timestamp;
    near(second - first, 0.5, 1e-1);
}

#[test]
fn gp_projection_test() {
    let mut g = gpg();
    let max_time = 1500.0;
    let step = 3.0;
    let t = lin_spaced(601, 0.0, max_time);
    let noise = sine(&t, 5.0, 26.0);
    let m: Vec<f64> = sine(&t, 50.0, 300.0)
        .iter()
        .zip(&noise)
        .map(|(a, b)| a + b)
        .collect();
    inject(&mut g, &t, &m, &vec![0.0; t.len()]);
    let p = sine(&[max_time, max_time + step], 50.0, 300.0);
    near(
        g.result(0.0, 2.0, step, NOW, Some(max_time)),
        p[1] - p[0],
        3e-1,
    );
}

#[test]
fn linear_drift_identification_test() {
    let mut g = gpg();
    let period_length = 300.0;
    let max_time = 3.0 * period_length;
    let t = lin_spaced(301, 0.0, max_time);
    let gear: Vec<f64> = sine(&t, 50.0, period_length)
        .iter()
        .zip(&t)
        .map(|(s, t)| s + 0.25 * t)
        .collect();
    let mut controls: Vec<f64> = gear.windows(2).map(|w| w[1] - w[0]).collect();
    controls.push(0.0);

    let mut h = g.hyperparameters();
    h.se0k_signal_variance = 1e-10;
    h.se1k_signal_variance = 1e-10;
    h.pk_period_length = period_length;
    g.set_compute_period(false);
    g.set_hyperparameters(&h);
    g.set_num_points_for_approximation(2000);

    inject(&mut g, &t, &vec![0.0; t.len()], &controls);
    // a period ahead, only the drift shows
    let prediction = 0.25 * period_length;
    near(
        g.result(0.0, 100.0, period_length, NOW, Some(max_time)),
        prediction,
        2e-1,
    );
}

#[test]
fn data_preparation_test() {
    let max_time = 900.0;
    let step = 3.0;
    let t = lin_spaced(201, 0.0, max_time);
    let s = sine(&t, 50.0, 300.0);
    let mut controls: Vec<f64> = s.windows(2).map(|w| w[1] - w[0]).collect();
    controls.push(0.0);
    let zeros = vec![0.0; t.len()];

    // the error compensated, so only in the controls
    let mut g = gpg();
    inject(&mut g, &t, &zeros, &controls);
    let controlled = g.result(0.0, 2.0, step, NOW, Some(max_time));
    g.reset(NOW);

    // the error left in the measurements
    inject(&mut g, &t, &s, &zeros);
    let measured = g.result(0.0, 2.0, step, NOW, Some(max_time));
    near(measured, controlled, 1e-1);
}

/// One parsed guide log row: time, RA raw distance, RA guide distance,
/// SNR.
fn log_rows(text: &str) -> Vec<(f64, f64, f64, f64)> {
    text.lines()
        .filter_map(|line| {
            let row: Vec<&str> = line.trim_end_matches('\r').split(',').collect();
            let first = row[0].chars().next();
            // gp_guider_test.cpp skips INFO, the header and DROP lines
            if first == Some('I')
                || first == Some('F')
                || row.get(2).and_then(|s| s.chars().nth(1)) == Some('D')
            {
                return None;
            }
            Some((
                row[1].parse().ok()?,
                row[5].parse().ok()?,
                row[7].parse().ok()?,
                row[16].parse().ok()?,
            ))
        })
        .collect()
}

#[test]
fn real_data_test() {
    let mut g = gpg();
    let rows = log_rows(include_str!("data/phd2/dataset01.csv"));
    assert!(!rows.is_empty());
    let mut time = 0.0;
    for (t, measurement, control, snr) in rows {
        time = t;
        g.inject_data_point(t, measurement, snr, control, NOW);
    }
    g.result(0.0, 25.0, 3.0, NOW, Some(time));
    near(period(&g), 483.0, 5.0);
}

#[test]
fn parameter_filter_test() {
    let mut g = gpg();
    let mut h = g.hyperparameters();
    h.pk_period_length = 483.0;
    g.set_hyperparameters(&h);
    g.set_learning_rate(0.01);
    let mut filtered = Vec::new();
    for line in include_str!("data/phd2/dataset02.csv").lines() {
        if line.starts_with('p') {
            continue;
        }
        let Ok(p) = line.trim().parse::<f64>() else {
            continue;
        };
        g.update_period_length(p);
        filtered.push(period(&g));
    }
    assert!(filtered.len() > 10);
    let tail = &filtered[filtered.len() - 10..];
    let mean = tail.iter().sum::<f64>() / 10.0;
    let sd = (tail.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / 9.0).sqrt();
    assert!(sd < 0.1, "{sd}");
}

#[test]
fn period_interpolation_test() {
    let mut g = gpg();
    let t = lin_spaced(528, 0.0, 2345.0);
    let m = sine(&t, 50.0, 317.0);
    inject(&mut g, &t, &m, &vec![0.0; t.len()]);
    g.result(0.15, 2.0, 3.0, NOW, None);
    near(period(&g), 317.0, 1.0);
}

/// PHD2 jitters the times with Eigen's unseeded random numbers; here the
/// normal deviates come from a fixed seed.
#[test]
fn data_regularization_test() {
    let mut g = gpg();
    let max_time = 20000.0;
    let n = 8192;
    let mut t = lin_spaced(n / 2, 0.0, max_time / 6.0);
    t.extend(lin_spaced(n / 2, max_time / 6.0 + 0.5, max_time));
    let mut state = 0x5eed_u64;
    for v in t.iter_mut() {
        *v += 0.5 * normal(&mut state);
    }
    let m = sine(&t, 50.0, 300.0);
    inject(&mut g, &t, &m, &vec![0.0; t.len()]);
    g.result(0.15, 2.0, 3.0, NOW, None);
    near(period(&g), 300.0, 1.0);
}

fn normal(state: &mut u64) -> f64 {
    let mut uniform = || {
        *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        ((z >> 11) as f64 / (1u64 << 53) as f64).max(1e-10)
    };
    let (u1, u2) = (uniform(), uniform());
    (-2.0 * u1.ln()).sqrt() * (TAU * u2).cos()
}

/// `guide_performance_tools.h`'s `read_data_from_file`: time, RA raw
/// distance, RA guide distance plus any dither just before, and SNR.
fn performance_rows(text: &str) -> Vec<(f64, f64, f64, f64)> {
    let mut rows = Vec::new();
    let mut dither = 0.0;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let row: Vec<&str> = line.split(',').collect();
        if row[0].starts_with('I') && row[0].get(6..12) == Some("DITHER") {
            dither = row[0].get(15..25).and_then(stod).unwrap_or(0.0);
        }
        if row[0].starts_with('F') || row.len() < 18 || row[5].is_empty() {
            continue;
        }
        let (Some(t), Some(m), Some(c), Some(s)) =
            (stod(row[1]), stod(row[5]), stod(row[7]), stod(row[16]))
        else {
            continue;
        };
        rows.push((t, m, c + dither, s));
        dither = 0.0;
    }
    rows
}

/// C++'s `std::stod`: the longest number at the start.
fn stod(s: &str) -> Option<f64> {
    let s = s.trim_start();
    (1..=s.len())
        .rev()
        .filter(|&i| s.is_char_boundary(i))
        .find_map(|i| s[..i].parse::<f64>().ok())
}

/// `get_exposure_from_file`: the last "Exposure = ... ms" line.
fn exposure(text: &str) -> f64 {
    let mut exposure = 3.0;
    for line in text.lines() {
        if line.starts_with("Exposure")
            && let Some(ms) = line.get(11..15).and_then(|s| s.trim().parse::<i32>().ok())
        {
            exposure = f64::from(ms) / 1000.0;
        }
    }
    exposure
}

/// `guide_performance_tools.h`'s `GAHysteresis`.
struct GaHysteresis {
    last_move: f64,
}

impl GaHysteresis {
    fn result(&mut self, input: f64) -> f64 {
        let mut r = (0.9 * input + 0.1 * self.last_move) * 0.7;
        if input.abs() < 0.2 {
            r = 0.0;
        }
        self.last_move = r;
        r
    }
}

/// `calculate_improvement`: replay the log's gear error against
/// hysteresis and the Gaussian-process guider, which is rebuilt from the
/// log up to each frame, and return how much lower its RMS is.
fn calculate_improvement(text: &str) -> f64 {
    let rows = performance_rows(text);
    let exposure = exposure(text);
    let mut g = GaussianProcessGuider::new(
        GpGuideParameters {
            control_gain: 0.7,
            min_move: 0.2,
            prediction_gain: 0.5,
            min_periods_for_inference: 2.0,
            min_periods_for_period_estimation: 2.0,
            points_for_approximation: 100,
            compute_period: true,
            hyperparameters: GpHyperparameters {
                se0k_length_scale: 700.0,
                se0k_signal_variance: 20.0,
                pk_length_scale: 10.0,
                pk_signal_variance: 20.0,
                se1k_length_scale: 25.0,
                se1k_signal_variance: 10.0,
                pk_period_length: 200.0,
            },
        },
        NOW,
    );
    let mut gah = GaHysteresis { last_move: 0.0 };
    let (mut hyst_state, mut gp_state) = (rows[0].1, rows[0].1);
    let (mut hyst_sq, mut gp_sq) = (0.0, 0.0);
    let n = rows.len() - 2;
    for i in 0..n {
        let disturbance = rows[i + 1].1 - (rows[i].1 - rows[i].2);
        let hc = gah.result(hyst_state);
        hyst_state += disturbance - hc;
        hyst_sq += hyst_state * hyst_state;

        g.reset(NOW);
        for row in &rows[..i] {
            g.inject_data_point(row.0, row.1, row.3, row.2, NOW);
        }
        let gc = g.result(gp_state, rows[i].3, exposure, NOW, None);
        gp_state += disturbance - gc;
        assert!(gp_state.abs() < 100.0);
        gp_sq += gp_state * gp_state;
    }
    1.0 - (gp_sq / n as f64).sqrt() / (hyst_sq / n as f64).sqrt()
}

macro_rules! performance_test {
    ($name:ident, $file:literal) => {
        #[test]
        fn $name() {
            let improvement = calculate_improvement(include_str!(concat!("data/phd2/", $file)));
            println!(
                "{}: {:.1}% better than hysteresis",
                $file,
                100.0 * improvement
            );
            assert!(improvement > 0.0, "{improvement}");
        }
    };
}

performance_test!(performance_dataset01, "performance_dataset01.txt");
performance_test!(performance_dataset02, "performance_dataset02.txt");
performance_test!(performance_dataset03, "performance_dataset03.txt");
performance_test!(performance_dataset07, "performance_dataset07.txt");
performance_test!(performance_dataset08, "performance_dataset08.txt");

/// A user's log that once gave PHD2 a NaN.
#[test]
fn real_data_test_nan_issue() {
    let mut g = gpg();
    let rows = performance_rows(include_str!("data/phd2/dataset03.csv"));
    assert!(!rows.is_empty());
    for (t, m, c, s) in rows {
        g.inject_data_point(t, m, s, c, NOW);
    }
    assert!(!g.result(0.622, 15.32, 2.0, NOW, None).is_nan());
}
