// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// contributions/MPI_IS_gaussian_process/src/gaussian_process_guider.cpp
// (GaussianProcessGuider), at commit 9174a18.
//
// gaussian_process_guider.cpp:
// Copyright 2014-2017, Max Planck Society.
// All rights reserved.
// Authors: Edgar D. Klenske, Stephan Wenninger, Raffi Enficiaud.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/MPI-IS-GP.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! PHD2's `GaussianProcessGuider`: the Gaussian-process model of the gear
//! error behind Predictive PEC, for one axis.
//!
//! Each measurement is stored with the correction that followed it. The
//! gear error is the running sum of the corrections plus the residual.
//! It is averaged onto a 5 s grid, its period is found with an FFT, and a
//! Gaussian process predicts how much the gear error will change over the
//! next exposure. That prediction is added to a proportional correction,
//! blended in from hysteresis guiding over the first periods.
//!
//! PHD2 reads a steady clock. Here every call that needs the time takes
//! `now`, in seconds on any steady clock.

use std::collections::VecDeque;

use super::gp::{Gp, NUM_GP_PARAMETERS};
use super::math::{Ldlt, Matrix, compute_spectrum, hamming_window};

/// Raw measurements kept.
const CIRCULAR_BUFFER_SIZE: usize = 8192;
/// Grid cells kept after regularizing.
const REGULAR_BUFFER_SIZE: usize = 2048;
/// FFT length for finding the period; at least the regular buffer.
const FFT_SIZE: usize = 4096;
/// Width of a grid cell, in seconds.
const GRID_INTERVAL: f64 = 5.0;
/// Steps a dither is treated as dark guiding for, unless settling ends
/// sooner.
const MAX_DITHER_STEPS: i32 = 10;
/// How far each new period estimate moves the period.
const DEFAULT_LEARNING_RATE: f64 = 0.01;
/// Hysteresis of the blended-in hysteresis correction.
const HYSTERESIS: f64 = 0.1;

/// The model's hyperparameters, in the units PHD2 shows them: seconds for
/// lengths and periods, pixels for the signal deviations.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpHyperparameters {
    /// Length scale of the long-range squared-exponential kernel.
    pub se0k_length_scale: f64,
    pub se0k_signal_variance: f64,
    /// Length scale of the periodic kernel.
    pub pk_length_scale: f64,
    pub pk_signal_variance: f64,
    /// Length scale of the short-range squared-exponential kernel.
    pub se1k_length_scale: f64,
    pub se1k_signal_variance: f64,
    /// Period of the periodic kernel: the worm period, once found.
    pub pk_period_length: f64,
}

/// PHD2's `guide_parameters`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpGuideParameters {
    /// Share of the measured error corrected each frame.
    pub control_gain: f64,
    /// Errors smaller than this, in pixels, get no proportional
    /// correction.
    pub min_move: f64,
    /// Share of the prediction added.
    pub prediction_gain: f64,
    /// Periods of data before the prediction is fully blended in.
    pub min_periods_for_inference: f64,
    /// Periods of data before the period is estimated.
    pub min_periods_for_period_estimation: f64,
    /// Grid points the Gaussian process is fitted to.
    pub points_for_approximation: usize,
    /// Estimate the period from the data.
    pub compute_period: bool,
    pub hyperparameters: GpHyperparameters,
}

/// One measurement and the correction that followed it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DataPoint {
    /// Seconds since the model started, at the middle of the exposure,
    /// in gear time.
    pub timestamp: f64,
    /// The error measured, in pixels.
    pub measurement: f64,
    /// The measurement's variance.
    pub variance: f64,
    /// The correction made after it, in pixels.
    pub control: f64,
}

/// PHD2 throws when regularizing during a dither runs past the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegularizeOverrun;

/// The regularized data: grid times, gear error and variance.
type Regularized = (Vec<f64>, Vec<f64>, Vec<f64>);

