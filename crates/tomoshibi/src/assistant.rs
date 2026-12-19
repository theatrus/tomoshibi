// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/guiding_assistant.cpp and src/guiding_assistant.h, with
// GuideAlgorithm::SmartDefaultMinMove from src/guide_algorithm.cpp,
// MyFrame::GetPixelScale from src/myframe.h and the binning choices of
// GuideCamera::GetBinningChoices from src/camera.cpp, at commit 9174a18.
//
// guiding_assistant.cpp:
// Created by Andy Galasso and Bruce Waddington
// Copyright (c) 2015 Andy Galasso and Bruce Waddington
// All rights reserved.
//
// guiding_assistant.h:
// Created by Andy Galasso
// Copyright (c) 2015 Andy Galasso
// All rights reserved.
//
// guide_algorithm.cpp:
// Created by Andy Galasso
// Copyright (c) 2013-2016 Andy Galasso
// All rights reserved.
// Based upon work by Craig Stark and Bret McKee.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
//
// myframe.h:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// Refactored by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// camera.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! PHD2's Guiding Assistant: it measures the mount and the sky with the
//! guide corrections turned off, then recommends settings.
//!
//! While it samples, guide pulses stop and the star wanders as the mount
//! and the air move it. From that the assistant measures:
//!
//! - the high-frequency motion on each axis (high-pass filtered), which
//!   is mostly seeing;
//! - the largest frame-to-frame jumps;
//! - the RA peak to peak and the fastest RA drift (low-pass filtered),
//!   which is mostly periodic error;
//! - the Dec drift, from a line fitted through Dec, and from it the polar
//!   alignment error by Barrett's formula.
//!
//! After at least two minutes it can run PHD2's Dec backlash measurement,
//! then recommends exposure times, min-move for each axis, backlash
//! compensation, binning, and flags poor polar alignment, focus, a faint
//! star or a calibration worth redoing.
//!
//! [`GuidingAssistant::start`] takes over a guiding [`Guider`] and
//! [`GuideMount`] as PHD2's dialog does; [`GuidingAssistant::new`] only
//! measures, for a caller that manages them itself. Feed it every frame
//! with [`GuidingAssistant::observe`], or every step with
//! [`GuidingAssistant::add_sample`].
//!
//! The dialog's display, its saved history of past runs and its
//! review mode are left to the caller. So are the buttons that apply a
//! recommendation, except [`GuidingAssistant::apply_backlash_comp`]: the
//! guide algorithms here have no common way to set min-move.

use crate::Direction;
use crate::backlash::{BacklashComp, BacklashMeasurementResult, MeasurementQuality};
use crate::calibration::{CalibrationDetails, CalibrationIssue, DecGuideMode};
use crate::guider::{FrameReport, Guider, GuiderEvent};
use crate::mount::{GuideMount, MoveKind};
use crate::stats::{AxisStats, DescriptiveStats, HighPassFilter, LowPassFilter};
use crate::transform::Point;

/// The shortest sampling PHD2 makes recommendations from without asking,
/// in seconds.
pub const MIN_SAMPLING_SECS: u64 = 120;

/// The largest Dec backlash compensation PHD2 recommends, in
/// milliseconds. Above it, PHD2 suggests guiding Dec one way.
pub const MAX_BACKLASH_COMP_MS: i32 = 3000;

/// PHD2's most software binning.
const MAX_SOFTWARE_BINNING: u32 = 4;

/// One guide step, as the assistant needs it from PHD2's
/// `GuideStepInfo`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GaSample {
    /// When the step was made, in milliseconds on the caller's clock.
    pub time_ms: u64,
    /// The star less the lock position, in mount coordinates.
    pub mount_offset: Point,
    pub snr: f64,
    pub mass: f64,
}

/// Why the assistant could not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GaError {
    /// The assistant samples while guiding.
    NotGuiding,
}

/// What the assistant measured, in pixels unless named otherwise. Multiply
/// by `pixel_scale` for arc-seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GaMeasurements {
    pub samples: usize,
    /// Whole seconds from the start to the latest sample.
    pub elapsed_s: u64,
    pub exposure_s: f64,
    pub mean_snr: f64,
    pub mean_mass: f64,
    /// Standard deviations of the high-pass filtered offsets.
    pub ra_rms: f64,
    pub dec_rms: f64,
    pub total_rms: f64,
    /// The largest change from one step to the next.
    pub ra_peak: f64,
    pub dec_peak: f64,
    /// Peak to peak of the low-pass filtered RA offset.
    pub ra_peak_to_peak: f64,
    /// RA drift from the first sample to the latest, per minute.
    pub ra_drift_per_min: f64,
    /// The fastest low-pass filtered RA drift between steps, per second.
    pub ra_max_drift_rate: f64,
    /// The exposure over which that drift reaches 1.3 times the RA RMS,
    /// in seconds. PHD2 replaces it with RA min-move over the rate once
    /// it has recommendations.
    pub ra_drift_limiting_exposure: Option<f64>,
    /// Dec drift per minute, from the fitted line.
    pub dec_drift_per_min: f64,
    /// Polar alignment error in arc-minutes, from the Dec drift.
    pub polar_alignment_error: f64,
    /// Whether the declination was known. Without it PHD2 takes the
    /// celestial equator, so the error is a lower bound.
    pub declination_known: bool,
    pub pixel_scale: f64,
}

/// What the recommendations depend on besides the measurements.
#[derive(Clone, Debug, PartialEq)]
pub struct GaSetup {
    /// Arc-seconds per guide camera pixel, at the current binning.
    pub pixel_scale: f64,
    /// For PHD2's fallback min-move, from the image scale at this focal
    /// length, pixel size and binning.
    pub focal_length_mm: f64,
    pub pixel_size_um: f64,
    pub binning: u32,
    /// The camera's most hardware binning.
    pub max_hw_binning: u32,
    /// Whether the mount has high-precision encoders.
    pub has_hp_encoders: bool,
    /// The guide star's HFD at the end of sampling.
    pub star_hfd: f64,
    /// Declination in radians, for the polar alignment error.
    pub declination: Option<f64>,
    /// The last calibration's sanity check, and what it measured.
    pub calibration_issue: CalibrationIssue,
    pub calibration_details: Option<CalibrationDetails>,
    pub dec_guide_mode: DecGuideMode,
    /// The backlash compensation pulse set now, enabled or not.
    pub backlash_comp_pulse_ms: i32,
    /// Each algorithm's min-move, or -1 for one without, as
    /// [`GuideAlgorithm::min_move`](crate::algorithm::GuideAlgorithm::min_move).
    pub ra_min_move: f64,
    pub dec_min_move: f64,
    /// The Dec algorithm's name, as
    /// [`GuideAlgorithm::name`](crate::algorithm::GuideAlgorithm::name).
    pub dec_algorithm: &'static str,
}

