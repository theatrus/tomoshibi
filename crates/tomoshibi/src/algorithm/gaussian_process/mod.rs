// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/guide_algorithm_gaussian_process.cpp (GuideAlgorithmGaussianProcess),
// at commit 9174a18.
//
// guide_algorithm_gaussian_process.cpp:
// Copyright Max Planck Society, 2014-2017.
// Authors: Edgar D. Klenske, Stephan Wenninger, Raffi Enficiaud.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! Predictive PEC: PHD2's Gaussian-process guide algorithm.
//!
//! It learns the mount's periodic error as it guides and adds a
//! prediction of the next exposure's gear error to a proportional
//! correction. It is meant for right ascension.
//!
//! It needs more than the error: the frame's time, the exposure, the
//! star's SNR, the RA rate and where the scope points. The mount passes
//! these each frame through [`GuideAlgorithm::set_context`].

mod gp;
pub mod gp_guider;
mod math;

use super::{AlgorithmContext, GuideAlgorithm};
use crate::transform::PierSide;
use gp_guider::{GaussianProcessGuider, GpGuideParameters, GpHyperparameters};

const DEFAULT_CONTROL_GAIN: f64 = 0.6;
const DEFAULT_PERIOD_LENGTHS_FOR_INFERENCE: f64 = 2.0;
const DEFAULT_MIN_MOVE: f64 = 0.2;
const DEFAULT_LENGTH_SCALE_SE0: f64 = 700.0;
const DEFAULT_SIGNAL_VARIANCE_SE0: f64 = 20.0;
const DEFAULT_LENGTH_SCALE_PER: f64 = 10.0;
const DEFAULT_PERIOD_LENGTH_PER: f64 = 200.0;
const DEFAULT_SIGNAL_VARIANCE_PER: f64 = 20.0;
const DEFAULT_LENGTH_SCALE_SE1: f64 = 25.0;
const DEFAULT_SIGNAL_VARIANCE_SE1: f64 = 10.0;
const DEFAULT_PERIOD_LENGTHS_FOR_PERIOD_ESTIMATION: f64 = 2.0;
const DEFAULT_NUM_POINTS_FOR_APPROXIMATION: usize = 100;
const DEFAULT_PREDICTION_GAIN: f64 = 0.5;
/// The most of the worm period that may pass while guiding is stopped for
/// the model to be kept.
const DEFAULT_NORESET_MAX_PCT_PERIOD: f64 = 40.0;
const DEFAULT_COMPUTE_PERIOD: bool = true;

/// SI seconds per sidereal second, as PHD2 rounds it.
const SIDEREAL_SECONDS_PER_SEC: f64 = 0.9973;

/// PHD2's default hyperparameters.
pub const DEFAULT_HYPERPARAMETERS: GpHyperparameters = GpHyperparameters {
    se0k_length_scale: DEFAULT_LENGTH_SCALE_SE0,
    se0k_signal_variance: DEFAULT_SIGNAL_VARIANCE_SE0,
    pk_length_scale: DEFAULT_LENGTH_SCALE_PER,
    pk_signal_variance: DEFAULT_SIGNAL_VARIANCE_PER,
    se1k_length_scale: DEFAULT_LENGTH_SCALE_SE1,
    se1k_signal_variance: DEFAULT_SIGNAL_VARIANCE_SE1,
    pk_period_length: DEFAULT_PERIOD_LENGTH_PER,
};

fn default_parameters() -> GpGuideParameters {
    GpGuideParameters {
        control_gain: DEFAULT_CONTROL_GAIN,
        min_move: DEFAULT_MIN_MOVE,
        prediction_gain: DEFAULT_PREDICTION_GAIN,
        min_periods_for_inference: DEFAULT_PERIOD_LENGTHS_FOR_INFERENCE,
        min_periods_for_period_estimation: DEFAULT_PERIOD_LENGTHS_FOR_PERIOD_ESTIMATION,
        points_for_approximation: DEFAULT_NUM_POINTS_FOR_APPROXIMATION,
        compute_period: DEFAULT_COMPUTE_PERIOD,
        hyperparameters: DEFAULT_HYPERPARAMETERS,
    }
}