/// PHD2's `GaussianProcessGuider`.
#[derive(Clone, Debug)]
pub struct GaussianProcessGuider {
    start_time: f64,
    last_time: f64,
    control_signal: f64,
    prediction: f64,
    last_prediction_end: f64,
    dither_steps: i32,
    dithering_active: bool,
    /// Gear time gained or lost to dithers, in seconds.
    dither_offset: f64,
    data: VecDeque<DataPoint>,
    gp: Gp,
    learning_rate: f64,
    parameters: GpGuideParameters,
}

impl GaussianProcessGuider {
    pub fn new(parameters: GpGuideParameters, now: f64) -> Self {
        let mut g = Self {
            start_time: now,
            last_time: now,
            control_signal: 0.0,
            prediction: 0.0,
            // PHD2's constructor leaves this at zero; reset() makes it -1
            last_prediction_end: 0.0,
            dither_steps: 0,
            dithering_active: false,
            dither_offset: 0.0,
            data: VecDeque::with_capacity(CIRCULAR_BUFFER_SIZE),
            gp: Gp::new(),
            learning_rate: DEFAULT_LEARNING_RATE,
            parameters,
        };
        // the first point, with no correction before it
        g.data.push_back(DataPoint::default());
        g.set_hyperparameters(&parameters.hyperparameters);
        g
    }

    fn last_point_mut(&mut self) -> &mut DataPoint {
        self.data.back_mut().expect("never empty")
    }

    /// The newest point: the correction just made, with no measurement
    /// yet.
    pub fn last_point(&self) -> &DataPoint {
        self.data.back().expect("never empty")
    }

    /// The point before the newest: the last measurement.
    pub fn second_last_point(&self) -> &DataPoint {
        &self.data[self.data.len() - 2]
    }

    pub fn number_of_measurements(&self) -> usize {
        self.data.len()
    }

    fn add_one_point(&mut self) {
        if self.data.len() == CIRCULAR_BUFFER_SIZE {
            self.data.pop_front();
        }
        self.data.push_back(DataPoint::default());
    }

    /// PHD2's `SetTimestamp`: the middle of the time since the last
    /// measurement, in gear time.
    fn set_timestamp(&mut self, now: f64) {
        let delta = now - self.last_time;
        self.last_time = now;
        let t = now - self.start_time - delta / 2.0 + self.dither_offset;
        self.last_point_mut().timestamp = t;
    }

    fn handle_guiding(&mut self, input: f64, snr: f64, now: f64) {
        self.set_timestamp(now);
        let variance = calculate_variance(snr);
        let p = self.last_point_mut();
        p.measurement = input;
        p.variance = variance;
        // predict only past what has been measured
        self.last_prediction_end = self.last_point().timestamp;
    }

    fn handle_dark_guiding(&mut self, now: f64) {
        self.set_timestamp(now);
        let p = self.last_point_mut();
        p.measurement = 0.0;
        p.variance = 1e4;
    }

    fn handle_controls(&mut self, control: f64) {
        self.last_point_mut().control = control;
    }

    /// PHD2's `UpdateGP`: regularize the gear error, find the period, and
    /// fit the Gaussian process around `prediction_point`.
    pub fn update_gp(&mut self, prediction_point: Option<f64>) -> Result<(), RegularizeOverrun> {
        let n = self.number_of_measurements();
        let mut timestamps = Vec::with_capacity(n - 1);
        let mut gear_error = Vec::with_capacity(n - 1);
        let mut variances = Vec::with_capacity(n - 1);
        let mut sum_control = 0.0;
        for p in self.data.iter().take(n - 1) {
            sum_control += p.control;
            timestamps.push(p.timestamp);
            // the accumulated gear error: the corrections plus the residual
            gear_error.push(sum_control + p.measurement);
            variances.push(p.variance);
        }

        let (timestamps, gear_error, variances) =
            self.regularize_dataset(&timestamps, &gear_error, &variances)?;

        let mut period_length = self.hyperparameters().pk_period_length;
        if self.parameters.compute_period
            && self.last_point().timestamp
                > self.parameters.min_periods_for_period_estimation * period_length
        {
            // de-trend with a lightly regularized linear fit
            let m = timestamps.len();
            let features = Matrix::from_fn(2, m, |r, c| if r == 0 { 1.0 } else { timestamps[c] });
            let mut normal = features.mul(&features.transpose());
            normal.set(0, 0, normal.get(0, 0) + 1e-3);
            normal.set(1, 1, normal.get(1, 1) + 1e-3);
            let weights = Ldlt::new(&normal).solve(&features.mul_vec(&gear_error));
            let detrended: Vec<f64> = (0..m)
                .map(|i| gear_error[i] - (weights[0] + weights[1] * timestamps[i]))
                .collect();
            period_length = estimate_period_length(&timestamps, &detrended);
            self.update_period_length(period_length);
        }

        self.gp.infer_sd(
            &timestamps,
            &gear_error,
            self.parameters.points_for_approximation,
            &variances,
            prediction_point,
        );
        Ok(())
    }

