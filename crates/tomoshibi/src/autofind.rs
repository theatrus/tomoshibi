// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/star.cpp (GuideStar::AutoFind and its helpers) and the 3x3 median
// filter in src/image_math.cpp, at commit 9174a18.
//
// star.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
// Refactored by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// image_math.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! Automatic guide star choice.
//!
//! [`auto_find`] looks over a whole frame and picks the star to guide on,
//! and for multi-star guiding a list of secondary stars. It removes hot
//! pixels with a 3x3 median, matches the frame against a star-shaped
//! kernel, takes the local peaks, drops peaks that are too close together
//! or too near the edge, and then measures the survivors with
//! [`crate::star::find`]. The chosen star is the brightest that
//! is not near saturation and has enough signal.

use crate::frame::{GuideFrame, Rect};
use crate::star::{self, DEFAULT_MAX_HFD, DEFAULT_MIN_HFD, DEFAULT_SEARCH_REGION, FindMode, Star};

/// PHD2's default minimum signal-to-noise ratio for a chosen star.
pub const DEFAULT_MIN_SNR: f64 = 6.0;

/// The most stars PHD2 lists for multi-star guiding.
pub const MULTI_STAR_LIST_SIZE: usize = 12;

/// Above this many arc-seconds per pixel, automatic downsampling keeps
/// the frame at full size.
const DOWNSAMPLE_SCALE_THRESHOLD: f64 = 0.6;

/// How to shrink the frame before looking for peaks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Downsample {
    /// PHD2's "Auto": 2x when the guide camera samples finer than 0.6
    /// arc-seconds per pixel, otherwise none. Give the scale in
    /// arc-seconds per pixel; PHD2 uses 1.0 when the scale is unknown.
    Auto { pixel_scale: f64 },
    /// A fixed factor. 1 means none.
    Factor(u32),
}

/// How the camera's saturation level is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Saturation {
    /// The camera saturates at this value in ADU, before the pedestal.
    /// Zero means the frame's full bit depth, as PHD2 assumes when the
    /// level was never set.
    ByAdu(u16),
    /// Unknown: find it from a star with a flat top, if there is one.
    Detect,
}

/// Settings for [`auto_find`]. `Default` gives PHD2's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoFindParams {
    /// The guide star search region, in pixels.
    pub search_region: i32,
    /// More distance to keep from the frame edge, in pixels. PHD2 gives
    /// the calibration distance here when the mount is not calibrated, so
    /// the star stays in the frame while calibration moves it.
    pub extra_edge_allowance: i32,
    /// Look only inside this part of the frame.
    pub roi: Option<Rect>,
    /// How many stars to list. 1 for single-star guiding; PHD2 asks for
    /// [`MULTI_STAR_LIST_SIZE`] for multi-star guiding.
    pub max_stars: usize,
    pub min_snr: f64,
    pub min_hfd: f64,
    pub max_hfd: f64,
    pub saturation: Saturation,
    pub downsample: Downsample,
}

impl Default for AutoFindParams {
    fn default() -> Self {
        Self {
            search_region: DEFAULT_SEARCH_REGION,
            extra_edge_allowance: 0,
            roi: None,
            max_stars: 1,
            min_snr: DEFAULT_MIN_SNR,
            min_hfd: DEFAULT_MIN_HFD,
            max_hfd: DEFAULT_MAX_HFD,
            saturation: Saturation::ByAdu(0),
            downsample: Downsample::Auto { pixel_scale: 1.0 },
        }
    }
}

/// A star chosen by [`auto_find`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FoundStar {
    /// The star as measured when it was chosen.
    pub star: Star,
    /// The position the star was found at.
    pub reference: (f64, f64),
    /// For a secondary star, its peak position less the primary star's.
    /// PHD2 uses it to find the stars again after a dither. Zero for the
    /// primary star.
    pub offset_from_primary: (f64, f64),
}

