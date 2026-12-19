// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/backlash_comp.cpp and src/backlash_comp.h (BacklashComp,
// BLCHistory and BacklashTool), at commit 9174a18.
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
//! [`BacklashMeasurement`] is PHD2's backlash measurement from its Guiding
//! Assistant: it clears the Dec backlash going North, steps North, steps
//! back South, and measures how long the South moves take to get going. The
//! result seeds the compensation pulse. It runs inside the guider; see
//! [`Guider::start_backlash_measurement`](crate::guider::Guider::start_backlash_measurement).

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

const BACKLASH_MIN_COUNT: i32 = 3;
const BACKLASH_EXPECTED_DISTANCE: f64 = 4.0;
const BACKLASH_EXEMPTION_DISTANCE: f64 = 40.0;
const MAX_CLEARING_STEPS: i32 = 100;
const NORTH_PULSE_SIZE: i32 = 500;
const MAX_NORTH_PULSES: i32 = 8000;

/// The measurement's steps, as PHD2's `BLT_STATE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeasurementState {
    Initialize,
    ClearNorth,
    StepNorth,
    StepSouth,
    Aborted,
    TestCorrection,
    Restore,
    WrapUp,
    Completed,
}

/// How good a measurement is, as PHD2's `MeasurementResults`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeasurementQuality {
    /// Too few North moves, or backlash large against them: the result
    /// is not accurate.
    TooFewNorth,
    /// The South moves never got going.
    TooFewSouth,
    /// North backlash would not clear.
    BacklashNotCleared,
    /// The Dec moves were too erratic.
    Sanity,
    Valid,
}

/// Why a measurement stopped short.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeasurementFailure {
    /// There is no Dec calibration to size the pulses from.
    NoCalibration,
    /// North backlash would not clear in 100 pulses.
    BacklashNotCleared,
    /// The star was too near the edge for enough North moves.
    TooCloseToEdge,
    TooErratic,
    NoConsistentSouthMoves,
    /// Stopped by the caller, or guiding stopped.
    Stopped,
}

/// What a measurement found.
#[derive(Clone, Debug, PartialEq)]
pub struct BacklashMeasurementResult {
    /// `None` when the measurement ran to the end.
    pub failure: Option<MeasurementFailure>,
    pub quality: MeasurementQuality,
    /// The backlash in pixels and as a pulse length.
    pub backlash_px: f64,
    pub backlash_ms: i32,
    /// The North rate measured, in pixels per millisecond.
    pub north_rate: f64,
    /// The uncertainty of the result, in pixels and milliseconds.
    pub sigma_px: f64,
    pub sigma_ms: f64,
    /// The North moves cleared a long way in steps too short to count, so
    /// PHD2 went on without three good clearing moves.
    pub exempted: bool,
    /// The Dec position, in mount pixels, before each North and South
    /// step, for a graph.
    pub north_steps: Vec<f64>,
    pub south_steps: Vec<f64>,
    /// The North pulse length used for the steps.
    pub pulse_ms: i32,
}

/// What the measurement needs from each frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeasurementFrame {
    /// The guide star's position on the camera.
    pub position: crate::transform::Point,
    /// The frame's width and height.
    pub frame_size: (usize, usize),
    /// The guider's search region, which bounds each move.
    pub max_move_px: i32,
    /// The calibration step length, in milliseconds.
    pub calibration_step_ms: i32,
    pub time_ms: u64,
}

