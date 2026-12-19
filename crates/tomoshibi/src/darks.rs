// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/image_math.cpp, src/camera.cpp, src/darks_dialog.cpp and
// src/Refine_DefMap.cpp, at commit 9174a18.
//
// image_math.cpp, camera.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
//
// darks_dialog.cpp:
// Created by Bruce Waddington in collaboration with David Ault and Andy Galasso
// Copyright (c) 2014 Bruce Waddington
// All rights reserved.
//
// Refine_DefMap.cpp:
// Created by Bruce Waddington in collaboration with Andy Galasso and David Ault
// Copyright(c) 2014 Bruce Waddington
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! Dark frames and defect maps: PHD2's two ways of removing a sensor's
//! fixed pattern before the star is measured.
//!
//! A [`DarkLibrary`] holds master darks by exposure, each the mean of
//! several dark frames. A [`DefectMap`] lists the hot and cold pixels,
//! which are replaced by the median of their neighbours;
//! [`DefectMapBuilder`] finds them in a long master dark. With both,
//! PHD2 uses the defect map.
//!
//! Darks and defects are in sensor pixels at the camera's own binning,
//! before any software binning, so one library serves every software
//! binning level. A frame that is only part of the sensor (PHD2's limit
//! frame) gives where its first pixel sits on the sensor.
//!
//! Kept from PHD2:
//!
//! - Dark subtraction adds a pedestal so that the background stays above
//!   zero. PHD2's comment gives it as the dark's median less the light's,
//!   but the light's median is not yet known when the dark is subtracted,
//!   so the pedestal is the dark's median. The frame's pedestal is set to
//!   it, which the star measurement removes before its saturation test.
//!
//! Differences from PHD2:
//!
//! - The defect map builder keeps every pixel past the threshold. PHD2
//!   keeps them in a set ordered by how far each is from its
//!   surroundings, so of several pixels the same distance off, such as
//!   hot pixels saturated at the same level, it keeps one.
//! - Replacing a defect leaves a frame narrower or shorter than 2 pixels
//!   as it is, and the builder's median filter stops at the edge of a
//!   dark narrower than its window. PHD2 reads outside them.
//! - Darks and defect maps are kept by the caller; PHD2 keeps them in
//!   files per profile. The defect map's text format is PHD2's.

use std::collections::BTreeMap;
use std::fmt;

use crate::frame::{GuideFrame, Rect};
use crate::image::{median_of, middle_value, region};

/// Why a dark could not be made or used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DarkError {
    /// No frames to average.
    NoFrames,
    /// The frames, or the frame and the dark, differ in size, or the frame
    /// falls outside the dark.
    SizeMismatch,
}

impl fmt::Display for DarkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DarkError::NoFrames => f.write_str("no dark frames"),
            DarkError::SizeMismatch => f.write_str("dark frame does not match the frame size"),
        }
    }
}

impl std::error::Error for DarkError {}

/// A master dark: the mean of `stack_count` dark frames.
#[derive(Clone, Debug)]
pub struct DarkFrame {
    frame: GuideFrame,
    pub exposure_ms: u32,
    pub stack_count: u32,
    median: u16,
}

impl DarkFrame {
    /// A master dark from one frame, or from a mean made elsewhere.
    pub fn new(frame: GuideFrame, exposure_ms: u32, stack_count: u32) -> Self {
        let mut px = frame.data().to_vec();
        let median = middle_value(&mut px);
        Self {
            frame,
            exposure_ms,
            stack_count,
            median,
        }
    }

    /// The mean of dark frames, rounded down, as PHD2's dark library
    /// builds it.
    pub fn average(frames: &[GuideFrame], exposure_ms: u32) -> Result<Self, DarkError> {
        let first = frames.first().ok_or(DarkError::NoFrames)?;
        let (w, h) = (first.width(), first.height());
        if frames.iter().any(|f| f.width() != w || f.height() != h) {
            return Err(DarkError::SizeMismatch);
        }
        let mut sum = vec![0u32; w * h];
        for f in frames {
            for (s, &v) in sum.iter_mut().zip(f.data()) {
                *s += u32::from(v);
            }
        }
        let n = frames.len() as u32;
        let data = sum.into_iter().map(|s| (s / n) as u16).collect();
        let mut frame = GuideFrame::new(w, h, data).expect("the size of the frames");
        frame.bits_per_pixel = first.bits_per_pixel;
        Ok(Self::new(frame, exposure_ms, n))
    }