/// The result of [`auto_find`].
#[derive(Clone, Debug, PartialEq)]
pub struct AutoFindResult {
    /// The primary star's position: the peak pixel of the matched frame,
    /// not its centroid. PHD2 measures the star again from here.
    pub primary: (i32, i32),
    /// The primary star first, then the secondary stars, brightest first.
    pub stars: Vec<FoundStar>,
    /// The saturation level used, including the pedestal.
    pub saturation_level: u32,
}

/// Why no star was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoFindError {
    /// The frame is a subframe. PHD2 chooses stars on full frames only.
    Subframe,
    /// The region of interest is smaller than the search region.
    RoiTooSmall,
    /// The frame is too small to search.
    FrameTooSmall,
    /// No usable star.
    NoStar,
}

/// A local peak of the matched frame.
#[derive(Clone, Copy, Debug)]
struct Peak {
    x: i32,
    y: i32,
    val: f32,
}

/// A frame of `f32` pixels.
struct FloatImg {
    px: Vec<f32>,
    width: usize,
    height: usize,
}

impl FloatImg {
    fn at(&self, x: i32, y: i32) -> f32 {
        self.px[y as usize * self.width + x as usize]
    }
}

/// Chooses guide stars on a full frame.
///
/// The steps and their constants are PHD2's. Two things differ in form,
/// not result: PHD2 keeps its peaks in a set ordered by brightness, which
/// drops a peak whose brightness equals one already kept, and this port
/// does the same with a sorted list; and PHD2 changes the camera's stored
/// saturation level as a side effect, which this port leaves to the caller
/// through [`AutoFindResult::saturation_level`].
pub fn auto_find(
    frame: &GuideFrame,
    params: &AutoFindParams,
) -> Result<AutoFindResult, AutoFindError> {
    if frame.subframe().is_some() {
        return Err(AutoFindError::Subframe);
    }
    let width = frame.width();
    let height = frame.height();
    if width < 2 || height < 2 {
        return Err(AutoFindError::FrameTooSmall);
    }

    // a 3x3 median first, to remove hot pixels
    let roi = match params.roi {
        Some(r) if !r.is_empty() => {
            let r = intersect(r, full_rect(width, height));
            if r.width < params.search_region
                || r.height < params.search_region
                || r.width < 2
                || r.height < 2
            {
                return Err(AutoFindError::RoiTooSmall);
            }
            Some(r)
        }
        _ => None,
    };
    let smoothed = median3(frame.data(), width, roi.unwrap_or(full_rect(width, height)));

    let mut conv = FloatImg {
        px: smoothed.iter().map(|&v| f32::from(v)).collect(),
        width,
        height,
    };

    let ds = match params.downsample {
        Downsample::Auto { pixel_scale } => {
            if pixel_scale > DOWNSAMPLE_SCALE_THRESHOLD {
                1
            } else {
                2
            }
        }
        Downsample::Factor(f) => f.max(1) as usize,
    };
    if ds > 1 {
        conv = downsample(&conv, ds);
    }
    let conv = psf_conv(&conv);

    const CONV_RADIUS: i32 = 4;
    let dw = conv.width as i32;
    let dh = conv.height as i32;
    if dw <= 2 * CONV_RADIUS || dh <= 2 * CONV_RADIUS {
        return Err(AutoFindError::FrameTooSmall);
    }
    let conv_rect = Rect {
        x: CONV_RADIUS,
        y: CONV_RADIUS,
        width: dw - 2 * CONV_RADIUS,
        height: dh - 2 * CONV_RADIUS,
    };

    const TOP_N: usize = 100;
    // ascending brightness, no two equal
    let mut stars: Vec<Peak> = Vec::new();

    let (_global_mean, global_stdev) = stats(&conv, conv_rect);

    const THRESHOLD: f64 = 0.1;
    const SRCH: i32 = 4;
    for y in conv_rect.top() + SRCH..=conv_rect.bottom() - SRCH {
        for x in conv_rect.left() + SRCH..=conv_rect.right() - SRCH {
            let val = conv.at(x, y);
            if val <= 0.0 {
                continue;
            }
            let is_max = (-SRCH..=SRCH).all(|j| {
                (-SRCH..=SRCH).all(|i| (i == 0 && j == 0) || conv.at(x + i, y + j) <= val)
            });
            if !is_max {
                continue;
            }

            // compare the peak with the mean of the pixels around it
            const LOCAL: i32 = 7;
            let local_rect = intersect(
                Rect {
                    x: x - LOCAL,
                    y: y - LOCAL,
                    width: 2 * LOCAL + 1,
                    height: 2 * LOCAL + 1,
                },
                conv_rect,
            );
            let (local_mean, _local_stdev) = stats(&conv, local_rect);

            // the measure of star intensity
            let h = (f64::from(val) - local_mean) / global_stdev;
            if h < THRESHOLD {
                continue;
            }

            // coordinates on the original frame
            let ds = ds as i32;
            let peak = Peak {
                x: x * ds + ds / 2,
                y: y * ds + ds / 2,
                val: h as f32,
            };
            insert_peak(&mut stars, peak);
            if stars.len() > TOP_N {
                stars.remove(0);
            }
        }
    }

    // merge stars that are very close into a single star
    'repeat: loop {
        for a in 0..stars.len() {
            for b in a + 1..stars.len() {
                let dx = stars[a].x - stars[b].x;
                let dy = stars[a].y - stars[b].y;
                if dx * dx + dy * dy < 5 * 5 {
                    // very close: erase the dimmer one
                    stars.remove(a);
                    continue 'repeat;
                }
            }
        }
        break;
    }

    // exclude stars that would fit within a single search region box
    {
        const EXTRA: i32 = 5;
        let fullw = params.search_region + EXTRA;
        let mut erase = vec![false; stars.len()];
        for a in 0..stars.len() {
            for b in a + 1..stars.len() {
                let dx = (stars[a].x - stars[b].x).abs();
                let dy = (stars[a].y - stars[b].y).abs();
                // but do not let a very dim star eliminate a very bright one
                if dx <= fullw && dy <= fullw && stars[b].val / stars[a].val < 5.0 {
                    erase[a] = true;
                    erase[b] = true;
                }
            }
        }
        let mut i = 0;
        stars.retain(|_| {
            let keep = !erase[i];
            i += 1;
            keep
        });
    }

    // exclude stars too close to the edge
    {
        let edge = params.search_region + params.extra_edge_allowance;
        let (w, h) = (width as i32, height as i32);
        stars.retain(|p| !(p.x <= edge || p.x >= w - edge || p.y <= edge || p.y >= h - edge));
    }

    // Measuring the survivors to pick the best would find hot pixels that
    // the kernel match avoids, so the peaks are ranked by brightness.

    let find_at = |p: &Peak, max_adu: u16| {
        star::find(
            frame,
            params.search_region,
            p.x,
            p.y,
            FindMode::Centroid,
            params.min_hfd,
            params.max_hfd,
            max_adu,
        )
    };

    let bpp_level = (1u32 << u32::from(frame.bits_per_pixel.min(16))) - 1;
    let pedestal = u32::from(frame.pedestal);
    let (sat_level, max_adu) = match params.saturation {
        Saturation::ByAdu(adu) => {
            let adu = if adu == 0 { bpp_level as u16 } else { adu };
            (u32::from(adu) + pedestal, adu)
        }
        Saturation::Detect => {
            // the peak pixel overall
            let max_val = frame.data().iter().copied().max().unwrap_or(0);
            // is any star flat-topped at that level?
            let found_saturated = stars.iter().rev().any(|p| {
                let s = find_at(p, 0);
                // a flat top below the frame's peak is a false positive
                s.was_found()
                    && s.result == star::FindResult::Saturated
                    && u32::from(max_val - s.peak) * 255 <= u32::from(max_val)
            });
            if found_saturated {
                (u32::from(max_val), 0)
            } else {
                (bpp_level + pedestal, 0)
            }
        }
    };

    let range = sat_level.saturating_sub(pedestal);
    // near saturation is 90% of the range
    let sat_thresh = (pedestal + 9 * range / 10).min(65535) as u16;

    // collect the candidates for multi-star guiding
    let mut found: Vec<FoundStar> = Vec::new();
    if params.max_stars > 1 {
        for p in stars.iter().rev() {
            let s = find_at(p, max_adu);
            if s.was_found() && s.snr >= params.min_snr {
                // a repeated find can land on a star already listed
                let duplicate = found
                    .iter()
                    .any(|o| (o.star.x - s.x).hypot(o.star.y - s.y) < 25.0);
                if !duplicate {
                    found.push(FoundStar {
                        star: s,
                        reference: (s.x, s.y),
                        offset_from_primary: (0.0, 0.0),
                    });
                }
            }
        }
    }

    // Choose the primary star:
    //   pass 1: the brightest with peak under 90% of saturation and enough SNR
    //   pass 2: the brightest not saturated with enough SNR
    //   pass 3: the brightest, even if saturated or faint
    for pass in 1..=3 {
        for p in stars.iter().rev() {
            let s = find_at(p, max_adu);
            if !s.was_found() {
                continue;
            }
            let weak = s.result == star::FindResult::Saturated || s.snr < params.min_snr;
            if (pass == 1 && (s.peak > sat_thresh || weak)) || (pass == 2 && weak) {
                continue;
            }

            let chosen = FoundStar {
                star: s,
                reference: (s.x, s.y),
                offset_from_primary: (0.0, 0.0),
            };
            if params.max_stars > 1 {
                let primary_ref = (f64::from(p.x), f64::from(p.y));
                let mut primary_loc = None;
                for (k, f) in found.iter_mut().enumerate() {
                    if f.star.x == s.x && f.star.y == s.y {
                        primary_loc = Some(k);
                    } else {
                        f.offset_from_primary =
                            (f.reference.0 - primary_ref.0, f.reference.1 - primary_ref.1);
                    }
                }
                match primary_loc {
                    Some(k) => {
                        // stars ahead of the chosen one are likely flawed
                        found.drain(..k);
                        found.truncate(params.max_stars);
                    }
                    None => {
                        found.clear();
                        found.push(chosen);
                    }
                }
            } else {
                found = vec![chosen];
            }

            return Ok(AutoFindResult {
                primary: (p.x, p.y),
                stars: found,
                saturation_level: sat_level,
            });
        }
    }

    Err(AutoFindError::NoStar)
}

