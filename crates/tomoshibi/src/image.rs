// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/image_math.cpp, src/image_math.h, src/usImage.cpp and
// src/camera.cpp, at commit 9174a18.
//
// image_math.cpp, usImage.cpp, camera.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
//
// image_math.h:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// Copyright (c) 2015-2024 openphdguiding.org
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! Image operations on guide frames: software binning, noise reduction,
//! the luminance pass for colour sensors, and the frame statistics.
//!
//! Differences from PHD2:
//!
//! - Software binning drops the last rows and columns that do not fill a
//!   bin at every binning level. PHD2 does so at 3; at 2 and 4 it reads
//!   past the end of a frame whose size is not a multiple.
//! - The 3x3 median leaves a frame, or subframe, narrower or shorter than
//!   2 pixels as it is. PHD2 reads outside it.
//! - The functions return new frames, or change one in place, and do not
//!   fail. PHD2 reports a failed allocation.

use crate::frame::{GuideFrame, Rect};

/// PHD2's largest software binning.
pub const MAX_SOFTWARE_BINNING: u8 = 4;

/// PHD2's image noise reduction choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum NoiseReduction {
    #[default]
    None,
    /// PHD2's 2x2 mean, its luminance pass for colour sensors.
    Mean2x2,
    /// A 3x3 median.
    Median3x3,
}

impl NoiseReduction {
    /// Applies the noise reduction to the frame in place.
    pub fn apply(self, frame: &mut GuideFrame) {
        match self {
            NoiseReduction::None => {}
            NoiseReduction::Mean2x2 => mean_2x2(frame),
            NoiseReduction::Median3x3 => median_3x3(frame),
        }
    }
}

/// The hardware and software binning PHD2 uses for each combined level:
/// `(combined, (hardware, software))`, in increasing order. Of the ways to
/// reach a level, the one with the most hardware binning.
pub fn binning_choices(max_hw_binning: u8) -> Vec<(u8, (u8, u8))> {
    let max_hw = max_hw_binning.max(1);
    let max_combined = max_hw.max(MAX_SOFTWARE_BINNING);
    let mut choices: Vec<(u8, (u8, u8))> = Vec::new();
    for hw in 1..=max_hw {
        for sw in 1..=MAX_SOFTWARE_BINNING {
            let combined = u16::from(hw) * u16::from(sw);
            if combined > u16::from(max_combined) {
                continue;
            }
            let combined = combined as u8;
            match choices.iter_mut().find(|c| c.0 == combined) {
                Some(c) => {
                    if hw > c.1.0 {
                        c.1 = (hw, sw);
                    }
                }
                None => choices.push((combined, (hw, sw))),
            }
        }
    }
    choices.sort_by_key(|c| c.0);
    choices
}

/// The hardware and software binning for a combined level: PHD2's
/// `GetHwAndSwBinning`. A level that cannot be reached gives the nearest
/// one below it.
pub fn hw_and_sw_binning(max_hw_binning: u8, combined: u8) -> (u8, u8) {
    let mut prev = (1, 1);
    for (c, split) in binning_choices(max_hw_binning) {
        if c == combined {
            return split;
        }
        if c > combined {
            return prev;
        }
        prev = split;
    }
    prev
}

/// Software binning: each output pixel is the mean of a `binning` by
/// `binning` block, rounded down. Binning of 1, or above 4, gives the
/// frame back unchanged. The subframe is scaled down with it; the
/// pedestal and bit depth stay.
pub fn bin_pixels(frame: &GuideFrame, binning: u8) -> GuideFrame {
    if !(2..=MAX_SOFTWARE_BINNING).contains(&binning) {
        return frame.clone();
    }
    let b = usize::from(binning);
    let (w, h) = (frame.width(), frame.height());
    let (bw, bh) = (w / b, h / b);
    if bw == 0 || bh == 0 {
        return frame.clone();
    }
    let src = frame.data();
    let mut out = Vec::with_capacity(bw * bh);
    let n = (b * b) as u32;
    for by in 0..bh {
        for bx in 0..bw {
            let mut sum = 0u32;
            for y in by * b..by * b + b {
                let row = &src[y * w + bx * b..y * w + bx * b + b];
                sum += row.iter().map(|&v| u32::from(v)).sum::<u32>();
            }
            out.push((sum / n) as u16);
        }
    }
    let mut binned = GuideFrame::new(bw, bh, out).expect("binned size");
    binned.pedestal = frame.pedestal;
    binned.bits_per_pixel = frame.bits_per_pixel;
    if let Some(r) = frame.subframe() {
        let bi = binning as i32;
        let scaled = Rect {
            x: r.x / bi,
            y: r.y / bi,
            width: r.width / bi,
            height: r.height / bi,
        };
        binned
            .set_subframe((!scaled.is_empty()).then_some(scaled))
            .expect("a scaled subframe stays inside");
    }
    binned
}

