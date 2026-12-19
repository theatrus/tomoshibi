// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/guider.cpp (Guider::UpdateGuideState, SetState, SetLockPosition,
// MoveLockPosition, ShiftLockPosition, UpdateLockPosShiftCameraCoords,
// UpdateCurrentDistance and CurrentError), src/point.h (ShiftPoint) and
// src/guider_multistar.cpp (GuiderMultiStar: MassChecker,
// DistanceChecker, AutoSelect, UpdateCurrentPosition and RefineOffset), at
// commit 9174a18.
//
// guider.cpp:
// Created by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// point.h:
// Created by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// guider_multistar.cpp:
// Original guider_onestar Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
// guider_onestar completely refactored by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
// guider_multistar extensions created by Bruce Waddington
// Copyright (c) 2020 Bruce Waddington
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! The guide loop.
//!
//! A [`Guider`] is given each guide frame and answers with what to do:
//! which pulses to send and what happened. It finds the guide star,
//! measures its offset from the lock position, refines that offset with
//! secondary stars, runs calibration when the mount needs it, and passes
//! guide steps to a [`GuideMount`].
//!
//! It follows PHD2's guider states: looking for a star, a star selected,
//! calibrating, calibrated, guiding. Time comes from the caller with each
//! frame, where PHD2 reads the clock.
//!
//! [`Guider::move_lock_position`] moves the lock position for a dither, and
//! the following frames recenter quickly, as PHD2's fast recentering does.
//! Settling is in the [`control`](crate::control) module.
//!
//! [`Guider::set_lock_shift`] moves the lock position at a steady rate, to
//! follow a comet or asteroid, and [`Guider::start_backlash_measurement`]
//! runs PHD2's Dec backlash measurement in place of guide steps.

use crate::autofind::{self, AutoFindError, AutoFindParams, Downsample, FoundStar, Saturation};
use crate::backlash::{BacklashMeasurement, BacklashMeasurementResult, MeasurementFrame};
use crate::calibration::{
    Action, CalibrationFailure, CalibrationResult, CalibrationSettings, Calibrator, Coordinates,
    DecGuideMode,
};
use crate::frame::{GuideFrame, Rect};
use crate::mount::{GuideMount, GuideStep, MoveKind};
use crate::star::{self, DEFAULT_MAX_HFD, DEFAULT_MIN_HFD, DEFAULT_SEARCH_REGION, FindMode};
use crate::star::{FindResult, Star};
use crate::stats::DescriptiveStats;
use crate::transform::{GuideParity, GuidePulse, Point, Pointing, PointingAdvisory};

const MIN_SEARCH_REGION: i32 = 7;
const MAX_SEARCH_REGION: i32 = 50;
const DEFAULT_MAX_STAR_COUNT: usize = 9;
const DEFAULT_STABILITY_SIGMA_X: f64 = 5.0;
const MAX_LIST_SIZE: usize = 12;
const DEFAULT_MASS_CHANGE_THRESHOLD: f64 = 0.5;
/// PHD2's mass checker looks back over twice its 22.5 s window.
const MASS_TIME_WINDOW_MS: u64 = 22_500 * 2;
const DISTANCE_WAIT_INTERVAL_MS: u64 = 5000;
const MIN_FRAMES_FOR_STATS: u32 = 10;
/// With no star for this long, PHD2 reports a large guide error.
const STAR_FOUND_THRESHOLD_S: u64 = 20;
const LARGE_DISTANCE: f64 = 100.0;

/// Guider settings. `Default` gives PHD2's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuiderSettings {
    /// Half the width of the box searched for the star, in pixels. Also
    /// the most a guide step may move it. Kept within 7 to 50.
    pub search_region: i32,
    pub find_mode: FindMode,
    pub min_hfd: f64,
    pub max_hfd: f64,
    /// The camera's saturation level in ADU, or 0 if unknown.
    pub saturation_adu: u16,
    /// Reject a frame whose star mass jumps by more than this fraction
    /// from recent frames, as when another star drifts in. `None` turns
    /// the check off.
    pub mass_change_threshold: Option<f64>,
    /// Reject a frame whose offset is more than this many times the recent
    /// average, as from a bump or wind. `None` keeps PHD2's default, which
    /// rejects only during the 5 s after a lost star.
    pub tolerate_jumps: Option<f64>,
    /// Use secondary stars to refine the offset.
    pub multi_star: bool,
    /// The most stars used, the primary included.
    pub max_stars: usize,
    /// A primary star offset over this many standard deviations makes the
    /// multi-star guider stop using secondary stars until it settles.
    pub stability_sigma_x: f64,
    /// While a star selected before guiding is lost, keep the lock position
    /// rather than starting over.
    pub ignore_lost_star_looping: bool,
    /// Image scale in arc-seconds per pixel, for automatic star choice.
    pub pixel_scale: f64,
    /// Whether the camera reads subframes. PHD2 then chooses one star.
    pub use_subframes: bool,
    /// After a dither, move the mount straight to the new lock position in
    /// large steps, around the guide algorithms.
    pub fast_recenter: bool,
}

impl Default for GuiderSettings {
    fn default() -> Self {
        Self {
            search_region: DEFAULT_SEARCH_REGION,
            find_mode: FindMode::Centroid,
            min_hfd: DEFAULT_MIN_HFD,
            max_hfd: DEFAULT_MAX_HFD,
            saturation_adu: 0,
            mass_change_threshold: Some(DEFAULT_MASS_CHANGE_THRESHOLD),
            tolerate_jumps: None,
            multi_star: false,
            max_stars: DEFAULT_MAX_STAR_COUNT,
            stability_sigma_x: DEFAULT_STABILITY_SIGMA_X,
            ignore_lost_star_looping: false,
            pixel_scale: 1.0,
            use_subframes: false,
            fast_recenter: true,
        }
    }
}

/// PHD2's guider states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuiderState {
    /// Looping exposures, looking for a star. With a position hint, the
    /// star is looked for there, and selected when found.
    Selecting,
    /// A star is selected and its position is the lock position.
    Selected,
    Calibrating,
    /// Calibrated; guiding starts on the next frame.
    Calibrated,
    Guiding,
}

/// How the guider is paused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pause {
    None,
    /// Frames are measured but no guide steps are made. Dead-reckoning
    /// moves continue.
    Looping,
    /// No frames are taken. The caller stops calling
    /// [`Guider::update`].
    Full,
}

/// What a frame needs besides its pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameContext {
    /// When the frame was taken, in milliseconds on any steady clock.
    pub time_ms: u64,
    /// The exposure length; a change restarts the mass check unless the
    /// exposure is automatic.
    pub exposure_ms: u32,
    /// Whether the exposure is chosen automatically, in which case the
    /// mass check compares mass per unit of exposure.
    pub auto_exposure: bool,
    /// The mount's coordinates, if it reports them, for calibration.
    pub coordinates: Option<Coordinates>,
    /// Where the scope points, for calibration and the start of guiding.
    pub pointing: Pointing,
}