impl GaSetup {
    /// A setup with the mount's Dec guide mode, backlash compensation and
    /// algorithms filled in, and the rest from the arguments.
    pub fn from_mount(
        mount: &mut GuideMount,
        pixel_scale: f64,
        declination: Option<f64>,
        star_hfd: f64,
    ) -> Self {
        Self {
            pixel_scale,
            focal_length_mm: 0.0,
            pixel_size_um: 0.0,
            binning: 1,
            max_hw_binning: 1,
            has_hp_encoders: false,
            star_hfd,
            declination,
            calibration_issue: CalibrationIssue::None,
            calibration_details: None,
            dec_guide_mode: mount.settings.dec_guide_mode,
            backlash_comp_pulse_ms: mount.backlash().pulse_width(),
            ra_min_move: mount.x_algorithm().min_move(),
            dec_min_move: mount.y_algorithm().min_move(),
            dec_algorithm: mount.y_algorithm().name(),
        }
    }
}

/// One of PHD2's recommendations. [`text`](Self::text) gives PHD2's
/// wording.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Recommendation {
    Exposure {
        min_s: f64,
        max_s: f64,
    },
    /// For a mount with encoders: an exposure range, with PHD2's variable
    /// delay to set the guide cadence.
    ExposureWithVariableDelay {
        min_s: f64,
        max_s: f64,
    },
    /// The image scale is under 0.5"/px: bin to this.
    Binning(u32),
    /// Redo the calibration: it raised an alert, or the backlash
    /// measurement found North backlash it could not clear normally.
    Recalibrate {
        prior_alert: bool,
    },
    BrighterStar,
    /// Polar alignment error over 5', or over 10' with `drift_align`,
    /// when PHD2 suggests its drift alignment tool.
    PolarAlignment {
        drift_align: bool,
    },
    Focus,
    RaMinMove(f64),
    DecMinMove(f64),
    BacklashEncoders,
    BacklashSmall,
    BacklashComp(i32),
    /// Backlash over the compensation limit: guide Dec only in this
    /// direction, the way it drifts.
    BacklashLarge {
        ms: i32,
        direction: Direction,
    },
    /// Switch Dec from ResistSwitch to Lowpass2. PHD2's button sets
    /// aggressiveness 80 and the recommended Dec min-move.
    DecLowpass2,
}

impl Recommendation {
    /// PHD2's message.
    pub fn text(&self) -> String {
        match *self {
            Self::Exposure { min_s, max_s } => {
                format!("Use exposure times in the range of {min_s:.1}s to {max_s:.1}s")
            }
            Self::ExposureWithVariableDelay { min_s, max_s } => format!(
                "Use exposure times from {min_s:.1}s to {max_s:.1}s and variable delay feature to control guide cadence"
            ),
            Self::Binning(b) => {
                format!("Make a new profile and set binning to {b}. Use software binning if necessary")
            }
            Self::Recalibrate { prior_alert } => format!(
                "Consider re-doing your calibration {}",
                if prior_alert {
                    "(Prior alert)"
                } else {
                    "(Backlash clearing)"
                }
            ),
            Self::BrighterStar => {
                "Consider using a brighter star for the test or increasing the exposure time".into()
            }
            Self::PolarAlignment { drift_align: false } => {
                "Polar alignment error > 5 arc-min; that could probably be improved.".into()
            }
            Self::PolarAlignment { drift_align: true } => {
                "Polar alignment error > 10 arc-min; try using the Drift Align tool to improve alignment.".into()
            }
            Self::Focus => "Consider trying to improve focus on the guide camera".into(),
            Self::RaMinMove(v) => format!("Try setting RA min-move to {v:.2}"),
            Self::DecMinMove(v) => format!("Try setting Dec min-move to {v:.2}"),
            Self::BacklashEncoders => "Mount has absolute encoders, no compensation needed".into(),
            Self::BacklashSmall => "Backlash is small, no compensation needed".into(),
            Self::BacklashComp(ms) => {
                format!("Try starting with a Dec backlash compensation of {ms} ms")
            }
            Self::BacklashLarge { ms, direction } => format!(
                "Backlash is >= {ms} ms; you may need to guide in only one Dec direction (currently {})",
                if direction == Direction::South {
                    "South"
                } else {
                    "North"
                }
            ),
            Self::DecLowpass2 => "Try using Lowpass2 for Dec guiding".into(),
        }
    }
}

/// PHD2's recommendations, in the order it lists them.
#[derive(Clone, Debug, PartialEq)]
pub struct GaRecommendations {
    pub ra_min_move: f64,
    pub dec_min_move: f64,
    pub min_exposure_s: f64,
    pub max_exposure_s: f64,
    /// RA min-move over the fastest RA drift rate, in seconds.
    pub drift_limiting_exposure_s: Option<f64>,
    /// The Dec backlash compensation PHD2's button would set, when it
    /// offers one: measured, under the limit and over 100 ms.
    pub backlash_comp_ms: Option<i32>,
    pub items: Vec<Recommendation>,
}

