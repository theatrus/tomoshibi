// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/myframe.cpp (DitherSpiral and MyFrame::Dither), at commit 9174a18.
//
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// Refactored by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! Choosing dithers.
//!
//! A [`Ditherer`] chooses how far to move the lock position for each
//! dither, in mount coordinates: at random within a square, or along
//! PHD2's spiral. [`Guider::move_lock_position`](crate::guider::Guider::move_lock_position)
//! carries the move out, and the [`control`](crate::control) module waits
//! for guiding to settle afterwards.

use crate::transform::Point;

/// How dithers are chosen, as PHD2's `DitherMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DitherMode {
    /// Uniformly within a square of half-width the dither amount.
    Random,
    /// Along a square spiral out from the start, one amount per step.
    Spiral,
}

/// Dither settings. `Default` gives PHD2's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DitherSettings {
    pub mode: DitherMode,
    /// Multiplies every dither amount. PHD2 refuses zero or less.
    pub scale: f64,
    /// Dither in RA only.
    pub ra_only: bool,
}

impl Default for DitherSettings {
    fn default() -> Self {
        Self {
            mode: DitherMode::Random,
            scale: 1.0,
            ra_only: false,
        }
    }
}

/// PHD2's `DitherSpiral`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Spiral {
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
    prev_ra_only: bool,
}

impl Spiral {
    fn new() -> Self {
        Self {
            x: 0,
            y: 0,
            dx: -1,
            dy: 0,
            prev_ra_only: false,
        }
    }

    fn rot(&mut self) {
        let t = -self.dx;
        self.dx = self.dy;
        self.dy = t;
    }

    fn next(&mut self, amount: f64, ra_only: bool) -> Point {
        // start over when switching between RA only and RA and Dec
        if ra_only != self.prev_ra_only {
            *self = Spiral::new();
            self.prev_ra_only = ra_only;
        }
        if ra_only {
            // x = 0, 1, -1, -2, 2, 3, -3, -4, 4, 5, ...
            self.rot();
            let x0 = self.x;
            if self.dy == 0 {
                self.x = -self.x;
            } else {
                self.x += self.dy;
            }
            Point::new(f64::from(self.x - x0) * amount, 0.0)
        } else {
            let (x, y) = (self.x, self.y);
            if x == y || (x > 0 && x == -y) || (x <= 0 && y == 1 - x) {
                self.rot();
            }
            self.x += self.dx;
            self.y += self.dy;
            Point::new(f64::from(self.dx) * amount, f64::from(self.dy) * amount)
        }
    }
}

/// Chooses dithers. See the [module documentation](self).
#[derive(Clone, Debug)]
pub struct Ditherer {
    pub settings: DitherSettings,
    spiral: Spiral,
    rng: u64,
}

impl Ditherer {
    /// PHD2 draws random dithers from the C library's `rand`; the port uses
    /// a small generator seeded here, so a run can be repeated.
    pub fn new(settings: DitherSettings, seed: u64) -> Self {
        Self {
            settings,
            spiral: Spiral::new(),
            // a zero state would stay zero
            rng: seed ^ 0x9e37_79b9_7f4a_7c15,
        }
    }

    /// Starts the spiral over, as PHD2 does each time guiding starts.
    pub fn reset(&mut self) {
        self.spiral = Spiral::new();
    }

    /// The next dither, in mount pixels: RA, then Dec. `ra_only` is added
    /// to the RA-only setting.
    pub fn next(&mut self, amount: f64, ra_only: bool) -> Point {
        let amount = amount * self.settings.scale;
        let ra_only = ra_only || self.settings.ra_only;
        match self.settings.mode {
            DitherMode::Spiral => self.spiral.next(amount, ra_only),
            DitherMode::Random => {
                let ra = amount * (self.uniform() * 2.0 - 1.0);
                let dec = if ra_only {
                    0.0
                } else {
                    amount * (self.uniform() * 2.0 - 1.0)
                };
                Point::new(ra, dec)
            }
        }
    }

    /// Uniform in [0, 1), from splitmix64.
    fn uniform(&mut self) -> f64 {
        self.rng = self.rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spiral() -> Ditherer {
        Ditherer::new(
            DitherSettings {
                mode: DitherMode::Spiral,
                ..DitherSettings::default()
            },
            1,
        )
    }

    #[test]
    fn the_ra_only_spiral_follows_phd2s_sequence() {
        let mut d = spiral();
        // PHD2's comment gives the positions 0, 1, -1, -2, 2, 3, -3, -4, 4, 5
        let mut x = 0.0;
        let mut seen = vec![];
        for _ in 0..9 {
            x += d.next(1.0, true).x;
            seen.push(x);
        }
        assert_eq!(seen, vec![1.0, -1.0, -2.0, 2.0, 3.0, -3.0, -4.0, 4.0, 5.0]);
    }

    #[test]
    fn the_spiral_walks_a_square_spiral() {
        let mut d = spiral();
        let mut p = Point::new(0.0, 0.0);
        let mut seen = vec![];
        for _ in 0..9 {
            let s = d.next(2.0, false);
            // one axis at a time, one amount at a time
            assert_eq!(s.x.abs() + s.y.abs(), 2.0);
            p = p + s;
            seen.push((p.x as i32 / 2, p.y as i32 / 2));
        }
        // nine distinct points within the 3 x 3 square around the start,
        // and one step out
        let mut sorted = seen.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 9);
        assert!(
            seen.iter()
                .all(|(x, y)| x.abs() <= 1 && *y >= -1 && *y <= 2)
        );
    }

    #[test]
    fn switching_to_ra_only_starts_the_spiral_over() {
        let mut d = spiral();
        d.next(1.0, false);
        d.next(1.0, false);
        assert_eq!(d.next(1.0, true), Point::new(1.0, 0.0));
    }

    #[test]
    fn random_dithers_stay_within_the_amount_and_scale() {
        let mut d = Ditherer::new(
            DitherSettings {
                scale: 0.5,
                ..DitherSettings::default()
            },
            7,
        );
        let mut max: f64 = 0.0;
        for _ in 0..1000 {
            let p = d.next(4.0, false);
            assert!(p.x.abs() <= 2.0 && p.y.abs() <= 2.0);
            max = max.max(p.x.abs()).max(p.y.abs());
        }
        assert!(max > 1.9);
        assert_eq!(d.next(4.0, true).y, 0.0);
    }
}