/// Something that happened on a frame.
#[derive(Clone, Debug, PartialEq)]
pub enum GuiderEvent {
    /// A star was found where one was looked for, and its position became
    /// the lock position.
    StarSelected(Point),
    /// The frame was dropped. While guiding, a deduced move may follow.
    StarLost(FindResult),
    CalibrationComplete(Box<CalibrationResult>),
    CalibrationFailed(CalibrationFailure),
    /// Guiding started, with any advisories from adjusting the
    /// calibration for where the scope points.
    GuidingStarted(Vec<PointingAdvisory>),
    /// The pointing adjustment found the image scale changed, so the
    /// calibration was dropped, and guiding cannot start. Recalibrate.
    CalibrationInvalid,
    /// The shifting lock position left the frame, so lock shift was
    /// turned off.
    LockShiftLimitReached,
    /// The backlash measurement ended, completed or not.
    BacklashMeasured(Box<BacklashMeasurementResult>),
}

/// The units of a lock shift rate, as PHD2's graph units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShiftUnits {
    /// Arc-seconds per hour. In mount coordinates these are taken for
    /// ephemeris rates in RA and Dec.
    Arcsec,
    /// Pixels per hour.
    Pixels,
}

/// A lock position shift, as PHD2's `LockPosShiftParams`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LockShift {
    /// The rate per hour, on each axis.
    pub rate: Point,
    pub units: ShiftUnits,
    /// Whether the rate is in RA and Dec rather than camera x and y.
    pub mount_coords: bool,
}

/// What the guider made of a frame.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameReport {
    /// The guider state after the frame.
    pub state: GuiderState,
    /// The primary star as measured on this frame, if it was.
    pub star: Option<Star>,
    /// Stars used for the offset: 1, or more with multi-star guiding.
    pub stars_used: usize,
    /// The star less the lock position, after any multi-star refinement.
    pub camera_offset: Option<Point>,
    /// The same in mount coordinates, when calibrated.
    pub mount_offset: Option<Point>,
    /// The guide step or deduced move made, if any.
    pub step: Option<GuideStep>,
    /// Pulses to send, in order: a calibration pulse, or a guide step's.
    pub pulses: Vec<GuidePulse>,
    pub events: Vec<GuiderEvent>,
}

/// PHD2's check on star mass, against the median of recent frames.
#[derive(Clone, Debug, Default)]
struct MassChecker {
    data: std::collections::VecDeque<(u64, f64)>,
    high_mass: f64,
    low_mass: f64,
    exposure_ms: u32,
    auto_exposure: bool,
}

impl MassChecker {
    fn new() -> Self {
        let mut m = Self::default();
        m.reset();
        m
    }

    fn reset(&mut self) {
        self.data.clear();
        self.high_mass = 0.0;
        self.low_mass = 9e99;
    }

    /// PHD2 restarts the check when a fixed exposure changes, or when
    /// automatic exposure is turned on or off. With automatic exposure it
    /// compares mass per millisecond of exposure instead.
    fn set_exposure(&mut self, exposure_ms: u32, auto_exposure: bool) {
        if auto_exposure != self.auto_exposure {
            self.auto_exposure = auto_exposure;
            self.exposure_ms = exposure_ms;
            self.reset();
        } else if exposure_ms != self.exposure_ms {
            self.exposure_ms = exposure_ms;
            if !auto_exposure {
                self.reset();
            }
        }
    }

    fn adjusted(&self, mass: f64) -> f64 {
        if self.auto_exposure {
            mass / f64::from(self.exposure_ms)
        } else {
            mass
        }
    }

    fn append(&mut self, now_ms: u64, mass: f64) {
        let oldest = now_ms.saturating_sub(MASS_TIME_WINDOW_MS);
        while self.data.front().is_some_and(|e| e.0 < oldest) {
            self.data.pop_front();
        }
        let mass = self.adjusted(mass);
        self.data.push_back((now_ms, mass));
    }

    /// Whether to reject `mass`.
    fn check(&mut self, mass: f64, threshold: f64) -> bool {
        if self.data.len() < 5 {
            return false;
        }
        let mut tmp: Vec<f64> = self.data.iter().map(|e| e.1).collect();
        let mid = tmp.len() / 2;
        tmp.select_nth_unstable_by(mid, f64::total_cmp);
        let med = tmp[mid];
        if med > self.high_mass {
            self.high_mass = med;
        }
        if med < self.low_mass {
            self.low_mass = med;
        }
        // the low-water mark follows the median back up after clouds
        self.low_mass += 0.05 * (med - self.low_mass);
        let low = self.low_mass * (1.0 - threshold);
        let high = self.high_mass * (1.0 + threshold);
        // a large spike is rejected even when the sky has dimmed the median
        let spike = med * (1.0 + 2.0 * threshold);
        let mass = self.adjusted(mass);
        mass < low || mass > high || mass > spike
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DistanceState {
    Guiding,
    Waiting,
    Recovering,
}

/// PHD2's check for a star that jumped: after a lost frame, or with
/// "tolerate jumps" set, a large offset is rejected for up to 5 s.
#[derive(Clone, Copy, Debug)]
struct DistanceChecker {
    state: DistanceState,
    expires_ms: u64,
    force_tolerance: f64,
}

impl DistanceChecker {
    fn new() -> Self {
        Self {
            state: DistanceState::Guiding,
            expires_ms: 0,
            force_tolerance: 0.0,
        }
    }

    fn activate(&mut self, now_ms: u64) {
        if self.state == DistanceState::Guiding {
            self.state = DistanceState::Waiting;
            self.expires_ms = now_ms + DISTANCE_WAIT_INTERVAL_MS;
            self.force_tolerance = 2.0;
        }
    }

    /// `small` is whether the offset is within tolerance, or the check does
    /// not apply.
    fn check(&mut self, small: bool, now_ms: u64) -> bool {
        match self.state {
            DistanceState::Guiding => {
                if small {
                    return true;
                }
                self.state = DistanceState::Waiting;
                self.expires_ms = now_ms + DISTANCE_WAIT_INTERVAL_MS;
                false
            }
            DistanceState::Waiting => {
                if small {
                    self.state = DistanceState::Guiding;
                    self.force_tolerance = 0.0;
                    return true;
                }
                if now_ms < self.expires_ms {
                    return false;
                }
                // timed out: accept frames until the offset is small again
                self.state = DistanceState::Recovering;
                true
            }
            DistanceState::Recovering => {
                if small {
                    self.state = DistanceState::Guiding;
                }
                true
            }
        }
    }
}

/// A secondary guide star, as PHD2's `GuideStar`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Secondary {
    star: Star,
    reference: Point,
    offset_from_primary: Point,
    was_lost: bool,
    zero_count: u32,
    miss_count: u32,
}

/// The guide loop. See the [module documentation](self).
#[derive(Clone, Debug)]
pub struct Guider {
    pub settings: GuiderSettings,
    state: GuiderState,
    pause: Pause,
    /// The primary star. Invalid but kept as a hint after it is lost.
    primary: Option<Star>,
    primary_valid: bool,
    lock: Option<Point>,
    secondaries: Vec<Secondary>,
    calibrator: Option<Calibrator>,
    /// The calibrator that ran last, kept for its log.
    last_calibrator: Option<Calibrator>,
    calibration_settings: CalibrationSettings,
    mass_checker: MassChecker,
    distance_checker: DistanceChecker,
    // distance averages, as PHD2's Guider
    avg_distance: f64,
    avg_distance_ra: f64,
    avg_distance_long: f64,
    avg_distance_long_ra: f64,
    avg_distance_count: u32,
    avg_distance_need_reset: bool,
    star_found_s: Option<u64>,
    // multi-star
    primary_dist_stats: DescriptiveStats,
    stabilizing: bool,
    lock_position_moved: bool,
    stars_used: usize,
    /// The size of the last frame, for lock position checks.
    frame_size: Option<(usize, usize)>,
    recenter: Option<Recenter>,
    settling: bool,
    // lock position shift, as PHD2's LockPosShiftParams and ShiftPoint
    lock_shift: Option<LockShift>,
    shift_enabled: bool,
    /// The shift rate on the camera, pixels per second.
    shift_rate: Option<Point>,
    /// Where the shift began, and when.
    shift_origin: Option<(Point, u64)>,
    /// The multi-star setting to restore when lock shift ends.
    user_multi_star: bool,
    /// The latest frame time and pointing, which PHD2 reads from the clock
    /// and the mount when it needs them.
    last_time_ms: u64,
    last_pointing: Pointing,
    measurement: Option<BacklashMeasurement>,
}

/// PHD2's fast recentering after a dither, in mount coordinates.
#[derive(Clone, Copy, Debug)]
struct Recenter {
    remaining: Point,
    dir: (f64, f64),
    step: Point,
}

/// Why the lock position could not be moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockMoveError {
    /// Moving the lock position for a dither needs a calibration.
    NotCalibrated,
    /// There is no lock position yet, or no frame to check it against.
    NoLockPosition,
    /// Every reflection of the move leaves the frame.
    OutsideFrame,
}

