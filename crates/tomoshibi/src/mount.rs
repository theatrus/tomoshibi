// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/mount.cpp (Mount::MoveOffset and the guiding notifications) and
// src/scope.cpp (Scope::MoveAxis), at commit 9174a18.
//
// mount.cpp:
// Created by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// scope.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! The mount side of a guide step: from a star offset to guide pulses.
//!
//! A [`GuideMount`] holds the calibration and one guide algorithm per
//! axis. [`GuideMount::move_offset`] turns a camera offset into mount
//! distances, passes them through the algorithms, and applies PHD2's
//! limits: the longest pulse on each axis and the Dec guide mode. It also
//! adds Dec backlash compensation, when that is on. The caller sends the
//! pulses.

use crate::algorithm::{AlgorithmContext, GuideAlgorithm, Hysteresis, ResistSwitch};
use crate::backlash::{BacklashComp, BlcMove};
use crate::calibration::DecGuideMode;
use crate::direction::Direction;
use crate::transform::{
    Calibration, GuidePulse, MountTransform, Point, Pointing, PointingAdvisory,
};

/// After this many limited pulses in a row in one direction, PHD2 warns
/// that the maximum pulse length may be too short.
const LIMIT_REACHED_WARN_COUNT: u32 = 5;

/// What kind of move PHD2 is making, which decides whether the guide
/// algorithms and the limits apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveKind {
    /// A guide step: through the algorithms, within the limits.
    GuideStep,
    /// A dead-reckoning move while the star is lost or guiding is paused:
    /// the algorithms deduce it, within the limits.
    Deduced,
    /// A recovery move, as after a dither: around the algorithms and the
    /// limits.
    Recovery,
    /// A manual move, which goes out even with guiding turned off.
    Manual,
}

impl MoveKind {
    fn uses_limits(self) -> bool {
        matches!(self, MoveKind::GuideStep | MoveKind::Deduced)
    }

    /// How backlash compensation treats the move. PHD2 sends manual and
    /// calibration moves around `MoveOffset`, so compensation never sees
    /// them; a manual move given here is treated as one without
    /// compensation.
    fn blc(self) -> BlcMove {
        match self {
            MoveKind::GuideStep => BlcMove::AlgorithmResult,
            MoveKind::Deduced | MoveKind::Recovery => BlcMove::Other,
            MoveKind::Manual => BlcMove::Untracked,
        }
    }
}

/// One axis's part of a move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AxisMove {
    pub direction: Direction,
    /// The pulse length the distance asked for, in milliseconds.
    pub requested_ms: i32,
    /// The pulse length to send, after the limits. Zero sends nothing.
    pub duration_ms: i32,
    /// Whether the maximum pulse length cut the pulse.
    pub limited: bool,
}

impl AxisMove {
    pub fn pulse(&self) -> Option<GuidePulse> {
        (self.duration_ms > 0).then_some(GuidePulse {
            direction: self.direction,
            duration_ms: self.duration_ms,
        })
    }
}

/// A move, as PHD2 records it in `GuideStepInfo`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuideStep {
    pub kind: MoveKind,
    /// The offset in camera pixels: the star less the lock position.
    pub camera_offset: Point,
    /// The offset in mount coordinates, before the algorithms.
    pub mount_offset: Point,
    /// The distances the algorithms returned, which the pulses carry out.
    pub ra_distance: f64,
    pub dec_distance: f64,
    pub ra: AxisMove,
    /// The Dec move. Its requested length includes any backlash
    /// compensation, as PHD2's does.
    pub dec: AxisMove,
    /// The backlash compensation added to the Dec pulse, in milliseconds.
    pub dec_backlash_ms: i32,
    /// Set when one axis has been cut by its maximum pulse length
    /// five times or more in a row in the same
    /// direction. PHD2 shows an alert, after a grace period this port
    /// leaves to the caller.
    pub ra_limit_alert: bool,
    pub dec_limit_alert: bool,
}