    /// PHD2's `PredictGearError`: the gear error's change from the end of
    /// the last prediction to `prediction_location`.
    fn predict_gear_error(&mut self, prediction_location: f64, now: f64) -> f64 {
        if self.last_prediction_end < 0.0 {
            self.last_prediction_end = now - self.start_time;
        }
        let locations = [
            self.last_prediction_end,
            prediction_location + self.dither_offset,
        ];
        let prediction = self.gp.predict_projected(&locations);
        self.last_prediction_end = locations[1];
        prediction[1] - prediction[0]
    }

    /// PHD2's `result`: the correction for `input` pixels of error, with
    /// the star's SNR, the exposure length `time_step` in seconds, and the
    /// time to predict from, which defaults to now.
    pub fn result(
        &mut self,
        input: f64,
        snr: f64,
        time_step: f64,
        now: f64,
        prediction_point: Option<f64>,
    ) -> f64 {
        // during a dither the measurement cannot be trusted, but the
        // correction can be assumed perfect
        if self.dithering_active {
            self.dither_steps -= 1;
            if self.dither_steps <= 0 {
                self.dithering_active = false;
            }
            if self.deduce_result_inner(time_step, now, None).is_err() {
                self.reset(now);
            }
            return self.parameters.control_gain * input;
        }

        if self.number_of_measurements() == 1 {
            self.start_time = now;
            self.last_time = now;
        }

        self.handle_guiding(input, snr, now);

        let last_control = if self.number_of_measurements() > 1 {
            self.second_last_point().control
        } else {
            0.0
        };
        let mut hysteresis_control =
            ((1.0 - HYSTERESIS) * input + HYSTERESIS * last_control) * self.parameters.control_gain;

        self.control_signal = self.parameters.control_gain * input;
        if input.abs() < self.parameters.min_move {
            self.control_signal = 0.0;
            hysteresis_control = 0.0;
        }

        if self.number_of_measurements() > 10 {
            let point = prediction_point.unwrap_or(now - self.start_time);
            // the most precise point should be between now and the next
            // step; the regularizing cannot over-run outside a dither
            let _ = self.update_gp(Some(point + 0.5 * time_step));
            self.prediction = self.predict_gear_error(point + time_step, now);
            self.control_signal += self.parameters.prediction_gain * self.prediction;

            // blend in from hysteresis over the first periods
            let period_length = self.hyperparameters().pk_period_length;
            let span = self.parameters.min_periods_for_inference * period_length;
            if self.last_point().timestamp < span {
                let percentage = (self.last_point().timestamp / span).min(1.0);
                self.control_signal =
                    percentage * self.control_signal + (1.0 - percentage) * hysteresis_control;
            }
        }

        if self.control_signal.is_nan() {
            self.control_signal = hysteresis_control;
        }

        // the correction belongs to the next point in time
        self.add_one_point();
        let c = self.control_signal;
        self.handle_controls(c);
        self.control_signal
    }