/// Predictive PEC, PHD2's `GuideAlgorithmGaussianProcess`.
#[derive(Clone, Debug)]
pub struct PredictivePec {
    gpg: GaussianProcessGuider,
    /// No model updates while guide output is off.
    block_updates: bool,
    /// Correct from the prediction alone, ignoring the measurements.
    dark_tracking: bool,
    retain_model_pct: f64,
    /// Where guiding last started: right ascension in radians and pier
    /// side.
    guiding_ra: Option<f64>,
    guiding_pier_side: PierSide,
    /// When guiding last stopped, in seconds.
    guiding_stopped_time: Option<f64>,
    context: AlgorithmContext,
}

impl Default for PredictivePec {
    fn default() -> Self {
        let context = AlgorithmContext::default();
        let mut gpg = GaussianProcessGuider::new(default_parameters(), seconds(context.time_ms));
        gpg.reset(seconds(context.time_ms));
        Self {
            gpg,
            block_updates: false,
            dark_tracking: false,
            retain_model_pct: DEFAULT_NORESET_MAX_PCT_PERIOD,
            guiding_ra: None,
            guiding_pier_side: PierSide::Unknown,
            guiding_stopped_time: None,
            context,
        }
    }
}

fn seconds(ms: u64) -> f64 {
    ms as f64 / 1000.0
}

impl PredictivePec {
    fn now(&self) -> f64 {
        seconds(self.context.time_ms)
    }

    /// The model, for inspection.
    pub fn model(&self) -> &GaussianProcessGuider {
        &self.gpg
    }

    pub fn control_gain(&self) -> f64 {
        self.gpg.parameters().control_gain
    }

    /// The share of the measured error corrected each frame. A negative
    /// value is refused and the default 0.6 is used.
    pub fn set_control_gain(&mut self, v: f64) -> bool {
        let ok = v >= 0.0;
        self.gpg
            .set_control_gain(if ok { v } else { DEFAULT_CONTROL_GAIN });
        ok
    }

    pub fn min_move(&self) -> f64 {
        self.gpg.parameters().min_move
    }

    /// Errors smaller than this, in pixels, get no proportional
    /// correction. A negative value is refused and the default 0.2 is
    /// used.
    pub fn set_min_move(&mut self, v: f64) -> bool {
        let ok = v >= 0.0;
        self.gpg.set_min_move(if ok { v } else { DEFAULT_MIN_MOVE });
        ok
    }

    pub fn prediction_gain(&self) -> f64 {
        self.gpg.parameters().prediction_gain
    }

    /// The share of the prediction added, from 0 to 1. A value outside
    /// that range is refused and the default 0.5 is used.
    pub fn set_prediction_gain(&mut self, v: f64) -> bool {
        let ok = (0.0..=1.0).contains(&v);
        self.gpg
            .set_prediction_gain(if ok { v } else { DEFAULT_PREDICTION_GAIN });
        ok
    }

    pub fn period_lengths_inference(&self) -> f64 {
        self.gpg.parameters().min_periods_for_inference
    }

    /// Periods of data before the prediction is fully blended in. A
    /// negative value is refused and the default 2 is used.
    pub fn set_period_lengths_inference(&mut self, v: f64) -> bool {
        let ok = v >= 0.0;
        self.gpg.set_period_lengths_inference(if ok {
            v
        } else {
            DEFAULT_PERIOD_LENGTHS_FOR_INFERENCE
        });
        ok
    }

    pub fn period_lengths_period_estimation(&self) -> f64 {
        self.gpg.parameters().min_periods_for_period_estimation
    }

    /// Periods of data before the period is estimated. A negative value is
    /// refused and the default 2 is used.
    pub fn set_period_lengths_period_estimation(&mut self, v: f64) -> bool {
        let ok = v >= 0.0;
        self.gpg.set_period_lengths_period_estimation(if ok {
            v
        } else {
            DEFAULT_PERIOD_LENGTHS_FOR_PERIOD_ESTIMATION
        });
        ok
    }

    pub fn num_points_for_approximation(&self) -> usize {
        self.gpg.parameters().points_for_approximation
    }