/// PHD2's Guiding Assistant. See the [module documentation](self).
#[derive(Clone, Debug)]
pub struct GuidingAssistant {
    exposure_s: f64,
    measuring: bool,
    start_ms: u64,
    elapsed_secs: u64,
    hpf_ra_stats: DescriptiveStats,
    lpf_ra_stats: DescriptiveStats,
    hpf_dec_stats: DescriptiveStats,
    dec_axis_stats: AxisStats,
    ra_axis_stats: AxisStats,
    axis_timebase_s: u64,
    ra_hpf: HighPassFilter,
    ra_lpf: LowPassFilter,
    dec_hpf: HighPassFilter,
    sum_snr: f64,
    sum_mass: f64,
    last_time_s: f64,
    max_rate_ra: f64,
    start_pos: Point,
    last_ra: f64,
    orig_multi_star: bool,
    /// What to restore when the assistant took over the guider and mount.
    takeover: Option<bool>,
    measuring_backlash: bool,
    backlash: Option<BacklashMeasurementResult>,
}

impl GuidingAssistant {
    /// An assistant that only measures, as PHD2's `OnStart` without
    /// touching the guider or mount. `multi_star` is whether multi-star
    /// guiding was on before, which lowers the min-move recommendations.
    pub fn new(exposure_ms: u32, multi_star: bool, now_ms: u64) -> Self {
        let exposure = f64::from(exposure_ms) / 1000.0;
        let lp_cutoff = (3.0 * exposure).max(6.0);
        let hp_cutoff = 1.0;
        Self {
            exposure_s: exposure,
            measuring: true,
            start_ms: now_ms,
            elapsed_secs: 0,
            hpf_ra_stats: DescriptiveStats::new(),
            lpf_ra_stats: DescriptiveStats::new(),
            hpf_dec_stats: DescriptiveStats::new(),
            dec_axis_stats: AxisStats::new(),
            ra_axis_stats: AxisStats::new(),
            axis_timebase_s: 0,
            ra_hpf: HighPassFilter::new(hp_cutoff, exposure),
            ra_lpf: LowPassFilter::new(lp_cutoff, exposure),
            dec_hpf: HighPassFilter::new(hp_cutoff, exposure),
            sum_snr: 0.0,
            sum_mass: 0.0,
            last_time_s: 0.0,
            max_rate_ra: 0.0,
            start_pos: Point::new(0.0, 0.0),
            last_ra: 0.0,
            orig_multi_star: multi_star,
            takeover: None,
            measuring_backlash: false,
            backlash: None,
        }
    }

    /// Starts sampling, as PHD2's `OnStart`: turns multi-star guiding and
    /// the mount's guide output off until [`stop`](Self::stop).
    pub fn start(
        guider: &mut Guider,
        mount: &mut GuideMount,
        exposure_ms: u32,
        now_ms: u64,
    ) -> Result<Self, GaError> {
        if !guider.is_guiding() {
            return Err(GaError::NotGuiding);
        }
        let mut ga = Self::new(exposure_ms, guider.settings.multi_star, now_ms);
        guider.settings.multi_star = false;
        ga.takeover = Some(mount.guiding_enabled());
        mount.set_guiding_enabled(false);
        Ok(ga)
    }

    /// Whether the assistant is sampling.
    pub fn is_measuring(&self) -> bool {
        self.measuring
    }

    pub fn is_measuring_backlash(&self) -> bool {
        self.measuring_backlash
    }

    /// Whether sampling has run long enough for PHD2 to recommend without
    /// asking first.
    pub fn long_enough(&self) -> bool {
        self.elapsed_secs >= MIN_SAMPLING_SECS
    }

    pub fn sample_count(&self) -> usize {
        self.lpf_ra_stats.count() as usize
    }

    /// The Dec drift in pixels per minute, from the line fitted so far.
    pub fn dec_drift_per_min(&self) -> f64 {
        60.0 * self.dec_axis_stats.linear_fit_results().slope
    }

    /// The backlash measurement's result, once it has one.
    pub fn backlash_result(&self) -> Option<&BacklashMeasurementResult> {
        self.backlash.as_ref()
    }

    /// Takes in a frame's report: a guide step while sampling, or the end
    /// of the backlash measurement. Returns whether a sample was taken.
    pub fn observe(&mut self, report: &FrameReport, time_ms: u64) -> bool {
        if self.measuring_backlash {
            for e in &report.events {
                if let GuiderEvent::BacklashMeasured(r) = e {
                    self.backlash_measured((**r).clone());
                }
            }
            return false;
        }
        let (Some(step), Some(star)) = (report.step.as_ref(), report.star.as_ref()) else {
            return false;
        };
        if step.kind != MoveKind::GuideStep || !self.measuring {
            return false;
        }
        self.add_sample(&GaSample {
            time_ms,
            mount_offset: step.mount_offset,
            snr: star.snr,
            mass: star.mass,
        });
        true
    }

    /// Adds a guide step, as PHD2's `UpdateInfo`. Ignored when not
    /// sampling.
    ///
    /// PHD2 times the Dec drift fit with the wall clock in whole seconds;
    /// the port uses the caller's clock, also in whole seconds.
    pub fn add_sample(&mut self, s: &GaSample) {
        if !self.measuring {
            return;
        }
        let ra = s.mount_offset.x;
        let dec = s.mount_offset.y;
        let time_s = s.time_ms as f64 / 1000.0;
        self.elapsed_secs = s.time_ms.saturating_sub(self.start_ms) / 1000;

        self.hpf_ra_stats.add(self.ra_hpf.add(ra));
        let mut prev_ra_lpf = self.ra_lpf.current();
        let new_ra_lpf = self.ra_lpf.add(ra);
        if self.lpf_ra_stats.count() == 0 {
            prev_ra_lpf = new_ra_lpf;
        }
        self.lpf_ra_stats.add(new_ra_lpf);
        self.hpf_dec_stats.add(self.dec_hpf.add(dec));
        let now_s = s.time_ms / 1000;
        if self.dec_axis_stats.count() == 0 {
            self.axis_timebase_s = now_s;
        }
        let axis_t = now_s.saturating_sub(self.axis_timebase_s) as f64;
        self.dec_axis_stats.add_guide_info(axis_t, dec, 0.0);
        self.ra_axis_stats.add_guide_info(axis_t, ra, 0.0);

        // the fastest RA drift between steps, from the low-passed offsets
        if self.lpf_ra_stats.count() == 1 {
            self.start_pos = s.mount_offset;
            self.max_rate_ra = 0.0;
        } else {
            let dt = time_s - self.last_time_s;
            if dt > 0.0001 {
                let rate = (new_ra_lpf - prev_ra_lpf).abs() / dt;
                if rate > self.max_rate_ra {
                    self.max_rate_ra = rate;
                }
            }
        }
        self.last_time_s = time_s;
        self.last_ra = ra;
        self.sum_snr += s.snr;
        self.sum_mass += s.mass;
    }

