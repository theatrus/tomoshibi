// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/guiding_stats.cpp and src/guiding_stats.h, at commit 9174a18.
//
// Created by Bruce Waddington
// Copyright (c) 2018 Bruce Waddington
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! Running statistics.
//!
//! [`DescriptiveStats`] is PHD2's running mean and deviation, which the
//! multi-star guider keeps on the primary star's distance and the Guiding
//! Assistant on filtered offsets.
//!
//! [`WindowedAxisStats`] is the part of PHD2's `WindowedAxisStats` that the
//! Lowpass algorithms use: the window, the median and the linear fit. The
//! sums are kept as PHD2 keeps them, added to and subtracted from as
//! entries come and go, so the fit rounds the same way.
//!
//! [`AxisStats`], [`HighPassFilter`] and [`LowPassFilter`] are what the
//! Guiding Assistant measures with.

use std::collections::VecDeque;

/// A running mean and standard deviation (Welford), with the minimum,
/// maximum and largest change between values, as PHD2's
/// `DescriptiveStats`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DescriptiveStats {
    count: u32,
    running_s: f64,
    running_mean: f64,
    min_value: f64,
    max_value: f64,
    last_value: f64,
    max_delta: f64,
}

impl DescriptiveStats {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, val: f64) {
        self.count += 1;
        if self.count == 1 {
            self.running_mean = val;
            self.min_value = val;
            self.max_value = val;
            self.max_delta = 0.0;
        } else {
            let new_mean = self.running_mean + (val - self.running_mean) / f64::from(self.count);
            self.running_s += (val - self.running_mean) * (val - new_mean);
            self.running_mean = new_mean;
            self.min_value = self.min_value.min(val);
            self.max_value = self.max_value.max(val);
            self.max_delta = self.max_delta.max((val - self.last_value).abs());
        }
        self.last_value = val;
    }

    pub fn minimum(&self) -> f64 {
        if self.count > 0 { self.min_value } else { 0.0 }
    }

    pub fn maximum(&self) -> f64 {
        if self.count > 0 { self.max_value } else { 0.0 }
    }

    /// The value added last, or zero before any.
    pub fn last_value(&self) -> f64 {
        self.last_value
    }

    /// The largest absolute change from one value to the next.
    pub fn max_delta(&self) -> f64 {
        if self.count > 1 { self.max_delta } else { 0.0 }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn count(&self) -> u32 {
        self.count
    }

    pub fn mean(&self) -> f64 {
        if self.count > 0 {
            self.running_mean
        } else {
            0.0
        }
    }

    /// The sample standard deviation. With one value PHD2 divides zero by
    /// zero; this returns 0 there instead.
    pub fn sigma(&self) -> f64 {
        if self.count > 1 {
            (self.running_s / f64::from(self.count - 1)).sqrt()
        } else {
            0.0
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    delta_time: f64,
    star_pos: f64,
}

/// A window of `(time, position)` entries with a median and a linear fit.
#[derive(Clone, Debug)]
pub struct WindowedAxisStats {
    entries: VecDeque<Entry>,
    /// Zero means the caller trims the window itself.
    window_size: usize,
    sum_y: f64,
    sum_y_sq: f64,
    sum_x: f64,
    sum_xy: f64,
    sum_x_sq: f64,
}

impl WindowedAxisStats {
    /// A window that drops its oldest entry once it holds more than
    /// `auto_window_size`. Zero turns that off.
    pub fn new(auto_window_size: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            window_size: auto_window_size,
            sum_y: 0.0,
            sum_y_sq: 0.0,
            sum_x: 0.0,
            sum_xy: 0.0,
            sum_x_sq: 0.0,
        }
    }

    pub fn clear_all(&mut self) {
        self.entries.clear();
        self.sum_y = 0.0;
        self.sum_y_sq = 0.0;
        self.sum_x = 0.0;
        self.sum_xy = 0.0;
        self.sum_x_sq = 0.0;
    }

    pub fn count(&self) -> usize {
        self.entries.len()
    }

    /// Adds an entry. `delta_t` should be a small number, on the order of
    /// an exposure time.
    pub fn add_guide_info(&mut self, delta_t: f64, star_pos: f64) {
        self.sum_x += delta_t;
        self.sum_xy += delta_t * star_pos;
        self.sum_x_sq += delta_t * delta_t;
        self.sum_y_sq += star_pos * star_pos;
        self.sum_y += star_pos;

        self.entries.push_back(Entry {
            delta_time: delta_t,
            star_pos,
        });

        if self.window_size > 0 && self.entries.len() > self.window_size {
            self.remove_oldest_entry();
        }
    }

    pub fn remove_oldest_entry(&mut self) {
        if let Some(target) = self.entries.pop_front() {
            let val = target.star_pos;
            let delta_t = target.delta_time;
            self.sum_y -= val;
            self.sum_y_sq -= val * val;
            self.sum_x -= delta_t;
            self.sum_x_sq -= delta_t * delta_t;
            self.sum_xy -= delta_t * val;
        }
    }

    /// The median position, or zero for an empty window.
    pub fn median(&self) -> f64 {
        let sz = self.entries.len();
        if sz > 1 {
            let mut sorted: Vec<f64> = self.entries.iter().map(|e| e.star_pos).collect();
            sorted.sort_by(f64::total_cmp);
            let ctr = sorted.len() / 2;
            if sorted.len() % 2 == 1 {
                sorted[ctr]
            } else {
                // an even number of entries: average the two at the centre
                (sorted[ctr] + sorted[ctr - 1]) / 2.0
            }
        } else if sz == 1 {
            self.entries[0].star_pos
        } else {
            0.0
        }
    }

    /// The least-squares line through the window, as `(slope, intercept)`.
    /// Both are zero with fewer than two entries.
    pub fn linear_fit(&self) -> (f64, f64) {
        let num_vals = self.entries.len();
        if num_vals <= 1 {
            return (0.0, 0.0);
        }
        let n = num_vals as f64;
        let slope = ((n * self.sum_xy) - (self.sum_x * self.sum_y))
            / ((n * self.sum_x_sq) - (self.sum_x * self.sum_x));
        let intercept = (self.sum_y - (slope * self.sum_x)) / n;
        (slope, intercept)
    }
}

/// PHD2's first-order high-pass filter, which takes out slow drift and
/// keeps fast changes. It keeps no history.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HighPassFilter {
    alpha: f64,
    count: u32,
    prev_val: f64,
    result: f64,
}

