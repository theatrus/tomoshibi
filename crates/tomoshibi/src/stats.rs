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
//! multi-star guider keeps on the primary star's distance.
//!
//! This is the part of PHD2's `WindowedAxisStats` that the Lowpass
//! algorithms use: the window, the median and the linear fit. The sums are
//! kept as PHD2 keeps them, added to and subtracted from as entries come
//! and go, so the fit rounds the same way.

use std::collections::VecDeque;

/// A running mean and standard deviation (Welford), as PHD2's
/// `DescriptiveStats`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DescriptiveStats {
    count: u32,
    running_s: f64,
    running_mean: f64,
}

impl DescriptiveStats {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, val: f64) {
        self.count += 1;
        if self.count == 1 {
            self.running_mean = val;
        } else {
            let new_mean = self.running_mean + (val - self.running_mean) / f64::from(self.count);
            self.running_s += (val - self.running_mean) * (val - new_mean);
            self.running_mean = new_mean;
        }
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
}