    /// The measurements so far, as PHD2 shows them, once there are two
    /// samples. `declination` in radians.
    pub fn measurements(
        &self,
        pixel_scale: f64,
        declination: Option<f64>,
    ) -> Option<GaMeasurements> {
        let n = self.lpf_ra_stats.count() as usize;
        if n <= 1 {
            return None;
        }
        let nf = n as f64;
        let ra_rms = self.hpf_ra_stats.sigma();
        let dec_rms = self.hpf_dec_stats.sigma();
        let dec_drift_per_min = self.dec_drift_per_min();
        // PHD2 divides by the whole seconds elapsed, which can be zero
        // for sub-second exposures; the port reports no drift then
        let ra_drift_per_min = if self.elapsed_secs > 0 {
            (self.last_ra - self.start_pos.x) / self.elapsed_secs as f64 * 60.0
        } else {
            0.0
        };
        Some(GaMeasurements {
            samples: n,
            elapsed_s: self.elapsed_secs,
            exposure_s: self.exposure_s,
            mean_snr: self.sum_snr / nf,
            mean_mass: self.sum_mass / nf,
            ra_rms,
            dec_rms,
            total_rms: ra_rms.hypot(dec_rms),
            ra_peak: self.ra_axis_stats.max_delta(),
            dec_peak: self.dec_axis_stats.max_delta(),
            ra_peak_to_peak: self.lpf_ra_stats.maximum() - self.lpf_ra_stats.minimum(),
            ra_drift_per_min,
            ra_max_drift_rate: self.max_rate_ra,
            ra_drift_limiting_exposure: (self.max_rate_ra > 0.0)
                .then(|| 1.3 * ra_rms / self.max_rate_ra),
            dec_drift_per_min,
            polar_alignment_error: polar_alignment_error(
                dec_drift_per_min,
                pixel_scale,
                declination,
            ),
            declination_known: declination.is_some(),
            pixel_scale,
        })
    }

    /// Ends sampling and starts PHD2's Dec backlash measurement, as its
    /// Stop button with the backlash box ticked. The guider's
    /// [`GuiderEvent::BacklashMeasured`] ends it; pass the reports to
    /// [`observe`](Self::observe). PHD2 also turns subframes off for it,
    /// so take full frames.
    pub fn start_backlash_measurement(
        &mut self,
        guider: &mut Guider,
        mount: &mut GuideMount,
    ) -> Result<(), BacklashMeasurementResult> {
        self.measuring = false;
        let drift = self.dec_drift_per_min();
        match guider.start_backlash_measurement(drift, mount) {
            Ok(()) => {
                self.measuring_backlash = true;
                Ok(())
            }
            Err(r) => {
                self.backlash = Some(r.clone());
                Err(r)
            }
        }
    }

    /// Records the backlash measurement's result, when the caller handles
    /// the guider's events itself.
    pub fn backlash_measured(&mut self, result: BacklashMeasurementResult) {
        self.backlash = Some(result);
        self.measuring_backlash = false;
    }

    /// Stops sampling, and any backlash measurement, and gives back the
    /// guide output and multi-star setting the assistant took, as PHD2's
    /// `DoStop`.
    pub fn stop(&mut self, guider: &mut Guider, mount: &mut GuideMount) {
        self.measuring = false;
        if self.measuring_backlash {
            if let Some(r) = guider.stop_backlash_measurement(mount) {
                self.backlash = Some(r);
            }
            self.measuring_backlash = false;
        }
        if let Some(enabled) = self.takeover.take() {
            mount.set_guiding_enabled(enabled);
            guider.settings.multi_star = self.orig_multi_star;
        }
    }

    /// Sets the recommended Dec backlash compensation on the mount and
    /// turns it on, as PHD2's button. Returns false when there is none to
    /// set.
    pub fn apply_backlash_comp(&self, recs: &GaRecommendations, mount: &mut GuideMount) -> bool {
        let Some(ms) = recs.backlash_comp_ms else {
            return false;
        };
        let mut comp = BacklashComp::new(ms, 0, 0);
        comp.enable(true);
        mount.set_backlash(comp);
        true
    }

    /// Whether the backlash measurement finished with a result PHD2
    /// reports.
    fn backlash_completed(&self) -> Option<&BacklashMeasurementResult> {
        self.backlash.as_ref().filter(|b| {
            b.failure.is_none()
                && matches!(
                    b.quality,
                    MeasurementQuality::Valid | MeasurementQuality::TooFewNorth
                )
        })
    }