impl Guider {
    pub fn new(settings: GuiderSettings) -> Self {
        let mut settings = settings;
        settings.search_region = settings
            .search_region
            .clamp(MIN_SEARCH_REGION, MAX_SEARCH_REGION);
        Self {
            settings,
            state: GuiderState::Selecting,
            pause: Pause::None,
            primary: None,
            primary_valid: false,
            lock: None,
            secondaries: Vec::new(),
            calibrator: None,
            last_calibrator: None,
            calibration_settings: CalibrationSettings::default(),
            mass_checker: MassChecker::new(),
            distance_checker: DistanceChecker::new(),
            avg_distance: 0.0,
            avg_distance_ra: 0.0,
            avg_distance_long: 0.0,
            avg_distance_long_ra: 0.0,
            avg_distance_count: 0,
            avg_distance_need_reset: false,
            star_found_s: None,
            primary_dist_stats: DescriptiveStats::new(),
            stabilizing: false,
            lock_position_moved: false,
            stars_used: 1,
            frame_size: None,
            recenter: None,
            settling: false,
            lock_shift: None,
            shift_enabled: false,
            shift_rate: None,
            shift_origin: None,
            user_multi_star: false,
            last_time_ms: 0,
            last_pointing: Pointing::default(),
            measurement: None,
        }
    }

    /// Sets the lock shift rate, as PHD2's `SetLockPosShiftRate`. `None`
    /// clears it. Takes effect at once when calibrated or guiding.
    pub fn set_lock_shift(&mut self, shift: Option<LockShift>, mount: &GuideMount) {
        self.lock_shift = shift;
        if matches!(self.state, GuiderState::Calibrated | GuiderState::Guiding) {
            self.update_shift_camera_rate(mount);
        }
    }

    pub fn lock_shift(&self) -> Option<LockShift> {
        self.lock_shift
    }

    /// Turns lock shift on or off, as PHD2's `EnableLockPosShift`. Turning
    /// it on turns multi-star guiding off until it is turned off again.
    pub fn enable_lock_shift(&mut self, enable: bool) {
        if enable != self.shift_enabled {
            self.shift_enabled = enable;
            if enable {
                self.user_multi_star = self.settings.multi_star;
                self.settings.multi_star = false;
                self.begin_shift();
            } else {
                self.settings.multi_star = self.user_multi_star;
            }
        }
    }

    pub fn lock_shift_enabled(&self) -> bool {
        self.shift_enabled
    }

    /// The lock shift rate on the camera, in pixels per second, once
    /// guiding has worked it out.
    pub fn lock_shift_camera_rate(&self) -> Option<Point> {
        self.shift_rate
    }

    /// PHD2's `ShiftPoint::BeginShift`: the shift runs from the current
    /// lock position. PHD2 reads the clock; the port takes the latest frame
    /// time.
    fn begin_shift(&mut self) {
        self.shift_origin = self.lock.map(|l| (l, self.last_time_ms));
    }

    /// PHD2's `UpdateLockPosShiftCameraCoords`.
    fn update_shift_camera_rate(&mut self, mount: &GuideMount) {
        let Some(shift) = self.lock_shift else {
            self.shift_rate = None;
            return;
        };
        let mut rate = Point::new(0.0, 0.0);
        if shift.mount_coords {
            let mut radec = shift.rate;
            if let Some(t) = mount.transform() {
                if shift.units == ShiftUnits::Arcsec {
                    // ephemeris rates: allow for the guide parity, if known
                    let cal = t.calibration();
                    if cal.ra_parity != GuideParity::Unknown
                        || cal.dec_parity != GuideParity::Unknown
                    {
                        if cal.ra_parity == GuideParity::Odd {
                            radec.x = -radec.x;
                        }
                        if cal.dec_parity == GuideParity::Odd {
                            radec.y = -radec.y;
                        }
                    }
                    // and for declination
                    if let Some(dec) = self.last_pointing.declination {
                        radec.x *= dec.cos();
                    }
                }
                rate = t.mount_to_camera(radec);
            }
        } else {
            rate = shift.rate;
        }
        if shift.units == ShiftUnits::Arcsec {
            rate = Point::new(
                rate.x / self.settings.pixel_scale,
                rate.y / self.settings.pixel_scale,
            );
        }
        // per hour to per second
        self.shift_rate = Some(Point::new(rate.x / 3600.0, rate.y / 3600.0));
        self.begin_shift();
    }

    /// PHD2's `ShiftLockPosition`: moves the lock position along the
    /// shift. Returns false if it left the valid area.
    fn shift_lock_position(&mut self) -> bool {
        if let (Some(rate), Some((origin, t0)), Some(_)) =
            (self.shift_rate, self.shift_origin, self.lock)
        {
            let dt = self.last_time_ms.saturating_sub(t0) as f64 / 1000.0;
            // PHD2 moves the point itself, so this is no dither
            self.lock = Some(Point::new(origin.x + rate.x * dt, origin.y + rate.y * dt));
        }
        self.lock.is_some_and(|p| self.is_valid_lock_position(p))
    }