/// PHD2's backlash measurement. See the [module documentation](self).
#[derive(Clone, Debug)]
pub struct BacklashMeasurement {
    state: MeasurementState,
    pulse_width: i32,
    step_count: i32,
    north_pulse_count: i32,
    restore_count: i32,
    accepted_moves: i32,
    last_clear_rslt: f64,
    last_dec_guide_rate: f64,
    backlash_result_px: f64,
    backlash_result_ms: i32,
    cum_clearing_distance: f64,
    backlash_exemption: bool,
    north_rate: f64,
    starting_point: crate::transform::Point,
    marker_point: crate::transform::Point,
    end_south: crate::transform::Point,
    north_steps: Vec<f64>,
    south_steps: Vec<f64>,
    /// PHD2 keeps these in an `AxisStats`; only their count, sum, median
    /// and variance are used.
    north_deltas: Vec<f64>,
    drift_per_sec: f64,
    msmt_start_ms: u64,
    msmt_end_ms: u64,
    quality: MeasurementQuality,
    failure: Option<MeasurementFailure>,
}

/// One step's answer: a pulse to send, if any.
type Step = Option<crate::transform::GuidePulse>;

impl BacklashMeasurement {
    /// A measurement for a mount calibrated at `dec_rate` pixels per
    /// millisecond of Dec pulse, as PHD2's `BacklashTool` constructor.
    /// `drift_per_min` is the Dec drift measured beforehand, in pixels per
    /// minute.
    pub fn new(dec_rate: Option<f64>, drift_per_min: f64) -> Self {
        let rate = dec_rate.filter(|r| *r > 0.0 && *r < crate::transform::UNCALIBRATED_RATE);
        let p = crate::transform::Point::new(0.0, 0.0);
        Self {
            state: if rate.is_some() {
                MeasurementState::Initialize
            } else {
                MeasurementState::Aborted
            },
            pulse_width: 0,
            step_count: 0,
            north_pulse_count: 0,
            restore_count: 0,
            accepted_moves: 0,
            last_clear_rslt: 0.0,
            last_dec_guide_rate: rate.unwrap_or(-1.0),
            backlash_result_px: 0.0,
            backlash_result_ms: 0,
            cum_clearing_distance: 0.0,
            backlash_exemption: false,
            north_rate: 0.0,
            starting_point: p,
            marker_point: p,
            end_south: p,
            north_steps: Vec::new(),
            south_steps: Vec::new(),
            north_deltas: Vec::new(),
            drift_per_sec: drift_per_min / 60.0,
            msmt_start_ms: 0,
            msmt_end_ms: 0,
            quality: MeasurementQuality::Valid,
            failure: rate.is_none().then_some(MeasurementFailure::NoCalibration),
        }
    }

    pub fn state(&self) -> MeasurementState {
        self.state
    }

    /// Whether the measurement has ended, completed or not.
    pub fn is_done(&self) -> bool {
        matches!(
            self.state,
            MeasurementState::Completed | MeasurementState::Aborted
        )
    }

    /// The result so far.
    pub fn result(&self) -> BacklashMeasurementResult {
        let (sigma_px, sigma_ms) = self.sigma();
        BacklashMeasurementResult {
            failure: self.failure,
            quality: self.quality,
            backlash_px: self.backlash_result_px,
            backlash_ms: self.backlash_result_ms,
            north_rate: self.north_rate,
            sigma_px,
            sigma_ms,
            exempted: self.backlash_exemption,
            north_steps: self.north_steps.clone(),
            south_steps: self.south_steps.clone(),
            pulse_ms: self.pulse_width,
        }
    }

    /// Stops the measurement, as PHD2's `StopMeasurement`.
    pub fn stop(&mut self) {
        if !self.is_done() {
            self.state = MeasurementState::Aborted;
            self.failure.get_or_insert(MeasurementFailure::Stopped);
        }
    }

    fn abort(&mut self, why: MeasurementFailure) -> Step {
        self.state = MeasurementState::Aborted;
        self.failure = Some(why);
        None
    }

    fn sigma(&self) -> (f64, f64) {
        let count = self.north_deltas.len();
        if matches!(
            self.quality,
            MeasurementQuality::Valid | MeasurementQuality::TooFewNorth
        ) && count > 1
        {
            // the sigma of the mean North move, and of two South
            // measurements, in quadrature
            let variance = axis_variance(&self.north_deltas);
            let n = count as f64;
            let sigma_px = (variance / n + 2.0 * variance / (n - 1.0)).sqrt();
            (sigma_px, sigma_px / self.north_rate)
        } else {
            (0.0, 0.0)
        }
    }

