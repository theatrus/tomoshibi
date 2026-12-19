// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/guide_algorithm_lowpass2.cpp, at commit 9174a18.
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
const DEFAULT_AGGRESSIVENESS: f64 = 80.0;
const HISTORY_SIZE: usize = 10;

/// Corrects by the slope of the recent errors, and drops its history when
/// the star jumps or the slope stops being useful.
#[derive(Clone, Debug)]
pub struct Lowpass2 {
    min_move: f64,
    aggressiveness: f64,
    axis_stats: WindowedAxisStats,
    time_base: i32,
    rejects: i32,
}

impl Default for Lowpass2 {
    fn default() -> Self {
        Self {
            min_move: DEFAULT_MIN_MOVE,
            aggressiveness: DEFAULT_AGGRESSIVENESS,
            axis_stats: WindowedAxisStats::new(HISTORY_SIZE),
            time_base: 0,
            rejects: 0,
        }
    }
}

impl Lowpass2 {
    /// Builds the algorithm. A refused value leaves the default in place.
    pub fn new(min_move: f64, aggressiveness: f64) -> Self {
        let mut a = Self::default();
        a.set_min_move(min_move);
        a.set_aggressiveness(aggressiveness);
        a
    }

    pub fn min_move(&self) -> f64 {
        self.min_move
    }

    pub fn aggressiveness(&self) -> f64 {
        self.aggressiveness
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

    /// The share of the computed correction to apply, in percent. A
    /// negative value is refused and the value in use stays, as it does in
    /// PHD2.
    pub fn set_aggressiveness(&mut self, aggressiveness: f64) -> bool {
        if aggressiveness < 0.0 {
            false
        } else {
            self.aggressiveness = aggressiveness;
            true
        }
    }
}

impl GuideAlgorithm for Lowpass2 {
    fn min_move(&self) -> f64 {
        Lowpass2::min_move(self)
    }

    fn name(&self) -> &'static str {
        "Lowpass2"
    }

    fn settings_summary(&self) -> String {
        format!(
            "Aggressiveness = {:.3}, Minimum move = {:.3}\n",
            self.aggressiveness, self.min_move
        )
    }

    fn result(&mut self, input: f64) -> f64 {
        let t = f64::from(self.time_base);
        self.time_base += 1;
        self.axis_stats.add_guide_info(t, input);
        let numpts = self.axis_stats.count();
        let attenuation = self.aggressiveness / 100.0;
        let mut ret;

        if numpts < 4 {
            // don't fall behind while the history fills
            ret = input * attenuation;
        } else if input.abs() > 4.0 * self.min_move {
            // an outlier deflection: dump the history
            ret = input * attenuation;
            self.reset();
        } else {
            let (new_slope, _intercept) = self.axis_stats.linear_fit();
            ret = new_slope * numpts as f64 * attenuation;
            // don't push the star further in the wrong direction
            if input * ret < 0.0 {
                ret = 0.0;
            }
        }

        if ret.abs() > input.abs() {
            // keep the correction below the size of the last deflection
            ret = input * attenuation;
            self.rejects += 1;
            if self.rejects > 3 {
                // the slope is not useful
                self.reset();
            }
        } else {
            self.rejects = 0;
        }

        if input.abs() < self.min_move {
            ret = 0.0;
        }

        ret
    }

    fn reset(&mut self) {
        self.axis_stats.clear_all();
        self.time_base = 0;
        self.rejects = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn scales_the_input_while_history_fills() {
        let mut a = Lowpass2::default();
        assert!(close(a.result(0.5), 0.4));
        assert!(close(a.result(0.5), 0.4));
        assert!(close(a.result(0.5), 0.4));
    }

    #[test]
    fn uses_the_slope_once_it_has_four_points() {
        let mut a = Lowpass2::default();
        a.result(0.3);
        a.result(0.4);
        a.result(0.5);
        // four points on a line of slope 0.1: 0.1 * 4 * 0.8
        assert!(close(a.result(0.6), 0.32));
    }

    #[test]
    fn a_flat_history_gives_no_correction() {
        let mut a = Lowpass2::default();
        for _ in 0..3 {
            a.result(0.5);
        }
        assert!(close(a.result(0.5), 0.0));
    }

    #[test]
    fn an_outlier_dumps_the_history() {
        let mut a = Lowpass2::default();
        for _ in 0..4 {
            a.result(0.5);
        }
        // over 4 x 0.2
        assert!(close(a.result(1.0), 0.8));
        // the history is empty again, so the input is scaled
        assert!(close(a.result(0.5), 0.4));
    }

    #[test]
    fn below_min_move_gives_no_correction() {
        let mut a = Lowpass2::default();
        assert_eq!(a.result(0.1), 0.0);
    }

    #[test]
    fn a_refused_aggressiveness_keeps_the_value_in_use() {
        let mut a = Lowpass2::new(0.2, 50.0);
        assert!(!a.set_aggressiveness(-1.0));
        assert_eq!(a.aggressiveness(), 50.0);
    }
}