impl HighPassFilter {
    /// `cutoff_period` and `sample_period` in seconds. Sample periods
    /// under 1 s count as 1 s, as in PHD2.
    pub fn new(cutoff_period: f64, sample_period: f64) -> Self {
        Self {
            alpha: cutoff_period / (cutoff_period + sample_period.max(1.0)),
            count: 0,
            prev_val: 0.0,
            result: 0.0,
        }
    }

    /// Adds a value and returns the filtered value.
    pub fn add(&mut self, val: f64) -> f64 {
        if self.count == 0 {
            self.result = val;
        } else {
            self.result = self.alpha * (self.result + val - self.prev_val);
        }
        self.prev_val = val;
        self.count += 1;
        self.result
    }

    pub fn current(&self) -> f64 {
        self.result
    }

    pub fn reset(&mut self) {
        self.count = 0;
        self.prev_val = 0.0;
        self.result = 0.0;
    }
}

/// PHD2's first-order low-pass filter, which smooths fast changes and
/// keeps slow drift. It keeps no history.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LowPassFilter {
    alpha: f64,
    count: u32,
    result: f64,
}

impl LowPassFilter {
    /// `cutoff_period` and `sample_period` in seconds. Sample periods
    /// under 1 s count as 1 s, as in PHD2.
    pub fn new(cutoff_period: f64, sample_period: f64) -> Self {
        Self {
            alpha: 1.0 - cutoff_period / (cutoff_period + sample_period.max(1.0)),
            count: 0,
            result: 0.0,
        }
    }

    /// Adds a value and returns the filtered value.
    pub fn add(&mut self, val: f64) -> f64 {
        if self.count == 0 {
            self.result = val;
        } else {
            self.result += self.alpha * (val - self.result);
        }
        self.count += 1;
        self.result
    }

    pub fn current(&self) -> f64 {
        self.result
    }