fn full_rect(width: usize, height: usize) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: width as i32,
        height: height as i32,
    }
}

fn intersect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    Rect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0),
        height: (y1 - y0).max(0),
    }
}

/// Inserts a peak in brightness order, dropping it when one of the same
/// brightness is already there, as PHD2's `std::set` does.
fn insert_peak(stars: &mut Vec<Peak>, peak: Peak) {
    match stars.binary_search_by(|p| p.val.total_cmp(&peak.val)) {
        Ok(_) => {}
        Err(at) => stars.insert(at, peak),
    }
}

/// Mean and population standard deviation over a window, by Welford's
/// method as PHD2 computes them.
fn stats(img: &FloatImg, win: Rect) -> (f64, f64) {
    let mut sum = 0.0;
    let mut a = 0.0;
    let mut q = 0.0;
    let mut k = 1.0;
    let mut km1 = 0.0;
    for y in win.top()..win.top() + win.height {
        for x in win.left()..win.left() + win.width {
            let v = f64::from(img.at(x, y));
            sum += v;
            let a0 = a;
            a += (v - a) / k;
            q += (v - a0) * (v - a);
            km1 = k;
            k += 1.0;
        }
    }
    (sum / km1, (q / km1).sqrt())
}

/// Averages `factor` x `factor` blocks.
fn downsample(src: &FloatImg, factor: usize) -> FloatImg {
    let dw = src.width / factor;
    let dh = src.height / factor;
    let d2 = (factor * factor) as f32;
    let mut px = vec![0.0f32; dw * dh];
    for yy in 0..dh {
        for xx in 0..dw {
            let mut sum = 0.0f32;
            for j in 0..factor {
                for i in 0..factor {
                    sum += src.px[(yy * factor + j) * src.width + xx * factor + i];
                }
            }
            px[yy * dw + xx] = sum / d2;
        }
    }
    FloatImg {
        px,
        width: dw,
        height: dh,
    }
}

