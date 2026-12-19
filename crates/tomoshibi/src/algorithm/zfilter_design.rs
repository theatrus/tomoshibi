// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/zfilterfactory.cpp and src/zfilterfactory.h, at commit 9174a18.
//
// Created by Ken Self
// Copyright (c) 2018 Ken Self
// All rights reserved.
//
// Based on mkfilter by A.J. Fisher, University of York, September 1992.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! Low-pass digital filter design, for the Z-filter guide algorithm.
//!
//! PHD2's factory also has a Chebyshev design and a matched z-transform.
//! Its guide algorithm uses neither, and they are not ported.

use std::f64::consts::PI;
use std::ops::{Add, Div, Mul, Neg, Sub};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Complex {
    re: f64,
    im: f64,
}

impl Complex {
    const fn new(re: f64, im: f64) -> Self {
        Self { re, im }
    }

    fn real(re: f64) -> Self {
        Self { re, im: 0.0 }
    }

    fn conj(self) -> Self {
        Self::new(self.re, -self.im)
    }

    fn polar(r: f64, theta: f64) -> Self {
        Self::new(r * theta.cos(), r * theta.sin())
    }

    fn abs(self) -> f64 {
        self.im.hypot(self.re)
    }
}

impl Add for Complex {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self::new(self.re + o.re, self.im + o.im)
    }
}

impl Sub for Complex {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        Self::new(self.re - o.re, self.im - o.im)
    }
}

impl Mul for Complex {
    type Output = Self;
    fn mul(self, o: Self) -> Self {
        Self::new(
            self.re * o.re - self.im * o.im,
            self.re * o.im + self.im * o.re,
        )
    }
}

impl Div for Complex {
    type Output = Self;
    fn div(self, o: Self) -> Self {
        let d = o.re * o.re + o.im * o.im;
        Self::new(
            (self.re * o.re + self.im * o.im) / d,
            (self.im * o.re - self.re * o.im) / d,
        )
    }
}

impl Neg for Complex {
    type Output = Self;
    fn neg(self) -> Self {
        Self::new(-self.re, -self.im)
    }
}

/// Bessel poles, one of each conjugate pair, for orders 1 to 10.
const BESSEL_POLES: [Complex; 30] = [
    Complex::new(-1.000_000_000_00e+00, 0.000_000_000_00e+00),
    Complex::new(-1.101_601_330_59e+00, 6.360_098_247_57e-01),
    Complex::new(-1.322_675_799_91e+00, 0.000_000_000_00e+00),
    Complex::new(-1.047_409_161_01e+00, 9.992_644_362_81e-01),
    Complex::new(-1.370_067_830_55e+00, 4.102_497_174_94e-01),
    Complex::new(-9.952_087_643_50e-01, 1.257_105_739_45e+00),
    Complex::new(-1.502_316_271_45e+00, 0.000_000_000_00e+00),
    Complex::new(-1.380_877_325_86e+00, 7.179_095_876_27e-01),
    Complex::new(-9.576_765_485_63e-01, 1.471_124_320_73e+00),
    Complex::new(-1.571_490_403_62e+00, 3.208_963_742_21e-01),
    Complex::new(-1.381_858_097_60e+00, 9.714_718_907_12e-01),
    Complex::new(-9.306_565_229_47e-01, 1.661_863_268_94e+00),
    Complex::new(-1.684_368_179_27e+00, 0.000_000_000_00e+00),
    Complex::new(-1.612_038_766_22e+00, 5.892_445_069_31e-01),
    Complex::new(-1.378_903_216_80e+00, 1.191_566_777_80e+00),
    Complex::new(-9.098_677_806_23e-01, 1.836_451_353_04e+00),
    Complex::new(-1.757_408_400_40e+00, 2.728_675_751_03e-01),
    Complex::new(-1.636_939_418_13e+00, 8.227_956_251_39e-01),
    Complex::new(-1.373_841_217_64e+00, 1.388_356_575_88e+00),
    Complex::new(-8.928_697_188_47e-01, 1.998_325_843_64e+00),
    Complex::new(-1.856_600_501_23e+00, 0.000_000_000_00e+00),
    Complex::new(-1.807_170_534_96e+00, 5.123_837_305_75e-01),
    Complex::new(-1.652_396_484_58e+00, 1.031_389_566_98e+00),
    Complex::new(-1.367_588_309_79e+00, 1.567_733_712_24e+00),
    Complex::new(-8.783_992_761_61e-01, 2.149_800_524_31e+00),
    Complex::new(-1.927_619_691_45e+00, 2.416_234_710_82e-01),
    Complex::new(-1.842_196_244_43e+00, 7.272_575_977_22e-01),
    Complex::new(-1.661_810_241_40e+00, 1.221_100_218_57e+00),
    Complex::new(-1.360_692_278_38e+00, 1.733_505_742_67e+00),
    Complex::new(-8.657_569_017_07e-01, 2.292_604_830_98e+00),
];