    /// PHD2's `GuiderMultiStar::IsValidLockPosition`.
    fn is_valid_lock_position(&self, p: Point) -> bool {
        let Some((w, h)) = self.frame_size else {
            return false;
        };
        let sr = f64::from(self.settings.search_region);
        p.x >= 1.0 + sr && p.x + 1.0 + sr < w as f64 && p.y >= 1.0 + sr && p.y + 1.0 + sr < h as f64
    }

    /// Starts PHD2's Dec backlash measurement, as the Guiding Assistant
    /// does: while it runs, guide steps give way to its pulses, and a
    /// [`GuiderEvent::BacklashMeasured`] reports the end. Needs guiding
    /// and a Dec calibration. `drift_per_min` is the Dec drift measured
    /// beforehand, in pixels per minute.
    pub fn start_backlash_measurement(
        &mut self,
        drift_per_min: f64,
        mount: &mut GuideMount,
    ) -> Result<(), BacklashMeasurementResult> {
        let dec_rate = mount.transform().map(|t| t.y_rate());
        let mut m = BacklashMeasurement::new(dec_rate, drift_per_min);
        let position = self.current_position();
        if !self.is_guiding() || m.is_done() || position.is_none() {
            m.stop();
            return Err(m.result());
        }
        // PHD2 turns guiding on, since the pulses must go out
        mount.set_guiding_enabled(true);
        let frame = self.measurement_frame(position.expect("checked"));
        let transform = mount.transform().expect("calibrated").clone();
        m.step(&frame, |p| transform.camera_to_mount(p));
        self.measurement = Some(m);
        Ok(())
    }

    /// Stops a backlash measurement, as PHD2's `StopMeasurement`.
    pub fn stop_backlash_measurement(
        &mut self,
        mount: &mut GuideMount,
    ) -> Option<BacklashMeasurementResult> {
        let mut m = self.measurement.take()?;
        m.stop();
        mount.reset_backlash_state();
        Some(m.result())
    }

    /// The calibrator running now, or else the one that ran last, for its
    /// step log.
    pub fn calibrator(&self) -> Option<&Calibrator> {
        self.calibrator.as_ref().or(self.last_calibrator.as_ref())
    }

    /// The calibration settings of the last calibration started.
    pub fn calibration_settings(&self) -> &CalibrationSettings {
        &self.calibration_settings
    }

    pub fn is_measuring_backlash(&self) -> bool {
        self.measurement.is_some()
    }

    fn measurement_frame(&self, position: Point) -> MeasurementFrame {
        MeasurementFrame {
            position,
            frame_size: self.frame_size.unwrap_or((0, 0)),
            max_move_px: self.settings.search_region,
            calibration_step_ms: self.calibration_settings.step_ms,
            time_ms: self.last_time_ms,
        }
    }

    /// Whether the primary star was found on the last frame, as PHD2's
    /// `IsLocked`.
    pub fn is_locked(&self) -> bool {
        self.primary.is_some_and(|s| s.was_found())
    }

    /// Whether fast recentering after a dither is under way.
    pub fn is_recentering(&self) -> bool {
        self.recenter.is_some()
    }

    /// Whether a settle is under way. While it is, the jump check and
    /// multi-star refinement stand aside, as in PHD2. The
    /// [`control`](crate::control) module sets this.
    pub fn is_settling(&self) -> bool {
        self.settling
    }

    pub fn set_settling(&mut self, settling: bool) {
        self.settling = settling;
    }

    /// Whether guiding is RA only, as PHD2's `GuidingRAOnly`: the Dec guide
    /// mode is off.
    pub fn guiding_ra_only(&self, mount: &GuideMount) -> bool {
        self.ra_only(mount)
    }

    pub fn state(&self) -> GuiderState {
        self.state
    }

    pub fn is_guiding(&self) -> bool {
        self.state == GuiderState::Guiding
    }

    /// The primary star: its last good position, with the result of the
    /// latest search, as PHD2 keeps it.
    pub fn primary_star(&self) -> Option<&Star> {
        self.primary.as_ref().filter(|_| self.primary_valid)
    }

    /// The primary star's position, if it is valid.
    pub fn current_position(&self) -> Option<Point> {
        self.primary_star().map(|s| Point::new(s.x, s.y))
    }

    pub fn lock_position(&self) -> Option<Point> {
        self.lock
    }

    /// The number of secondary stars held for multi-star guiding.
    pub fn secondary_count(&self) -> usize {
        self.secondaries.len()
    }

    pub fn pause(&self) -> Pause {
        self.pause
    }

    /// Pauses or resumes, as PHD2's `MyFrame::SetPaused`. Resuming clears
    /// the guide algorithms' history.
    pub fn set_paused(&mut self, pause: Pause, mount: &mut GuideMount) {
        let was = self.pause;
        if pause == was {
            return;
        }
        if was == Pause::Full {
            self.avg_distance_need_reset = true;
        }
        self.pause = pause;
        if pause == Pause::None {
            mount.notify_guiding_resumed();
        }
    }

    /// The recent guide error in pixels, a moving average with a short
    /// memory. Over all axes, or RA alone.
    pub fn current_error(&self, now_ms: u64, ra_only: bool) -> f64 {
        let avg = if ra_only {
            self.avg_distance_ra
        } else {
            self.avg_distance
        };
        self.error_or_large(now_ms, avg)
    }

    /// The same with a long memory, about a 15-frame half-life.
    pub fn current_error_smoothed(&self, now_ms: u64, ra_only: bool) -> f64 {
        let avg = if ra_only {
            self.avg_distance_long_ra
        } else {
            self.avg_distance_long
        };
        self.error_or_large(now_ms, avg)
    }

    fn error_or_large(&self, now_ms: u64, avg: f64) -> f64 {
        match self.star_found_s {
            None => LARGE_DISTANCE,
            Some(t) if now_ms / 1000 - t > STAR_FOUND_THRESHOLD_S => LARGE_DISTANCE,
            Some(_) => avg,
        }
    }

    fn find_at(&self, frame: &GuideFrame, x: f64, y: f64, mode: FindMode) -> Star {
        star::find_near(
            frame,
            self.settings.search_region,
            x,
            y,
            mode,
            self.settings.min_hfd,
            self.settings.max_hfd,
            self.settings.saturation_adu,
        )
    }

    fn ra_only(&self, mount: &GuideMount) -> bool {
        mount.settings.dec_guide_mode == DecGuideMode::None
    }

