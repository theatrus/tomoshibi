// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/star.cpp and src/star.h, at commit 9174a18.
//
// Created by Craig Stark.
// Refactored by Bret McKee
// Copyright (c) 2006-2010 Craig Stark.
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! Guide star measurement: PHD2's `Star::Find`.
//!
//! The measurement looks only at a window around an expected position. It
//! finds the peak, measures the background in a ring around the peak, and
//! takes the centroid of the pixels above the background.
//!
//! Differences from PHD2, all outside the arithmetic:
//!
//! - The result is returned. PHD2 updates the star object in place.
//! - Pixels tied on distance from the centroid are summed in frame order
//!   for the half-flux diameter. PHD2 sorts them with `std::sort`, whose
//!   order for ties is not defined. The HFD can differ in its last digits.
//! - A threshold above 65,535 ADU saturates. In PHD2 that conversion is
//!   undefined.

use crate::frame::GuideFrame;

/// PHD2's default search region, in pixels from the expected position.
pub const DEFAULT_SEARCH_REGION: i32 = 15;
/// PHD2's default lower limit on the half-flux diameter, in pixels.
pub const DEFAULT_MIN_HFD: f64 = 1.5;
/// PHD2's upper limit on the half-flux diameter, in pixels.
pub const DEFAULT_MAX_HFD: f64 = 20.0;

/// Inner radius of the background ring, and the centroid aperture radius.
const A: i32 = 7;
/// Outer radius of the background ring.
const B: i32 = 12;
/// Stars below this signal-to-noise ratio are rejected.
const LOW_SNR: f64 = 3.0;
/// Stars below this mass, in ADU above background, are rejected.
const LOW_MASS: f64 = 10.0;
/// Nominal camera gain in electrons per ADU, used by the SNR estimate.
const GAIN: f64 = 0.5;

/// How the star's position is measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindMode {
    /// The centroid of the pixels above background. The normal mode.
    Centroid,
    /// The brightest pixel.
    Peak,
}

/// The outcome of a measurement. The names follow PHD2's `FindResult`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindResult {
    Ok,
    /// Found, and its brightest pixels are at the camera's limit.
    Saturated,
    LowSnr,
    LowMass,
    LowHfd,
    HighHfd,
    /// Set by the guider, not by [`find`].
    TooNearEdge,
    /// Set by the guider, not by [`find`].
    MassChange,
    Error,
}

impl FindResult {
    /// Whether the star was found. A saturated star counts as found.
    pub fn was_found(self) -> bool {
        matches!(self, Self::Ok | Self::Saturated)
    }
}

/// One measurement of a guide star.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Star {
    /// Position in pixels. When the star is not found this is the
    /// position the search started from.
    pub x: f64,
    pub y: f64,
    /// Sum of the star's pixels above background, in ADU.
    pub mass: f64,
    pub snr: f64,
    /// Half-flux diameter in pixels.
    pub hfd: f64,
    /// The brightest raw pixel in the search region, in ADU.
    pub peak: u16,
    pub result: FindResult,
}

impl Star {
    pub fn was_found(&self) -> bool {
        self.result.was_found()
    }
}

struct R2M {
    r2: f64,
    x: i32,
    y: i32,
    m: f64,
}