    pub fn frame(&self) -> &GuideFrame {
        &self.frame
    }

    pub fn width(&self) -> usize {
        self.frame.width()
    }

    pub fn height(&self) -> usize {
        self.frame.height()
    }

    /// The median of the whole dark.
    pub fn median(&self) -> u16 {
        self.median
    }
}

/// Where a frame's first pixel sits on the sensor, for a frame that is
/// only part of it; `None` for a full frame.
pub type SensorOrigin = Option<(usize, usize)>;

/// The part of the dark under the frame, or an error if the frame does
/// not fit.
fn frame_on_sensor(
    frame: &GuideFrame,
    sensor: (usize, usize),
    origin: SensorOrigin,
) -> Option<Rect> {
    let (ox, oy) = origin.unwrap_or((0, 0));
    let fits = match origin {
        None => frame.width() == sensor.0 && frame.height() == sensor.1,
        Some(_) => ox + frame.width() <= sensor.0 && oy + frame.height() <= sensor.1,
    };
    fits.then_some(Rect {
        x: ox as i32,
        y: oy as i32,
        width: frame.width() as i32,
        height: frame.height() as i32,
    })
}

/// Subtracts a master dark: PHD2's `Subtract`. Each pixel becomes the
/// light plus the pedestal less the dark, kept within 0 and 65,535. The
/// pedestal is the dark's median under the frame (see the module notes),
/// and becomes the frame's pedestal. Only the subframe changes.
pub fn subtract_dark(
    light: &mut GuideFrame,
    dark: &DarkFrame,
    origin: SensorOrigin,
) -> Result<(), DarkError> {
    let on_sensor = frame_on_sensor(light, (dark.width(), dark.height()), origin)
        .ok_or(DarkError::SizeMismatch)?;
    let light_roi = light.valid_rect();
    let dark_roi = Rect {
        x: light_roi.x + on_sensor.x,
        y: light_roi.y + on_sensor.y,
        ..light_roi
    };
    let median_dark = if light.subframe().is_none() && origin.is_none() {
        dark.median
    } else {
        middle_value(&mut region(dark.frame.data(), dark.width(), dark_roi))
    };
    // the light's median is 0 here in PHD2: see the module notes
    if median_dark > 0 {
        light.pedestal = median_dark;
    }
    let pedestal = i32::from(light.pedestal);
    let lw = light.width();
    let dw = dark.width();
    let dd = dark.frame.data();
    let ld = light.data_mut();
    for r in 0..light_roi.height as usize {
        let lrow = (light_roi.y as usize + r) * lw + light_roi.x as usize;
        let drow = (dark_roi.y as usize + r) * dw + dark_roi.x as usize;
        for c in 0..light_roi.width as usize {
            let v = i32::from(ld[lrow + c]) + pedestal - i32::from(dd[drow + c]);
            ld[lrow + c] = v.clamp(0, 65_535) as u16;
        }
    }
    Ok(())
}

/// Master darks by exposure.
#[derive(Clone, Debug, Default)]
pub struct DarkLibrary {
    darks: BTreeMap<u32, DarkFrame>,
}

impl DarkLibrary {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a dark, replacing one of the same exposure.
    pub fn add(&mut self, dark: DarkFrame) {
        self.darks.insert(dark.exposure_ms, dark);
    }

    pub fn clear(&mut self) {
        self.darks.clear();
    }

    pub fn len(&self) -> usize {
        self.darks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.darks.is_empty()
    }

    /// The shortest and longest exposures in the library.
    pub fn exposure_range(&self) -> Option<(u32, u32)> {
        Some((*self.darks.keys().next()?, *self.darks.keys().next_back()?))
    }

    pub fn darks(&self) -> impl Iterator<Item = &DarkFrame> {
        self.darks.values()
    }