    /// Chooses a guide star, and secondary stars for multi-star guiding,
    /// and locks on the primary, as PHD2's `GuiderMultiStar::AutoSelect`.
    /// `roi` limits the search. An uncalibrated mount needs room for
    /// calibration, so stars near the edge are passed over.
    pub fn auto_select(
        &mut self,
        frame: &GuideFrame,
        roi: Option<Rect>,
        mount: &GuideMount,
    ) -> Result<Point, AutoFindError> {
        let edge_allowance = if mount.is_calibrated() {
            0
        } else {
            self.calibration_settings.distance.round() as i32
        };
        let max_stars = if self.settings.use_subframes || !self.settings.multi_star {
            1
        } else {
            MAX_LIST_SIZE
        };
        let params = AutoFindParams {
            search_region: self.settings.search_region,
            extra_edge_allowance: edge_allowance,
            roi,
            max_stars,
            min_hfd: self.settings.min_hfd,
            max_hfd: self.settings.max_hfd,
            saturation: if self.settings.saturation_adu > 0 {
                Saturation::ByAdu(self.settings.saturation_adu)
            } else {
                Saturation::Detect
            },
            downsample: Downsample::Auto {
                pixel_scale: self.settings.pixel_scale,
            },
            ..AutoFindParams::default()
        };
        let found = autofind::auto_find(frame, &params)?;
        self.mass_checker.reset();
        let (px, py) = found.primary;
        let star = self.find_at(frame, f64::from(px), f64::from(py), FindMode::Centroid);
        if !star.was_found() {
            return Err(AutoFindError::NoStar);
        }
        self.secondaries = found.stars.iter().skip(1).map(secondary_from).collect();
        self.primary_dist_stats.clear();
        self.primary = Some(star);
        self.primary_valid = true;
        let p = Point::new(star.x, star.y);
        self.frame_size = Some((frame.width(), frame.height()));
        self.set_lock_position(p, None);
        if self.state == GuiderState::Selecting {
            self.state = GuiderState::Selected;
        }
        Ok(p)
    }

    /// Selects the star near `(x, y)` and locks on it, as PHD2's
    /// `SetLockPosToStarAtPosition`. Secondary stars are dropped.
    pub fn select_star(&mut self, frame: &GuideFrame, x: f64, y: f64) -> Result<Point, FindResult> {
        if x <= 0.0 || x >= frame.width() as f64 || y <= 0.0 || y >= frame.height() as f64 {
            return Err(FindResult::Error);
        }
        self.mass_checker.reset();
        let star = self.find_at(frame, x, y, self.settings.find_mode);
        if !star.was_found() {
            return Err(star.result);
        }
        self.secondaries.clear();
        self.primary = Some(star);
        self.primary_valid = true;
        let p = Point::new(star.x, star.y);
        self.frame_size = Some((frame.width(), frame.height()));
        self.set_lock_position(p, None);
        if self.state == GuiderState::Selecting {
            self.state = GuiderState::Selected;
        }
        Ok(p)
    }

    /// Sets the lock position, as PHD2's `GuiderMultiStar::SetLockPosition`.
    /// While guiding, the algorithms treat a move as a dither. Returns
    /// false for a position outside the frame.
    pub fn move_lock_to(&mut self, p: Point, frame: &GuideFrame, mount: &mut GuideMount) -> bool {
        self.frame_size = Some((frame.width(), frame.height()));
        self.set_lock_position(p, Some(mount))
    }

    fn set_lock_position(&mut self, p: Point, mount: Option<&mut GuideMount>) -> bool {
        let Some((w, h)) = self.frame_size else {
            return false;
        };
        if p.x < 0.0 || p.x >= w as f64 || p.y < 0.0 || p.y >= h as f64 {
            return false;
        }
        if self.lock != Some(p)
            && self.state == GuiderState::Guiding
            && let (Some(old), Some(mount)) = (self.lock, mount)
        {
            mount.notify_guiding_dithered(p - old);
        }
        self.lock = Some(p);
        // PHD2's ShiftPoint starts its shift over whenever it is set
        self.begin_shift();
        if self.settings.multi_star {
            self.lock_position_moved = true;
            self.stabilizing = true;
        }
        true
    }

    /// Moves the lock position by `mount_delta`, in mount pixels, for a
    /// dither, as PHD2's `MoveLockPosition`. Returns the new lock position.
    ///
    /// If the move would put the lock position too near the edge of the
    /// frame, its reflections along the RA and Dec axes are tried; if none
    /// fits, the one farthest from the edge is used. The distance averages
    /// grow by the move at once, so a settle sees it, and with fast
    /// recentering on, the next frames move the mount straight there.
    pub fn move_lock_position(
        &mut self,
        mount_delta: Point,
        mount: &mut GuideMount,
    ) -> Result<Point, LockMoveError> {
        if !mount.is_calibrated() {
            return Err(LockMoveError::NotCalibrated);
        }
        let (Some(lock), Some((w, h))) = (self.lock, self.frame_size) else {
            return Err(LockMoveError::NoLockPosition);
        };
        let sr = f64::from(self.settings.search_region);
        let valid = |p: Point| {
            // PHD2's GuiderMultiStar::IsValidLockPosition
            p.x >= 1.0 + sr
                && p.x + 1.0 + sr < w as f64
                && p.y >= 1.0 + sr
                && p.y + 1.0 + sr < h as f64
        };
        let edge = |p: Point| p.x.min(w as f64 - p.x).min(p.y).min(h as f64 - p.y);

        let mut chosen = None;
        let mut best = 0.0;
        for q in 0..4 {
            let sx = if q & 1 == 0 { 1.0 } else { -1.0 };
            let sy = if q & 2 == 0 { 1.0 } else { -1.0 };
            let m = Point::new(mount_delta.x * sx, mount_delta.y * sy);
            let c = mount.mount_to_camera(m).expect("calibrated");
            let candidate = lock + c;
            if valid(candidate) {
                chosen = Some((c, m));
                break;
            }
            let d = edge(candidate);
            if q == 0 || d > best {
                chosen = Some((c, m));
                best = d;
            }
        }
        let (camera_delta, mount_delta) = chosen.expect("four tries");
        let new_lock = lock + camera_delta;
        if !self.set_lock_position(new_lock, Some(mount)) {
            return Err(LockMoveError::OutsideFrame);
        }

        let dist = camera_delta.length();
        let dist_ra = mount_delta.x.abs();
        self.avg_distance += dist;
        self.avg_distance_long += dist;
        self.avg_distance_ra += dist_ra;
        self.avg_distance_long_ra += dist_ra;

        // a zero dither only starts a settle
        if self.settings.fast_recenter && dist != 0.0 {
            let remaining = Point::new(mount_delta.x.abs(), mount_delta.y.abs());
            let dir = (
                if mount_delta.x < 0.0 { 1.0 } else { -1.0 },
                if mount_delta.y < 0.0 { 1.0 } else { -1.0 },
            );
            // each step a little short of the search region, so the star
            // stays in the box
            let f = f64::from(self.settings.search_region) * 0.7 / remaining.length();
            self.recenter = Some(Recenter {
                remaining,
                dir,
                step: Point::new(f * remaining.x, f * remaining.y),
            });
        }
        Ok(new_lock)
    }

    /// Starts guiding, calibrating first if the mount needs it, as PHD2's
    /// `StartGuiding`. A star must be selected.
    pub fn start_guiding(
        &mut self,
        calibration: CalibrationSettings,
        mount: &GuideMount,
    ) -> Result<(), StartError> {
        if self.state != GuiderState::Selected {
            return Err(StartError::NoStarSelected);
        }
        let position = self.current_position().ok_or(StartError::NoStarSelected)?;
        self.calibration_settings = calibration;
        if mount.is_calibrated() {
            self.state = GuiderState::Calibrated;
        } else {
            self.calibrator = Some(Calibrator::new(calibration, position));
            self.state = GuiderState::Calibrating;
        }
        Ok(())
    }

