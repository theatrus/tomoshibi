// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/guide_algorithm_lowpass.cpp, at commit 9174a18.
//
// Created by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// Based upon work by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

use super::GuideAlgorithm;
use crate::stats::WindowedAxisStats;

const DEFAULT_MIN_MOVE: f64 = 0.2;
const DEFAULT_SLOPE_WEIGHT: f64 = 5.0;
const HISTORY_SIZE: usize = 10;

/// Corrects by the median of the recent errors plus a weighted slope, so
/// it follows slow drift and ignores frame-to-frame noise.
#[derive(Clone, Debug)]
pub struct Lowpass {
    min_move: f64,
    slope_weight: f64,
    axis_stats: WindowedAxisStats,
    time_base: i32,
}

impl Default for Lowpass {
    fn default() -> Self {
        let mut a = Self {
            min_move: DEFAULT_MIN_MOVE,
            slope_weight: DEFAULT_SLOPE_WEIGHT,
            // the window is trimmed by hand in `result`
            axis_stats: WindowedAxisStats::new(0),
            time_base: 0,
        };
        a.reset();
        a
    }
}

impl Lowpass {
    /// Builds the algorithm, applying PHD2's fallback to any refused value.
    pub fn new(min_move: f64, slope_weight: f64) -> Self {
        let mut a = Self::default();
        a.set_min_move(min_move);
        a.set_slope_weight(slope_weight);
        a
    }

    pub fn min_move(&self) -> f64 {
        self.min_move
    }

    pub fn slope_weight(&self) -> f64 {
        self.slope_weight
    }

    /// Errors smaller than this, in pixels, get no correction. A negative
    /// value is refused and the default 0.2 is used.
    pub fn set_min_move(&mut self, min_move: f64) -> bool {
        if min_move < 0.0 {
            self.min_move = DEFAULT_MIN_MOVE;
            false
        } else {
            self.min_move = min_move;
            true
        }
    }

    /// The weight of the slope term. A negative value is refused and the
    /// default 5.0 is used.
    pub fn set_slope_weight(&mut self, slope_weight: f64) -> bool {
        if slope_weight < 0.0 {
            self.slope_weight = DEFAULT_SLOPE_WEIGHT;
            false
        } else {
            self.slope_weight = slope_weight;
            true
        }
    }

    fn next_time(&mut self) -> f64 {
        let t = f64::from(self.time_base);
        self.time_base += 1;
        t
    }
}

impl GuideAlgorithm for Lowpass {
    fn min_move(&self) -> f64 {
        Lowpass::min_move(self)
    }

    fn name(&self) -> &'static str {
        "Lowpass"
    }

    fn settings_summary(&self) -> String {
        format!(
            "Slope weight = {:.3}, Minimum move = {:.3}\n",
            self.slope_weight, self.min_move
        )
    }

    fn result(&mut self, input: f64) -> f64 {
        // The median covers eleven entries and the fit the newest ten, as
        // in the original algorithm.
        let t = self.next_time();
        self.axis_stats.add_guide_info(t, input);
        let median = self.axis_stats.median();
        self.axis_stats.remove_oldest_entry();
        let (slope, _intercept) = self.axis_stats.linear_fit();
        let mut ret = median + self.slope_weight * slope;

        if ret.abs() > input.abs() {
            ret = input;
        }

        if input.abs() < self.min_move {
            ret = 0.0;
        }

        ret
    }

    fn reset(&mut self) {
        self.axis_stats.clear_all();
        self.time_base = 0;

        // the window starts filled with zeros
        while self.axis_stats.count() < HISTORY_SIZE {
            let t = self.next_time();
            self.axis_stats.add_guide_info(t, 0.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Slope of the least-squares line through `ys` at unit spacing.
    fn slope_of(ys: &[f64]) -> f64 {
        let n = ys.len() as f64;
        let mean_x = (n - 1.0) / 2.0;
        let mean_y = ys.iter().sum::<f64>() / n;
        let mut sxy = 0.0;
        let mut sxx = 0.0;
        for (i, y) in ys.iter().enumerate() {
            let dx = i as f64 - mean_x;
            sxy += dx * (y - mean_y);
            sxx += dx * dx;
        }
        sxy / sxx
    }

    #[test]
    fn matches_median_plus_weighted_slope() {
        let inputs = [0.5, 0.6, 0.4, 0.7, 0.8, 0.9, 0.7, 1.0, 1.1, 0.9, 1.2, 1.3];
        let mut a = Lowpass::default();
        let mut history = vec![0.0_f64; HISTORY_SIZE];

        for &input in &inputs {
            history.push(input);
            let mut sorted = history.clone();
            sorted.sort_by(f64::total_cmp);
            let median = sorted[sorted.len() / 2]; // eleven entries
            history.remove(0);
            let mut expected = median + 5.0 * slope_of(&history);
            if expected.abs() > input.abs() {
                expected = input;
            }

            let got = a.result(input);
            assert!((got - expected).abs() < 1e-9, "{got} != {expected}");
        }
    }

    #[test]
    fn below_min_move_gives_no_correction() {
        let mut a = Lowpass::default();
        for _ in 0..20 {
            assert_eq!(a.result(0.1), 0.0);
        }
    }

    #[test]
    fn never_exceeds_the_input() {
        let mut a = Lowpass::default();
        for i in 0..30 {
            let input = 0.3 + 0.2 * f64::from(i);
            assert!(a.result(input).abs() <= input.abs());
        }
    }
}
