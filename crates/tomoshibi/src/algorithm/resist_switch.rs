// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/guide_algorithm_resistswitch.cpp, at commit 9174a18.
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
const DEFAULT_AGGRESSION: f64 = 1.0;
const HISTORY_SIZE: usize = 10;

/// Corrects on one side only, and changes side when the recent errors make
/// a compelling case. It avoids reversing an axis that has backlash.
///
/// PHD2's default for declination.
#[derive(Clone, Debug)]
pub struct ResistSwitch {
    min_move: f64,
    aggression: f64,
    fast_switch: bool,
    history: [f64; HISTORY_SIZE],
    current_side: i32,
}

impl Default for ResistSwitch {
    fn default() -> Self {
        Self {
            min_move: DEFAULT_MIN_MOVE,
            aggression: DEFAULT_AGGRESSION,
            fast_switch: true,
            history: [0.0; HISTORY_SIZE],
            current_side: 0,
        }
    }
}

fn sign(x: f64) -> i32 {
    if x > 0.0 {
        1
    } else if x < 0.0 {
        -1
    } else {
        0
    }
}

impl ResistSwitch {
    /// Builds the algorithm, applying PHD2's fallback to any refused value.
    pub fn new(min_move: f64, aggression: f64, fast_switch: bool) -> Self {
        let mut a = Self::default();
        a.set_min_move(min_move);
        a.set_aggression(aggression);
        a.set_fast_switch(fast_switch);
        a
    }

    pub fn min_move(&self) -> f64 {
        self.min_move
    }

    pub fn aggression(&self) -> f64 {
        self.aggression
    }

    pub fn fast_switch(&self) -> bool {
        self.fast_switch
    }

    /// Errors smaller than this, in pixels, get no correction. Zero or a
    /// negative value is refused and the default 0.2 is used. An accepted
    /// value also forgets the current side.
    pub fn set_min_move(&mut self, min_move: f64) -> bool {
        if min_move <= 0.0 {
            self.min_move = DEFAULT_MIN_MOVE;
            false
        } else {
            self.min_move = min_move;
            self.current_side = 0;
            true
        }
    }

    /// The share of the error to correct, from 0 to 1. A value outside
    /// that range is refused and the default 1.0 is used.
    pub fn set_aggression(&mut self, aggression: f64) -> bool {
        if !(0.0..=1.0).contains(&aggression) {
            self.aggression = DEFAULT_AGGRESSION;
            false
        } else {
            self.aggression = aggression;
            true
        }
    }

    /// Whether an error over three times the minimum move changes side at
    /// once.
    pub fn set_fast_switch(&mut self, enable: bool) {
        self.fast_switch = enable;
    }

    /// Whether this frame's error should be corrected. Updates the side.
    fn accept(&mut self, input: f64) -> bool {
        if input.abs() < self.min_move {
            return false;
        }

        if self.fast_switch {
            let thresh = 3.0 * self.min_move;
            if sign(input) != self.current_side && input.abs() > thresh {
                // a large excursion: force the switch
                self.current_side = 0;
                for h in &mut self.history[..HISTORY_SIZE - 3] {
                    *h = 0.0;
                }
                for h in &mut self.history[HISTORY_SIZE - 3..] {
                    *h = input;
                }
            }
        }

        let mut dec_history = 0_i32;
        for &h in &self.history {
            if h.abs() > self.min_move {
                dec_history += sign(h);
            }
        }

        if self.current_side == 0 || self.current_side.signum() == -dec_history.signum() {
            if dec_history.abs() < 3 {
                // not compelling enough
                return false;
            }

            let mut oldest = 0.0_f64;
            let mut newest = 0.0_f64;
            for i in 0..3 {
                oldest += self.history[i];
                newest += self.history[HISTORY_SIZE - (i + 1)];
            }

            if newest.abs() <= oldest.abs() {
                // not getting worse
                return false;
            }

            self.current_side = dec_history.signum();
        }

        // false here means the star overshot, and the move is vetoed
        self.current_side == sign(input)
    }
}

impl GuideAlgorithm for ResistSwitch {
    fn min_move(&self) -> f64 {
        ResistSwitch::min_move(self)
    }

    fn name(&self) -> &'static str {
        "ResistSwitch"
    }

    fn log_name(&self) -> &'static str {
        "Resist Switch"
    }

    fn settings_summary(&self) -> String {
        format!(
            "Minimum move = {:.3} Aggression = {:.0}% FastSwitch = {}\n",
            self.min_move,
            self.aggression * 100.0,
            if self.fast_switch {
                "enabled"
            } else {
                "disabled"
            }
        )
    }

    fn result(&mut self, input: f64) -> f64 {
        self.history.rotate_left(1);
        self.history[HISTORY_SIZE - 1] = input;

        let mut rslt = if self.accept(input) { input } else { 0.0 };

        rslt *= self.aggression;

        rslt
    }

    fn reset(&mut self) {
        self.history = [0.0; HISTORY_SIZE];
        self.current_side = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_three_errors_on_one_side() {
        let mut a = ResistSwitch::default();
        assert_eq!(a.result(0.5), 0.0);
        assert_eq!(a.result(0.5), 0.0);
        // three on one side, and the newest three outweigh the oldest
        assert_eq!(a.result(0.5), 0.5);
        assert_eq!(a.result(0.4), 0.4);
    }

    #[test]
    fn vetoes_a_small_error_on_the_other_side() {
        let mut a = ResistSwitch::default();
        for _ in 0..3 {
            a.result(0.5);
        }
        assert_eq!(a.result(-0.3), 0.0);
        // still on the first side
        assert_eq!(a.result(0.3), 0.3);
    }

    #[test]
    fn fast_switch_changes_side_on_a_large_error() {
        let mut a = ResistSwitch::default();
        for _ in 0..3 {
            a.result(0.5);
        }
        // over 3 x 0.2 on the other side
        assert_eq!(a.result(-1.0), -1.0);
        assert_eq!(a.result(-0.3), -0.3);
    }

    #[test]
    fn without_fast_switch_a_large_error_is_vetoed() {
        let mut a = ResistSwitch::new(0.2, 1.0, false);
        for _ in 0..3 {
            a.result(0.5);
        }
        assert_eq!(a.result(-1.0), 0.0);
    }

    #[test]
    fn below_min_move_is_ignored_and_aggression_scales() {
        let mut a = ResistSwitch::new(0.2, 0.5, true);
        assert_eq!(a.result(0.1), 0.0);
        for _ in 0..2 {
            a.result(0.5);
        }
        assert_eq!(a.result(0.5), 0.25);
    }

    #[test]
    fn refused_settings_fall_back_as_phd2_does() {
        let mut a = ResistSwitch::default();
        assert!(!a.set_min_move(0.0));
        assert_eq!(a.min_move(), 0.2);
        assert!(!a.set_aggression(1.5));
        assert_eq!(a.aggression(), 1.0);
    }
}