impl GuideStep {
    /// The pulses to send, RA first, as PHD2 sends them.
    pub fn pulses(&self) -> Vec<GuidePulse> {
        self.ra
            .pulse()
            .into_iter()
            .chain(self.dec.pulse())
            .collect()
    }
}

/// Why a move could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveError {
    /// There is no calibration to turn a camera offset into mount
    /// distances.
    NotCalibrated,
}

#[derive(Clone, Copy, Debug, Default)]
struct LimitTracker {
    direction: Option<Direction>,
    count: u32,
}

impl LimitTracker {
    /// PHD2's count of limited pulses in a row in one direction.
    fn track(&mut self, direction: Direction, limited: bool) -> bool {
        let mut alert = false;
        if limited && self.direction == Some(direction) {
            self.count += 1;
            alert = self.count >= LIMIT_REACHED_WARN_COUNT;
        } else {
            self.count = 0;
        }
        self.direction = limited.then_some(direction);
        alert
    }
}

/// Mount settings for guiding. `Default` gives PHD2's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuideMountSettings {
    /// The longest guide pulses, in milliseconds.
    pub max_ra_ms: i32,
    pub max_dec_ms: i32,
    pub dec_guide_mode: DecGuideMode,
    /// Adjust the RA rate for declination.
    pub dec_compensation: bool,
    /// The mount's Dec axis does not reverse at a meridian flip.
    pub dec_flip_required: bool,
    /// The RA guide speed as a multiple of the sidereal rate, when the
    /// mount reports it. Predictive PEC turns dithers into gear time with
    /// it; PHD2 takes 1 when it is unknown.
    pub ra_guide_speed: Option<f64>,
}

impl Default for GuideMountSettings {
    fn default() -> Self {
        Self {
            max_ra_ms: 2500,
            max_dec_ms: 2500,
            dec_guide_mode: DecGuideMode::Auto,
            dec_compensation: true,
            dec_flip_required: false,
            ra_guide_speed: None,
        }
    }
}

/// A mount being guided: its calibration, its guide algorithms and its
/// limits.
pub struct GuideMount {
    pub settings: GuideMountSettings,
    transform: Option<MountTransform>,
    x_algorithm: Box<dyn GuideAlgorithm + Send>,
    y_algorithm: Box<dyn GuideAlgorithm + Send>,
    guiding_enabled: bool,
    ra_limit: LimitTracker,
    dec_limit: LimitTracker,
    backlash: BacklashComp,
}

impl std::fmt::Debug for GuideMount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuideMount")
            .field("settings", &self.settings)
            .field("transform", &self.transform)
            .field("x_algorithm", &self.x_algorithm.name())
            .field("y_algorithm", &self.y_algorithm.name())
            .field("guiding_enabled", &self.guiding_enabled)
            .field("backlash", &self.backlash)
            .finish()
    }
}

impl GuideMount {
    /// An uncalibrated mount with PHD2's default algorithms: Hysteresis on
    /// RA and ResistSwitch on Dec.
    pub fn new(settings: GuideMountSettings) -> Self {
        Self::with_algorithms(
            settings,
            Box::new(Hysteresis::default()),
            Box::new(ResistSwitch::default()),
        )
    }

    pub fn with_algorithms(
        settings: GuideMountSettings,
        x_algorithm: Box<dyn GuideAlgorithm + Send>,
        y_algorithm: Box<dyn GuideAlgorithm + Send>,
    ) -> Self {
        Self {
            settings,
            transform: None,
            x_algorithm,
            y_algorithm,
            guiding_enabled: true,
            ra_limit: LimitTracker::default(),
            dec_limit: LimitTracker::default(),
            backlash: BacklashComp::default(),
        }
    }

    /// Dec backlash compensation; off by default.
    pub fn backlash(&self) -> &BacklashComp {
        &self.backlash
    }