/// PHD2's 2x2 mean (`QuickLRecon`): each pixel becomes the mean of
/// itself and its neighbours to the right and below, which takes the
/// luminance from a colour sensor's Bayer pattern. The last column and
/// row use the pixels there are. Only the subframe is kept; the rest of
/// the frame becomes 0.
pub fn mean_2x2(frame: &mut GuideFrame) {
    let w = frame.width();
    let r = frame.valid_rect();
    let has_sub = frame.subframe().is_some();
    let (rx, ry, rw, rh) = (
        r.x as usize,
        r.y as usize,
        r.width as usize,
        r.height as usize,
    );
    let src = frame.data();
    let ix = |x: usize, y: usize| (ry + y) * w + rx + x;
    let mut tmp = if has_sub {
        vec![0u16; src.len()]
    } else {
        src.to_vec()
    };
    for y in 0..rh.saturating_sub(1) {
        for x in 0..rw - 1 {
            let t = u32::from(src[ix(x, y)])
                + u32::from(src[ix(x + 1, y)])
                + u32::from(src[ix(x, y + 1)])
                + u32::from(src[ix(x + 1, y + 1)]);
            tmp[ix(x, y)] = (t >> 2) as u16;
        }
        // last column
        let t = u32::from(src[ix(rw - 1, y)]) + u32::from(src[ix(rw - 1, y + 1)]);
        tmp[ix(rw - 1, y)] = (t >> 1) as u16;
    }
    // last row
    for x in 0..rw - 1 {
        let t = u32::from(src[ix(x, rh - 1)]) + u32::from(src[ix(x + 1, rh - 1)]);
        tmp[ix(x, rh - 1)] = (t >> 1) as u16;
    }
    // bottom-right pixel
    tmp[ix(rw - 1, rh - 1)] = src[ix(rw - 1, rh - 1)];
    frame.data_mut().copy_from_slice(&tmp);
}

/// The median as PHD2's small median functions take it: the middle
/// value, or for an even count the mean of the two middle values rounded
/// down.
pub(crate) fn median_of(values: &mut [u16]) -> u16 {
    values.sort_unstable();
    let n = values.len();
    if n % 2 == 1 {
        values[n / 2]
    } else {
        ((u32::from(values[n / 2 - 1]) + u32::from(values[n / 2])) / 2) as u16
    }
}

/// The 3x3 median of a region, into `dst`: PHD2's `Median3`. Edges take
/// the median of the 6 pixels there are, and corners of 4.
fn median_3x3_into(dst: &mut [u16], src: &[u16], width: usize, r: Rect) {
    let (rx, ry, rw, rh) = (
        r.x as usize,
        r.y as usize,
        r.width as usize,
        r.height as usize,
    );
    let ix = |x: usize, y: usize| (ry + y) * width + rx + x;
    let mut a = [0u16; 9];
    for y in 0..rh {
        let y0 = y.saturating_sub(1);
        let y1 = (y + 1).min(rh - 1);
        for x in 0..rw {
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(rw - 1);
            let mut n = 0;
            for yy in y0..=y1 {
                for xx in x0..=x1 {
                    a[n] = src[ix(xx, yy)];
                    n += 1;
                }
            }
            dst[ix(x, y)] = median_of(&mut a[..n]);
        }
    }
}

/// PHD2's 3x3 median noise reduction. Only the subframe is kept; the rest
/// of the frame becomes 0.
pub fn median_3x3(frame: &mut GuideFrame) {
    let r = frame.valid_rect();
    if r.width < 2 || r.height < 2 {
        return;
    }
    let w = frame.width();
    let mut tmp = vec![0u16; frame.data().len()];
    median_3x3_into(&mut tmp, frame.data(), w, r);
    frame.data_mut().copy_from_slice(&tmp);
}

/// The statistics PHD2 keeps for each frame, over its subframe if it has
/// one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub min: u16,
    pub max: u16,
    /// The value at the middle of the sorted pixels; for an even count the
    /// upper of the two middle values.
    pub median: u16,
    /// The least and greatest values after a 3x3 median, which hot pixels
    /// do not reach.
    pub filtered_min: u16,
    pub filtered_max: u16,
}

/// The value at index `n / 2` of the sorted values: PHD2's histogram
/// median and `std::nth_element` median.
pub(crate) fn middle_value(values: &mut [u16]) -> u16 {
    let n = values.len();
    *values.select_nth_unstable(n / 2).1
}

/// The pixels of a region, in row order.
pub(crate) fn region(data: &[u16], width: usize, r: Rect) -> Vec<u16> {
    let mut out = Vec::with_capacity((r.width * r.height) as usize);
    for y in r.y..r.y + r.height {
        let start = y as usize * width + r.x as usize;
        out.extend_from_slice(&data[start..start + r.width as usize]);
    }
    out
}

