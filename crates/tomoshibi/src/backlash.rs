// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/backlash_comp.cpp and src/backlash_comp.h (BacklashComp and
// BLCHistory), at commit 9174a18.
//
// Created by Bruce Waddington
// Copyright (c) 2015 Bruce Waddington and Andy Galasso
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! Dec backlash compensation.
//!
//! When a Dec guide pulse reverses direction, [`BacklashComp`] adds a fixed
//! extra pulse to take up the slack in the gears. Unless the pulse is
//! fixed, it watches the next one or two Dec errors after each compensated
//! pulse and nudges the extra pulse up after undershoots and down after
//! overshoots, within a floor and a ceiling.
//!
//! PHD2's backlash measurement tool, part of its Guiding Assistant, is not
//! ported here.

/// The smallest compensation pulse, in milliseconds. Small enough to turn
/// compensation off in effect.
pub const MIN_COMP_AMOUNT: i32 = 20;
/// The largest compensation pulse, in milliseconds.
pub const MAX_COMP_AMOUNT: i32 = 8000;

const ENTRY_CAPACITY: usize = 3;
const HISTORY_DEPTH: usize = 10;

/// A Dec direction, as PHD2's guide direction for the axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecDirection {
    /// PHD2's `UP`: North.
    North,
    /// PHD2's `DOWN`: South.
    South,
}

impl DecDirection {
    /// The direction a positive Dec distance is corrected in, as PHD2's
    /// `MoveOffset`: positive goes South.
    fn of(distance: f64) -> Self {
        if distance > 0.0 {
            DecDirection::South
        } else {
            DecDirection::North
        }
    }
}

/// One compensated pulse and the errors after it.
#[derive(Clone, Debug, PartialEq)]
struct BlcEvent {
    /// The deflection that triggered the pulse, then the misses after it.
    /// A positive miss needed more correction (undershoot), a negative
    /// one less (overshoot).
    misses: Vec<f64>,
    initial_overshoot: bool,
    initial_undershoot: bool,
    stiction_seen: bool,
}

impl BlcEvent {
    fn new(trigger: f64) -> Self {
        Self {
            misses: vec![trigger],
            initial_overshoot: false,
            initial_undershoot: false,
            stiction_seen: false,
        }
    }