    pub fn reset(&mut self) {
        self.count = 0;
        self.result = 0.0;
    }
}

/// A guide star position at a time, as PHD2's `StarDisplacement`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StarDisplacement {
    /// Seconds from a time base of the caller's choosing.
    pub delta_time: f64,
    pub star_pos: f64,
    /// Whether a guide pulse went out on this entry.
    pub guided: bool,
    /// Whether that pulse reversed the previous one's direction.
    pub reversal: bool,
}

/// The result of [`AxisStats::linear_fit_results`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinearFit {
    pub slope: f64,
    pub intercept: f64,
    /// The standard deviation of the positions once the line is taken
    /// out, computed as PHD2 computes it (see
    /// [`AxisStats::linear_fit_results`]).
    pub sigma: f64,
    /// The coefficient of determination.
    pub r_squared: f64,
}

/// A whole series of `(time, position)` entries, as PHD2's unwindowed
/// `AxisStats`, which the Guiding Assistant keeps for each axis.
#[derive(Clone, Debug, Default)]
pub struct AxisStats {
    entries: Vec<StarDisplacement>,
    axis_moves: u32,
    axis_reversals: u32,
    prev_move: f64,
    prev_position: f64,
    sum_x: f64,
    sum_y: f64,
    sum_xy: f64,
    sum_x_sq: f64,
    sum_y_sq: f64,
    max_delta: f64,
}

impl AxisStats {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear_all(&mut self) {
        *self = Self::default();
    }

    /// Adds an entry. `delta_t` should be a small number, such as seconds
    /// since the series began; `guide_amt` is the guide pulse, or zero.
    ///
    /// PHD2 starts tracking the largest change between entries from the
    /// third entry, so the change from the first entry to the second is
    /// never counted. The port keeps that.
    pub fn add_guide_info(&mut self, delta_t: f64, star_pos: f64, guide_amt: f64) {
        let mut info = StarDisplacement {
            delta_time: delta_t,
            star_pos,
            guided: false,
            reversal: false,
        };
        self.sum_x += delta_t;
        self.sum_xy += delta_t * star_pos;
        self.sum_x_sq += delta_t * delta_t;
        self.sum_y_sq += star_pos * star_pos;
        self.sum_y += star_pos;
        if guide_amt != 0.0 {
            info.guided = true;
            self.axis_moves += 1;
            if guide_amt * self.prev_move < 0.0 {
                self.axis_reversals += 1;
                info.reversal = true;
            }
            self.prev_move = guide_amt;
        }
        if self.entries.len() > 1 {
            let delta = (star_pos - self.prev_position).abs();
            if delta >= self.max_delta {
                self.max_delta = delta;
            }
        }
        self.entries.push(info);
        self.prev_position = star_pos;
    }

    pub fn count(&self) -> usize {
        self.entries.len()
    }

    /// The entry at `index`, or a zero entry past the end, as in PHD2.
    pub fn entry(&self, index: usize) -> StarDisplacement {
        self.entries
            .get(index)
            .copied()
            .unwrap_or(StarDisplacement {
                delta_time: 0.0,
                star_pos: 0.0,
                guided: false,
                reversal: false,
            })
    }

    /// The last entry, or a zero entry for an empty series.
    pub fn last_entry(&self) -> StarDisplacement {
        self.entry(self.entries.len().wrapping_sub(1))
    }

    pub fn move_count(&self) -> u32 {
        self.axis_moves
    }

    pub fn reversal_count(&self) -> u32 {
        self.axis_reversals
    }

    pub fn sum(&self) -> f64 {
        self.sum_y
    }

    pub fn mean(&self) -> f64 {
        if self.entries.is_empty() {
            0.0
        } else {
            self.sum_y / self.entries.len() as f64
        }
    }

    /// The sample standard deviation, from the running sums.
    pub fn sigma(&self) -> f64 {
        let sz = self.entries.len();
        if sz > 1 {
            let n = sz as f64;
            let variance = (n * self.sum_y_sq - self.sum_y * self.sum_y) / (n * (n - 1.0));
            if variance >= 0.0 {
                variance.sqrt()
            } else {
                0.0
            }
        } else {
            0.0
        }
    }