    /// PHD2's `ComputeBacklashPx`.
    fn compute_backlash_px(&mut self) -> MeasurementQuality {
        let mut bl_px = 0.0;
        let mut n_rate = 0.0;
        let mut rslt;
        if self.north_steps.len() > 3 {
            // the drift over the North moves
            let drift_amt_px =
                self.drift_per_sec * (self.msmt_end_ms - self.msmt_start_ms) as f64 / 1000.0;
            let step_count = self.north_deltas.len() as f64;
            let north_delta: f64 = self.north_deltas.iter().sum();
            n_rate =
                ((north_delta - drift_amt_px) / (step_count * f64::from(self.pulse_width))).abs();
            let drift_px_per_frame = drift_amt_px / step_count;

            // 90% of the median North move, which also accepts a mount
            // whose South rate never quite matches its North rate
            let expected_magnitude = (0.9 * axis_median(&self.north_deltas)).abs();
            let mut good_south_moves = 0;
            let mut last_south_move = 0.0;
            let mut early_south_moves = 0.0;
            rslt = MeasurementQuality::TooFewSouth;
            for step in 1..self.south_steps.len() {
                let south_move = self.south_steps[step] - self.south_steps[step - 1];
                early_south_moves += south_move;
                // big enough and South, smoothing a short-long pattern
                if south_move < 0.0
                    && (south_move.abs() >= expected_magnitude
                        || (south_move + last_south_move / 2.0).abs() > expected_magnitude)
                {
                    good_south_moves += 1;
                    // two in a row, past any false start
                    if good_south_moves == 2 {
                        let step = step as f64;
                        bl_px = step * expected_magnitude
                            - (early_south_moves - step * drift_px_per_frame).abs();
                        rslt = if bl_px * n_rate < -200.0 {
                            MeasurementQuality::Sanity
                        } else if bl_px >= 0.7 * north_delta {
                            MeasurementQuality::TooFewNorth
                        } else {
                            MeasurementQuality::Valid
                        };
                        if bl_px < 0.0 {
                            bl_px = 0.0;
                        }
                        break;
                    }
                } else if good_south_moves > 0 {
                    good_south_moves -= 1;
                }
                last_south_move = south_move;
            }
            if good_south_moves < 2 {
                rslt = MeasurementQuality::TooFewSouth;
            }
        } else {
            rslt = MeasurementQuality::TooFewNorth;
        }
        self.backlash_result_px = bl_px;
        // PHD2 truncates; a zero rate gives no pulse
        self.backlash_result_ms = if n_rate > 0.0 {
            (bl_px / n_rate) as i32
        } else {
            0
        };
        self.north_rate = n_rate;
        rslt
    }