    /// The dark for an exposure: PHD2's `SelectDark`. The shortest dark at
    /// least as long, or failing that the longest.
    pub fn select(&self, exposure_ms: u32) -> Option<&DarkFrame> {
        self.darks
            .range(exposure_ms..)
            .next()
            .or_else(|| self.darks.iter().next_back())
            .map(|(_, d)| d)
    }
}

/// The hot and cold pixels of a sensor, in sensor pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefectMap {
    defects: Vec<(i32, i32)>,
}

impl DefectMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_points(defects: Vec<(i32, i32)>) -> Self {
        Self { defects }
    }

    pub fn points(&self) -> &[(i32, i32)] {
        &self.defects
    }

    pub fn len(&self) -> usize {
        self.defects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.defects.is_empty()
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.defects.contains(&(x, y))
    }

    /// Adds a defect found by hand, unless it is listed. Whether it was
    /// added.
    pub fn add(&mut self, x: i32, y: i32) -> bool {
        if self.contains(x, y) {
            return false;
        }
        self.defects.push((x, y));
        true
    }

    /// The sensor pixel under a star position on a processed frame: the
    /// position rounded, scaled up by the software binning and moved by
    /// the frame's place on the sensor. PHD2 rounds the position and uses
    /// it as it is.
    pub fn sensor_pixel(x: f64, y: f64, software_binning: u8, origin: SensorOrigin) -> (i32, i32) {
        let b = i32::from(software_binning.max(1));
        let (ox, oy) = origin.unwrap_or((0, 0));
        (
            (x + 0.5) as i32 * b + ox as i32,
            (y + 0.5) as i32 * b + oy as i32,
        )
    }

    /// The map in PHD2's file format: a header, the info lines as
    /// comments, the count, then one `x y` line per defect.
    pub fn to_text(&self, info: &[String]) -> String {
        let mut s = String::from("# PHD2 Defect Map v1\n");
        for line in info {
            s.push_str("# ");
            s.push_str(line);
            s.push('\n');
        }
        s.push_str(&format!("# Defect count: {}\n", self.defects.len()));
        for (x, y) in &self.defects {
            s.push_str(&format!("{x} {y}\n"));
        }
        s
    }

    /// Reads PHD2's file format. Comment lines and lines that are not two
    /// numbers are skipped, as PHD2 skips them.
    pub fn parse(text: &str) -> Self {
        let defects = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                let x = it.next()?.parse().ok()?;
                let y = it.next()?.parse().ok()?;
                Some((x, y))
            })
            .collect();
        Self { defects }
    }
}

/// The median of the pixels around one: PHD2's
/// `MedianBorderingPixels`. Eight inside the frame, five on an edge,
/// three in a corner.
fn median_bordering(frame: &GuideFrame, x: usize, y: usize) -> u16 {
    let (w, h) = (frame.width(), frame.height());
    let d = frame.data();
    let mut a = [0u16; 8];
    let mut n = 0;
    for yy in y.saturating_sub(1)..=(y + 1).min(h - 1) {
        for xx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
            if (xx, yy) != (x, y) {
                a[n] = d[yy * w + xx];
                n += 1;
            }
        }
    }
    median_of(&mut a[..n])
}

/// Replaces each defect inside the frame's subframe, or the frame, with
/// the median of its neighbours: PHD2's `RemoveDefects`. Defects are
/// taken in turn, so a neighbour already replaced counts as replaced. The
/// number replaced.
pub fn remove_defects(light: &mut GuideFrame, map: &DefectMap, origin: SensorOrigin) -> usize {
    if light.width() < 2 || light.height() < 2 {
        return 0;
    }
    let (ox, oy) = origin.unwrap_or((0, 0));
    let r = light.valid_rect();
    let w = light.width();
    let mut count = 0;
    for &(sx, sy) in &map.defects {
        let x = sx - ox as i32;
        let y = sy - oy as i32;
        if x < r.left() || x > r.right() || y < r.top() || y > r.bottom() {
            continue;
        }
        let v = median_bordering(light, x as usize, y as usize);
        light.data_mut()[y as usize * w + x as usize] = v;
        count += 1;
    }
    count
}