/// The filter family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterDesign {
    Bessel,
    Butterworth,
}

impl FilterDesign {
    /// PHD2's name for the design.
    pub fn name(self) -> &'static str {
        match self {
            FilterDesign::Bessel => "Bessel",
            FilterDesign::Butterworth => "Butterworth",
        }
    }
}

/// Why a filter could not be designed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesignError {
    /// The order is zero, or over 10 for a Bessel filter.
    InvalidOrder,
    /// The corner period is under two samples.
    InvalidCorner,
}

/// A designed low-pass filter, as a recurrence relation.
#[derive(Clone, Debug, PartialEq)]
pub struct ZFilterDesign {
    pub design: FilterDesign,
    pub order: usize,
    /// The corner period, in samples.
    pub corner: f64,
    /// Gain at zero frequency. Inputs are divided by it.
    pub gain: f64,
    /// Weights of the inputs, newest first.
    pub xcoeffs: Vec<f64>,
    /// Weights of the earlier outputs, newest first. Entry 0 is not used.
    pub ycoeffs: Vec<f64>,
}

impl ZFilterDesign {
    /// Designs a low-pass filter of the given order whose corner is at a
    /// period of `corner` samples, by the bilinear transform.
    pub fn new(design: FilterDesign, order: usize, corner: f64) -> Result<Self, DesignError> {
        if order == 0 || (design == FilterDesign::Bessel && order > 10) {
            return Err(DesignError::InvalidOrder);
        }
        if corner.is_nan() || corner < 2.0 {
            return Err(DesignError::InvalidCorner);
        }
        let raw_alpha = 1.0 / corner;

        // S-plane poles of the prototype filter; only the left half-plane
        // is kept
        let mut spoles: Vec<Complex> = Vec::new();
        let mut set_pole = |z: Complex| {
            if z.re < 0.0 {
                spoles.push(z);
            }
        };
        match design {
            FilterDesign::Bessel => {
                let mut p = (order * order) / 4;
                if order & 1 == 1 {
                    set_pole(BESSEL_POLES[p]);
                    p += 1;
                }
                for _ in 0..order / 2 {
                    set_pole(BESSEL_POLES[p]);
                    set_pole(BESSEL_POLES[p].conj());
                    p += 1;
                }
            }
            FilterDesign::Butterworth => {
                for i in 0..2 * order {
                    let theta = if order & 1 == 1 {
                        (i as f64 * PI) / order as f64
                    } else {
                        ((i as f64 + 0.5) * PI) / order as f64
                    };
                    set_pole(Complex::polar(1.0, theta));
                }
            }
        }

        // pre-warp for the bilinear transform, then scale to the corner
        let warped_alpha = (PI * raw_alpha).tan() / PI;
        let w1 = 2.0 * PI * warped_alpha;

        // Z-plane poles and zeros
        let two = Complex::real(2.0);
        let zpoles: Vec<Complex> = spoles
            .iter()
            .map(|&s| {
                let pz = s * Complex::real(w1);
                (two + pz) / (two - pz)
            })
            .collect();
        let zzeros = vec![Complex::real(-1.0); zpoles.len()];

        let topcoeffs = expand(&zzeros);
        let botcoeffs = expand(&zpoles);

        let one = Complex::real(1.0);
        let dc_gain = eval(&topcoeffs, one) / eval(&botcoeffs, one);

        let lead = botcoeffs[botcoeffs.len() - 1].re;
        let xcoeffs = topcoeffs.iter().rev().map(|c| c.re / lead).collect();
        let ycoeffs = botcoeffs.iter().rev().map(|c| -(c.re / lead)).collect();

        Ok(Self {
            design,
            order,
            corner,
            gain: dc_gain.abs(),
            xcoeffs,
            ycoeffs,
        })
    }
}