    /// PHD2's `DecMeasurementStep`: given this frame's star position,
    /// answer with the pulse to send. `to_mount` turns a camera position
    /// into mount coordinates.
    pub fn step(
        &mut self,
        f: &MeasurementFrame,
        to_mount: impl Fn(crate::transform::Point) -> crate::transform::Point,
    ) -> Step {
        use crate::direction::Direction::{North, South};
        use crate::transform::GuidePulse;
        let pulse = |direction, duration_ms| {
            Some(GuidePulse {
                direction,
                duration_ms,
            })
        };
        let curr = to_mount(f.position);
        let (w, h) = f.frame_size;
        let margin = f64::from(f.max_move_px);
        let out_of_room = f.position.x < margin
            || f.position.y < margin
            || f.position.x >= w as f64 - margin
            || f.position.y >= h as f64 - margin;
        let max_move = f64::from(f.max_move_px);

        let mut dec_delta = 0.0;
        if self.state != MeasurementState::Initialize {
            dec_delta = curr.y - self.marker_point.y;
            self.cum_clearing_distance += dec_delta;
        }

        loop {
            match self.state {
                MeasurementState::Initialize => {
                    self.step_count = 0;
                    self.marker_point = curr;
                    self.starting_point = curr;
                    // nudged up to sidestep near misses
                    self.pulse_width =
                        (BACKLASH_EXPECTED_DISTANCE * 1.25 / self.last_dec_guide_rate) as i32;
                    self.accepted_moves = 0;
                    self.last_clear_rslt = 0.0;
                    self.cum_clearing_distance = 0.0;
                    self.backlash_exemption = false;
                    self.quality = MeasurementQuality::Valid;
                    self.north_steps.clear();
                    self.south_steps.clear();
                    self.north_deltas.clear();
                    self.state = MeasurementState::ClearNorth;
                    return None;
                }

                MeasurementState::ClearNorth => {
                    // three North moves in a row of the expected distance
                    if self.step_count == 0 {
                        self.step_count = 1;
                        return pulse(North, self.pulse_width);
                    }
                    if dec_delta.abs() >= BACKLASH_EXPECTED_DISTANCE {
                        if self.accepted_moves == 0 || self.last_clear_rslt * dec_delta > 0.0 {
                            self.accepted_moves += 1;
                        } else {
                            // a reversal starts the count again
                            self.accepted_moves = 0;
                        }
                    }
                    if self.accepted_moves < BACKLASH_MIN_COUNT {
                        if self.step_count < MAX_CLEARING_STEPS {
                            if self.cum_clearing_distance.abs() > BACKLASH_EXEMPTION_DISTANCE {
                                // a long way North in moves too short to
                                // count, probably a poor calibration: go on
                                // before the star goes too far
                                self.backlash_exemption = true;
                            } else if !out_of_room {
                                self.step_count += 1;
                                self.marker_point = curr;
                                self.last_clear_rslt = dec_delta;
                                return pulse(North, self.pulse_width);
                            }
                        } else {
                            self.quality = MeasurementQuality::BacklashNotCleared;
                            return self.abort(MeasurementFailure::BacklashNotCleared);
                        }
                    }
                    if self.accepted_moves >= BACKLASH_MIN_COUNT
                        || self.backlash_exemption
                        || out_of_room
                    {
                        self.state = MeasurementState::StepNorth;
                        let total_backlash_cleared = f64::from(self.step_count * self.pulse_width);
                        // at least 500 ms North, but within 70% of the
                        // search region, leaving room for seeing and drift
                        self.pulse_width = NORTH_PULSE_SIZE.max(f.calibration_step_ms);
                        let max_pulse = (0.7 * max_move / self.last_dec_guide_rate).floor() as i32;
                        self.pulse_width = self.pulse_width.min(max_pulse);
                        self.step_count = 0;
                        // half as far again as the backlash cleared, or 8 s
                        let pw = self.pulse_width;
                        self.north_pulse_count = f64::from((MAX_NORTH_PULSES + pw - 1) / pw)
                            .max(total_backlash_cleared * 1.5 / f64::from(pw))
                            as i32;
                        self.msmt_start_ms = f.time_ms;
                    }
                }

                MeasurementState::StepNorth => {
                    if self.step_count < self.north_pulse_count && !out_of_room {
                        if self.step_count >= 1 {
                            let delta = curr.y - self.north_steps.last().expect("a step");
                            self.north_deltas.push(delta);
                        } else {
                            self.marker_point = curr;
                        }
                        self.north_steps.push(curr.y);
                        self.step_count += 1;
                        return pulse(North, self.pulse_width);
                    }
                    // finished, or out of room
                    self.msmt_end_ms = f.time_ms;
                    if self.step_count >= 1 {
                        let delta = curr.y - self.north_steps.last().expect("a step");
                        self.north_deltas.push(delta);
                    }
                    self.north_steps.push(curr.y);
                    if self.step_count < self.north_pulse_count
                        && f64::from(self.step_count) < 0.5 * f64::from(self.north_pulse_count)
                    {
                        self.quality = MeasurementQuality::TooFewNorth;
                        return self.abort(MeasurementFailure::TooCloseToEdge);
                    }
                    self.north_pulse_count = self.step_count;
                    self.step_count = 0;
                    self.state = MeasurementState::StepSouth;
                }

                MeasurementState::StepSouth => {
                    if self.step_count < self.north_pulse_count {
                        self.south_steps.push(curr.y);
                        self.step_count += 1;
                        return pulse(South, self.pulse_width);
                    }
                    self.south_steps.push(curr.y);
                    self.end_south = curr;
                    self.state = MeasurementState::TestCorrection;
                    self.step_count = 0;
                }

                MeasurementState::TestCorrection => {
                    if self.step_count == 0 {
                        self.quality = self.compute_backlash_px();
                        match self.quality {
                            MeasurementQuality::Sanity => {
                                return self.abort(MeasurementFailure::TooErratic);
                            }
                            MeasurementQuality::TooFewSouth => {
                                return self.abort(MeasurementFailure::NoConsistentSouthMoves);
                            }
                            // completed, but not accurate; the caller
                            // decides what to make of it
                            _ => {}
                        }
                        if self.backlash_result_ms > 0 {
                            // keep the star within the search region
                            if self.backlash_result_px < max_move {
                                // this should bring the star back near where
                                // the North moves began
                                self.step_count += 1;
                                return pulse(South, self.backlash_result_ms);
                            }
                            let max_frame_move = (0.8 * max_move / self.north_rate).floor() as i32;
                            self.step_count = 0;
                            self.state = MeasurementState::Restore;
                            return pulse(South, max_frame_move);
                        }
                        self.state = MeasurementState::Restore;
                        self.step_count = 0;
                    }
                    // after the trial pulse PHD2 only logs how close it came
                    // to where the North moves began
                    self.state = MeasurementState::Restore;
                    self.step_count = 0;
                }

                MeasurementState::Restore => {
                    // get back near the start without losing the star
                    if self.step_count == 0 {
                        let amt = (curr.y - self.starting_point.y).abs();
                        if amt > max_move {
                            self.restore_count = ((amt / self.north_rate)
                                / f64::from(self.pulse_width))
                            .floor() as i32;
                            self.restore_count = self.restore_count.min(10);
                        } else {
                            self.restore_count = 0;
                            self.state = MeasurementState::WrapUp;
                        }
                    }
                    if self.step_count < self.restore_count {
                        self.step_count += 1;
                        return pulse(South, self.pulse_width);
                    }
                    self.state = MeasurementState::WrapUp;
                }

                MeasurementState::WrapUp => {
                    self.state = MeasurementState::Completed;
                    return None;
                }

                MeasurementState::Completed | MeasurementState::Aborted => return None,
            }
        }
    }
}