/// Statistics of a master dark.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DarkStats {
    pub mean: f64,
    /// The population standard deviation.
    pub stdev: f64,
    pub median: u16,
    /// The median absolute deviation from the median.
    pub mad: u16,
}

/// PHD2's `GetImageStats` over a whole frame.
fn dark_stats(frame: &GuideFrame) -> DarkStats {
    let mut a = 0.0;
    let mut q = 0.0;
    let mut k = 1.0;
    let mut km1 = 0.0;
    for &v in frame.data() {
        let x = f64::from(v);
        let a0 = a;
        a += (x - a) / k;
        q += (x - a0) * (x - a);
        km1 = k;
        k += 1.0;
    }
    let mut px = frame.data().to_vec();
    let median = middle_value(&mut px);
    for p in px.iter_mut() {
        *p = (i32::from(*p) - i32::from(median)).unsigned_abs() as u16;
    }
    let mad = middle_value(&mut px);
    DarkStats {
        mean: a,
        stdev: (q / km1).sqrt(),
        median,
        mad,
    }
}

/// A median filter over a square `2 * half_width + 1` wide, cut off at the
/// edges: PHD2's `MedianFilter`, with its running two-level histogram.
fn median_filter(src: &GuideFrame, half_width: usize) -> Vec<u16> {
    let (width, height) = (src.width(), src.height());
    let data = src.data();
    let px = |x: usize, y: usize| data[y * width + x] as usize;
    let mut out = Vec::with_capacity(width * height);
    let mut histo1 = vec![0u32; 256];
    let mut histo2 = vec![0u32; 65_536];
    let median = |histo1: &[u32], histo2: &[u32], n: u32| -> u16 {
        let mut n = n / 2;
        let mut i = 0;
        while i < 256 {
            if histo1[i] > n {
                break;
            }
            n -= histo1[i];
            i += 1;
        }
        i <<= 8;
        while i < 65_536 {
            if histo2[i] > n {
                break;
            }
            n -= histo2[i];
            i += 1;
        }
        i.min(65_535) as u16
    };
    for y in 0..height {
        let top = y.saturating_sub(half_width);
        let bot = (y + half_width).min(height - 1);
        histo1.iter_mut().for_each(|h| *h = 0);
        histo2.iter_mut().for_each(|h| *h = 0);
        let right = half_width.min(width - 1);
        for j in top..=bot {
            for i in 0..=right {
                histo1[px(i, j) >> 8] += 1;
                histo2[px(i, j)] += 1;
            }
        }
        let rows = (bot - top + 1) as u32;
        let mut n = (right + 1) as u32 * rows;
        out.push(median(&histo1, &histo2, n));
        for i in 1..width {
            let left = i.saturating_sub(half_width);
            if left > 0 {
                for j in top..=bot {
                    histo1[px(left - 1, j) >> 8] -= 1;
                    histo2[px(left - 1, j)] -= 1;
                }
                n -= rows;
            }
            if i + half_width < width {
                for j in top..=bot {
                    histo1[px(i + half_width, j) >> 8] += 1;
                    histo2[px(i + half_width, j)] += 1;
                }
                n += rows;
            }
            out.push(median(&histo1, &histo2, n));
        }
    }
    out
}

/// PHD2's default aggressiveness, from its bad-pixel map dialog.
pub const DEFAULT_AGGRESSIVENESS: u8 = 75;

/// The median filter's half width for the defect map builder: a window 31
/// pixels across.
const FILTER_HALF_WIDTH: usize = 15;

/// Aggressiveness 0 to 100 as a multiple of the standard deviation, from
/// 8 down to 0.125.
pub fn aggressiveness_to_sigma(aggressiveness: u8) -> f64 {
    (3.0 - (6.0 / 100.0) * f64::from(aggressiveness)).exp2()
}

/// A pixel that differs from its surroundings, by how much.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Candidate {
    x: i32,
    y: i32,
    v: i32,
}

/// Finds hot and cold pixels in a master dark: PHD2's
/// `DefectMapBuilder`. Each pixel is compared with a 31-pixel median of
/// its surroundings; aggressiveness sets how far off, in standard
/// deviations of the dark, makes it a defect.
#[derive(Clone, Debug)]
pub struct DefectMapBuilder {
    stats: DarkStats,
    exposure_ms: u32,
    stack_count: u32,
    /// In increasing order of distance, and in frame order for ties.
    cold: Vec<Candidate>,
    hot: Vec<Candidate>,
    aggressiveness_cold: u8,
    aggressiveness_hot: u8,
}