    /// PHD2's `deduceResult`: the correction with no measurement, from the
    /// prediction alone once there are enough periods of data.
    ///
    /// PHD2 lets an over-run during a dither escape as an exception. This
    /// resets the model and makes no correction.
    pub fn deduce_result(
        &mut self,
        time_step: f64,
        now: f64,
        prediction_point: Option<f64>,
    ) -> f64 {
        match self.deduce_result_inner(time_step, now, prediction_point) {
            Ok(c) => c,
            Err(RegularizeOverrun) => {
                self.reset(now);
                0.0
            }
        }
    }

    fn deduce_result_inner(
        &mut self,
        time_step: f64,
        now: f64,
        prediction_point: Option<f64>,
    ) -> Result<f64, RegularizeOverrun> {
        self.handle_dark_guiding(now);
        self.control_signal = 0.0;
        let span =
            self.parameters.min_periods_for_inference * self.hyperparameters().pk_period_length;
        if self.number_of_measurements() > 10 && self.last_point().timestamp > span {
            let point = prediction_point.unwrap_or(now - self.start_time);
            self.update_gp(Some(point + 0.5 * time_step))?;
            self.prediction = self.predict_gear_error(point + time_step, now);
            self.control_signal += self.prediction;
        }
        self.add_one_point();
        let c = self.control_signal;
        self.handle_controls(c);
        if self.control_signal.is_nan() {
            self.control_signal = 0.0;
        }
        Ok(self.control_signal)
    }

    /// PHD2's `reset`: drop the data and start the clock again.
    pub fn reset(&mut self, now: f64) {
        self.data.clear();
        self.gp.clear_data();
        self.data.push_back(DataPoint::default());
        self.last_prediction_end = -1.0;
        self.start_time = now;
        self.last_time = now;
        self.dither_offset = 0.0;
        self.dither_steps = 0;
        self.dithering_active = false;
    }

    /// PHD2's `GuidingDithered`: a dither of `amount` pixels at `rate`
    /// pixels per second of gear time shifts the gear time.
    pub fn guiding_dithered(&mut self, amount: f64, rate: f64) {
        self.dither_offset += amount / rate;
        self.dithering_active = true;
        self.dither_steps = MAX_DITHER_STEPS;
    }

    /// PHD2's `GuidingDitherSettleDone`: after a good settle the next
    /// frame is the last treated as part of the dither.
    pub fn guiding_dither_settle_done(&mut self, success: bool) {
        if success {
            self.dither_steps = 1;
        }
    }

    /// PHD2's `DirectMoveApplied`, which does nothing: its gear time
    /// correction is left as a to-do.
    pub fn direct_move_applied(&mut self, _amount: f64, _rate: f64) {}

    pub fn parameters(&self) -> &GpGuideParameters {
        &self.parameters
    }

    pub fn set_control_gain(&mut self, v: f64) {
        self.parameters.control_gain = v;
    }

    pub fn set_min_move(&mut self, v: f64) {
        self.parameters.min_move = v;
    }

    pub fn set_prediction_gain(&mut self, v: f64) {
        self.parameters.prediction_gain = v;
    }

    pub fn set_period_lengths_inference(&mut self, v: f64) {
        self.parameters.min_periods_for_inference = v;
    }

    pub fn set_period_lengths_period_estimation(&mut self, v: f64) {
        self.parameters.min_periods_for_period_estimation = v;
    }

    pub fn set_num_points_for_approximation(&mut self, v: usize) {
        self.parameters.points_for_approximation = v;
    }

    pub fn set_compute_period(&mut self, v: bool) {
        self.parameters.compute_period = v;
    }

    pub fn set_learning_rate(&mut self, v: f64) {
        self.learning_rate = v;
    }

    /// PHD2's `GetGPHyperparameters`.
    pub fn hyperparameters(&self) -> GpHyperparameters {
        let full = self.gp.hyperparameters().map(f64::exp);
        let period = full[7];
        GpHyperparameters {
            se0k_length_scale: full[1],
            se0k_signal_variance: full[2],
            // the periodic length scale back to natural units
            pk_length_scale: (full[3] / 4.0).asin() * period / std::f64::consts::PI,
            pk_signal_variance: full[4],
            se1k_length_scale: full[5],
            se1k_signal_variance: full[6],
            pk_period_length: period,
        }
    }