/// Multiplies out the factors `(z - w)`; entry `k` is the weight of `z^k`.
fn expand(pz: &[Complex]) -> Vec<Complex> {
    let mut coeffs = vec![Complex::real(0.0); pz.len() + 1];
    coeffs[0] = Complex::real(1.0);
    for &w in pz {
        let nw = -w;
        for i in (1..coeffs.len()).rev() {
            coeffs[i] = nw * coeffs[i] + coeffs[i - 1];
        }
        coeffs[0] = nw * coeffs[0];
    }
    // the poles and zeros come in conjugate pairs, so the weights are real
    debug_assert!(coeffs.iter().all(|c| c.im.abs() <= 1e-10));
    coeffs
}

fn eval(coeffs: &[Complex], z: Complex) -> Complex {
    coeffs
        .iter()
        .rev()
        .fold(Complex::real(0.0), |sum, &c| sum * z + c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() < tol
    }

    #[test]
    fn butterworth_matches_the_textbook_half_band_filter() {
        // Fourth order, corner at a quarter of the sample rate. The
        // textbook transfer function is
        // 0.0940 (1 + z^-1)^4 / (1 + 0.4860 z^-2 + 0.0177 z^-4).
        let f = ZFilterDesign::new(FilterDesign::Butterworth, 4, 4.0).unwrap();
        let x = [1.0, 4.0, 6.0, 4.0, 1.0];
        let y = [-1.0, 0.0, -0.486_028_822_1, 0.0, -0.017_664_800_9];
        for i in 0..5 {
            assert!(close(f.xcoeffs[i], x[i], 1e-9), "x{i} {}", f.xcoeffs[i]);
            assert!(close(f.ycoeffs[i], y[i], 1e-9), "y{i} {}", f.ycoeffs[i]);
        }
        assert!(close(f.gain, 16.0 / 1.503_693_623, 1e-6), "{}", f.gain);
    }

    #[test]
    fn a_constant_input_passes_unchanged() {
        for (design, order, corner) in [
            (FilterDesign::Bessel, 4, 8.0),
            (FilterDesign::Bessel, 3, 12.0),
            (FilterDesign::Butterworth, 4, 4.0),
            (FilterDesign::Butterworth, 5, 5.0),
        ] {
            let f = ZFilterDesign::new(design, order, corner).unwrap();
            assert_eq!(f.xcoeffs.len(), order + 1);
            assert_eq!(f.ycoeffs.len(), order + 1);
            // at a steady output y: y = sum(x) / gain + y * sum(ycoeffs[1..])
            let sx: f64 = f.xcoeffs.iter().sum();
            let sy: f64 = f.ycoeffs[1..].iter().sum();
            assert!(close(sx / f.gain + sy, 1.0, 1e-9), "{design:?} {order}");
        }
    }

    #[test]
    fn bad_requests_are_refused() {
        let bessel = FilterDesign::Bessel;
        assert_eq!(
            ZFilterDesign::new(bessel, 0, 8.0),
            Err(DesignError::InvalidOrder)
        );
        assert_eq!(
            ZFilterDesign::new(bessel, 11, 8.0),
            Err(DesignError::InvalidOrder)
        );
        assert_eq!(
            ZFilterDesign::new(bessel, 4, 1.9),
            Err(DesignError::InvalidCorner)
        );
        assert_eq!(
            ZFilterDesign::new(bessel, 4, f64::NAN),
            Err(DesignError::InvalidCorner)
        );
    }
}