    /// Sets Dec backlash compensation. As in PHD2, compensation is turned
    /// off unless the Dec guide mode is Auto, since a one-way mode cannot
    /// recover from an overshoot, and an active compensation pulse longer
    /// than the longest Dec pulse raises the longest Dec pulse.
    pub fn set_backlash(&mut self, backlash: BacklashComp) {
        self.backlash = backlash;
        if self.settings.dec_guide_mode != DecGuideMode::Auto {
            self.backlash.enable(false);
        }
        self.sync_max_dec();
    }

    /// Forgets the last Dec direction for backlash compensation, as after
    /// moves it did not see.
    pub fn reset_backlash_state(&mut self) {
        self.backlash.reset_state();
    }

    /// PHD2's `SetCompValues` raises the longest Dec pulse to fit an active
    /// compensation pulse.
    fn sync_max_dec(&mut self) {
        if self.backlash.is_enabled() && self.backlash.pulse_width() > self.settings.max_dec_ms {
            self.settings.max_dec_ms = self.backlash.pulse_width();
        }
    }

    /// Sets the Dec guide mode, as PHD2's `SetDecGuideMode`: any mode but
    /// Auto turns backlash compensation off, and Auto forgets the last Dec
    /// direction.
    pub fn set_dec_guide_mode(&mut self, mode: DecGuideMode) {
        if mode != self.settings.dec_guide_mode {
            self.settings.dec_guide_mode = mode;
            if mode == DecGuideMode::Auto {
                self.backlash.reset_state();
            } else {
                self.backlash.enable(false);
            }
        }
    }

    pub fn is_calibrated(&self) -> bool {
        self.transform.is_some()
    }

    pub fn transform(&self) -> Option<&MountTransform> {
        self.transform.as_ref()
    }

    pub fn set_calibration(&mut self, cal: Calibration) {
        self.transform = Some(MountTransform::new(cal));
    }

    pub fn clear_calibration(&mut self) {
        self.transform = None;
    }

    /// Flips the calibration for the other side of the pier, as PHD2's
    /// `FlipCalibration`. Whether it was calibrated.
    pub fn flip_calibration(&mut self) -> bool {
        let dec_flip_required = self.settings.dec_flip_required;
        match self.transform.as_mut() {
            Some(t) => {
                t.flip(dec_flip_required);
                true
            }
            None => false,
        }
    }

    pub fn x_algorithm(&mut self) -> &mut (dyn GuideAlgorithm + Send) {
        self.x_algorithm.as_mut()
    }

    pub fn y_algorithm(&mut self) -> &mut (dyn GuideAlgorithm + Send) {
        self.y_algorithm.as_mut()
    }

    pub fn set_x_algorithm(&mut self, algorithm: Box<dyn GuideAlgorithm + Send>) {
        self.x_algorithm = algorithm;
    }

    pub fn set_y_algorithm(&mut self, algorithm: Box<dyn GuideAlgorithm + Send>) {
        self.y_algorithm = algorithm;
    }

    pub fn guiding_enabled(&self) -> bool {
        self.guiding_enabled
    }

    /// Turns guide output on or off, as PHD2's `SetGuidingEnabled`. Star
    /// offsets still reach the algorithms while it is off.
    pub fn set_guiding_enabled(&mut self, enabled: bool) {
        if enabled != self.guiding_enabled {
            self.guiding_enabled = enabled;
            if enabled {
                self.x_algorithm.guiding_enabled();
                self.y_algorithm.guiding_enabled();
            } else {
                self.x_algorithm.guiding_disabled();
                self.y_algorithm.guiding_disabled();
            }
        }
    }

    /// Adjusts the calibration for where the scope points, as PHD2 does
    /// when guiding starts.
    pub fn adjust_for_pointing(&mut self, pointing: &Pointing) -> Vec<PointingAdvisory> {
        let s = self.settings;
        match self.transform.as_mut() {
            Some(t) => t.adjust_for_pointing(pointing, s.dec_compensation, s.dec_flip_required),
            None => Vec::new(),
        }
    }

    pub fn camera_to_mount(&self, camera: Point) -> Option<Point> {
        self.transform.as_ref().map(|t| t.camera_to_mount(camera))
    }