    /// PHD2's `SetGPHyperparameters`: length scales are kept at least 1,
    /// and every parameter above 1e-10 for the log.
    pub fn set_hyperparameters(&mut self, h: &GpHyperparameters) {
        let mut v = [
            h.se0k_length_scale.max(1.0),
            h.se0k_signal_variance,
            h.pk_length_scale.max(1.0),
            h.pk_signal_variance,
            h.se1k_length_scale.max(1.0),
            h.se1k_signal_variance,
            h.pk_period_length,
        ];
        // the periodic length scale from natural units to the kernel's
        v[2] = 4.0 * (v[2] * std::f64::consts::PI / v[6]).sin();
        let mut full = [0.0; NUM_GP_PARAMETERS];
        full[0] = 1f64.ln();
        for (i, x) in v.iter().enumerate() {
            full[i + 1] = x.max(1e-10).ln();
        }
        self.gp.set_hyperparameters(full);
    }

    /// PHD2's `UpdatePeriodLength`: move the period towards a new
    /// estimate at the learning rate.
    pub fn update_period_length(&mut self, period_length: f64) {
        let mut h = self.hyperparameters();
        let period_length = if period_length.is_nan() {
            h.pk_period_length
        } else {
            period_length
        };
        h.pk_period_length =
            (1.0 - self.learning_rate) * h.pk_period_length + self.learning_rate * period_length;
        self.set_hyperparameters(&h);
    }

    /// PHD2's `inject_data_point`: add a measurement and its correction at
    /// a given time, as the tests and replays do.
    pub fn inject_data_point(
        &mut self,
        timestamp: f64,
        input: f64,
        snr: f64,
        control: f64,
        now: f64,
    ) {
        self.handle_guiding(input, snr, now);
        self.last_prediction_end = timestamp;
        self.last_point_mut().timestamp = timestamp;
        // PHD2 truncates to whole seconds here
        self.start_time = now - timestamp.trunc();
        self.add_one_point();
        self.handle_controls(control);
    }

    /// PHD2's `regularize_dataset`: average the gear error and variance
    /// over 5 s cells by the trapezoid rule, interpolating at the cell
    /// edges. Cells run from time zero, and PHD2 keeps only the first
    /// 2048.
    pub fn regularize_dataset(
        &self,
        timestamps: &[f64],
        gear_error: &[f64],
        variances: &[f64],
    ) -> Result<Regularized, RegularizeOverrun> {
        let n = self.number_of_measurements();
        let grid_interval = GRID_INTERVAL;
        let mut last_cell_end = -grid_interval;
        let mut last_timestamp = -grid_interval;
        let mut last_gear_error = 0.0;
        let mut last_variance = 0.0;
        let mut gear_error_sum = 0.0;
        let mut variance_sum = 0.0;
        let grid_size = (timestamps[timestamps.len() - 1] / grid_interval).ceil() as i64 + 1;
        let mut reg_t = Vec::new();
        let mut reg_g = Vec::new();
        let mut reg_v = Vec::new();
        for i in 0..n - 1 {
            if timestamps[i] < last_cell_end + grid_interval {
                gear_error_sum +=
                    (timestamps[i] - last_timestamp) * 0.5 * (last_gear_error + gear_error[i]);
                variance_sum +=
                    (timestamps[i] - last_timestamp) * 0.5 * (last_variance + variances[i]);
                last_timestamp = timestamps[i];
            } else {
                while timestamps[i] >= last_cell_end + grid_interval {
                    if self.dithering_active && reg_t.len() as i64 >= grid_size {
                        return Err(RegularizeOverrun);
                    }
                    let inter_timestamp = last_cell_end + grid_interval;
                    let proportion =
                        (inter_timestamp - last_timestamp) / (timestamps[i] - last_timestamp);
                    let inter_gear_error =
                        proportion * gear_error[i] + (1.0 - proportion) * last_gear_error;
                    let inter_variance =
                        proportion * variances[i] + (1.0 - proportion) * last_variance;

                    gear_error_sum += (inter_timestamp - last_timestamp)
                        * 0.5
                        * (last_gear_error + inter_gear_error);
                    variance_sum +=
                        (inter_timestamp - last_timestamp) * 0.5 * (last_variance + inter_variance);

                    reg_t.push(last_cell_end + 0.5 * grid_interval);
                    reg_g.push(gear_error_sum / grid_interval);
                    reg_v.push(variance_sum / grid_interval);

                    last_timestamp = inter_timestamp;
                    last_gear_error = inter_gear_error;
                    last_variance = inter_variance;
                    last_cell_end = inter_timestamp;
                    gear_error_sum = 0.0;
                    variance_sum = 0.0;
                }
            }
        }
        reg_t.truncate(REGULAR_BUFFER_SIZE);
        reg_g.truncate(REGULAR_BUFFER_SIZE);
        reg_v.truncate(REGULAR_BUFFER_SIZE);
        Ok((reg_t, reg_g, reg_v))
    }
}