/// PHD2's `AxisStats::GetVariance`, over the values.
fn axis_variance(v: &[f64]) -> f64 {
    let n = v.len() as f64;
    if v.len() > 1 {
        let sum: f64 = v.iter().sum();
        let sum_sq: f64 = v.iter().map(|x| x * x).sum();
        (n * sum_sq - sum * sum) / (n * (n - 1.0))
    } else {
        0.0
    }
}

/// PHD2's `AxisStats::GetMedian`, over the values.
fn axis_median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    match s.len() {
        0 => 0.0,
        1 => s[0],
        n if n % 2 == 1 => s[n / 2],
        n => (s[n / 2] + s[n / 2 - 1]) / 2.0,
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

    /// A Dec axis in mount pixels with gear slack: North pulses raise the
    /// position, South pulses lower it, once the slack is taken up.
    struct DecAxis {
        input: f64,
        output: f64,
        slack: f64,
        rate: f64,
    }

    impl DecAxis {
        fn pulse(&mut self, p: crate::transform::GuidePulse) {
            let d = self.rate * f64::from(p.duration_ms);
            self.input += match p.direction {
                crate::direction::Direction::North => d,
                _ => -d,
            };
            let half = self.slack / 2.0;
            if self.input > self.output + half {
                self.output = self.input - half;
            } else if self.input < self.output - half {
                self.output = self.input + half;
            }
        }
    }

    fn measure(slack: f64) -> (BacklashMeasurementResult, usize) {
        let rate = 0.005;
        let mut axis = DecAxis {
            input: 0.0,
            output: 0.0,
            slack,
            rate,
        };
        let mut m = BacklashMeasurement::new(Some(rate), 0.0);
        let mut frames = 0;
        let mut time = 0;
        loop {
            let f = MeasurementFrame {
                position: crate::transform::Point::new(500.0, 500.0 + axis.output),
                frame_size: (1000, 1000),
                max_move_px: 15,
                calibration_step_ms: 750,
                time_ms: time,
            };
            if let Some(p) = m.step(&f, |p| p) {
                axis.pulse(p);
            }
            time += 2000;
            frames += 1;
            if m.is_done() || frames > 500 {
                return (m.result(), frames);
            }
        }
    }

    #[test]
    fn measures_the_slack_in_a_dec_axis() {
        // North steps are 3.75 px. PHD2 counts a South step of 90% of that
        // as moving, so each step up to the second good one reads 0.375 px
        // low: with 3 px of slack the steps are -0.75, -3.75, -3.75, and
        // the result 3 * 3.375 - 8.25 = 1.875 px; with 8 px, the steps are
        // 0, 0, -3.25, -3.75, -3.75 and the result 5 * 3.375 - 10.75
        for (slack, expected) in [(0.0, 0.0), (3.0, 1.875), (8.0, 6.125)] {
            let (r, frames) = measure(slack);
            assert_eq!(r.failure, None, "slack {slack}: {r:?}");
            assert_eq!(r.quality, MeasurementQuality::Valid, "slack {slack}");
            assert!(
                (r.backlash_px - expected).abs() < 1e-6,
                "slack {slack}: {:.3} px",
                r.backlash_px
            );
            assert!((r.north_rate - 0.005).abs() < 1e-6);
            assert!(frames < 100);
        }
    }

    #[test]
    fn the_north_moves_are_sized_from_the_calibration() {
        let (r, _) = measure(3.0);
        // 750 ms, the calibration step, which is within 70% of the search
        // region at 0.005 px/ms
        assert_eq!(r.pulse_ms, 750);
        // 8 s of North moves, the last position after them included
        assert_eq!(r.north_steps.len(), 12);
        assert_eq!(r.south_steps.len(), 12);
    }

    #[test]
    fn without_a_dec_calibration_it_cannot_start() {
        let m = BacklashMeasurement::new(None, 0.0);
        assert!(m.is_done());
        assert_eq!(m.result().failure, Some(MeasurementFailure::NoCalibration));
    }

    #[test]
    fn a_dead_dec_axis_never_clears() {
        let mut m = BacklashMeasurement::new(Some(0.005), 0.0);
        let mut pulses = 0;
        for i in 0..200 {
            let f = MeasurementFrame {
                position: crate::transform::Point::new(500.0, 500.0),
                frame_size: (1000, 1000),
                max_move_px: 15,
                calibration_step_ms: 750,
                time_ms: i * 2000,
            };
            if m.step(&f, |p| p).is_some() {
                pulses += 1;
            }
            if m.is_done() {
                break;
            }
        }
        assert_eq!(
            m.result().failure,
            Some(MeasurementFailure::BacklashNotCleared)
        );
        assert_eq!(pulses, 100);
    }

    #[test]
    fn the_ceiling_holds() {
        let mut b = active(300, 0, 310);
        reversal(&mut b, 0.5, 0.4);
        assert_eq!(b.pulse_width(), 310);
    }
}