    /// Grid points the Gaussian process is fitted to.
    pub fn set_num_points_for_approximation(&mut self, v: usize) {
        self.gpg.set_num_points_for_approximation(v);
    }

    pub fn compute_period(&self) -> bool {
        self.gpg.parameters().compute_period
    }

    /// Estimate the period from the data, rather than keep the one set.
    pub fn set_compute_period(&mut self, v: bool) {
        self.gpg.set_compute_period(v);
    }

    pub fn hyperparameters(&self) -> GpHyperparameters {
        self.gpg.hyperparameters()
    }

    /// Sets the hyperparameters. Each length scale and the period must be
    /// at least 1, and each signal variance not negative; a refused value
    /// takes its default, and the result is `false`.
    pub fn set_hyperparameters(&mut self, h: &GpHyperparameters) -> bool {
        let d = DEFAULT_HYPERPARAMETERS;
        let mut ok = true;
        let mut check = |v: f64, valid: bool, default: f64| {
            if valid {
                v
            } else {
                ok = false;
                default
            }
        };
        let checked = GpHyperparameters {
            se0k_length_scale: check(
                h.se0k_length_scale,
                h.se0k_length_scale >= 1.0,
                d.se0k_length_scale,
            ),
            se0k_signal_variance: check(
                h.se0k_signal_variance,
                h.se0k_signal_variance >= 0.0,
                d.se0k_signal_variance,
            ),
            pk_length_scale: check(
                h.pk_length_scale,
                h.pk_length_scale >= 1.0,
                d.pk_length_scale,
            ),
            pk_signal_variance: check(
                h.pk_signal_variance,
                h.pk_signal_variance >= 0.0,
                d.pk_signal_variance,
            ),
            se1k_length_scale: check(
                h.se1k_length_scale,
                h.se1k_length_scale >= 1.0,
                d.se1k_length_scale,
            ),
            se1k_signal_variance: check(
                h.se1k_signal_variance,
                h.se1k_signal_variance >= 0.0,
                d.se1k_signal_variance,
            ),
            pk_period_length: check(
                h.pk_period_length,
                h.pk_period_length >= 1.0,
                d.pk_period_length,
            ),
        };
        self.gpg.set_hyperparameters(&checked);
        ok
    }

    pub fn dark_tracking(&self) -> bool {
        self.dark_tracking
    }

    /// Corrects from the prediction alone, ignoring the measurements.
    pub fn set_dark_tracking(&mut self, v: bool) {
        self.dark_tracking = v;
    }

    pub fn retain_model_pct(&self) -> f64 {
        self.retain_model_pct
    }

    /// The most of the worm period, in percent, that may pass between
    /// guiding stopping and starting again on the same side of the pier
    /// for the model to be kept.
    pub fn set_retain_model_pct(&mut self, v: f64) {
        self.retain_model_pct = v;
    }

    /// PHD2's `GetRAGuideRate` for the time a dither shifts the gear by:
    /// pixels per second of gear time. Without a calibration the dither
    /// is taken as no shift.
    fn gear_rate(&self) -> Option<f64> {
        self.context.ra_gear_rate.filter(|r| *r > 0.0)
    }
}

