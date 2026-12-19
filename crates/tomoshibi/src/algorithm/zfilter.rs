// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/guide_algorithm_zfilter.cpp, at commit 9174a18.
//
// Created by Ken Self
// Copyright (c) 2018 Ken Self
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

use super::GuideAlgorithm;
use super::zfilter_design::{FilterDesign, ZFilterDesign};

const DEFAULT_MIN_MOVE: f64 = 0.1;
const DEFAULT_EXP_FACTOR: f64 = 2.0;
const ORDER: usize = 4;

/// Low-pass filters the star's uncorrected motion and corrects toward the
/// filtered value.
///
/// The algorithm adds its own past corrections back to each error to
/// rebuild the motion the mount would have shown unguided, filters that,
/// and returns the filtered value less the corrections already made.
#[derive(Clone, Debug)]
pub struct ZFilter {
    min_move: f64,
    exp_factor: f64,
    filter: ZFilterDesign,
    xv: Vec<f64>,
    yv: Vec<f64>,
    /// Sum of all corrections issued.
    sum_corr: f64,
}

impl Default for ZFilter {
    fn default() -> Self {
        let filter = Self::design_for(DEFAULT_EXP_FACTOR);
        let mut a = Self {
            min_move: DEFAULT_MIN_MOVE,
            exp_factor: DEFAULT_EXP_FACTOR,
            filter,
            xv: Vec::new(),
            yv: Vec::new(),
            sum_corr: 0.0,
        };
        a.reset();
        a
    }
}

impl ZFilter {
    /// Builds the algorithm, applying PHD2's fallback to any refused value.
    pub fn new(min_move: f64, exp_factor: f64) -> Self {
        let mut a = Self::default();
        a.set_min_move(min_move);
        a.set_exp_factor(exp_factor);
        a
    }

    pub fn min_move(&self) -> f64 {
        self.min_move
    }

    pub fn exp_factor(&self) -> f64 {
        self.exp_factor
    }

    /// The filter in use.
    pub fn filter(&self) -> &ZFilterDesign {
        &self.filter
    }

    /// Corrections smaller than this, in pixels, are not made. A negative
    /// value is refused and the default 0.1 is used. As in PHD2, a change
    /// clears the history.
    pub fn set_min_move(&mut self, min_move: f64) -> bool {
        let ok = min_move >= 0.0;
        self.min_move = if ok { min_move } else { DEFAULT_MIN_MOVE };
        self.reset();
        ok
    }

    /// The filter's corner period in exposures, divided by four. A value
    /// under 1 is refused and the default 2.0 is used. A change clears the
    /// history.
    pub fn set_exp_factor(&mut self, exp_factor: f64) -> bool {
        let ok = exp_factor >= 1.0;
        self.exp_factor = if ok { exp_factor } else { DEFAULT_EXP_FACTOR };
        self.filter = Self::design_for(self.exp_factor);
        self.reset();
        ok
    }

    fn design_for(exp_factor: f64) -> ZFilterDesign {
        let corner = exp_factor * 4.0;
        let design = if corner < 6.0 {
            FilterDesign::Butterworth
        } else {
            FilterDesign::Bessel
        };
        ZFilterDesign::new(design, ORDER, corner)
            .expect("an exposure factor of 1 or more gives a valid filter")
    }
}

impl GuideAlgorithm for ZFilter {
    fn min_move(&self) -> f64 {
        ZFilter::min_move(self)
    }

    fn name(&self) -> &'static str {
        "ZFilter"
    }

    fn settings_summary(&self) -> String {
        format!(
            "Type={}-{}, Exp-factor={:.1}, Minimum move = {:.3}\n",
            self.filter.design.name(),
            self.filter.order,
            self.filter.corner / 4.0,
            self.min_move
        )
    }

    fn result(&mut self, input: f64) -> f64 {
        let n = self.xv.len();

        // Shift the readings and results. The corrections made so far are
        // added to the input to get the uncorrected waveform.
        self.xv.copy_within(0..n - 1, 1);
        self.xv[0] = (input + self.sum_corr) / self.filter.gain;
        self.yv.copy_within(0..n - 1, 1);
        self.yv[0] = 0.0;

        let mut y = 0.0;
        for i in 0..n {
            y += self.xv[i] * self.filter.xcoeffs[i];
        }
        for i in 1..n {
            y += self.yv[i] * self.filter.ycoeffs[i];
        }
        self.yv[0] = y;

        // the difference from the uncorrected waveform
        let mut ret = y - self.sum_corr;
        if ret.abs() < self.min_move {
            ret = 0.0;
        }
        self.sum_corr += ret;

        ret
    }

    fn reset(&mut self) {
        self.xv = vec![0.0; self.filter.xcoeffs.len()];
        self.yv = vec![0.0; self.filter.ycoeffs.len()];
        self.sum_corr = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_a_fourth_order_bessel_at_eight_exposures() {
        let a = ZFilter::default();
        assert_eq!(a.filter().design, FilterDesign::Bessel);
        assert_eq!(a.filter().order, 4);
        assert_eq!(a.filter().corner, 8.0);
        assert_eq!(a.min_move(), 0.1);
    }

    #[test]
    fn a_short_corner_uses_butterworth() {
        let a = ZFilter::new(0.1, 1.0);
        assert_eq!(a.filter().design, FilterDesign::Butterworth);
        assert_eq!(a.filter().corner, 4.0);
    }

    #[test]
    fn the_first_result_is_the_input_scaled_by_the_filter() {
        let mut a = ZFilter::new(0.0, 2.0);
        // with empty history, y = x0 * input / gain, and x0 is 1
        let expected = 1.0 / a.filter().gain;
        assert!((a.result(1.0) - expected).abs() < 1e-12);
    }

    #[test]
    fn removes_a_steady_offset_from_a_mount_that_obeys() {
        let mut a = ZFilter::new(0.0, 2.0);
        let offset = 2.0;
        let mut corrected = 0.0;
        let mut error = offset;
        for _ in 0..60 {
            corrected += a.result(error);
            error = offset - corrected;
        }
        assert!(error.abs() < 0.01, "left {error}");
    }

    #[test]
    fn follows_a_steady_drift_with_a_bounded_lag() {
        let mut a = ZFilter::new(0.0, 2.0);
        let mut corrected = 0.0;
        let mut error = 0.0;
        for i in 0..200 {
            let drift = 0.05 * f64::from(i);
            error = drift - corrected;
            corrected += a.result(error);
        }
        // the filter lags a ramp by a fixed number of samples
        assert!(error > 0.0 && error < 0.5, "error {error}");
    }

    #[test]
    fn small_corrections_are_not_made() {
        let mut a = ZFilter::default();
        assert_eq!(a.result(0.05), 0.0);
    }

    #[test]
    fn refused_settings_fall_back_and_changes_clear_history() {
        let mut a = ZFilter::default();
        a.result(1.0);
        assert!(!a.set_min_move(-1.0));
        assert_eq!(a.min_move(), 0.1);
        assert!(!a.set_exp_factor(0.5));
        assert_eq!(a.exp_factor(), 2.0);

        let mut fresh = ZFilter::default();
        assert_eq!(a.result(1.0), fresh.result(1.0));
    }
}