    /// PHD2's `GetMinMoveRecs`: min-move from the best estimate of the
    /// seeing in Dec, as `(ra, dec)`.
    ///
    /// For runs over 2.4 minutes PHD2 looks for the calmest two-minute
    /// window, stepping a minute at a time. If the data has a gap longer
    /// than about half a minute, PHD2's step can land back where the
    /// window began and loop forever; the port then moves on by one entry.
    fn min_move_recs(&self, setup: &GaSetup) -> (f64, f64) {
        const WINDOW: f64 = 120.0;
        const ADJUSTMENT: f64 = WINDOW / 2.0;
        let stats = &self.dec_axis_stats;
        let pxscale = setup.pixel_scale;
        let mut best_estimate = 1000.0_f64;
        let multiplier_dec = if pxscale < 1.5 { 1.28 } else { 1.65 };
        let mut min_move_floor = 0.1_f64;
        let count = stats.count();
        let mut t_start = stats.entry(0).delta_time;

        if stats.last_entry().delta_time - t_start > 1.2 * WINDOW {
            let last_inx = count - 1;
            let mut dec_vals = AxisStats::new();
            let mut inx = 0usize;
            let mut window_start = 0usize;
            loop {
                let val = stats.entry(inx);
                dec_vals.add_guide_info(val.delta_time, val.star_pos, 0.0);
                if val.delta_time - t_start >= WINDOW
                    || (inx == last_inx && val.delta_time - t_start >= 0.8 * WINDOW)
                {
                    if dec_vals.count() > 1 {
                        let simple_sigma = dec_vals.sigma();
                        let fit = dec_vals.linear_fit_results();
                        // drift correction only helps when there is drift
                        if fit.sigma < simple_sigma {
                            best_estimate = best_estimate.min(fit.sigma);
                        } else {
                            best_estimate = best_estimate.min(simple_sigma);
                        }
                    }
                    // the next window starts a minute before this one ended
                    let target = val.delta_time - ADJUSTMENT;
                    while inx > 0 && stats.entry(inx).delta_time > target {
                        inx -= 1;
                    }
                    if inx <= window_start {
                        inx = window_start + 1;
                    }
                    window_start = inx;
                    t_start = stats.entry(inx).delta_time;
                    dec_vals.clear_all();
                } else {
                    inx += 1;
                }
                if inx > last_inx {
                    break;
                }
            }
        } else if count > 1 {
            let simple_sigma = stats.sigma();
            let fit = stats.linear_fit_results();
            best_estimate = if fit.sigma < simple_sigma {
                fit.sigma
            } else {
                simple_sigma
            };
        }

        if self.orig_multi_star {
            best_estimate *= 0.9;
            min_move_floor = 0.05;
        }
        let multiplier_ra = if setup.has_hp_encoders { 1.0 } else { 0.65 };
        // up to the next 0.05, and no less than 0.05
        let unit = 0.05;
        let round_up_est = ((best_estimate * multiplier_dec / unit + 0.5).round() * unit).max(0.05);
        // a min-move over 1.25" means something went wrong in the run
        let dec = if pxscale * round_up_est <= 1.25 {
            round_up_est
        } else {
            smart_default_min_move(setup.focal_length_mm, setup.pixel_size_um, setup.binning)
        };
        let ra = min_move_floor.max(dec * multiplier_ra);
        (ra, dec)
    }

    /// PHD2's `LikelyBacklash`: whether the mount probably has large Dec
    /// backlash, so poor polar alignment, which keeps Dec moving one way,
    /// may be helping.
    fn likely_backlash(&self, setup: &GaSetup) -> bool {
        if self
            .backlash_completed()
            .is_some_and(|b| b.backlash_ms > MAX_BACKLASH_COMP_MS)
        {
            return true;
        }
        // compensation may have been tried with too large a pulse
        if setup.backlash_comp_pulse_ms > MAX_BACKLASH_COMP_MS {
            return true;
        }
        // guiding Dec one way already
        if !matches!(
            setup.dec_guide_mode,
            DecGuideMode::Auto | DecGuideMode::None
        ) {
            return true;
        }
        // the last calibration barely moved South
        if let Some(cal) = &setup.calibration_details
            && cal.dec_step_count > 0
            && let (Some(north_start), Some(north_end), Some(south_end)) = (
                cal.dec_steps.first(),
                cal.dec_steps.get(cal.dec_step_count - 1),
                cal.dec_steps.last(),
            )
        {
            let north = (north_start.0 - north_end.0).hypot(north_start.1 - north_end.1);
            let south = (north_end.0 - south_end.0).hypot(north_end.1 - south_end.1);
            return south <= 0.1 * north;
        }
        false
    }

    /// PHD2's recommendations, as its `MakeRecommendations`.
    pub fn recommend(&self, setup: &GaSetup) -> GaRecommendations {
        let suspect_calibration = setup.calibration_issue != CalibrationIssue::None
            || self.backlash.as_ref().is_some_and(|b| b.exempted);
        let (ra_min_move, dec_min_move) = self.min_move_recs(setup);
        let drift_limiting_exposure_s =
            (self.max_rate_ra > 0.0).then(|| ra_min_move / self.max_rate_ra);

        // exposure: no longer than RA takes to drift its RMS
        let rarms = self.hpf_ra_stats.sigma();
        let has_encoders = setup.has_hp_encoders;
        let ideal_min_exposure = if has_encoders { 4.0 } else { 2.0 };
        let ideal_max_exposure = if has_encoders { 8.0 } else { 4.0 };
        let drift_exp = if self.max_rate_ra > 0.0 {
            (rarms / self.max_rate_ra / 0.5).ceil() * 0.5
        } else {
            ideal_min_exposure
        };
        let min_rec_range = 2.0;
        let min_exp = drift_exp.min(ideal_min_exposure).max(1.0);
        let max_exp = if drift_exp > min_exp {
            if drift_exp < ideal_max_exposure {
                drift_exp.max(min_exp + min_rec_range)
            } else {
                ideal_max_exposure
            }
        } else {
            min_exp + min_rec_range
        };

        let mut items = Vec::new();
        items.push(if has_encoders {
            Recommendation::ExposureWithVariableDelay {
                min_s: ideal_min_exposure,
                max_s: ideal_max_exposure,
            }
        } else {
            Recommendation::Exposure {
                min_s: min_exp,
                max_s: max_exp,
            }
        });

        let max_binning = setup.max_hw_binning.max(MAX_SOFTWARE_BINNING);
        if setup.pixel_scale < 0.5 && setup.binning < max_binning {
            items.push(Recommendation::Binning(recommended_binning(
                setup.pixel_scale,
                setup.binning,
                max_binning,
                0.5,
            )));
        }

        if suspect_calibration {
            items.push(Recommendation::Recalibrate {
                prior_alert: setup.calibration_issue != CalibrationIssue::None,
            });
        }

        let n = self.lpf_ra_stats.count();
        if n > 0 && self.sum_snr / f64::from(n) < 10.0 {
            items.push(Recommendation::BrighterStar);
        }

        let pae = polar_alignment_error(
            self.dec_drift_per_min(),
            setup.pixel_scale,
            setup.declination,
        );
        if pae > 5.0 {
            if self.likely_backlash(setup) {
                // with large backlash, PHD2 lets up to 10' go
                if pae > 10.0 {
                    items.push(Recommendation::PolarAlignment { drift_align: true });
                }
            } else {
                items.push(Recommendation::PolarAlignment {
                    drift_align: pae >= 10.0,
                });
            }
        }

        if setup.pixel_scale > 1.0 && setup.star_hfd > 4.5 {
            items.push(Recommendation::Focus);
        }

        if setup.ra_min_move >= 0.0 {
            items.push(Recommendation::RaMinMove(ra_min_move));
        }
        if setup.dec_min_move >= 0.0 {
            items.push(Recommendation::DecMinMove(dec_min_move));
        }

        let mut small_backlash = false;
        let mut backlash_comp_ms = None;
        if let Some(b) = self.backlash_completed() {
            let ms = b.backlash_ms;
            let recommended = if ms > 0 { (ms / 10 * 10).max(10) } else { 0 };
            let large = ms > MAX_BACKLASH_COMP_MS;
            if ms < 100 || has_encoders {
                items.push(if has_encoders {
                    Recommendation::BacklashEncoders
                } else {
                    Recommendation::BacklashSmall
                });
                small_backlash = true;
            } else if !large {
                items.push(Recommendation::BacklashComp(recommended));
            } else {
                items.push(Recommendation::BacklashLarge {
                    ms,
                    direction: if self.dec_drift_per_min() >= 0.0 {
                        Direction::South
                    } else {
                        Direction::North
                    },
                });
            }
            if !large && recommended > 100 {
                backlash_comp_ms = Some(recommended);
            }
        }

        if (has_encoders || small_backlash) && setup.dec_algorithm == "ResistSwitch" {
            items.push(Recommendation::DecLowpass2);
        }

        GaRecommendations {
            ra_min_move,
            dec_min_move,
            min_exposure_s: min_exp,
            max_exposure_s: max_exp,
            drift_limiting_exposure_s,
            backlash_comp_ms,
            items,
        }
    }
}