    pub fn mount_to_camera(&self, mount: Point) -> Option<Point> {
        self.transform.as_ref().map(|t| t.mount_to_camera(mount))
    }

    /// Passes a frame's time, exposure, guide star SNR and pointing to
    /// both algorithms, with the RA gear rate from the calibration, as
    /// PHD2's Predictive PEC reads them.
    pub fn set_algorithm_context(
        &mut self,
        time_ms: u64,
        exposure_ms: u32,
        snr: f64,
        pointing: &Pointing,
    ) {
        let speed = self
            .settings
            .ra_guide_speed
            .filter(|s| *s > 0.0)
            .unwrap_or(1.0);
        let ctx = AlgorithmContext {
            time_ms,
            exposure_ms,
            snr,
            ra_gear_rate: self.transform.as_ref().map(|t| 1000.0 * t.x_rate() / speed),
            right_ascension: pointing.right_ascension,
            pier_side: pointing.pier_side,
        };
        self.x_algorithm.set_context(&ctx);
        self.y_algorithm.set_context(&ctx);
    }

    pub fn notify_guiding_started(&mut self) {
        self.x_algorithm.guiding_started();
        self.y_algorithm.guiding_started();
    }

    pub fn notify_guiding_stopped(&mut self) {
        self.x_algorithm.guiding_stopped();
        self.y_algorithm.guiding_stopped();
        self.backlash.reset_state();
    }

    pub fn notify_guiding_paused(&mut self) {
        self.x_algorithm.guiding_paused();
        self.y_algorithm.guiding_paused();
    }

    pub fn notify_guiding_resumed(&mut self) {
        self.x_algorithm.guiding_resumed();
        self.y_algorithm.guiding_resumed();
    }

    /// The lock position moved by a camera offset, as PHD2's
    /// `NotifyGuidingDithered` with camera coordinates.
    pub fn notify_guiding_dithered(&mut self, camera: Point) {
        let d = self.camera_to_mount(camera).unwrap_or(camera);
        self.x_algorithm.guiding_dithered(d.x);
        self.y_algorithm.guiding_dithered(d.y);
    }

    pub fn notify_dither_settle_done(&mut self, success: bool) {
        self.x_algorithm.guiding_dither_settle_done(success);
        self.y_algorithm.guiding_dither_settle_done(success);
    }

    pub fn notify_direct_move(&mut self, mount: Point) {
        self.x_algorithm.direct_move_applied(mount.x);
        self.y_algorithm.direct_move_applied(mount.y);
    }

    /// Works out a move, as PHD2's `Mount::MoveOffset` and
    /// `Scope::MoveAxis`. `camera` is the star less the lock position;
    /// `mount`, if given, is used in place of transforming it.
    ///
    /// Returns `Ok(None)` for a deduced move that the algorithms make no
    /// correction for, which PHD2 does not record.
    pub fn move_offset(
        &mut self,
        camera: Point,
        mount: Option<Point>,
        kind: MoveKind,
    ) -> Result<Option<GuideStep>, MoveError> {
        let transform = self.transform.as_ref().ok_or(MoveError::NotCalibrated)?;
        let y_rate = transform.y_rate();

        let mount_offset;
        let (x_distance, y_distance);
        if kind == MoveKind::Deduced {
            x_distance = self.x_algorithm.deduce_result();
            y_distance = self.y_algorithm.deduce_result();
            if x_distance == 0.0 && y_distance == 0.0 {
                return Ok(None);
            }
            mount_offset = Point::new(x_distance, y_distance);
        } else {
            mount_offset = mount.unwrap_or_else(|| transform.camera_to_mount(camera));
            // backlash compensation learns from the raw Dec offset
            self.backlash.track_results(
                kind.blc(),
                mount_offset.y,
                self.y_algorithm.min_move(),
                y_rate,
            );
            if kind == MoveKind::GuideStep {
                x_distance = self.x_algorithm.result(mount_offset.x);
                y_distance = self.y_algorithm.result(mount_offset.y);
            } else {
                x_distance = mount_offset.x;
                y_distance = mount_offset.y;
            }
        }

        let (ra_pulse, mut dec_pulse) = transform.pulses(Point::new(x_distance, y_distance));
        let uncompensated = dec_pulse.duration_ms;
        dec_pulse.duration_ms = self.backlash.apply(kind.blc(), y_distance, uncompensated);
        let dec_backlash_ms = dec_pulse.duration_ms - uncompensated;
        self.sync_max_dec();
        let (ra, ra_limit_alert) = self.limit(ra_pulse, kind);
        let (dec, dec_limit_alert) = self.limit(dec_pulse, kind);

        Ok(Some(GuideStep {
            kind,
            camera_offset: camera,
            mount_offset,
            ra_distance: x_distance,
            dec_distance: y_distance,
            ra,
            dec,
            dec_backlash_ms,
            ra_limit_alert,
            dec_limit_alert,
        }))
    }