impl GuideAlgorithm for PredictivePec {
    fn name(&self) -> &'static str {
        "Predictive PEC"
    }

    fn settings_summary(&self) -> String {
        let h = self.hyperparameters();
        format!(
            "Control gain = {:.3}\n\
             Prediction gain = {:.3}\n\
             Minimum move = {:.3}\n\
             Hyperparameters\n\
             \tLength scale long range SE kernel = {:.3}\n\
             \tSignal variance long range SE kernel = {:.3}\n\
             \tLength scale periodic kernel = {:.3}\n\
             \tSignal variance periodic kernel = {:.3}\n\
             \tLength scale short range SE kernel = {:.3}\n\
             \tSignal variance short range SE kernel = {:.3}\n\
             \tPeriod length periodic kernel = {:.3}\n\
             \tFFT called after = {:.3} worm cycles\n\
             \tAuto-adjust period length = {}\n",
            self.control_gain(),
            self.prediction_gain(),
            PredictivePec::min_move(self),
            h.se0k_length_scale,
            h.se0k_signal_variance,
            h.pk_length_scale,
            h.pk_signal_variance,
            h.se1k_length_scale,
            h.se1k_signal_variance,
            h.pk_period_length,
            self.period_lengths_period_estimation(),
            if self.compute_period() { "On" } else { "Off" }
        )
    }

    fn set_context(&mut self, ctx: &AlgorithmContext) {
        self.context = *ctx;
    }

    fn result(&mut self, input: f64) -> f64 {
        if self.block_updates {
            return 0.0;
        }
        if self.dark_tracking {
            return self.deduce_result();
        }
        let exposure = f64::from(self.context.exposure_ms) / 1000.0;
        let now = self.now();
        self.gpg
            .result(input, self.context.snr, exposure, now, None)
    }

    fn deduce_result(&mut self) -> f64 {
        let exposure = f64::from(self.context.exposure_ms) / 1000.0;
        let now = self.now();
        self.gpg.deduce_result(exposure, now, None)
    }

    fn reset(&mut self) {
        let now = self.now();
        self.gpg.reset(now);
    }

    fn min_move(&self) -> f64 {
        PredictivePec::min_move(self)
    }

    /// Keeps the model if guiding starts again on the same side of the
    /// pier before the worm has turned 40% of a period, counting both the
    /// time stopped and any move in right ascension.
    fn guiding_started(&mut self) {
        let now = self.now();
        let prev_ra = self.guiding_ra;
        self.guiding_ra = self.context.right_ascension;
        let prev_side = self.guiding_pier_side;
        self.guiding_pier_side = self.context.pier_side;

        let mut need_reset = true;
        let mut ra_offset = 0.0;
        if let (Some(ra), Some(prev), Some(stopped)) =
            (self.guiding_ra, prev_ra, self.guiding_stopped_time)
            && prev_side != PierSide::Unknown
            && prev_side == self.guiding_pier_side
        {
            // an increase in RA turns the worm back relative to tracking
            let hours = norm((prev - ra).to_degrees() / 15.0, -12.0, 12.0);
            ra_offset = hours * 3600.0 / SIDEREAL_SECONDS_PER_SEC;
            let worm_offset = (now - stopped) + ra_offset;
            let period_length = self.gpg.hyperparameters().pk_period_length;
            if worm_offset.abs() < self.retain_model_pct / 100.0 * period_length {
                need_reset = false;
            }
            // the model cannot run gear time backwards
            if !need_reset && worm_offset < 0.0 {
                need_reset = true;
            }
        }

        if need_reset {
            self.reset();
        } else {
            // shift the gear time, like a dither
            self.gpg.guiding_dithered(ra_offset, 1.0);
        }
    }

    /// Notes when guiding stopped; the model is kept for a restart.
    fn guiding_stopped(&mut self) {
        self.guiding_stopped_time = Some(self.now());
    }

    fn guiding_paused(&mut self) {}

    fn guiding_resumed(&mut self) {}

    fn guiding_dithered(&mut self, amount: f64) {
        match self.gear_rate() {
            Some(rate) => self.gpg.guiding_dithered(amount, rate),
            None => self.gpg.guiding_dithered(0.0, 1.0),
        }
    }

    fn guiding_dither_settle_done(&mut self, success: bool) {
        self.gpg.guiding_dither_settle_done(success);
    }

    fn direct_move_applied(&mut self, amount: f64) {
        self.gpg
            .direct_move_applied(amount, self.gear_rate().unwrap_or(1.0));
    }

    /// Model updates are blocked while guide output is off.
    fn guiding_disabled(&mut self) {
        self.block_updates = true;
        self.guiding_stopped();
    }

    fn guiding_enabled(&mut self) {
        self.block_updates = false;
    }
}