impl DefectMapBuilder {
    pub fn new(dark: &DarkFrame) -> Self {
        let frame = dark.frame();
        let stats = dark_stats(frame);
        let filtered = median_filter(frame, FILTER_HALF_WIDTH);
        let thresh = (aggressiveness_to_sigma(100) * stats.stdev) as i32;
        let (mut cold, mut hot) = (Vec::new(), Vec::new());
        let w = frame.width();
        for (i, (&v, &f)) in frame.data().iter().zip(&filtered).enumerate() {
            let d = i32::from(v) - i32::from(f);
            let (x, y) = ((i % w) as i32, (i / w) as i32);
            if d > thresh {
                hot.push(Candidate { x, y, v: d });
            } else if -d > thresh {
                cold.push(Candidate { x, y, v: -d });
            }
        }
        cold.sort_by_key(|c| c.v);
        hot.sort_by_key(|c| c.v);
        Self {
            stats,
            exposure_ms: dark.exposure_ms,
            stack_count: dark.stack_count,
            cold,
            hot,
            aggressiveness_cold: DEFAULT_AGGRESSIVENESS,
            aggressiveness_hot: DEFAULT_AGGRESSIVENESS,
        }
    }

    pub fn stats(&self) -> DarkStats {
        self.stats
    }

    /// Sets the aggressiveness for cold and hot pixels, each 0 to 100.
    pub fn set_aggressiveness(&mut self, cold: u8, hot: u8) {
        self.aggressiveness_cold = cold.min(100);
        self.aggressiveness_hot = hot.min(100);
    }

    pub fn aggressiveness(&self) -> (u8, u8) {
        (self.aggressiveness_cold, self.aggressiveness_hot)
    }

    fn thresholds(&self) -> (i32, i32) {
        (
            (aggressiveness_to_sigma(self.aggressiveness_cold) * self.stats.stdev) as i32,
            (aggressiveness_to_sigma(self.aggressiveness_hot) * self.stats.stdev) as i32,
        )
    }

    fn selected(list: &[Candidate], thresh: i32) -> &[Candidate] {
        &list[list.partition_point(|c| c.v < thresh)..]
    }

    /// How many cold pixels the current aggressiveness picks.
    pub fn cold_count(&self) -> usize {
        Self::selected(&self.cold, self.thresholds().0).len()
    }

    /// How many hot pixels the current aggressiveness picks.
    pub fn hot_count(&self) -> usize {
        Self::selected(&self.hot, self.thresholds().1).len()
    }

    /// The defect map: cold pixels, then hot, each from the least to the
    /// most off.
    pub fn build(&self) -> DefectMap {
        let (tc, th) = self.thresholds();
        let defects = Self::selected(&self.cold, tc)
            .iter()
            .chain(Self::selected(&self.hot, th))
            .map(|c| (c.x, c.y))
            .collect();
        DefectMap { defects }
    }