    /// PHD2's `Scope::MoveAxis`: the Dec guide mode and the maximum pulse
    /// lengths, for guide steps and deduced moves.
    fn limit(&mut self, pulse: GuidePulse, kind: MoveKind) -> (AxisMove, bool) {
        let mut duration = pulse.duration_ms;
        let mut limited = false;
        let mut alert = false;
        if !self.guiding_enabled && kind != MoveKind::Manual {
            // PHD2 refuses the move, so nothing goes out
            duration = 0;
        } else if kind.uses_limits() {
            let s = self.settings;
            match pulse.direction {
                Direction::North | Direction::South => {
                    let refused = match s.dec_guide_mode {
                        DecGuideMode::None => true,
                        DecGuideMode::NorthOnly => pulse.direction == Direction::South,
                        DecGuideMode::SouthOnly => pulse.direction == Direction::North,
                        DecGuideMode::Auto => false,
                    };
                    if refused {
                        duration = 0;
                    }
                    if duration > s.max_dec_ms {
                        duration = s.max_dec_ms;
                        limited = true;
                    }
                    alert = self.dec_limit.track(pulse.direction, limited);
                }
                Direction::East | Direction::West => {
                    if duration > s.max_ra_ms {
                        duration = s.max_ra_ms;
                        limited = true;
                    }
                    alert = self.ra_limit.track(pulse.direction, limited);
                }
            }
        }
        (
            AxisMove {
                direction: pulse.direction,
                requested_ms: pulse.duration_ms,
                duration_ms: duration.max(0),
                limited,
            },
            alert,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::algorithm::Identity;
    use crate::transform::{GuideParity, PierSide};
    use std::f64::consts::PI;

    fn calibrated(settings: GuideMountSettings) -> GuideMount {
        let mut m = GuideMount::with_algorithms(settings, Box::new(Identity), Box::new(Identity));
        m.set_calibration(Calibration {
            x_rate: 0.005,
            y_rate: 0.004,
            x_angle: 0.0,
            y_angle: PI / 2.0,
            declination: Some(0.0),
            pier_side: PierSide::East,
            rotator_angle: None,
            binning: 1,
            ra_parity: GuideParity::Even,
            dec_parity: GuideParity::Even,
        });
        m
    }

    #[test]
    fn refuses_to_move_uncalibrated() {
        let mut m = GuideMount::new(GuideMountSettings::default());
        assert_eq!(
            m.move_offset(Point::new(1.0, 1.0), None, MoveKind::GuideStep),
            Err(MoveError::NotCalibrated)
        );
    }

    #[test]
    fn a_guide_step_goes_through_the_transform() {
        let mut m = calibrated(GuideMountSettings::default());
        let step = m
            .move_offset(Point::new(2.0, -1.0), None, MoveKind::GuideStep)
            .unwrap()
            .unwrap();
        assert_eq!(step.ra.direction, Direction::West);
        assert_eq!(step.ra.duration_ms, 400);
        assert_eq!(step.dec.direction, Direction::North);
        assert_eq!(step.dec.duration_ms, 250);
        assert_eq!(step.pulses().len(), 2);
    }

    #[test]
    fn guide_steps_are_limited_but_recovery_moves_are_not() {
        let mut m = calibrated(GuideMountSettings {
            max_ra_ms: 1000,
            max_dec_ms: 500,
            ..GuideMountSettings::default()
        });
        let step = m
            .move_offset(Point::new(10.0, 10.0), None, MoveKind::GuideStep)
            .unwrap()
            .unwrap();
        assert_eq!((step.ra.requested_ms, step.ra.duration_ms), (2000, 1000));
        assert!(step.ra.limited);
        assert_eq!((step.dec.requested_ms, step.dec.duration_ms), (2500, 500));
        let step = m
            .move_offset(Point::new(10.0, 10.0), None, MoveKind::Recovery)
            .unwrap()
            .unwrap();
        assert_eq!(step.ra.duration_ms, 2000);
        assert!(!step.ra.limited);
    }

    #[test]
    fn the_dec_guide_mode_refuses_pulses() {
        let mut m = calibrated(GuideMountSettings {
            dec_guide_mode: DecGuideMode::NorthOnly,
            ..GuideMountSettings::default()
        });
        let south = m
            .move_offset(Point::new(0.0, 1.0), None, MoveKind::GuideStep)
            .unwrap()
            .unwrap();
        assert_eq!(south.dec.direction, Direction::South);
        assert_eq!(south.dec.duration_ms, 0);
        let north = m
            .move_offset(Point::new(0.0, -1.0), None, MoveKind::GuideStep)
            .unwrap()
            .unwrap();
        assert_eq!(north.dec.duration_ms, 250);

        m.settings.dec_guide_mode = DecGuideMode::None;
        let none = m
            .move_offset(Point::new(0.0, -1.0), None, MoveKind::GuideStep)
            .unwrap()
            .unwrap();
        assert_eq!(none.dec.duration_ms, 0);
        // a manual move is not a guide step
        let manual = m
            .move_offset(Point::new(0.0, -1.0), None, MoveKind::Manual)
            .unwrap()
            .unwrap();
        assert_eq!(manual.dec.duration_ms, 250);
    }

    #[test]
    fn warns_after_five_limited_pulses_in_a_row() {
        let mut m = calibrated(GuideMountSettings {
            max_ra_ms: 100,
            ..GuideMountSettings::default()
        });
        let alerts: Vec<bool> = (0..7)
            .map(|_| {
                m.move_offset(Point::new(5.0, 0.0), None, MoveKind::GuideStep)
                    .unwrap()
                    .unwrap()
                    .ra_limit_alert
            })
            .collect();
        // the first limited pulse starts the run; the count reaches 5 on
        // the sixth
        assert_eq!(alerts, [false, false, false, false, false, true, true]);
        // a pulse the other way starts again
        let step = m
            .move_offset(Point::new(-5.0, 0.0), None, MoveKind::GuideStep)
            .unwrap()
            .unwrap();
        assert!(!step.ra_limit_alert);
    }

    #[test]
    fn nothing_goes_out_with_guiding_off_but_manual_moves() {
        let mut m = calibrated(GuideMountSettings::default());
        m.set_guiding_enabled(false);
        let step = m
            .move_offset(Point::new(1.0, 1.0), None, MoveKind::GuideStep)
            .unwrap()
            .unwrap();
        assert!(step.pulses().is_empty());
        let step = m
            .move_offset(Point::new(1.0, 1.0), None, MoveKind::Manual)
            .unwrap()
            .unwrap();
        assert_eq!(step.pulses().len(), 2);
    }

    #[test]
    fn a_deduced_move_with_nothing_to_deduce_is_not_made() {
        let mut m = calibrated(GuideMountSettings::default());
        assert_eq!(
            m.move_offset(Point::new(0.0, 0.0), None, MoveKind::Deduced),
            Ok(None)
        );
    }
}