/// Half-flux radius of the pixels in `vec` about `(cx, cy)`.
fn hfr(vec: &mut [R2M], cx: f64, cy: f64, mass: f64) -> f64 {
    if vec.len() == 1 {
        // a hot pixel
        return 0.25;
    }

    for it in vec.iter_mut() {
        let dx = f64::from(it.x) - cx;
        let dy = f64::from(it.y) - cy;
        it.r2 = dx * dx + dy * dy;
    }
    vec.sort_by(|a, b| a.r2.total_cmp(&b.r2));

    // find the radius of half the mass
    let (mut r20, mut r21, mut m0, mut m1) = (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
    let halfm = 0.5 * mass;
    for rm in vec.iter() {
        r20 = r21;
        m0 = m1;
        r21 = rm.r2;
        m1 += rm.m;
        if m1 > halfm {
            break;
        }
    }

    // interpolate
    if m1 > m0 {
        let r0 = r20.sqrt();
        let r1 = r21.sqrt();
        let s = (r1 - r0) / (m1 - m0);
        r0 + s * (halfm - m0)
    } else {
        0.25
    }
}

/// Measures the star nearest the brightest point within `search_region`
/// pixels of `(base_x, base_y)`.
///
/// `max_adu` is the camera's saturation level with the pedestal removed.
/// Zero means it is not known, and a flat-top test is used instead.
///
/// PHD2 passes the star's last position here, truncated to whole pixels.
/// [`find_near`] does that conversion.
#[allow(clippy::too_many_arguments)]
pub fn find(
    frame: &GuideFrame,
    search_region: i32,
    base_x: i32,
    base_y: i32,
    mode: FindMode,
    min_hfd: f64,
    max_hfd: f64,
    max_adu: u16,
) -> Star {
    let mut star = Star {
        x: f64::from(base_x),
        y: f64::from(base_y),
        mass: 0.0,
        snr: 0.0,
        hfd: 0.0,
        peak: 0,
        result: FindResult::Ok,
    };

    star.result = measure(
        frame,
        search_region,
        base_x,
        base_y,
        mode,
        min_hfd,
        max_hfd,
        max_adu,
        &mut star,
    );

    if star.result == FindResult::Error {
        star.mass = 0.0;
        star.snr = 0.0;
        star.hfd = 0.0;
    }

    star
}

/// [`find`] from a fractional position, which is truncated toward zero as
/// PHD2 truncates it.
#[allow(clippy::too_many_arguments)]
pub fn find_near(
    frame: &GuideFrame,
    search_region: i32,
    x: f64,
    y: f64,
    mode: FindMode,
    min_hfd: f64,
    max_hfd: f64,
    max_adu: u16,
) -> Star {
    find(
        frame,
        search_region,
        x as i32,
        y as i32,
        mode,
        min_hfd,
        max_hfd,
        max_adu,
    )
}

#[allow(clippy::too_many_arguments)]
fn measure(
    frame: &GuideFrame,
    search_region: i32,
    base_x: i32,
    base_y: i32,
    mode: FindMode,
    min_hfd: f64,
    max_hfd: f64,
    max_adu: u16,
    star: &mut Star,
) -> FindResult {
    let (minx, miny, maxx, maxy) = match frame.subframe() {
        Some(sf) => (sf.left(), sf.top(), sf.right(), sf.bottom()),
        None => (0, 0, frame.width() as i32 - 1, frame.height() as i32 - 1),
    };

    // search region bounds
    let mut start_x = (base_x.saturating_sub(search_region)).max(minx);
    let mut end_x = (base_x.saturating_add(search_region)).min(maxx);
    let mut start_y = (base_y.saturating_sub(search_region)).max(miny);
    let mut end_y = (base_y.saturating_add(search_region)).min(maxy);

    if end_x <= start_x || end_y <= start_y {
        // coordinates are invalid
        return FindResult::Error;
    }

    let mut peak_x = 0_i32;
    let mut peak_y = 0_i32;
    let mut peak_val = 0_u32;
    let mut max3 = [0_u16; 3];

    match mode {
        FindMode::Peak => {
            for y in start_y..=end_y {
                for x in start_x..=end_x {
                    let val = u32::from(frame.px(x, y));
                    if val > peak_val {
                        peak_val = val;
                        peak_x = x;
                        peak_y = y;
                    }
                }
            }
            star.peak = peak_val as u16;
        }
        FindMode::Centroid => {
            // find the peak value within the search region using a
            // smoothing function, and track the three brightest pixels
            for y in (start_y + 1)..=(end_y - 1) {
                for x in (start_x + 1)..=(end_x - 1) {
                    let mut p = frame.px(x, y);
                    let val = 4 * u32::from(p)
                        + u32::from(frame.px(x - 1, y - 1))
                        + u32::from(frame.px(x + 1, y - 1))
                        + u32::from(frame.px(x - 1, y + 1))
                        + u32::from(frame.px(x + 1, y + 1))
                        + 2 * u32::from(frame.px(x, y - 1))
                        + 2 * u32::from(frame.px(x - 1, y))
                        + 2 * u32::from(frame.px(x + 1, y))
                        + 2 * u32::from(frame.px(x, y + 1));

                    if val > peak_val {
                        peak_val = val;
                        peak_x = x;
                        peak_y = y;
                    }

                    if p > max3[0] {
                        std::mem::swap(&mut p, &mut max3[0]);
                    }
                    if p > max3[1] {
                        std::mem::swap(&mut p, &mut max3[1]);
                    }
                    if p > max3[2] {
                        std::mem::swap(&mut p, &mut max3[2]);
                    }
                }
            }

            star.peak = max3[0]; // raw peak value
            peak_val /= 16; // smoothed peak value
        }
    }

    // measure noise in the ring with inner radius A and outer radius B
    let a2 = A * A;
    let b2 = B * B;

    // centre the window on the peak
    start_x = (peak_x - B).max(minx);
    end_x = (peak_x + B).min(maxx);
    start_y = (peak_y - B).max(miny);
    end_y = (peak_y + B).min(maxy);

    // find the mean and standard deviation of the background

    let mut nbg = 0_u32;
    let mut mean_bg = 0.0_f64;
    let mut sigma2_bg = 0.0_f64;
    let mut sigma_bg = 0.0_f64;

    for iter in 0..9 {
        let mut sum = 0.0_f64;
        let mut a = 0.0_f64;
        let mut q = 0.0_f64;
        nbg = 0;

        for y in start_y..=end_y {
            let dy = y - peak_y;
            let dy2 = dy * dy;
            for x in start_x..=end_x {
                let dx = x - peak_x;
                let r2 = dx * dx + dy2;

                // exclude points not in the ring
                if r2 <= a2 || r2 > b2 {
                    continue;
                }

                let val = f64::from(frame.px(x, y));

                if iter > 0 && (val < mean_bg - 2.0 * sigma_bg || val > mean_bg + 2.0 * sigma_bg) {
                    continue;
                }

                sum += val;
                nbg += 1;
                let k = f64::from(nbg);
                let a0 = a;
                a += (val - a) / k;
                q += (val - a0) * (val - a);
            }
        }

        if nbg < 10 {
            // too few background points
            break;
        }

        let prev_mean_bg = mean_bg;
        mean_bg = sum / f64::from(nbg);
        sigma2_bg = q / f64::from(nbg - 1);
        sigma_bg = sigma2_bg.sqrt();

        if iter > 0 && (mean_bg - prev_mean_bg).abs() < 0.5 {
            break;
        }
    }

    let thresh: u16;
    let mut cx = 0.0_f64;
    let mut cy = 0.0_f64;
    let mut mass = 0.0_f64;
    let n: u32;

    let mut hfrvec: Vec<R2M> = Vec::new();

    match mode {
        FindMode::Peak => {
            mass = f64::from(peak_val);
            n = 1;
            thresh = 0;
        }
        FindMode::Centroid => {
            thresh = (mean_bg + 3.0 * sigma_bg + 0.5) as u16;

            // find pixels over the threshold within the aperture, and
            // compute mass and centroid

            start_x = (peak_x - A).max(minx);
            end_x = (peak_x + A).min(maxx);
            start_y = (peak_y - A).max(miny);
            end_y = (peak_y + A).min(maxy);

            let mut count = 0_u32;

            for y in start_y..=end_y {
                let dy = y - peak_y;
                let dy2 = dy * dy;
                if dy2 > a2 {
                    continue;
                }

                for x in start_x..=end_x {
                    let dx = x - peak_x;

                    // exclude points outside the aperture
                    if dx * dx + dy2 > a2 {
                        continue;
                    }

                    // exclude points below the threshold
                    let val = frame.px(x, y);
                    if val < thresh {
                        continue;
                    }

                    let d = f64::from(val) - mean_bg;

                    cx += f64::from(dx) * d;
                    cy += f64::from(dy) * d;
                    mass += d;
                    count += 1;

                    hfrvec.push(R2M {
                        r2: 0.0,
                        x,
                        y,
                        m: d,
                    });
                }
            }

            n = count;
        }
    }

    star.mass = mass;

    // SNR estimate from: Measuring the Signal-to-Noise Ratio S/N of the CCD
    // Image of a Star or Nebula, J.H.Simonetti, 2004 January 8
    star.snr = if n > 0 {
        mass / (mass / GAIN + sigma2_bg * f64::from(n) * (1.0 + 1.0 / f64::from(nbg))).sqrt()
    } else {
        0.0
    };

    // a few scattered pixels over the threshold can give a false positive;
    // avoid this by requiring the smoothed peak to be above the threshold
    if peak_val <= u32::from(thresh) && star.snr >= LOW_SNR {
        star.snr = LOW_SNR - 0.1;
    }

    if mass < LOW_MASS {
        star.hfd = 0.0;
        return FindResult::LowMass;
    }

    if star.snr < LOW_SNR {
        star.hfd = 0.0;
        return FindResult::LowSnr;
    }

    let new_x = f64::from(peak_x) + cx / mass;
    let new_y = f64::from(peak_y) + cy / mass;
    star.x = new_x;
    star.y = new_y;

    star.hfd = 2.0 * hfr(&mut hfrvec, new_x, new_y, mass);
    // check the limits on HFD
    if mode != FindMode::Peak {
        if star.hfd < min_hfd {
            return FindResult::LowHfd;
        }
        if star.hfd > max_hfd {
            return FindResult::HighHfd;
        }
    }

    // check for saturation

    // remove the pedestal
    let mx = u32::from(max3[0]).saturating_sub(u32::from(frame.pedestal));

    if max_adu > 0 {
        // the saturation level is known
        return if mx >= u32::from(max_adu) {
            FindResult::Saturated
        } else {
            FindResult::Ok
        };
    }

    // The saturation level is not known, so use the flat-top test. Even at
    // saturation the top values vary a little with noise. Call the star
    // saturated if the top three values are within 32 parts in 65535 of the
    // maximum for a 16-bit camera, or 1 part in 191 for an 8-bit camera.
    let d = u32::from(max3[0] - max3[2]);

    let saturated = if frame.bits_per_pixel < 12 {
        d * 191 < mx
    } else {
        d * 65535 < 32 * mx
    };

    if saturated {
        FindResult::Saturated
    } else {
        FindResult::Ok
    }
}