    /// The largest absolute change between consecutive entries.
    pub fn max_delta(&self) -> f64 {
        if self.entries.len() > 1 {
            self.max_delta
        } else {
            0.0
        }
    }

    /// The least-squares line through the series, and the spread about
    /// it. All zero with fewer than two entries.
    ///
    /// PHD2's spread is not quite a standard deviation: its running mean
    /// divides each change by the full count rather than by the entries
    /// seen so far, so it starts from the first residual and moves slowly.
    /// The Guiding Assistant's min-move recommendation rests on it, so the
    /// port keeps it.
    pub fn linear_fit_results(&self) -> LinearFit {
        let num_vals = self.entries.len();
        if num_vals <= 1 {
            return LinearFit {
                slope: 0.0,
                intercept: 0.0,
                sigma: 0.0,
                r_squared: 0.0,
            };
        }
        let n = num_vals as f64;
        let slope = ((n * self.sum_xy) - (self.sum_x * self.sum_y))
            / ((n * self.sum_x_sq) - (self.sum_x * self.sum_x));
        let intercept = (self.sum_y - (slope * self.sum_x)) / n;

        let mut current_mean = 0.0;
        let mut current_variance = 0.0;
        for (inx, e) in self.entries.iter().enumerate() {
            let new_val = e.star_pos - (e.delta_time * slope + intercept);
            if inx == 0 {
                current_mean = new_val;
            } else {
                let delta = new_val - current_mean;
                current_mean += delta / n;
                current_variance += delta * delta;
            }
        }
        let sigma = (current_variance / (n - 1.0)).sqrt();

        let syy = self.sum_y_sq - (self.sum_y * self.sum_y) / n;
        let sxy = self.sum_xy - (self.sum_x * self.sum_y) / n;
        let sxx = self.sum_x_sq - (self.sum_x * self.sum_x) / n;
        let sse = syy - (sxy * sxy) / sxx;
        let r_squared = (syy - sse) / syy;
        LinearFit {
            slope,
            intercept,
            sigma,
            r_squared,
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn descriptive_stats_match_a_direct_computation() {
        let vals = [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0];
        let mut d = DescriptiveStats::new();
        for v in vals {
            d.add(v);
        }
        assert_eq!(d.count(), 8);
        assert!((d.mean() - 5.0).abs() < 1e-12);
        // sample deviation: sum of squares 32 over 7
        assert!((d.sigma() - (32.0_f64 / 7.0).sqrt()).abs() < 1e-12);
        d.clear();
        assert_eq!((d.count(), d.sigma()), (0, 0.0));
    }

    use super::*;

    #[test]
    fn median_of_odd_and_even_windows() {
        let mut s = WindowedAxisStats::new(0);
        assert_eq!(s.median(), 0.0);
        s.add_guide_info(0.0, 3.0);
        assert_eq!(s.median(), 3.0);
        s.add_guide_info(1.0, 1.0);
        assert_eq!(s.median(), 2.0);
        s.add_guide_info(2.0, 10.0);
        assert_eq!(s.median(), 3.0);
    }

    #[test]
    fn linear_fit_recovers_a_line() {
        let mut s = WindowedAxisStats::new(0);
        for i in 0..10 {
            let x = f64::from(i);
            s.add_guide_info(x, 0.25 * x - 1.0);
        }
        let (slope, intercept) = s.linear_fit();
        assert!((slope - 0.25).abs() < 1e-12);
        assert!((intercept + 1.0).abs() < 1e-12);
    }

    #[test]
    fn auto_window_drops_the_oldest() {
        let mut s = WindowedAxisStats::new(3);
        for i in 0..5 {
            s.add_guide_info(f64::from(i), f64::from(i));
        }
        assert_eq!(s.count(), 3);
        assert_eq!(s.median(), 3.0);
        let (slope, _) = s.linear_fit();
        assert!((slope - 1.0).abs() < 1e-12);
    }

    #[test]
    fn descriptive_stats_track_extremes_and_the_largest_step() {
        let mut d = DescriptiveStats::new();
        assert_eq!((d.minimum(), d.maximum(), d.max_delta()), (0.0, 0.0, 0.0));
        for v in [-1.0, 2.0, 1.5, -3.0] {
            d.add(v);
        }
        assert_eq!((d.minimum(), d.maximum()), (-3.0, 2.0));
        assert_eq!(d.max_delta(), 4.5);
        assert_eq!(d.last_value(), -3.0);
    }

    #[test]
    fn filters_follow_phd2s_formulas() {
        // high pass: alpha = 1 / (1 + 2) with a 2 s sample period
        let mut h = HighPassFilter::new(1.0, 2.0);
        assert_eq!(h.add(5.0), 5.0);
        assert!((h.add(6.0) - (5.0 + 1.0) / 3.0).abs() < 1e-12);
        // a steady value decays away
        for _ in 0..40 {
            h.add(6.0);
        }
        assert!(h.current().abs() < 1e-12);
        // sample periods under a second count as one
        let mut h2 = HighPassFilter::new(1.0, 0.1);
        h2.add(0.0);
        assert!((h2.add(1.0) - 0.5).abs() < 1e-12);

        // low pass: alpha = 1 - 6 / (6 + 2)
        let mut l = LowPassFilter::new(6.0, 2.0);
        assert_eq!(l.add(4.0), 4.0);
        assert!((l.add(8.0) - 5.0).abs() < 1e-12);
        l.reset();
        assert_eq!(l.add(1.0), 1.0);
    }

    #[test]
    fn axis_stats_skip_the_first_step_as_phd2_does() {
        let mut a = AxisStats::new();
        a.add_guide_info(0.0, 0.0, 0.0);
        a.add_guide_info(1.0, 10.0, 0.0);
        assert_eq!(a.max_delta(), 0.0);
        a.add_guide_info(2.0, 12.0, 0.0);
        assert_eq!(a.max_delta(), 2.0);
        a.add_guide_info(3.0, 9.0, 0.0);
        assert_eq!(a.max_delta(), 3.0);
        assert_eq!(a.entry(1).star_pos, 10.0);
        assert_eq!(a.entry(99).star_pos, 0.0);
        assert_eq!(a.last_entry().delta_time, 3.0);
    }

    #[test]
    fn axis_stats_count_moves_and_reversals() {
        let mut a = AxisStats::new();
        for (i, g) in [1.0, 0.0, 2.0, -1.0, -1.0, 3.0].iter().enumerate() {
            a.add_guide_info(i as f64, 0.0, *g);
        }
        assert_eq!(a.move_count(), 5);
        assert_eq!(a.reversal_count(), 2);
        assert!(a.entry(3).reversal && a.entry(3).guided);
    }

    #[test]
    fn linear_fit_results_keep_phd2s_spread() {
        let mut a = AxisStats::new();
        let ys = [0.3, 0.9, 2.4, 2.8, 4.6];
        for (i, y) in ys.iter().enumerate() {
            a.add_guide_info(i as f64, *y, 0.0);
        }
        let fit = a.linear_fit_results();
        // least squares by hand: x mean 2, y mean 2.2
        let sxy: f64 = ys
            .iter()
            .enumerate()
            .map(|(i, y)| (i as f64 - 2.0) * (y - 2.2))
            .sum();
        let slope = sxy / 10.0;
        let intercept = 2.2 - 2.0 * slope;
        assert!((fit.slope - slope).abs() < 1e-12);
        assert!((fit.intercept - intercept).abs() < 1e-12);
        // PHD2's spread: a running mean that moves by delta / n
        let res: Vec<f64> = ys
            .iter()
            .enumerate()
            .map(|(i, y)| y - (i as f64 * slope + intercept))
            .collect();
        let mut mean = res[0];
        let mut var = 0.0;
        for r in &res[1..] {
            let d = r - mean;
            mean += d / 5.0;
            var += d * d;
        }
        assert!((fit.sigma - (var / 4.0).sqrt()).abs() < 1e-12);
        let ss_res: f64 = res.iter().map(|r| r * r).sum();
        let ss_tot: f64 = ys.iter().map(|y| (y - 2.2).powi(2)).sum();
        assert!((fit.r_squared - (1.0 - ss_res / ss_tot)).abs() < 1e-9);
        // and the plain sigma from the sums
        assert!((a.sigma() - (ss_tot / 4.0).sqrt()).abs() < 1e-12);
    }
}