/// PHD2's `CalcStats`.
pub fn frame_stats(frame: &GuideFrame) -> FrameStats {
    let r = frame.valid_rect();
    let mut px = region(frame.data(), frame.width(), r);
    let min = *px.iter().min().expect("a frame has pixels");
    let max = *px.iter().max().expect("a frame has pixels");
    let (rw, rh) = (r.width as usize, r.height as usize);
    let (filtered_min, filtered_max) = if rw >= 2 && rh >= 2 {
        let mut filt = vec![0u16; px.len()];
        median_3x3_into(
            &mut filt,
            &px,
            rw,
            Rect {
                x: 0,
                y: 0,
                width: r.width,
                height: r.height,
            },
        );
        (
            *filt.iter().min().expect("pixels"),
            *filt.iter().max().expect("pixels"),
        )
    } else {
        (min, max)
    };
    let median = middle_value(&mut px);
    FrameStats {
        min,
        max,
        median,
        filtered_min,
        filtered_max,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: usize, h: usize, data: Vec<u16>) -> GuideFrame {
        GuideFrame::new(w, h, data).unwrap()
    }

    #[test]
    fn binning_choices_prefer_hardware() {
        // no hardware binning: software up to 4
        assert_eq!(
            binning_choices(1),
            vec![(1, (1, 1)), (2, (1, 2)), (3, (1, 3)), (4, (1, 4))]
        );
        // 2x2 in hardware: 2 is hardware, 4 is 2x2 hardware with 2x2
        // software, 3 stays software
        assert_eq!(
            binning_choices(2),
            vec![(1, (1, 1)), (2, (2, 1)), (3, (1, 3)), (4, (2, 2))]
        );
        assert_eq!(hw_and_sw_binning(2, 4), (2, 2));
        assert_eq!(hw_and_sw_binning(4, 4), (4, 1));
        // no choice of 5: the one below
        assert_eq!(hw_and_sw_binning(1, 5), (1, 4));
        assert_eq!(hw_and_sw_binning(1, 0), (1, 1));
    }

    #[test]
    fn binning_averages_and_scales_the_subframe() {
        let data: Vec<u16> = (0..36).collect();
        let mut f = frame(6, 6, data);
        f.pedestal = 7;
        f.set_subframe(Some(Rect {
            x: 2,
            y: 2,
            width: 4,
            height: 4,
        }))
        .unwrap();
        let b = bin_pixels(&f, 2);
        assert_eq!((b.width(), b.height()), (3, 3));
        // top-left block 0, 1, 6, 7: 14 / 4 = 3
        assert_eq!(b.data()[0], 3);
        assert_eq!(b.pedestal, 7);
        assert_eq!(
            b.subframe(),
            Some(Rect {
                x: 1,
                y: 1,
                width: 2,
                height: 2
            })
        );
        // 3x3 on a 7x7 frame drops the last row and column
        let f = frame(7, 7, vec![9; 49]);
        let b = bin_pixels(&f, 3);
        assert_eq!((b.width(), b.height()), (2, 2));
        assert!(b.data().iter().all(|&v| v == 9));
        // 1 is no binning
        assert_eq!(bin_pixels(&f, 1).data(), f.data());
    }

    #[test]
    fn the_2x2_mean_follows_phd2_at_the_edges() {
        let f0 = frame(3, 2, vec![0, 4, 8, 12, 16, 20]);
        let mut f = f0.clone();
        mean_2x2(&mut f);
        // (0+4+12+16)/4, (4+8+16+20)/4, last column (8+20)/2;
        // last row (12+16)/2, (16+20)/2, then the corner as it was
        assert_eq!(f.data(), &[8, 12, 14, 14, 18, 20]);
        // a subframe: the rest becomes 0
        let mut f = frame(4, 3, (0..12).collect());
        f.set_subframe(Some(Rect {
            x: 1,
            y: 1,
            width: 2,
            height: 2,
        }))
        .unwrap();
        mean_2x2(&mut f);
        // pixels 5, 6, 9, 10
        assert_eq!(f.data(), &[0, 0, 0, 0, 0, 7, 8, 0, 0, 9, 10, 0]);
    }

    #[test]
    fn the_median_removes_a_hot_pixel() {
        let mut data = vec![100u16; 25];
        data[12] = 60_000;
        let mut f = frame(5, 5, data);
        median_3x3(&mut f);
        assert!(f.data().iter().all(|&v| v == 100));
        // even counts average the middle two
        assert_eq!(median_of(&mut [1, 2, 3, 10]), 2);
        assert_eq!(median_of(&mut [1, 2, 4, 10]), 3);
        assert_eq!(median_of(&mut [5, 1, 9]), 5);
        // a corner takes the median of 4: 100, 100, 100, 60000 -> 100
        let mut data = vec![100u16; 9];
        data[0] = 60_000;
        let mut f = frame(3, 3, data);
        median_3x3(&mut f);
        assert_eq!(f.data()[0], 100);
        // too small to filter
        let mut f = frame(1, 3, vec![1, 2, 3]);
        median_3x3(&mut f);
        assert_eq!(f.data(), &[1, 2, 3]);
    }

    #[test]
    fn stats_skip_hot_pixels_in_the_filtered_range() {
        let mut data = vec![100u16; 16];
        data[5] = 50_000;
        data[6] = 50;
        let f = frame(4, 4, data);
        let s = frame_stats(&f);
        assert_eq!((s.min, s.max, s.median), (50, 50_000, 100));
        assert_eq!((s.filtered_min, s.filtered_max), (100, 100));
        // PHD2's median of an even count is the upper middle value
        let f = frame(2, 2, vec![1, 2, 3, 4]);
        assert_eq!(frame_stats(&f).median, 3);
    }
}
