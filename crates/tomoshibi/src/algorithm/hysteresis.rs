// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/guide_algorithm_hysteresis.cpp, at commit 9174a18.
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

const DEFAULT_MIN_MOVE: f64 = 0.2;
const DEFAULT_HYSTERESIS: f64 = 0.1;
const DEFAULT_AGGRESSION: f64 = 0.7;
const MAX_AGGRESSION: f64 = 2.0;
const MAX_HYSTERESIS: f64 = 0.99;

/// Blends this frame's error with the last correction, then scales it.
///
/// PHD2's default for right ascension.
#[derive(Clone, Debug)]
pub struct Hysteresis {
    min_move: f64,
    hysteresis: f64,
    aggression: f64,
    last_move: f64,
}

impl Default for Hysteresis {
    fn default() -> Self {
        Self {
            min_move: DEFAULT_MIN_MOVE,
            hysteresis: DEFAULT_HYSTERESIS,
            aggression: DEFAULT_AGGRESSION,
            last_move: 0.0,
        }
    }
}

impl Hysteresis {
    /// Builds the algorithm, applying PHD2's fallback to any refused value.
    pub fn new(min_move: f64, hysteresis: f64, aggression: f64) -> Self {
        let mut a = Self::default();
        a.set_min_move(min_move);
        a.set_hysteresis(hysteresis);
        a.set_aggression(aggression);
        a
    }

    pub fn min_move(&self) -> f64 {
        self.min_move
    }

    pub fn hysteresis(&self) -> f64 {
        self.hysteresis
    }

    pub fn aggression(&self) -> f64 {
        self.aggression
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

    /// The share of the last correction carried into this one, from 0 to
    /// 0.99. A value outside that range is refused and clipped into it.
    pub fn set_hysteresis(&mut self, hysteresis: f64) -> bool {
        if !(0.0..=MAX_HYSTERESIS).contains(&hysteresis) {
            self.hysteresis = clip(hysteresis, 0.0, MAX_HYSTERESIS);
            false
        } else {
            self.hysteresis = hysteresis;
            true
        }
    }

    /// The share of the blended error to correct, from 0 to 2. A value
    /// outside that range is refused and the default 0.7 is used.
    pub fn set_aggression(&mut self, aggression: f64) -> bool {
        // PHD2 forgets the last move here, and in no other setter
        self.last_move = 0.0;
        if !(0.0..=MAX_AGGRESSION).contains(&aggression) {
            self.aggression = DEFAULT_AGGRESSION;
            false
        } else {
            self.aggression = aggression;
            true
        }
    }
}

/// PHD2's `wxClip`: the upper bound is tested first.
fn clip(v: f64, lo: f64, hi: f64) -> f64 {
    if v > hi {
        hi
    } else if v < lo {
        lo
    } else {
        v
    }
}

impl GuideAlgorithm for Hysteresis {
    fn min_move(&self) -> f64 {
        Hysteresis::min_move(self)
    }

    fn name(&self) -> &'static str {
        "Hysteresis"
    }

    fn settings_summary(&self) -> String {
        format!(
            "Hysteresis = {:.3}, Aggression = {:.3}, Minimum move = {:.3}\n",
            self.hysteresis, self.aggression, self.min_move
        )
    }

    fn result(&mut self, input: f64) -> f64 {
        let mut ret = (1.0 - self.hysteresis) * input + self.hysteresis * self.last_move;

        ret *= self.aggression;

        if input.abs() < self.min_move {
            ret = 0.0;
        }

        self.last_move = ret;

        ret
    }

    fn reset(&mut self) {
        self.last_move = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_aggression_forgets_the_last_move() {
        let mut a = Hysteresis::new(0.2, 0.1, 0.7);
        a.result(1.0);
        a.set_aggression(0.8);
        // no share of the earlier move: 0.9 * 1.0 * 0.8
        assert!((a.result(1.0) - 0.72).abs() < 1e-12);

        // the other setters keep it
        a.set_hysteresis(0.1);
        a.set_min_move(0.2);
        assert!((a.result(1.0) - (0.9 + 0.1 * 0.72) * 0.8).abs() < 1e-12);
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    #[test]
    fn blends_the_last_move_and_applies_min_move() {
        let mut a = Hysteresis::default();
        // (0.9 * 1.0 + 0.1 * 0) * 0.7
        assert!(close(a.result(1.0), 0.63));
        // below the minimum move: no correction, and the history is zeroed
        assert_eq!(a.result(0.1), 0.0);
        // (0.9 * -0.5 + 0.1 * 0) * 0.7
        assert!(close(a.result(-0.5), -0.315));
        // (0.9 * -0.5 + 0.1 * -0.315) * 0.7
        assert!(close(a.result(-0.5), -0.33705));
    }

    #[test]
    fn reset_clears_the_last_move() {
        let mut a = Hysteresis::default();
        a.result(1.0);
        a.reset();
        assert!(close(a.result(1.0), 0.63));
    }

    #[test]
    fn refused_settings_fall_back_as_phd2_does() {
        let mut a = Hysteresis::default();
        assert!(!a.set_min_move(-1.0));
        assert_eq!(a.min_move(), 0.2);
        assert!(!a.set_hysteresis(1.5));
        assert_eq!(a.hysteresis(), 0.99);
        assert!(!a.set_hysteresis(-0.5));
        assert_eq!(a.hysteresis(), 0.0);
        assert!(!a.set_aggression(2.5));
        assert_eq!(a.aggression(), 0.7);
        assert!(a.set_aggression(2.0));
        assert_eq!(a.aggression(), 2.0);
    }
}