/// PHD2's `norm`: `val` wrapped into `[start, end)`.
fn norm(val: f64, start: f64, end: f64) -> f64 {
    let range = end - start;
    let ofs = val - start;
    val - (ofs / range).floor() * range
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(time_ms: u64) -> AlgorithmContext {
        AlgorithmContext {
            time_ms,
            exposure_ms: 2000,
            snr: 50.0,
            ra_gear_rate: Some(10.0),
            right_ascension: Some(1.0),
            pier_side: PierSide::West,
        }
    }

    #[test]
    fn defaults_are_phd2s() {
        let p = PredictivePec::default();
        assert_eq!(p.control_gain(), 0.6);
        assert_eq!(p.min_move(), 0.2);
        assert_eq!(p.prediction_gain(), 0.5);
        assert_eq!(p.period_lengths_inference(), 2.0);
        assert_eq!(p.num_points_for_approximation(), 100);
        let h = p.hyperparameters();
        assert!((h.pk_period_length - 200.0).abs() < 1e-9);
        assert!((h.pk_length_scale - 10.0).abs() < 1e-9);
        assert!((h.se0k_length_scale - 700.0).abs() < 1e-9);
    }

    #[test]
    fn refused_settings_take_the_defaults() {
        let mut p = PredictivePec::default();
        assert!(!p.set_control_gain(-1.0));
        assert_eq!(p.control_gain(), 0.6);
        assert!(!p.set_prediction_gain(1.5));
        assert_eq!(p.prediction_gain(), 0.5);
        let mut h = p.hyperparameters();
        h.pk_period_length = 0.5;
        h.se1k_signal_variance = 3.0;
        assert!(!p.set_hyperparameters(&h));
        let h = p.hyperparameters();
        assert!((h.pk_period_length - 200.0).abs() < 1e-9);
        assert!((h.se1k_signal_variance - 3.0).abs() < 1e-9);
    }

    #[test]
    fn at_first_it_is_a_proportional_controller() {
        let mut p = PredictivePec::default();
        p.set_context(&ctx(10_000));
        p.guiding_started();
        assert!((p.result(1.0) - 0.6).abs() < 1e-12);
        p.set_context(&ctx(12_000));
        assert_eq!(p.result(0.1), 0.0, "below the minimum move");
    }

    #[test]
    fn with_guide_output_off_it_does_nothing() {
        let mut p = PredictivePec::default();
        p.set_context(&ctx(10_000));
        p.guiding_disabled();
        assert_eq!(p.result(1.0), 0.0);
        p.guiding_enabled();
        assert!(p.result(1.0) > 0.0);
    }

    fn guide_for(p: &mut PredictivePec, from_ms: u64, frames: u64) -> u64 {
        let mut t = from_ms;
        for _ in 0..frames {
            p.set_context(&ctx(t));
            p.result(0.5);
            t += 2000;
        }
        t
    }

    #[test]
    fn a_short_stop_keeps_the_model() {
        let mut p = PredictivePec::default();
        p.set_context(&ctx(0));
        p.guiding_started();
        let t = guide_for(&mut p, 0, 30);
        let n = p.model().number_of_measurements();
        p.guiding_stopped();
        // 40 s of a 200 s period: 20%
        p.set_context(&ctx(t + 40_000));
        p.guiding_started();
        assert_eq!(p.model().number_of_measurements(), n);
    }

    #[test]
    fn a_long_stop_or_a_pier_flip_resets_the_model() {
        let mut p = PredictivePec::default();
        p.set_context(&ctx(0));
        p.guiding_started();
        let t = guide_for(&mut p, 0, 30);
        p.guiding_stopped();
        p.set_context(&ctx(t + 100_000));
        p.guiding_started();
        assert_eq!(p.model().number_of_measurements(), 1);

        let t = guide_for(&mut p, t + 100_000, 30);
        p.guiding_stopped();
        let mut flipped = ctx(t + 10_000);
        flipped.pier_side = PierSide::East;
        p.set_context(&flipped);
        p.guiding_started();
        assert_eq!(p.model().number_of_measurements(), 1);
    }

    #[test]
    fn norm_wraps_like_phd2() {
        assert!((norm(13.0, -12.0, 12.0) + 11.0).abs() < 1e-12);
        assert!((norm(-12.0, -12.0, 12.0) + 12.0).abs() < 1e-12);
        assert!((norm(3.0, -12.0, 12.0) - 3.0).abs() < 1e-12);
    }
}