/// Polar alignment error in arc-minutes from the Dec drift in pixels per
/// minute, by Barrett's formula, as PHD2. An unknown declination is taken
/// as the equator.
pub fn polar_alignment_error(
    dec_drift_per_min: f64,
    pixel_scale: f64,
    declination: Option<f64>,
) -> f64 {
    let cosdec = declination.map_or(1.0, f64::cos);
    3.8197 * dec_drift_per_min.abs() * pixel_scale / cosdec
}

/// Image scale in arc-seconds per pixel, as PHD2's
/// `MyFrame::GetPixelScale`.
pub fn pixel_scale(pixel_size_um: f64, focal_length_mm: f64, binning: u32) -> f64 {
    206.265 * pixel_size_um * f64::from(binning) / focal_length_mm
}

/// PHD2's starting min-move for an image scale, as
/// `GuideAlgorithm::SmartDefaultMinMove`. A zero focal length gives
/// 0.1515, as in PHD2.
pub fn smart_default_min_move(focal_length_mm: f64, pixel_size_um: f64, binning: u32) -> f64 {
    let image_scale = pixel_scale(pixel_size_um, focal_length_mm, binning);
    (0.1515 + 0.1548 / image_scale).max(0.15)
}

/// PHD2's `RecommendedBinning`: the least binning that reaches
/// `target_scale`. PHD2's choices, hardware and software binning
/// combined, are every level from 1 to the most.
fn recommended_binning(
    curr_scale: f64,
    curr_binning: u32,
    max_binning: u32,
    target_scale: f64,
) -> u32 {
    let bin1_scale = curr_scale / f64::from(curr_binning);
    (1..=max_binning)
        .find(|&b| bin1_scale * f64::from(b) >= target_scale)
        .unwrap_or(max_binning)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds samples every `step_ms` from `f(t_seconds) -> (ra, dec)`.
    fn feed(
        ga: &mut GuidingAssistant,
        from_ms: u64,
        n: usize,
        step_ms: u64,
        f: impl Fn(f64) -> (f64, f64),
    ) {
        for i in 0..n {
            let t = from_ms + step_ms * i as u64;
            let (ra, dec) = f(t as f64 / 1000.0);
            ga.add_sample(&GaSample {
                time_ms: t,
                mount_offset: Point::new(ra, dec),
                snr: 40.0,
                mass: 5000.0,
            });
        }
    }

    fn setup(pixel_scale: f64) -> GaSetup {
        GaSetup {
            pixel_scale,
            focal_length_mm: 400.0,
            pixel_size_um: 3.75,
            binning: 1,
            max_hw_binning: 2,
            has_hp_encoders: false,
            star_hfd: 2.5,
            declination: Some(0.0),
            calibration_issue: CalibrationIssue::None,
            calibration_details: None,
            dec_guide_mode: DecGuideMode::Auto,
            backlash_comp_pulse_ms: 0,
            ra_min_move: 0.2,
            dec_min_move: 0.2,
            dec_algorithm: "ResistSwitch",
        }
    }

    /// A deterministic wobble of about `amp` standard deviation.
    fn wobble(t: f64, amp: f64) -> f64 {
        amp * std::f64::consts::SQRT_2 * ((t * 2.3).sin() * 0.6 + (t * 5.7 + 1.0).sin() * 0.8)
    }

    #[test]
    fn dec_drift_gives_the_polar_alignment_error() {
        let mut ga = GuidingAssistant::new(2000, false, 0);
        // 0.5 px a minute in Dec
        feed(&mut ga, 0, 80, 2000, |t| (0.0, 0.5 * t / 60.0));
        let m = ga.measurements(1.5, Some(60f64.to_radians())).unwrap();
        assert!((m.dec_drift_per_min - 0.5).abs() < 0.02, "{m:?}");
        let expected = 3.8197 * 0.5 * 1.5 / 0.5;
        assert!((m.polar_alignment_error - expected).abs() < 0.1, "{m:?}");
        assert!(m.declination_known);
        let unknown = ga.measurements(1.5, None).unwrap();
        assert!((unknown.polar_alignment_error - expected / 2.0).abs() < 0.05);
        assert_eq!(m.elapsed_s, 158);
        assert_eq!(m.samples, 80);
        assert!(ga.long_enough());
    }

    #[test]
    fn ra_drift_and_peaks_are_measured() {
        let mut ga = GuidingAssistant::new(2000, false, 0);
        // RA drifts 1.2 px a minute with a single 3 px jump
        feed(&mut ga, 0, 40, 2000, |t| {
            (
                0.02 * t + if (40.0..42.0).contains(&t) { 3.0 } else { 0.0 },
                0.0,
            )
        });
        let m = ga.measurements(1.0, None).unwrap();
        assert!((m.ra_drift_per_min - 1.2).abs() < 1e-9, "{m:?}");
        assert!((m.ra_peak - 3.04).abs() < 1e-9, "{m:?}");
        assert!(m.ra_max_drift_rate > 0.02);
        assert!(m.ra_peak_to_peak > 1.0);
        assert!(m.ra_drift_limiting_exposure.is_some());
    }

    #[test]
    fn no_measurements_before_two_samples() {
        let mut ga = GuidingAssistant::new(2000, false, 0);
        assert!(ga.measurements(1.0, None).is_none());
        feed(&mut ga, 0, 1, 2000, |_| (1.0, 1.0));
        assert!(ga.measurements(1.0, None).is_none());
    }

    #[test]
    fn min_move_follows_the_dec_seeing() {
        let mut ga = GuidingAssistant::new(2000, false, 0);
        feed(&mut ga, 0, 60, 2000, |t| {
            (wobble(t, 0.3), wobble(t + 7.0, 0.3))
        });
        let recs = ga.recommend(&setup(1.0));
        let sigma = ga
            .dec_axis_stats
            .sigma()
            .min(ga.dec_axis_stats.linear_fit_results().sigma);
        let expected = ((sigma * 1.28 / 0.05 + 0.5).round() * 0.05).max(0.05);
        assert!((recs.dec_min_move - expected).abs() < 1e-12, "{recs:?}");
        assert!((recs.ra_min_move - (expected * 0.65).max(0.1)).abs() < 1e-12);
        assert!(recs.items.contains(&Recommendation::DecMinMove(expected)));

        // multi-star lowers it by a tenth
        let mut ms = GuidingAssistant::new(2000, true, 0);
        feed(&mut ms, 0, 60, 2000, |t| {
            (wobble(t, 0.3), wobble(t + 7.0, 0.3))
        });
        let r = ms.recommend(&setup(1.0));
        assert!(r.dec_min_move <= recs.dec_min_move);

        // at coarse scales the activity target changes
        let coarse = ga.recommend(&setup(2.0));
        let expected = ((sigma * 1.65 / 0.05 + 0.5).round() * 0.05).max(0.05);
        assert!((coarse.dec_min_move - expected).abs() < 1e-12);
    }

    #[test]
    fn an_implausible_min_move_falls_back_to_the_smart_default() {
        let mut ga = GuidingAssistant::new(2000, false, 0);
        feed(&mut ga, 0, 60, 2000, |t| (0.0, wobble(t, 3.0)));
        let s = setup(1.0);
        let recs = ga.recommend(&s);
        let smart = smart_default_min_move(400.0, 3.75, 1);
        assert!((recs.dec_min_move - smart).abs() < 1e-12, "{recs:?}");
        assert!((smart - (0.1515 + 0.1548 / pixel_scale(3.75, 400.0, 1))).abs() < 1e-12);
        assert!((smart_default_min_move(0.0, 3.75, 1) - 0.1515).abs() < 1e-12);
    }

    #[test]
    fn a_long_run_picks_the_calmest_window() {
        let mut ga = GuidingAssistant::new(2000, false, 0);
        // calm for four minutes, then rough
        feed(&mut ga, 0, 240, 2000, |t| {
            let amp = if t < 240.0 { 0.2 } else { 1.0 };
            (0.0, wobble(t, amp))
        });
        let recs = ga.recommend(&setup(1.0));
        let whole = ga.dec_axis_stats.sigma();
        // the whole run's spread would give far more
        assert!(recs.dec_min_move < whole * 1.28, "{recs:?} vs {whole}");
        assert!(recs.dec_min_move <= 0.45, "{recs:?}");
    }

    #[test]
    fn a_gap_in_a_long_run_does_not_hang() {
        let mut ga = GuidingAssistant::new(2000, false, 0);
        feed(&mut ga, 0, 30, 2000, |t| (0.0, wobble(t, 0.2)));
        // the star was lost for 90 s
        feed(&mut ga, 150_000, 60, 2000, |t| (0.0, wobble(t, 0.2)));
        let recs = ga.recommend(&setup(1.0));
        assert!(recs.dec_min_move > 0.0);
    }

    #[test]
    fn exposure_range_follows_the_ra_drift() {
        let mut ga = GuidingAssistant::new(2000, false, 0);
        feed(&mut ga, 0, 60, 2000, |t| (wobble(t, 0.3) + 0.02 * t, 0.0));
        let recs = ga.recommend(&setup(1.0));
        let rarms = ga.hpf_ra_stats.sigma();
        let drift = (rarms / ga.max_rate_ra / 0.5).ceil() * 0.5;
        let min = drift.clamp(1.0, 2.0);
        assert_eq!(recs.min_exposure_s, min);
        assert!(recs.max_exposure_s >= min + 2.0 || recs.max_exposure_s == 4.0);
        assert!(matches!(recs.items[0], Recommendation::Exposure { .. }));

        let mut enc = setup(1.0);
        enc.has_hp_encoders = true;
        let r = ga.recommend(&enc);
        assert_eq!(
            r.items[0],
            Recommendation::ExposureWithVariableDelay {
                min_s: 4.0,
                max_s: 8.0
            }
        );
        // with encoders RA min-move matches Dec
        assert_eq!(r.ra_min_move, r.dec_min_move.max(0.1));
    }

    #[test]
    fn flags_binning_focus_a_faint_star_and_calibration() {
        let mut ga = GuidingAssistant::new(2000, false, 0);
        for i in 0..60u64 {
            ga.add_sample(&GaSample {
                time_ms: i * 2000,
                mount_offset: Point::new(0.0, 0.0),
                snr: 6.0,
                mass: 100.0,
            });
        }
        let mut s = setup(0.3);
        s.calibration_issue = CalibrationIssue::Orthogonality;
        let recs = ga.recommend(&s);
        assert!(recs.items.contains(&Recommendation::Binning(2)));
        assert!(recs.items.contains(&Recommendation::BrighterStar));
        assert!(
            recs.items
                .contains(&Recommendation::Recalibrate { prior_alert: true })
        );

        let mut s = setup(1.5);
        s.star_hfd = 5.0;
        s.ra_min_move = -1.0;
        let recs = ga.recommend(&s);
        assert!(recs.items.contains(&Recommendation::Focus));
        assert!(
            !recs
                .items
                .iter()
                .any(|r| matches!(r, Recommendation::RaMinMove(_)))
        );
        assert_eq!(recommended_binning(0.2, 1, 4, 0.5), 3);
        assert_eq!(recommended_binning(0.05, 1, 4, 0.5), 4);
        assert_eq!(recommended_binning(0.2, 2, 8, 0.5), 5);
    }

    fn blt(ms: i32) -> BacklashMeasurementResult {
        BacklashMeasurementResult {
            failure: None,
            quality: MeasurementQuality::Valid,
            backlash_px: f64::from(ms) / 100.0,
            backlash_ms: ms,
            north_rate: 0.01,
            sigma_px: 0.1,
            sigma_ms: 10.0,
            exempted: false,
            north_steps: Vec::new(),
            south_steps: Vec::new(),
            pulse_ms: 500,
        }
    }

    #[test]
    fn backlash_recommendations() {
        let mut ga = GuidingAssistant::new(2000, false, 0);
        feed(&mut ga, 0, 60, 2000, |t| (0.0, wobble(t, 0.2) - 0.01 * t));
        let s = setup(1.0);

        ga.backlash_measured(blt(1234));
        let r = ga.recommend(&s);
        assert!(r.items.contains(&Recommendation::BacklashComp(1230)));
        assert_eq!(r.backlash_comp_ms, Some(1230));
        assert!(!r.items.contains(&Recommendation::DecLowpass2));

        ga.backlash_measured(blt(60));
        let r = ga.recommend(&s);
        assert!(r.items.contains(&Recommendation::BacklashSmall));
        assert_eq!(r.backlash_comp_ms, None);
        // small backlash with ResistSwitch on Dec: try Lowpass2
        assert!(r.items.contains(&Recommendation::DecLowpass2));

        ga.backlash_measured(blt(4000));
        let r = ga.recommend(&s);
        assert!(r.items.contains(&Recommendation::BacklashLarge {
            ms: 4000,
            direction: Direction::North
        }));
        assert_eq!(r.backlash_comp_ms, None);

        // a measurement that failed gives none
        let mut failed = blt(1000);
        failed.quality = MeasurementQuality::Sanity;
        ga.backlash_measured(failed);
        let r = ga.recommend(&s);
        assert!(!r.items.iter().any(|i| matches!(
            i,
            Recommendation::BacklashComp(_)
                | Recommendation::BacklashSmall
                | Recommendation::BacklashLarge { .. }
        )));

        // an exempted clearing calls the calibration into question
        let mut ex = blt(500);
        ex.exempted = true;
        ga.backlash_measured(ex);
        let r = ga.recommend(&s);
        assert!(
            r.items
                .contains(&Recommendation::Recalibrate { prior_alert: false })
        );

        let mut mount = GuideMount::new(Default::default());
        ga.backlash_measured(blt(800));
        let r = ga.recommend(&s);
        assert!(ga.apply_backlash_comp(&r, &mut mount));
        assert!(mount.backlash().is_enabled());
        assert_eq!(mount.backlash().pulse_width(), 800);
    }

    #[test]
    fn polar_alignment_is_relaxed_for_a_mount_with_backlash() {
        let mut ga = GuidingAssistant::new(2000, false, 0);
        // 1.5 px/min at 1"/px on the equator: 5.7'
        feed(&mut ga, 0, 60, 2000, |t| (0.0, 1.5 * t / 60.0));
        let s = setup(1.0);
        let r = ga.recommend(&s);
        assert!(
            r.items
                .contains(&Recommendation::PolarAlignment { drift_align: false })
        );

        let mut one_way = setup(1.0);
        one_way.dec_guide_mode = DecGuideMode::NorthOnly;
        let r = ga.recommend(&one_way);
        assert!(
            !r.items
                .iter()
                .any(|i| matches!(i, Recommendation::PolarAlignment { .. }))
        );

        // the calibration barely moved South
        let mut cal = setup(1.0);
        cal.calibration_details = Some(CalibrationDetails {
            dec_steps: vec![(0.0, 0.0), (0.0, 10.0), (0.0, 20.0), (0.0, 19.5)],
            dec_step_count: 3,
            ..CalibrationDetails::default()
        });
        let r = ga.recommend(&cal);
        assert!(
            !r.items
                .iter()
                .any(|i| matches!(i, Recommendation::PolarAlignment { .. }))
        );

        // past 10' PHD2 says so either way
        let mut ga = GuidingAssistant::new(2000, false, 0);
        feed(&mut ga, 0, 60, 2000, |t| (0.0, 3.0 * t / 60.0));
        let r = ga.recommend(&one_way);
        assert!(
            r.items
                .contains(&Recommendation::PolarAlignment { drift_align: true })
        );
    }

    #[test]
    fn texts_match_phd2() {
        assert_eq!(
            Recommendation::Exposure {
                min_s: 1.0,
                max_s: 3.5
            }
            .text(),
            "Use exposure times in the range of 1.0s to 3.5s"
        );
        assert_eq!(
            Recommendation::DecMinMove(0.25).text(),
            "Try setting Dec min-move to 0.25"
        );
        assert_eq!(
            Recommendation::BacklashLarge {
                ms: 3200,
                direction: Direction::South
            }
            .text(),
            "Backlash is >= 3200 ms; you may need to guide in only one Dec direction (currently South)"
        );
    }
}