/// PHD2's `CalculateVariance`: the measurement variance for a star's SNR,
/// from simulated experiments.
fn calculate_variance(snr: f64) -> f64 {
    let snr = snr.max(3.4);
    let sd = 2.1752 / (snr - 3.3) + 0.5;
    sd * sd
}

/// PHD2's `EstimatePeriodLength`: the strongest period in the spectrum
/// below 1500 s, refined by fitting a parabola through the peak.
fn estimate_period_length(time: &[f64], data: &[f64]) -> f64 {
    let window = hamming_window(data.len());
    let windowed: Vec<f64> = data.iter().zip(&window).map(|(d, w)| d * w).collect();
    let (amplitudes, frequencies) = compute_spectrum(&windowed, FFT_SIZE);

    let dt = (time[time.len() - 1] - time[0]) / (time.len() - 1) as f64;
    let frequencies: Vec<f64> = frequencies.iter().map(|f| f / dt).collect();
    let amplitudes: Vec<f64> = amplitudes
        .iter()
        .zip(&frequencies)
        .map(|(a, f)| if 1.0 / f > 1500.0 { 0.0 } else { *a })
        .collect();

    // the first largest, as Eigen's maxCoeff
    let mut max_index = 0;
    for (i, a) in amplitudes.iter().enumerate() {
        if *a > amplitudes[max_index] {
            max_index = i;
        }
    }
    let mut max_frequency = frequencies[max_index];

    if max_index > 0 && max_index < frequencies.len() - 1 {
        let spread = (frequencies[max_index - 1] - frequencies[max_index + 1]).abs();
        let loc: Vec<f64> = (max_index - 1..=max_index + 1)
            .map(|i| (frequencies[i] - max_frequency) / spread)
            .collect();
        let dat: Vec<f64> = (max_index - 1..=max_index + 1)
            .map(|i| amplitudes[i] / amplitudes[max_index])
            .collect();
        let (lo, hi) = dat
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
                (lo.min(*v), hi.max(*v))
            });
        if hi - lo < 1e-10 {
            return 1.0 / max_frequency;
        }
        let phi = Matrix::from_fn(3, 3, |r, c| loc[c].powi(2 - r as i32));
        let normal = phi.mul(&phi.transpose());
        let w = Ldlt::new(&normal).solve(&phi.mul_vec(&dat));
        max_frequency -= w[1] / (2.0 * w[0]) * spread;
    }
    1.0 / max_frequency
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variance_falls_with_snr_to_a_floor() {
        assert!((calculate_variance(1.0) - calculate_variance(3.4)).abs() < 1e-12);
        assert!(calculate_variance(10.0) > calculate_variance(100.0));
        assert!((calculate_variance(1e9) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn the_period_of_a_sine_is_found() {
        let time: Vec<f64> = (0..600).map(|i| i as f64 * 5.0 + 2.5).collect();
        let data: Vec<f64> = time
            .iter()
            .map(|t| (2.0 * std::f64::consts::PI * t / 317.0).sin())
            .collect();
        let p = estimate_period_length(&time, &data);
        assert!((p - 317.0).abs() < 1.0, "{p}");
    }
}