/// Matches the frame against PHD2's 9x9 star-shaped kernel. Pixels within
/// 4 of the edge are left at zero.
fn psf_conv(src: &FloatImg) -> FloatImg {
    //                  A      B1     B2     C1    C2     C3     D1     D2     D3
    const PSF: [f64; 9] = [
        0.906, 0.584, 0.365, 0.117, 0.049, -0.05, -0.064, -0.074, -0.094,
    ];

    let width = src.width as i32;
    let height = src.height as i32;
    let mut dst = vec![0.0f32; src.px.len()];

    // The kernel is:
    //   D3 D3 D3 D3 D3 D3 D3 D3 D3
    //   D3 D3 D3 D2 D1 D2 D3 D3 D3
    //   D3 D3 C3 C2 C1 C2 C3 D3 D3
    //   D3 D2 C2 B2 B1 B2 C2 D2 D3
    //   D3 D1 C1 B1 A  B1 C1 D1 D3
    //   D3 D2 C2 B2 B1 B2 C2 D2 D3
    //   D3 D3 C3 C2 C1 C2 C3 D3 D3
    //   D3 D3 D3 D2 D1 D2 D3 D3 D3
    //   D3 D3 D3 D3 D3 D3 D3 D3 D3
    const R: i32 = 4;
    for y in R..height - R {
        for x in R..width - R {
            let px = |dx: i32, dy: i32| src.at(x + dx, y + dy);
            // sums in f32, in PHD2's order
            let a = px(0, 0);
            let b1 = px(0, -1) + px(0, 1) + px(1, 0) + px(-1, 0);
            let b2 = px(-1, -1) + px(1, -1) + px(-1, 1) + px(1, 1);
            let c1 = px(0, -2) + px(-2, 0) + px(2, 0) + px(0, 2);
            let c2 = px(-1, -2)
                + px(1, -2)
                + px(-2, -1)
                + px(2, -1)
                + px(-2, 1)
                + px(2, 1)
                + px(-1, 2)
                + px(1, 2);
            let c3 = px(-2, -2) + px(2, -2) + px(-2, 2) + px(2, 2);
            let d1 = px(0, -3) + px(-3, 0) + px(3, 0) + px(0, 3);
            let d2 = px(-1, -3)
                + px(1, -3)
                + px(-3, -1)
                + px(3, -1)
                + px(-3, 1)
                + px(3, 1)
                + px(-1, 3)
                + px(1, 3);
            let mut d3 = px(-4, -2)
                + px(-3, -2)
                + px(3, -2)
                + px(4, -2)
                + px(-4, -1)
                + px(4, -1)
                + px(-4, 0)
                + px(4, 0)
                + px(-4, 1)
                + px(4, 1)
                + px(-4, 2)
                + px(-3, 2)
                + px(3, 2)
                + px(4, 2);
            for i in -4..=4 {
                d3 += px(i, -4);
            }
            for i in [-4, -3, -2, 2, 3, 4] {
                d3 += px(i, -3);
            }
            for i in [-4, -3, -2, 2, 3, 4] {
                d3 += px(i, 3);
            }
            for i in -4..=4 {
                d3 += px(i, 4);
            }

            let mean = f64::from(a + b1 + b2 + c1 + c2 + c3 + d1 + d2 + d3) / 81.0;
            let fit = PSF[0] * (f64::from(a) - mean)
                + PSF[1] * (f64::from(b1) - 4.0 * mean)
                + PSF[2] * (f64::from(b2) - 4.0 * mean)
                + PSF[3] * (f64::from(c1) - 4.0 * mean)
                + PSF[4] * (f64::from(c2) - 8.0 * mean)
                + PSF[5] * (f64::from(c3) - 4.0 * mean)
                + PSF[6] * (f64::from(d1) - 4.0 * mean)
                + PSF[7] * (f64::from(d2) - 8.0 * mean)
                + PSF[8] * (f64::from(d3) - 44.0 * mean);

            dst[(width * y + x) as usize] = fit as f32;
        }
    }

    FloatImg {
        px: dst,
        width: src.width,
        height: src.height,
    }
}