    /// Stops calibrating or guiding, as PHD2's `StopGuiding`. A stopped
    /// calibration starts over from looking for a star; stopped guiding
    /// keeps the star selected.
    pub fn stop_guiding(&mut self, mount: &mut GuideMount) {
        match self.state {
            GuiderState::Selecting | GuiderState::Selected => {}
            GuiderState::Calibrating => {
                self.calibrator = None;
                self.uninitialize();
            }
            GuiderState::Calibrated | GuiderState::Guiding => {
                mount.notify_guiding_stopped();
                self.state = GuiderState::Selected;
            }
        }
    }

    /// PHD2's move to `STATE_UNINITIALIZED`, which becomes selecting: the
    /// lock position is dropped and the star is looked for where it was.
    fn uninitialize(&mut self) {
        self.lock = None;
        self.primary_valid = false;
        self.state = GuiderState::Selecting;
    }

    /// Forgets the star altogether, as PHD2's full reset.
    pub fn reset(&mut self, mount: &mut GuideMount) {
        self.stop_guiding(mount);
        self.uninitialize();
        self.primary = None;
        self.secondaries.clear();
    }

    /// Handles a frame, as PHD2's `Guider::UpdateGuideState`.
    pub fn update(
        &mut self,
        frame: &GuideFrame,
        ctx: &FrameContext,
        mount: &mut GuideMount,
    ) -> FrameReport {
        let mut report = FrameReport {
            state: self.state,
            star: None,
            stars_used: 0,
            camera_offset: None,
            mount_offset: None,
            step: None,
            pulses: Vec::new(),
            events: Vec::new(),
        };

        self.frame_size = Some((frame.width(), frame.height()));
        self.last_time_ms = ctx.time_ms;
        self.last_pointing = ctx.pointing;
        if self.primary.is_none() {
            // no star selected; PHD2 just keeps looping
            return report;
        }

        if self.shift_enabled && self.is_guiding() && !self.shift_lock_position() {
            report.events.push(GuiderEvent::LockShiftLimitReached);
            self.enable_lock_shift(false);
        }

        let position = self.update_current_position(frame, ctx, mount, &mut report);
        let snr = match (&position, self.primary) {
            (Ok(()), Some(star)) => star.snr,
            _ => 0.0,
        };
        mount.set_algorithm_context(ctx.time_ms, ctx.exposure_ms, snr, &ctx.pointing);
        if let Err(result) = position {
            report.events.push(GuiderEvent::StarLost(result));
            match self.state {
                GuiderState::Selecting => {}
                GuiderState::Selected => {
                    if !self.settings.ignore_lost_star_looping {
                        self.uninitialize();
                    }
                }
                // PHD2 blunders on through calibration
                GuiderState::Calibrating | GuiderState::Calibrated => {}
                GuiderState::Guiding => {
                    // the algorithms may make a dead-reckoning move
                    self.deduced_move(mount, &mut report);
                }
            }
            report.state = self.state;
            return report;
        }

        if self.pause != Pause::None {
            if self.state == GuiderState::Guiding {
                self.deduced_move(mount, &mut report);
            }
            report.state = self.state;
            return report;
        }

        let current = self.current_position().expect("found above");
        match self.state {
            GuiderState::Selecting => {
                self.set_lock_position(current, Some(mount));
                report.events.push(GuiderEvent::StarSelected(current));
                self.state = GuiderState::Selected;
            }
            GuiderState::Selected => {}
            GuiderState::Calibrating => {
                let calibrator = self.calibrator.as_mut().expect("calibrating");
                match calibrator.update(current, ctx.coordinates, &ctx.pointing) {
                    Action::Pulse {
                        direction,
                        duration_ms,
                    } => report.pulses.push(GuidePulse {
                        direction,
                        duration_ms,
                    }),
                    Action::Failed(why) => {
                        self.last_calibrator = self.calibrator.take();
                        report.events.push(GuiderEvent::CalibrationFailed(why));
                        self.uninitialize();
                    }
                    Action::Complete(result) => {
                        self.last_calibrator = self.calibrator.take();
                        mount.set_calibration(result.calibration);
                        report.events.push(GuiderEvent::CalibrationComplete(result));
                        // PHD2 falls through to start guiding on this frame
                        self.begin_guiding(current, ctx, mount, &mut report);
                    }
                }
            }
            GuiderState::Calibrated => {
                self.begin_guiding(current, ctx, mount, &mut report);
            }
            GuiderState::Guiding => {
                if let Some(r) = self.recenter.as_mut() {
                    // fast recentering after a dither: large steps around
                    // the guide algorithms
                    let step = Point::new(r.remaining.x.min(r.step.x), r.remaining.y.min(r.step.y));
                    r.remaining = r.remaining - step;
                    let dir = r.dir;
                    if r.remaining.x < 0.5 && r.remaining.y < 0.5 {
                        self.recenter = None;
                        self.avg_distance_need_reset = true;
                    }
                    let mount_ofs = Point::new(step.x * dir.0, step.y * dir.1);
                    let camera = mount.mount_to_camera(mount_ofs).unwrap_or(mount_ofs);
                    if let Ok(Some(step)) =
                        mount.move_offset(camera, Some(mount_ofs), MoveKind::Recovery)
                    {
                        report.pulses = step.pulses();
                        report.step = Some(step);
                    }
                    // the algorithms hear of the direct move
                    mount.notify_direct_move(mount_ofs);
                } else if self.measurement.is_some() {
                    // the backlash measurement's pulses in place of a
                    // guide step
                    let frame = self.measurement_frame(current);
                    let m = self.measurement.as_mut().expect("checked");
                    if let Some(t) = mount.transform().cloned() {
                        if let Some(p) = m.step(&frame, |p| t.camera_to_mount(p)) {
                            report.pulses.push(p);
                        }
                    } else {
                        m.stop();
                    }
                    if m.is_done() {
                        let result = m.result();
                        self.measurement = None;
                        mount.reset_backlash_state();
                        report
                            .events
                            .push(GuiderEvent::BacklashMeasured(Box::new(result)));
                    }
                } else {
                    let camera = report.camera_offset.expect("offset when guiding");
                    if let Ok(Some(step)) =
                        mount.move_offset(camera, report.mount_offset, MoveKind::GuideStep)
                    {
                        report.pulses = step.pulses();
                        report.step = Some(step);
                    }
                }
            }
        }
        self.end_measurement_unless_guiding(mount, &mut report);
        report.state = self.state;
        report
    }

    /// PHD2 ends the backlash measurement when guiding stops.
    fn end_measurement_unless_guiding(&mut self, mount: &mut GuideMount, report: &mut FrameReport) {
        if !self.is_guiding()
            && let Some(result) = self.stop_backlash_measurement(mount)
        {
            report
                .events
                .push(GuiderEvent::BacklashMeasured(Box::new(result)));
        }
    }