    /// PHD2's information lines for the map file. `generated` is the local
    /// time as text.
    pub fn map_info(&self, generated: &str, camera: &str) -> Vec<String> {
        let (tc, th) = self.thresholds();
        let s = self.stats;
        vec![
            format!("Generated: {generated}"),
            format!("Camera: {camera}"),
            format!("Dark Exposure Time: {} ms", self.exposure_ms),
            format!("Dark Frame Count: {}", self.stack_count),
            format!("Aggressiveness, cold: {}", self.aggressiveness_cold),
            format!("Aggressiveness, hot: {}", self.aggressiveness_hot),
            format!(
                "Sigma Thresh, cold: {:.2}",
                aggressiveness_to_sigma(self.aggressiveness_cold)
            ),
            format!(
                "Sigma Thresh, hot: {:.2}",
                aggressiveness_to_sigma(self.aggressiveness_hot)
            ),
            format!("Mean: {:.0}", s.mean),
            format!("Stdev: {:.0}", s.stdev),
            format!("Median: {}", s.median),
            format!("MAD: {}", s.mad),
            format!("DeltaCold: {:+}", -tc),
            format!("DeltaHot: {:+}", th),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: usize, h: usize, data: Vec<u16>) -> GuideFrame {
        GuideFrame::new(w, h, data).unwrap()
    }

    #[test]
    fn a_master_dark_is_the_mean_rounded_down() {
        let d = DarkFrame::average(
            &[frame(2, 1, vec![10, 20]), frame(2, 1, vec![11, 25])],
            3000,
        )
        .unwrap();
        assert_eq!(d.frame().data(), &[10, 22]);
        assert_eq!((d.exposure_ms, d.stack_count, d.median()), (3000, 2, 22));
        assert_eq!(
            DarkFrame::average(&[], 1000).err(),
            Some(DarkError::NoFrames)
        );
        assert_eq!(
            DarkFrame::average(&[frame(2, 1, vec![0, 0]), frame(1, 2, vec![0, 0])], 1).err(),
            Some(DarkError::SizeMismatch)
        );
    }

    #[test]
    fn the_library_picks_the_shortest_dark_at_least_as_long() {
        let mut lib = DarkLibrary::new();
        assert!(lib.select(1000).is_none());
        for ms in [1000, 3000, 5000] {
            lib.add(DarkFrame::new(frame(1, 1, vec![0]), ms, 1));
        }
        assert_eq!(lib.select(500).unwrap().exposure_ms, 1000);
        assert_eq!(lib.select(3000).unwrap().exposure_ms, 3000);
        assert_eq!(lib.select(3500).unwrap().exposure_ms, 5000);
        assert_eq!(lib.select(8000).unwrap().exposure_ms, 5000);
        assert_eq!(lib.exposure_range(), Some((1000, 5000)));
    }

    #[test]
    fn subtraction_keeps_the_dark_median_as_a_pedestal() {
        let dark = DarkFrame::new(frame(3, 1, vec![100, 100, 900]), 1000, 1);
        let mut light = frame(3, 1, vec![150, 90, 950]);
        subtract_dark(&mut light, &dark, None).unwrap();
        // the hot pixel goes, the background stays near 100
        assert_eq!(light.data(), &[150, 90, 150]);
        assert_eq!(light.pedestal, 100);
        // clipped at 0 where the dark is brighter than light and pedestal
        let dark = DarkFrame::new(frame(3, 1, vec![0, 0, 5000]), 1000, 1);
        let mut light = frame(3, 1, vec![10, 10, 10]);
        subtract_dark(&mut light, &dark, None).unwrap();
        assert_eq!(light.data(), &[10, 10, 0]);
        assert_eq!(light.pedestal, 0);
        // wrong size
        let mut light = frame(2, 1, vec![0, 0]);
        assert_eq!(
            subtract_dark(&mut light, &dark, None),
            Err(DarkError::SizeMismatch)
        );
    }

    #[test]
    fn subtraction_follows_the_frame_on_the_sensor() {
        // a 4x2 sensor; the frame is its right half, with a subframe of
        // its second column
        let dark = DarkFrame::new(frame(4, 2, vec![1, 2, 3, 40, 5, 6, 7, 80]), 1000, 1);
        let mut light = frame(2, 2, vec![100, 100, 100, 100]);
        light
            .set_subframe(Some(Rect {
                x: 1,
                y: 0,
                width: 1,
                height: 2,
            }))
            .unwrap();
        subtract_dark(&mut light, &dark, Some((2, 0))).unwrap();
        // dark under the subframe is 40 and 80; median of the two is 80
        assert_eq!(light.pedestal, 80);
        assert_eq!(light.data(), &[100, 140, 100, 100]);
        // off the sensor
        let mut light = frame(2, 2, vec![0; 4]);
        assert!(subtract_dark(&mut light, &dark, Some((3, 0))).is_err());
    }

    #[test]
    fn defects_take_their_neighbours_median() {
        let mut data = vec![100u16; 16];
        data[5] = 60_000; // (1, 1)
        data[0] = 0; // corner (0, 0)
        let mut f = frame(4, 4, data);
        let map = DefectMap::from_points(vec![(1, 1), (0, 0), (9, 9)]);
        assert_eq!(remove_defects(&mut f, &map, None), 2);
        assert!(f.data().iter().all(|&v| v == 100), "{:?}", f.data());
        // on the sensor: defect (3, 1) is the frame's (1, 1)
        let mut data = vec![100u16; 9];
        data[4] = 9;
        let mut f = frame(3, 3, data);
        let map = DefectMap::from_points(vec![(3, 1)]);
        assert_eq!(remove_defects(&mut f, &map, Some((2, 0))), 1);
        assert_eq!(f.data()[4], 100);
    }

    #[test]
    fn the_defect_map_text_round_trips() {
        let mut map = DefectMap::from_points(vec![(3, 4), (10, 2)]);
        assert!(map.add(7, 7));
        assert!(!map.add(3, 4));
        let text = map.to_text(&["Camera: Synthetic".into()]);
        assert_eq!(
            text,
            "# PHD2 Defect Map v1\n# Camera: Synthetic\n# Defect count: 3\n3 4\n10 2\n7 7\n"
        );
        let back = DefectMap::parse(&format!("{text}junk\n12\n"));
        assert_eq!(back, map);
        assert_eq!(
            DefectMap::sensor_pixel(10.4, 3.6, 2, Some((100, 50))),
            (120, 58)
        );
    }

    #[test]
    fn aggressiveness_maps_to_sigma() {
        assert_eq!(aggressiveness_to_sigma(0), 8.0);
        assert_eq!(aggressiveness_to_sigma(50), 1.0);
        assert_eq!(aggressiveness_to_sigma(100), 0.125);
    }

    #[test]
    fn the_median_filter_matches_a_direct_median() {
        let data: Vec<u16> = (0..20 * 13).map(|i| ((i * 7919) % 1013) as u16).collect();
        let f = frame(20, 13, data.clone());
        let filt = median_filter(&f, 3);
        for y in 0..13usize {
            for x in 0..20usize {
                let mut win = Vec::new();
                for yy in y.saturating_sub(3)..=(y + 3).min(12) {
                    for xx in x.saturating_sub(3)..=(x + 3).min(19) {
                        win.push(data[yy * 20 + xx]);
                    }
                }
                assert_eq!(filt[y * 20 + x], middle_value(&mut win), "({x}, {y})");
            }
        }
    }

    #[test]
    fn the_builder_finds_hot_and_cold_pixels() {
        // a flat dark with three hot pixels, two of them at the same level,
        // and one cold
        let (w, h) = (64, 48);
        let mut data = vec![500u16; w * h];
        data[10 * w + 10] = 4000;
        data[20 * w + 30] = 4000;
        data[30 * w + 50] = 9000;
        data[40 * w + 5] = 20;
        let dark = DarkFrame::new(frame(w, h, data), 5000, 10);
        let mut b = DefectMapBuilder::new(&dark);
        // the defects make up the whole spread
        assert!((b.stats().stdev - 177.6).abs() < 0.1, "{:?}", b.stats());
        assert_eq!(b.aggressiveness(), (75, 75));
        assert_eq!((b.cold_count(), b.hot_count()), (1, 3));
        // cold, then hot from the least to the most off; both pixels at
        // 4000 are kept, where PHD2 keeps one
        assert_eq!(b.build().points(), &[(5, 40), (10, 10), (30, 20), (50, 30)]);
        // at 0 the threshold is 8 sigma, 1420 ADU: the cold pixel, 480
        // below, is left out
        b.set_aggressiveness(0, 0);
        assert_eq!((b.cold_count(), b.hot_count()), (0, 3));
        b.set_aggressiveness(200, 100);
        assert_eq!(b.aggressiveness(), (100, 100));
        assert_eq!(b.build().len(), 4);
        let info = b.map_info("2026-12-18 22:00:00", "Synthetic");
        assert_eq!(info[0], "Generated: 2026-12-18 22:00:00");
        assert_eq!(info[3], "Dark Frame Count: 10");
        assert_eq!(info[12], "DeltaCold: -22");
        assert_eq!(info[13], "DeltaHot: +22");
    }
}