/// The median of up to nine values. For an even count, the mean of the
/// middle two, rounded down, as PHD2's `median4` and `median6` give.
fn median_of(vals: &mut [u16]) -> u16 {
    vals.sort_unstable();
    let n = vals.len();
    if n % 2 == 1 {
        vals[n / 2]
    } else {
        ((u32::from(vals[n / 2 - 1]) + u32::from(vals[n / 2])) / 2) as u16
    }
}

/// PHD2's 3x3 median over `rect`. Edge and corner pixels take the median
/// of the neighbours inside `rect`. Pixels outside `rect` are zero.
fn median3(src: &[u16], width: usize, rect: Rect) -> Vec<u16> {
    let mut dst = vec![0u16; src.len()];
    let (rx, ry, rw, rh) = (rect.x, rect.y, rect.width, rect.height);
    let ix = |x: i32, y: i32| ((ry + y) as usize) * width + (rx + x) as usize;
    let mut buf = [0u16; 9];
    for y in 0..rh {
        for x in 0..rw {
            let mut n = 0;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (xx, yy) = (x + dx, y + dy);
                    if xx >= 0 && xx < rw && yy >= 0 && yy < rh {
                        buf[n] = src[ix(xx, yy)];
                        n += 1;
                    }
                }
            }
            dst[ix(x, y)] = median_of(&mut buf[..n]);
        }
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_of_odd_and_even_counts() {
        assert_eq!(median_of(&mut [5, 1, 9, 3, 7, 2, 8, 4, 6]), 5);
        assert_eq!(median_of(&mut [4, 1, 3, 2]), 2);
        assert_eq!(median_of(&mut [10, 1, 7, 3, 9, 2]), 5);
    }

    #[test]
    fn median3_removes_a_hot_pixel_and_keeps_edges() {
        let mut src = vec![100u16; 25];
        src[12] = 60_000;
        let out = median3(&src, 5, full_rect(5, 5));
        assert!(out.iter().all(|&v| v == 100));
    }

    #[test]
    fn median3_zeroes_outside_the_rect() {
        let src = vec![100u16; 36];
        let r = Rect {
            x: 1,
            y: 1,
            width: 4,
            height: 4,
        };
        let out = median3(&src, 6, r);
        assert_eq!(out[0], 0);
        assert_eq!(out[7], 100);
        assert_eq!(out[35], 0);
    }

    #[test]
    fn the_kernel_ignores_a_flat_frame() {
        let img = FloatImg {
            px: vec![500.0; 20 * 20],
            width: 20,
            height: 20,
        };
        let out = psf_conv(&img);
        assert!(out.px.iter().all(|v| v.abs() < 1e-3));
    }

    #[test]
    fn equal_peaks_are_kept_once() {
        let mut v = Vec::new();
        insert_peak(
            &mut v,
            Peak {
                x: 1,
                y: 1,
                val: 2.0,
            },
        );
        insert_peak(
            &mut v,
            Peak {
                x: 9,
                y: 9,
                val: 2.0,
            },
        );
        insert_peak(
            &mut v,
            Peak {
                x: 5,
                y: 5,
                val: 1.0,
            },
        );
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].x, v[1].x), (5, 1));
    }
}