    /// PHD2's move to `STATE_GUIDING`: adjust the calibration for where the
    /// scope points, lock on the star where it is now, and tell the
    /// algorithms. No guide step is made on this frame.
    fn begin_guiding(
        &mut self,
        current: Point,
        ctx: &FrameContext,
        mount: &mut GuideMount,
        report: &mut FrameReport,
    ) {
        let advisories = mount.adjust_for_pointing(&ctx.pointing);
        if advisories.contains(&PointingAdvisory::ImageScaleChanged) {
            // PHD2 clears the calibration here
            mount.clear_calibration();
            report.events.push(GuiderEvent::CalibrationInvalid);
            self.state = GuiderState::Selected;
            return;
        }
        self.recenter = None;
        // PHD2 sets the lock position before the state changes, so the
        // algorithms do not take it for a dither
        self.set_lock_position(current, Some(mount));
        self.state = GuiderState::Guiding;
        mount.notify_guiding_started();
        // the camera angle is known now, so the shift rate can be worked out
        self.update_shift_camera_rate(mount);
        report.events.push(GuiderEvent::GuidingStarted(advisories));
    }

    fn deduced_move(&mut self, mount: &mut GuideMount, report: &mut FrameReport) {
        if let Ok(Some(step)) = mount.move_offset(Point::new(0.0, 0.0), None, MoveKind::Deduced) {
            report.pulses = step.pulses();
            report.step = Some(step);
        }
    }

    /// PHD2's `GuiderMultiStar::UpdateCurrentPosition`: find the star,
    /// reject it on a mass change or a jump, and work out the offset.
    fn update_current_position(
        &mut self,
        frame: &GuideFrame,
        ctx: &FrameContext,
        mount: &GuideMount,
        report: &mut FrameReport,
    ) -> Result<(), FindResult> {
        let now = ctx.time_ms;
        let Some(prev) = self.primary else {
            // no star selected
            return Err(FindResult::Error);
        };

        let new_star = self.find_at(frame, prev.x, prev.y, self.settings.find_mode);
        if !new_star.was_found() {
            // PHD2 keeps the last good position and records the error
            if let Some(p) = self.primary.as_mut() {
                p.result = new_star.result;
            }
            self.distance_checker.activate(now);
            return Err(new_star.result);
        }
        report.star = Some(new_star);

        if let Some(threshold) = self.settings.mass_change_threshold {
            self.mass_checker
                .set_exposure(ctx.exposure_ms, ctx.auto_exposure);
            if self.mass_checker.check(new_star.mass, threshold) {
                if let Some(p) = self.primary.as_mut() {
                    p.result = FindResult::MassChange;
                }
                self.mass_checker.append(now, new_star.mass);
                self.distance_checker.activate(now);
                return Err(FindResult::MassChange);
            }
        }

        let ra_only = self.ra_only(mount);
        let distance = match self.lock {
            Some(lock) if ra_only => (new_star.x - lock.x).abs(),
            Some(lock) => Point::new(new_star.x, new_star.y).distance(lock),
            None => 0.0,
        };

        let tolerance = self.settings.tolerate_jumps.unwrap_or(9e99);
        let tolerance = if self.distance_checker.force_tolerance != 0.0 {
            self.distance_checker.force_tolerance
        } else {
            tolerance
        };
        let small = self.distance_is_small(distance, ra_only, tolerance, now);
        if !self.distance_checker.check(small, now) {
            if let Some(p) = self.primary.as_mut() {
                p.result = FindResult::Error;
            }
            return Err(FindResult::Error);
        }

        self.primary = Some(new_star);
        self.primary_valid = true;
        if self.settings.mass_change_threshold.is_some() {
            self.mass_checker.append(now, new_star.mass);
        }

        if let Some(lock) = self.lock {
            let mut camera = Point::new(new_star.x, new_star.y) - lock;
            let mut distance = distance;
            if self.settings.multi_star && !self.secondaries.is_empty() {
                if let Some(refined) = self.refine_offset(frame, camera, mount) {
                    camera = refined;
                    distance = camera.length();
                }
            } else {
                self.stars_used = 1;
            }
            let mount_offset = mount.camera_to_mount(camera);
            let distance_ra = mount_offset.map_or(0.0, |m| m.x.abs());
            self.update_current_distance(distance, distance_ra, now);
            report.camera_offset = Some(camera);
            report.mount_offset = mount_offset;
        }
        report.stars_used = self.stars_used;
        Ok(())
    }

    /// PHD2's `DistanceChecker::_CheckDistance`.
    fn distance_is_small(&self, distance: f64, ra_only: bool, tolerance: f64, now: u64) -> bool {
        if !self.is_guiding()
            || self.pause != Pause::None
            || self.settling
            || self.avg_distance_count < MIN_FRAMES_FOR_STATS
        {
            return true;
        }
        let avg = self.current_error_smoothed(now, ra_only);
        distance <= tolerance * avg
    }

    /// PHD2's `Guider::UpdateCurrentDistance`.
    fn update_current_distance(&mut self, distance: f64, distance_ra: f64, now_ms: u64) {
        self.star_found_s = Some(now_ms / 1000);
        if self.is_guiding() {
            let alpha = 0.3;
            self.avg_distance += alpha * (distance - self.avg_distance);
            self.avg_distance_ra += alpha * (distance_ra - self.avg_distance_ra);
            self.avg_distance_count += 1;
            if self.avg_distance_count < 10 {
                // the long average starts as the mean of the first points
                let n = f64::from(self.avg_distance_count);
                self.avg_distance_long += (distance - self.avg_distance_long) / n;
                self.avg_distance_long_ra += (distance_ra - self.avg_distance_long_ra) / n;
            } else {
                let alpha_long = 0.045;
                self.avg_distance_long += alpha_long * (distance - self.avg_distance_long);
                self.avg_distance_long_ra += alpha_long * (distance_ra - self.avg_distance_long_ra);
            }
        } else {
            self.reset_distance(distance, distance_ra);
        }
        if self.avg_distance_need_reset {
            self.reset_distance(distance, distance_ra);
            self.avg_distance_need_reset = false;
        }
    }

    fn reset_distance(&mut self, distance: f64, distance_ra: f64) {
        self.avg_distance = distance;
        self.avg_distance_long = distance;
        self.avg_distance_ra = distance_ra;
        self.avg_distance_long_ra = distance_ra;
        self.avg_distance_count = 1;
    }