    fn add(&mut self, miss: f64, min_move: f64) {
        // the second entry is the first miss after the pulse; the third,
        // if there is one, shows stiction
        if self.misses.len() < 3 {
            self.misses.push(miss);
            if miss.abs() > min_move {
                if self.misses.len() == 2 {
                    if miss > 0.0 {
                        self.initial_undershoot = true;
                    } else {
                        self.initial_overshoot = true;
                    }
                } else if self.misses.len() == 3 {
                    // the second miss overshot after the first undershot
                    self.stiction_seen = miss < 0.0 && self.misses[1] > 0.0;
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct RecentStats {
    short_count: i32,
    long_count: i32,
    stiction_count: i32,
    avg_initial_miss: f64,
    avg_stiction_amount: f64,
}

/// PHD2's `BLCHistory`: the last ten compensated pulses.
#[derive(Clone, Debug, Default)]
struct BlcHistory {
    events: Vec<BlcEvent>,
    /// PHD2 keeps an index to the current event; it is always the last.
    window_open: bool,
}

impl BlcHistory {
    fn close_window(&mut self) {
        self.window_open = false;
    }

    fn record_new_pulse(&mut self, trigger: f64) {
        if self.events.len() >= HISTORY_DEPTH {
            self.events.remove(0);
        }
        self.events.push(BlcEvent::new(trigger));
        self.window_open = true;
    }

    fn add_deflection(&mut self, miss: f64, min_move: f64) {
        match self.events.last_mut() {
            Some(e) if e.misses.len() < ENTRY_CAPACITY => e.add(miss, min_move),
            _ => self.close_window(),
        }
    }

    /// PHD2 removes the oldest matching events, never the current one.
    fn remove_oldest(&mut self, how_many: usize, matches: impl Fn(&BlcEvent) -> bool) {
        for _ in 0..how_many {
            let last = self.events.len().saturating_sub(1);
            if let Some(i) = self.events[..last].iter().position(&matches) {
                self.events.remove(i);
            }
        }
    }

    fn stats(&self, num_events: usize) -> RecentStats {
        let mut r = RecentStats::default();
        let mut sum = 0.0;
        let mut stiction_sum = 0.0;
        let mut ct = 0;
        for e in self.events.iter().rev().take(num_events) {
            if e.initial_overshoot {
                r.long_count += 1;
            } else {
                r.short_count += 1;
            }
            if e.stiction_seen {
                r.stiction_count += 1;
                stiction_sum += e.misses[2];
            }
            // average only the first miss after each pulse
            if e.misses.len() > 1 {
                sum += e.misses[1];
                ct += 1;
            }
        }
        r.avg_initial_miss = if ct > 0 { sum / f64::from(ct) } else { 0.0 };
        r.avg_stiction_amount = if r.stiction_count > 0 {
            stiction_sum / f64::from(r.stiction_count)
        } else {
            0.0
        };
        r
    }

    /// PHD2's `AdjustmentNeeded`: the change to make to the pulse, in
    /// milliseconds, if any.
    fn adjustment_needed(&mut self, miss: f64, min_move: f64, y_rate: f64) -> Option<f64> {
        let current = self.events.last()?.clone();
        let stats = self.stats(HISTORY_DEPTH);
        let avg_init_miss = stats.avg_initial_miss;
        let current_index = self.events.len() - 1;

        if miss.abs() < min_move {
            return None;
        }
        let corr = ((avg_init_miss.abs() / y_rate).floor() + 0.5) as i32;
        let mut correction = None;
        if miss > 0.0 {
            // undershoot
            if avg_init_miss > 0.0 {
                // wait for two misses after the pulse, and hold off after
                // stiction or overshoots
                if current.misses.len() == ENTRY_CAPACITY
                    && stats.stiction_count <= 2
                    && stats.long_count < 2
                {
                    correction = Some(f64::from(corr));
                }
            } else {
                self.close_window();
            }
        } else if current.stiction_seen {
            // seeing and a low minimum move can look like stiction
            if stats.stiction_count > 1 {
                let stiction_corr =
                    ((stats.avg_stiction_amount.abs() / y_rate).floor() + 0.5) as i32;
                correction = Some(-f64::from(stiction_corr));
                self.remove_oldest(1, |e| e.stiction_seen);
            }
        } else if stats.long_count > stats.short_count && current_index >= 4 {
            correction = Some(-f64::from(corr));
            self.remove_oldest(2, |e| e.initial_overshoot);
        } else if avg_init_miss <= -0.1 {
            correction = Some(-f64::from(corr));
        } else {
            self.close_window();
        }

        if correction.is_some() {
            self.close_window();
        }
        correction
    }
}

/// What a move is, for backlash compensation: PHD2's move options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlcMove {
    /// A guide step through the algorithm: compensated and tracked.
    AlgorithmResult,
    /// A deduced or recovery move: compensated, not tracked.
    Other,
    /// A move outside compensation, such as a manual or calibration move.
    /// It moves Dec without telling compensation which way.
    Untracked,
}

/// Dec backlash compensation, as PHD2's `BacklashComp`.
#[derive(Clone, Debug)]
pub struct BacklashComp {
    active: bool,
    last_direction: Option<DecDirection>,
    floor: i32,
    ceiling: i32,
    pulse_width: i32,
    fixed_size: bool,
    history: BlcHistory,
}

impl Default for BacklashComp {
    /// Compensation off, with no pulse.
    fn default() -> Self {
        let mut b = Self {
            active: false,
            last_direction: None,
            floor: 0,
            ceiling: 0,
            pulse_width: 0,
            fixed_size: true,
            history: BlcHistory::default(),
        };
        b.set_comp_values(0, 0, 0);
        b
    }
}

impl BacklashComp {
    /// Compensation with a pulse of `pulse_ms`, adjusted between `floor`
    /// and `ceiling`. A ceiling below the pulse means one and a half times
    /// the pulse; a floor outside 20 ms to the pulse means 20 ms. Floor and
    /// ceiling within 20 ms of each other fix the pulse.
    pub fn new(pulse_ms: i32, floor: i32, ceiling: i32) -> Self {
        let mut b = Self::default();
        b.set_comp_values(pulse_ms, floor, ceiling);
        b
    }

    pub fn is_enabled(&self) -> bool {
        self.active
    }

    pub fn pulse_width(&self) -> i32 {
        self.pulse_width
    }

    pub fn floor(&self) -> i32 {
        self.floor
    }

    pub fn ceiling(&self) -> i32 {
        self.ceiling
    }

    /// Whether the pulse is fixed rather than adjusted.
    pub fn is_fixed(&self) -> bool {
        self.fixed_size
    }

    fn set_comp_values(&mut self, requested: i32, floor: i32, ceiling: i32) {
        self.pulse_width = requested.clamp(0, MAX_COMP_AMOUNT);
        self.floor = if floor > self.pulse_width || floor < MIN_COMP_AMOUNT {
            MIN_COMP_AMOUNT
        } else {
            floor
        };
        self.ceiling = if ceiling < self.pulse_width {
            // PHD2 converts 1.5 times the pulse back to an integer by
            // truncation
            ((1.5 * f64::from(self.pulse_width)) as i32).min(MAX_COMP_AMOUNT)
        } else {
            ceiling.min(MAX_COMP_AMOUNT)
        };
        self.fixed_size = (self.ceiling - self.floor).abs() < MIN_COMP_AMOUNT;
    }

    /// Sets the pulse, floor and ceiling, as PHD2's
    /// `SetBacklashPulseWidth`. A change of more than 100 ms clears the
    /// history.
    pub fn set_pulse_width(&mut self, pulse_ms: i32, floor: i32, ceiling: i32) {
        if self.pulse_width != pulse_ms || self.floor != floor || self.ceiling != ceiling {
            let old = self.pulse_width;
            self.set_comp_values(pulse_ms, floor, ceiling);
            if (self.pulse_width - old).abs() > 100 {
                self.history = BlcHistory::default();
            }
        }
    }

    /// Turns compensation on or off. Turning it on forgets the last Dec
    /// direction.
    pub fn enable(&mut self, enable: bool) {
        if enable && !self.active {
            self.active = true;
            self.reset_state();
        }
        self.active = enable;
    }

    /// Forgets the last Dec direction, as when guiding stops.
    pub fn reset_state(&mut self) {
        if self.active {
            self.last_direction = None;
            self.history.close_window();
        }
    }

    /// PHD2's `TrackBLCResults`: given the raw Dec offset before a move,
    /// learn from how the last compensated pulse did.
    pub fn track_results(&mut self, kind: BlcMove, y_raw_offset: f64, min_move: f64, y_rate: f64) {
        if !self.active {
            return;
        }
        match kind {
            BlcMove::Untracked => {
                self.reset_state();
                return;
            }
            BlcMove::Other => {
                // the follow-up data for the last pulse are spoiled
                self.history.close_window();
                return;
            }
            BlcMove::AlgorithmResult => {}
        }
        if !self.history.window_open || self.fixed_size {
            return;
        }

        // positive: needed more of the same (undershoot); negative: less
        let dir = DecDirection::of(y_raw_offset);
        let distance = y_raw_offset.abs();
        let miss = if Some(dir) == self.last_direction {
            distance
        } else {
            -distance
        };
        // an algorithm without a minimum move reports -1
        let min_move = min_move.max(0.0);
        self.history.add_deflection(miss, min_move);

        let Some(adjustment) = self.history.adjustment_needed(miss, min_move, y_rate) else {
            return;
        };
        let pw = f64::from(self.pulse_width);
        let nominal = pw + adjustment;
        let new_blc = if nominal > pw {
            round(nominal.min(pw * 1.1)).min(self.ceiling)
        } else {
            round(nominal.max(0.8 * pw)).max(self.floor)
        };
        self.set_comp_values(new_blc, self.floor, self.ceiling);
    }

    /// PHD2's `ApplyBacklashComp`: the Dec pulse length with compensation
    /// added when the direction reverses. `y_distance` is the Dec distance
    /// the move carries out.
    pub fn apply(&mut self, kind: BlcMove, y_distance: f64, y_amount_ms: i32) -> i32 {
        if kind == BlcMove::Untracked || !self.active || self.pulse_width <= 0 || y_distance == 0.0
        {
            return y_amount_ms;
        }
        let dir = DecDirection::of(y_distance);
        let mut amount = y_amount_ms;
        if self.last_direction.is_some_and(|last| last != dir) {
            amount += self.pulse_width;
            if kind == BlcMove::AlgorithmResult {
                self.history.record_new_pulse(y_distance);
            } else {
                self.history.close_window();
            }
        }
        self.last_direction = Some(dir);
        amount
    }
}

/// PHD2's `ROUND`.
fn round(x: f64) -> i32 {
    (x + 0.5).floor() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active(pulse: i32, floor: i32, ceiling: i32) -> BacklashComp {
        let mut b = BacklashComp::new(pulse, floor, ceiling);
        b.enable(true);
        b
    }

    #[test]
    fn comp_values_follow_phd2s_rules() {
        let b = BacklashComp::new(400, 0, 0);
        assert_eq!((b.pulse_width(), b.floor(), b.ceiling()), (400, 20, 600));
        assert!(!b.is_fixed());
        let b = BacklashComp::new(400, 395, 405);
        assert!(b.is_fixed());
        let b = BacklashComp::new(9000, 100, 0);
        assert_eq!((b.pulse_width(), b.ceiling()), (8000, 8000));
    }

    #[test]
    fn compensates_only_on_a_reversal() {
        let mut b = active(300, 0, 0);
        // the first move sets the direction
        assert_eq!(b.apply(BlcMove::AlgorithmResult, 1.0, 100), 100);
        assert_eq!(b.apply(BlcMove::AlgorithmResult, 0.5, 100), 100);
        // reversal
        assert_eq!(b.apply(BlcMove::AlgorithmResult, -0.5, 100), 400);
        assert_eq!(b.apply(BlcMove::AlgorithmResult, -0.5, 100), 100);
        // zero distance changes nothing
        assert_eq!(b.apply(BlcMove::AlgorithmResult, 0.0, 0), 0);
        assert_eq!(b.apply(BlcMove::AlgorithmResult, 0.2, 50), 350);
    }

    #[test]
    fn does_nothing_when_off_or_untracked() {
        let mut b = BacklashComp::new(300, 0, 0);
        b.apply(BlcMove::AlgorithmResult, 1.0, 100);
        assert_eq!(b.apply(BlcMove::AlgorithmResult, -1.0, 100), 100);
        let mut b = active(300, 0, 0);
        b.apply(BlcMove::AlgorithmResult, 1.0, 100);
        assert_eq!(b.apply(BlcMove::Untracked, -1.0, 100), 100);
        // an untracked move makes the direction unknown
        b.track_results(BlcMove::Untracked, 0.0, 0.1, 0.005);
        assert_eq!(b.apply(BlcMove::AlgorithmResult, -1.0, 100), 100);
    }

    /// One compensated reversal followed by two misses.
    fn reversal(b: &mut BacklashComp, miss1: f64, miss2: f64) {
        b.apply(BlcMove::AlgorithmResult, 1.0, 100);
        b.apply(BlcMove::AlgorithmResult, -1.0, 100);
        // misses are given as raw offsets: negative continues North,
        // which is the compensated direction
        b.track_results(BlcMove::AlgorithmResult, -miss1, 0.1, 0.005);
        b.track_results(BlcMove::AlgorithmResult, -miss2, 0.1, 0.005);
    }

    #[test]
    fn repeated_undershoots_grow_the_pulse_by_ten_percent_at_most() {
        let mut b = active(300, 0, 0);
        reversal(&mut b, 0.5, 0.4);
        // the average first miss of 0.5 px at 0.005 px/ms asks for 100 ms;
        // the increase is held to 10%
        assert_eq!(b.pulse_width(), 330);
        reversal(&mut b, 0.5, 0.4);
        assert_eq!(b.pulse_width(), 363);
    }

    #[test]
    fn overshoots_shrink_the_pulse_by_twenty_percent_at_most() {
        let mut b = active(300, 0, 0);
        // an overshoot shows as the offset carrying on past the target
        b.apply(BlcMove::AlgorithmResult, 1.0, 100);
        b.apply(BlcMove::AlgorithmResult, -1.0, 100);
        b.track_results(BlcMove::AlgorithmResult, 0.6, 0.1, 0.005);
        assert_eq!(b.pulse_width(), 240);
    }

    #[test]
    fn a_fixed_pulse_is_never_adjusted() {
        let mut b = active(300, 295, 305);
        reversal(&mut b, 0.5, 0.4);
        assert_eq!(b.pulse_width(), 300);
    }

    #[test]
    fn the_ceiling_holds() {
        let mut b = active(300, 0, 310);
        reversal(&mut b, 0.5, 0.4);
        assert_eq!(b.pulse_width(), 310);
    }
}