    /// PHD2's `GuiderMultiStar::RefineOffset`: average the primary star's
    /// offset with the secondary stars' movement, weighted by SNR, when
    /// that gives a smaller offset. Returns the refined offset, if any.
    fn refine_offset(
        &mut self,
        frame: &GuideFrame,
        offset: Point,
        mount: &GuideMount,
    ) -> Option<Point> {
        self.stars_used = 1;
        if !(self.is_guiding() && mount.guiding_enabled() && !self.settling) {
            return None;
        }
        let primary = self.primary.expect("found");
        let primary_pos = Point::new(primary.x, primary.y);
        let mut sum_weights = 1.0;
        let mut sum_x = offset.x;
        let mut sum_y = offset.y;
        let primary_distance = sum_x.hypot(sum_y);
        let mut primary_sigma = 0.0;
        let mut averaged = false;

        self.primary_dist_stats.add(primary_distance);
        if self.primary_dist_stats.count() > 5 {
            primary_sigma = self.primary_dist_stats.sigma();
            if !self.stabilizing
                && primary_distance > self.settings.stability_sigma_x * primary_sigma
            {
                self.stabilizing = true;
            } else if self.stabilizing && primary_distance <= 2.0 * primary_sigma {
                self.stabilizing = false;
                if self.lock_position_moved {
                    self.lock_position_moved = false;
                    // take the secondary stars' positions afresh
                    for i in 0..self.secondaries.len() {
                        let gs = self.secondaries[i];
                        let expected = primary_pos + gs.offset_from_primary;
                        let at = if valid_secondary_position(expected, frame) {
                            expected
                        } else {
                            Point::new(gs.star.x, gs.star.y)
                        };
                        let found = self.find_at(frame, at.x, at.y, self.settings.find_mode);
                        let gs = &mut self.secondaries[i];
                        if found.was_found() {
                            gs.star = found;
                            gs.reference = Point::new(found.x, found.y);
                            gs.was_lost = false;
                        } else {
                            gs.star.result = found.result;
                            gs.was_lost = true;
                        }
                    }
                    return None;
                }
            }
        } else {
            // gather data on the primary star's movement first
            self.stabilizing = true;
        }

        if !self.stabilizing && (sum_x != 0.0 || sum_y != 0.0) {
            let mut i = 0;
            while i < self.secondaries.len() {
                if self.stars_used >= self.settings.max_stars {
                    break;
                }
                let gs = self.secondaries[i];
                let at = if gs.was_lost {
                    // look where it should be from the primary star
                    primary_pos + gs.offset_from_primary
                } else {
                    Point::new(gs.star.x, gs.star.y)
                };
                let found = self.find_at(frame, at.x, at.y, self.settings.find_mode);
                if !found.was_found() {
                    let gs = &mut self.secondaries[i];
                    gs.star.result = found.result;
                    gs.was_lost = true;
                    i += 1;
                    continue;
                }
                let gs = &mut self.secondaries[i];
                gs.star = found;
                let dx = found.x - gs.reference.x;
                let dy = found.y - gs.reference.y;
                gs.was_lost = false;
                self.stars_used += 1;

                if dx == 0.0 && dy == 0.0 {
                    // exactly no movement: probably a hot pixel
                    self.secondaries.remove(i);
                    continue;
                }
                // a result of exactly zero on one axis is suspect
                if dx == 0.0 || dy == 0.0 {
                    gs.zero_count += 1;
                } else if gs.zero_count > 0 {
                    gs.zero_count -= 1;
                }
                if gs.zero_count == 5 {
                    self.secondaries.remove(i);
                    continue;
                }
                // a large excursion counts as a miss
                if dx.hypot(dy) > 2.5 * primary_sigma {
                    gs.miss_count += 1;
                    if gs.miss_count > 10 {
                        gs.reference = Point::new(found.x, found.y);
                        gs.miss_count = 0;
                    }
                    i += 1;
                    continue;
                } else if gs.miss_count > 0 {
                    gs.miss_count -= 1;
                }
                let wt = found.snr / primary.snr;
                sum_x += wt * dx;
                sum_y += wt * dy;
                sum_weights += wt;
                averaged = true;
                i += 1;
            }

            if averaged {
                sum_x /= sum_weights;
                sum_y /= sum_weights;
                // use the average only if it is smaller than the one-star
                // offset
                if sum_x.hypot(sum_y) < primary_distance {
                    return Some(Point::new(sum_x, sum_y));
                }
            }
        }
        None
    }
}

/// Why guiding could not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartError {
    NoStarSelected,
}

fn secondary_from(f: &FoundStar) -> Secondary {
    Secondary {
        star: f.star,
        reference: Point::new(f.reference.0, f.reference.1),
        offset_from_primary: Point::new(f.offset_from_primary.0, f.offset_from_primary.1),
        was_lost: false,
        zero_count: 0,
        miss_count: 0,
    }
}

/// PHD2's `IsValidSecondaryStarPosition`.
fn valid_secondary_position(p: Point, frame: &GuideFrame) -> bool {
    p.x >= 5.0
        && p.x + 5.0 < frame.width() as f64
        && p.y >= 5.0
        && p.y + 5.0 < frame.height() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mass_checker_needs_five_frames_then_rejects_jumps() {
        let mut m = MassChecker::new();
        for t in 0..4 {
            m.append(t * 1000, 1000.0);
            assert!(!m.check(5000.0, 0.5));
        }
        m.append(4000, 1000.0);
        assert!(!m.check(1100.0, 0.5));
        assert!(m.check(2100.0, 0.5)); // over twice the median
        assert!(m.check(400.0, 0.5)); // under half the low-water mark
    }

    #[test]
    fn mass_checker_compares_mass_per_exposure_when_automatic() {
        let mut m = MassChecker::new();
        // a fixed exposure that changes starts the check over
        m.set_exposure(2000, false);
        for t in 0..5 {
            m.append(t * 1000, 2000.0);
        }
        m.set_exposure(1000, false);
        assert!(m.data.is_empty());
        // automatic: the same star at half the exposure has half the mass,
        // which is no change
        m.set_exposure(2000, true);
        for t in 0..5 {
            m.append(t * 1000, 2000.0);
        }
        m.set_exposure(1000, true);
        assert_eq!(m.data.len(), 5);
        assert!(!m.check(1000.0, 0.5));
        assert!(m.check(2500.0, 0.5));
        // turning automatic exposure off starts over
        m.set_exposure(1000, false);
        assert!(m.data.is_empty());
    }

    #[test]
    fn mass_checker_forgets_old_frames() {
        let mut m = MassChecker::new();
        for t in 0..5 {
            m.append(t * 1000, 1000.0);
        }
        m.append(100_000, 1000.0);
        assert_eq!(m.data.len(), 1);
    }

    #[test]
    fn distance_checker_rejects_for_five_seconds_then_recovers() {
        let mut d = DistanceChecker::new();
        assert!(d.check(true, 0));
        assert!(!d.check(false, 1000));
        assert!(!d.check(false, 5999));
        // timed out: the large offset is accepted from here
        assert!(d.check(false, 6000));
        assert_eq!(d.state, DistanceState::Recovering);
        assert!(d.check(true, 7000));
        assert_eq!(d.state, DistanceState::Guiding);
    }

    #[test]
    fn a_lost_star_forces_a_tolerance_of_two() {
        let mut d = DistanceChecker::new();
        d.activate(0);
        assert_eq!(d.force_tolerance, 2.0);
        assert!(d.check(true, 100));
        assert_eq!(d.force_tolerance, 0.0);
    }
}
