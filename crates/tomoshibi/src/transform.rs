// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/mount.cpp, src/mount.h, src/point.h and src/image_math.h (norm),
// at commit 9174a18.
//
// mount.cpp, mount.h, point.h:
// Created by Bret McKee
// Copyright (c) 2012 Bret McKee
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

//! The calibration result and the transform between camera and mount
//! coordinates.
//!
//! Calibration measures, on the guide camera, the direction and speed in
//! which each mount axis moves the star. With it, a star offset in camera
//! pixels becomes a distance along each mount axis, which the guide
//! algorithms correct.
//!
//! Angles are in radians and rates in pixels per millisecond of guide
//! pulse, as PHD2 keeps them.

use std::f64::consts::PI;

use crate::direction::Direction;

/// The rate PHD2 stores for an axis that was not calibrated.
pub const UNCALIBRATED_RATE: f64 = 123e4;

/// PHD2 adjusts the RA rate for declination only when calibration was
/// done within 60 degrees of the celestial equator.
pub const DEC_COMP_LIMIT: f64 = PI / 2.0 * 2.0 / 3.0;

/// A point or vector in camera pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// `self.x - other.x`, as PHD2's `dX`.
    pub fn dx(self, other: Point) -> f64 {
        self.x - other.x
    }

    /// `self.y - other.y`, as PHD2's `dY`.
    pub fn dy(self, other: Point) -> f64 {
        self.y - other.y
    }

    pub fn distance(self, other: Point) -> f64 {
        self.dx(other).hypot(self.dy(other))
    }

    /// The angle of the vector from `other` to `self`. Zero when the two
    /// are the same point.
    pub fn angle_from(self, other: Point) -> f64 {
        let dx = self.dx(other);
        let dy = self.dy(other);
        if dx != 0.0 || dy != 0.0 {
            dy.atan2(dx)
        } else {
            0.0
        }
    }

    /// The length of the vector from the origin.
    pub fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    /// The angle of the vector from the origin.
    pub fn angle(self) -> f64 {
        self.angle_from(Point::new(0.0, 0.0))
    }
}

impl std::ops::Sub for Point {
    type Output = Point;
    fn sub(self, o: Point) -> Point {
        Point::new(self.x - o.x, self.y - o.y)
    }
}

impl std::ops::Add for Point {
    type Output = Point;
    fn add(self, o: Point) -> Point {
        Point::new(self.x + o.x, self.y + o.y)
    }
}

/// Which side of the pier a German equatorial mount is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PierSide {
    Unknown,
    East,
    West,
}

impl PierSide {
    pub fn opposite(self) -> PierSide {
        match self {
            PierSide::East => PierSide::West,
            PierSide::West => PierSide::East,
            PierSide::Unknown => PierSide::Unknown,
        }
    }

    fn is_opposite(self, other: PierSide) -> bool {
        matches!(
            (self, other),
            (PierSide::East, PierSide::West) | (PierSide::West, PierSide::East)
        )
    }
}

/// Whether a guide pulse moves the scope the way it is named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GuideParity {
    /// A North pulse moves the scope north; a West pulse moves it west.
    Even,
    /// The pulse moves the scope the other way.
    Odd,
    Unknown,
}

impl GuideParity {
    pub fn opposite(self) -> GuideParity {
        match self {
            GuideParity::Even => GuideParity::Odd,
            GuideParity::Odd => GuideParity::Even,
            GuideParity::Unknown => GuideParity::Unknown,
        }
    }

    /// PHD2's mark for the parity in its logs.
    pub fn mark(self) -> &'static str {
        match self {
            GuideParity::Even => "+",
            GuideParity::Odd => "-",
            GuideParity::Unknown => "?",
        }
    }
}

/// A calibration result.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Calibration {
    /// Pixels per millisecond of RA pulse, at the calibration declination.
    pub x_rate: f64,
    /// Pixels per millisecond of Dec pulse, or [`UNCALIBRATED_RATE`].
    pub y_rate: f64,
    /// The angle on the camera of the RA axis. PHD2 measures it from the
    /// end of the West moves back to their start, so it points east.
    pub x_angle: f64,
    /// The angle on the camera of the Dec axis, pointing north.
    pub y_angle: f64,
    /// Declination in radians at calibration, when known.
    pub declination: Option<f64>,
    pub pier_side: PierSide,
    /// Rotator angle in degrees at calibration, when known.
    pub rotator_angle: Option<f64>,
    pub binning: u16,
    pub ra_parity: GuideParity,
    pub dec_parity: GuideParity,
}

impl Calibration {
    /// Whether the Dec axis was calibrated.
    pub fn has_dec(&self) -> bool {
        self.y_rate != UNCALIBRATED_RATE
    }

    /// How far the axes are from perpendicular, in degrees.
    pub fn orthogonality_error(&self) -> f64 {
        (norm_angle(self.x_angle - self.y_angle).abs() - PI / 2.0)
            .abs()
            .to_degrees()
    }
}

/// Where the scope points now, for [`MountTransform::adjust_for_pointing`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pointing {
    /// Declination in radians, when known.
    pub declination: Option<f64>,
    /// Right ascension in radians, when known. Predictive PEC uses it to
    /// keep its model across a pause in guiding.
    pub right_ascension: Option<f64>,
    pub pier_side: PierSide,
    /// Rotator angle in degrees, when known.
    pub rotator_angle: Option<f64>,
    pub binning: u16,
}

impl Default for Pointing {
    fn default() -> Self {
        Self {
            declination: None,
            right_ascension: None,
            pier_side: PierSide::Unknown,
            rotator_angle: None,
            binning: 1,
        }
    }
}

/// Something [`MountTransform::adjust_for_pointing`] found that the user
/// should know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointingAdvisory {
    /// The calibration has no pier side, so a meridian flip cannot be
    /// corrected for. Recalibrate.
    NoPierSideInCalibration,
    /// The image scale changed with the binning. PHD2 clears the
    /// calibration here; the transform should not be used.
    ImageScaleChanged,
    /// The rotator angle at calibration is unknown, so a rotation cannot
    /// be corrected for. Recalibrate.
    RotatorUnknownAtCalibration,
    /// Calibration was over 60 degrees from the equator, so the RA rate
    /// is not adjusted for declination. Recalibrate.
    CalibrationTooFarFromEquator,
}

/// A guide pulse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuidePulse {
    pub direction: Direction,
    pub duration_ms: i32,
}

/// PHD2's `ROUND`: `floor(x + 0.5)`.
fn round_half_up(x: f64) -> i32 {
    (x + 0.5).floor() as i32
}

/// `val` brought into `[start, end)`, as PHD2's `norm`.
fn norm(val: f64, start: f64, end: f64) -> f64 {
    let range = end - start;
    let ofs = val - start;
    val - (ofs / range).floor() * range
}

/// An angle brought into `[-PI, PI)`.
pub fn norm_angle(val: f64) -> f64 {
    norm(val, -PI, PI)
}

/// A calibration in use: the transform between camera and mount
/// coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct MountTransform {
    cal: Calibration,
    /// How far the Dec axis is from perpendicular to the RA axis, as PHD2
    /// computes it. Near zero or near PI, depending on parity.
    y_angle_error: f64,
    /// The RA rate in use, after any adjustment for declination.
    x_rate: f64,
}

impl MountTransform {
    /// Puts a calibration in use, as PHD2's `Mount::SetCalibration`.
    pub fn new(cal: Calibration) -> Self {
        Self {
            cal,
            y_angle_error: norm_angle(cal.x_angle - cal.y_angle + PI / 2.0),
            x_rate: cal.x_rate,
        }
    }

    pub fn calibration(&self) -> &Calibration {
        &self.cal
    }

    /// The RA rate in use, in pixels per millisecond.
    pub fn x_rate(&self) -> f64 {
        self.x_rate
    }

    /// The Dec rate in use, in pixels per millisecond.
    pub fn y_rate(&self) -> f64 {
        self.cal.y_rate
    }

    pub fn y_angle_error(&self) -> f64 {
        self.y_angle_error
    }

    fn set_calibration(&mut self, cal: Calibration) {
        *self = MountTransform::new(cal);
    }

    /// A camera vector as distances along the RA and Dec axes.
    pub fn camera_to_mount(&self, camera: Point) -> Point {
        let hyp = camera.length();
        let camera_theta = camera.angle();
        let x_angle = camera_theta - self.cal.x_angle;
        let y_angle = camera_theta - (self.cal.x_angle + self.y_angle_error);
        Point::new(x_angle.cos() * hyp, y_angle.sin() * hyp)
    }

    /// Distances along the RA and Dec axes as a camera vector. When the
    /// axes are not perpendicular this is not quite the inverse of
    /// [`camera_to_mount`](Self::camera_to_mount), as in PHD2.
    pub fn mount_to_camera(&self, mount: Point) -> Point {
        let hyp = mount.length();
        let mut mount_theta = mount.angle();
        if self.y_angle_error.abs() > PI / 2.0 {
            mount_theta = -mount_theta;
        }
        let x_angle = mount_theta + self.cal.x_angle;
        Point::new(x_angle.cos() * hyp, x_angle.sin() * hyp)
    }

    /// The guide pulses for a correction in mount coordinates, as the
    /// duration computation in PHD2's `Mount::MoveOffset`: positive RA
    /// goes West, positive Dec goes South, and each length is the distance
    /// over the rate, rounded half up. A pulse of 0 ms sends nothing.
    ///
    /// The guide offset PHD2 corrects is the star's position less the
    /// lock position, put through
    /// [`camera_to_mount`](Self::camera_to_mount) and the guide
    /// algorithms. The maximum pulse lengths and the Dec guide mode are
    /// applied after this, by the guide loop.
    pub fn pulses(&self, mount: Point) -> (GuidePulse, GuidePulse) {
        let ra = GuidePulse {
            direction: if mount.x > 0.0 {
                Direction::West
            } else {
                Direction::East
            },
            duration_ms: round_half_up((mount.x / self.x_rate).abs()),
        };
        let dec = GuidePulse {
            direction: if mount.y > 0.0 {
                Direction::South
            } else {
                Direction::North
            },
            duration_ms: round_half_up((mount.y / self.cal.y_rate).abs()),
        };
        (ra, dec)
    }

    /// Turns the calibration for the other side of the pier, as PHD2's
    /// `Mount::FlipCalibration`. `dec_flip_required` is set for mounts
    /// whose Dec axis does not reverse at a flip.
    pub fn flip(&mut self, dec_flip_required: bool) {
        let mut cal = self.cal;
        cal.x_angle = norm_angle(cal.x_angle + PI);
        cal.y_angle = if dec_flip_required {
            norm_angle(cal.y_angle + PI)
        } else {
            norm_angle(cal.y_angle)
        };
        cal.pier_side = cal.pier_side.opposite();
        // Dec parity changes with the pier side, unless the mount needs
        // the Dec flip
        if !dec_flip_required {
            cal.dec_parity = cal.dec_parity.opposite();
        }
        self.set_calibration(cal);
    }

    /// Adjusts the calibration for where the scope points now, as PHD2's
    /// `Mount::AdjustCalibrationForScopePointing`: for binning, a meridian
    /// flip, a rotator turn and declination, in that order.
    ///
    /// Two of PHD2's checks are left to the caller, because they need
    /// state this crate does not keep: a change of mount guide speed since
    /// calibration, and a camera pixel size that differs from the profile.
    ///
    /// PHD2 computes the image scale change from the binning with integer
    /// division, so a change from binning 2 to 3 (3 / 2 = 1) is not seen,
    /// although the rates are adjusted. This port keeps that.
    pub fn adjust_for_pointing(
        &mut self,
        pointing: &Pointing,
        dec_comp_enabled: bool,
        dec_flip_required: bool,
    ) -> Vec<PointingAdvisory> {
        let mut advisories = Vec::new();

        if pointing.pier_side != PierSide::Unknown && self.cal.pier_side == PierSide::Unknown {
            advisories.push(PointingAdvisory::NoPierSideInCalibration);
        }

        let mut scale_adjustment = 1.0;
        if pointing.binning != self.cal.binning {
            let mut cal = self.cal;
            scale_adjustment *= f64::from(pointing.binning / self.cal.binning.max(1));
            let adj = f64::from(self.cal.binning) / f64::from(pointing.binning.max(1));
            cal.x_rate *= adj;
            cal.y_rate *= adj;
            cal.binning = pointing.binning;
            self.set_calibration(cal);
        }

        if (scale_adjustment - 1.0_f64).abs() >= 0.01 {
            advisories.push(PointingAdvisory::ImageScaleChanged);
            return advisories;
        }

        if pointing.pier_side.is_opposite(self.cal.pier_side) {
            self.flip(dec_flip_required);
        }

        if let Some(new_rotator) = pointing.rotator_angle {
            match self.cal.rotator_angle {
                None => {
                    advisories.push(PointingAdvisory::RotatorUnknownAtCalibration);
                    self.cal.rotator_angle = Some(new_rotator);
                }
                Some(old) => {
                    let da = new_rotator - old;
                    if da.abs() > 0.05 {
                        let da = da.to_radians();
                        let mut cal = self.cal;
                        cal.x_angle = norm_angle(cal.x_angle - da);
                        cal.y_angle = norm_angle(cal.y_angle - da);
                        cal.rotator_angle = Some(new_rotator);
                        self.set_calibration(cal);
                    }
                }
            }
        }

        // the adjusted RA rate is never stored in the calibration
        let mut dec_comp = false;
        if let (Some(new_dec), Some(cal_dec)) = (pointing.declination, self.cal.declination)
            && new_dec != cal_dec
        {
            if cal_dec.abs() > DEC_COMP_LIMIT {
                advisories.push(PointingAdvisory::CalibrationTooFarFromEquator);
            } else if dec_comp_enabled {
                // not too close to the pole, where the rate would blow up
                let new_dec = new_dec.clamp((-89.0_f64).to_radians(), 89.0_f64.to_radians());
                self.x_rate = (self.cal.x_rate / cal_dec.cos()) * new_dec.cos();
                dec_comp = true;
            }
        }
        if !dec_comp {
            self.x_rate = self.cal.x_rate;
        }

        advisories
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cal(x_angle: f64, y_angle: f64) -> Calibration {
        Calibration {
            x_rate: 0.002,
            y_rate: 0.003,
            x_angle,
            y_angle,
            declination: Some(0.3),
            pier_side: PierSide::East,
            rotator_angle: None,
            binning: 1,
            ra_parity: GuideParity::Even,
            dec_parity: GuideParity::Even,
        }
    }

    fn close(a: Point, b: Point) -> bool {
        (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9
    }

    #[test]
    fn norm_angle_wraps_into_range() {
        assert!((norm_angle(3.0 * PI / 2.0) + PI / 2.0).abs() < 1e-12);
        assert!((norm_angle(-3.0 * PI / 2.0) - PI / 2.0).abs() < 1e-12);
        assert!((norm_angle(PI) + PI).abs() < 1e-12);
        assert_eq!(norm_angle(0.25), 0.25);
    }

    #[test]
    fn points_follow_phd2_sign_conventions() {
        let a = Point::new(3.0, 4.0);
        let b = Point::new(1.0, 1.0);
        assert_eq!((a.dx(b), a.dy(b)), (2.0, 3.0));
        assert_eq!(a.distance(b), 13.0_f64.sqrt());
        assert!((a.angle_from(b) - 3.0_f64.atan2(2.0)).abs() < 1e-12);
        assert_eq!(a.angle_from(a), 0.0);
    }

    #[test]
    fn an_aligned_camera_maps_straight_through() {
        // RA along camera x, Dec along camera y, both "even"
        let t = MountTransform::new(cal(0.0, PI / 2.0));
        assert!(t.y_angle_error().abs() < 1e-12);
        assert!(close(
            t.camera_to_mount(Point::new(2.0, 0.0)),
            Point::new(2.0, 0.0)
        ));
        assert!(close(
            t.camera_to_mount(Point::new(0.0, 3.0)),
            Point::new(0.0, 3.0)
        ));
    }

    #[test]
    fn a_rotated_camera_is_rotated_back() {
        let a = 0.6;
        let t = MountTransform::new(cal(a, a + PI / 2.0));
        let along_ra = Point::new(a.cos() * 5.0, a.sin() * 5.0);
        assert!(close(t.camera_to_mount(along_ra), Point::new(5.0, 0.0)));
    }

    #[test]
    fn the_transforms_invert_each_other_for_perpendicular_axes() {
        for (xa, ya) in [
            (0.3, 0.3 + PI / 2.0),
            (0.3, 0.3 - PI / 2.0),
            (-2.5, -2.5 + PI / 2.0),
        ] {
            let t = MountTransform::new(cal(xa, ya));
            for p in [
                Point::new(1.0, 0.0),
                Point::new(-2.0, 3.5),
                Point::new(0.1, -7.0),
            ] {
                let back = t.mount_to_camera(t.camera_to_mount(p));
                assert!(close(back, p), "{xa} {ya} {p:?} -> {back:?}");
            }
        }
    }

    #[test]
    fn a_flip_turns_ra_and_reverses_dec_parity() {
        let mut t = MountTransform::new(cal(0.2, 0.2 + PI / 2.0));
        t.flip(false);
        let c = t.calibration();
        assert!((c.x_angle - norm_angle(0.2 + PI)).abs() < 1e-12);
        assert!((c.y_angle - (0.2 + PI / 2.0)).abs() < 1e-12);
        assert_eq!(c.pier_side, PierSide::West);
        assert_eq!(c.dec_parity, GuideParity::Odd);

        let mut t = MountTransform::new(cal(0.2, 0.2 + PI / 2.0));
        t.flip(true);
        let c = t.calibration();
        assert!((c.y_angle - norm_angle(0.2 + 3.0 * PI / 2.0)).abs() < 1e-12);
        assert_eq!(c.dec_parity, GuideParity::Even);
    }

    #[test]
    fn pointing_on_the_other_side_flips() {
        let mut t = MountTransform::new(cal(0.2, 0.2 + PI / 2.0));
        let p = Pointing {
            declination: Some(0.3),
            pier_side: PierSide::West,
            ..Pointing::default()
        };
        assert!(t.adjust_for_pointing(&p, true, false).is_empty());
        assert_eq!(t.calibration().pier_side, PierSide::West);
    }

    #[test]
    fn the_ra_rate_follows_declination() {
        let mut t = MountTransform::new(cal(0.0, PI / 2.0));
        let p = Pointing {
            declination: Some(1.0),
            pier_side: PierSide::East,
            ..Pointing::default()
        };
        t.adjust_for_pointing(&p, true, false);
        let expected = 0.002 / 0.3_f64.cos() * 1.0_f64.cos();
        assert!((t.x_rate() - expected).abs() < 1e-15);
        // the stored calibration keeps the measured rate
        assert_eq!(t.calibration().x_rate, 0.002);

        // without compensation the measured rate is used
        t.adjust_for_pointing(&p, false, false);
        assert_eq!(t.x_rate(), 0.002);
    }

    #[test]
    fn no_dec_compensation_far_from_the_equator() {
        let mut c = cal(0.0, PI / 2.0);
        c.declination = Some(70.0_f64.to_radians());
        let mut t = MountTransform::new(c);
        let p = Pointing {
            declination: Some(0.1),
            pier_side: PierSide::East,
            ..Pointing::default()
        };
        let adv = t.adjust_for_pointing(&p, true, false);
        assert_eq!(adv, vec![PointingAdvisory::CalibrationTooFarFromEquator]);
        assert_eq!(t.x_rate(), 0.002);
    }

    #[test]
    fn a_rotator_turn_turns_both_angles() {
        let mut c = cal(0.2, 0.2 + PI / 2.0);
        c.rotator_angle = Some(10.0);
        let mut t = MountTransform::new(c);
        let p = Pointing {
            pier_side: PierSide::East,
            rotator_angle: Some(40.0),
            ..Pointing::default()
        };
        t.adjust_for_pointing(&p, true, false);
        let d = 30.0_f64.to_radians();
        assert!((t.calibration().x_angle - (0.2 - d)).abs() < 1e-12);
        assert!((t.calibration().y_angle - (0.2 + PI / 2.0 - d)).abs() < 1e-12);
        assert_eq!(t.calibration().rotator_angle, Some(40.0));
    }

    #[test]
    fn binning_changes_the_rates_and_maybe_the_scale() {
        // 1 -> 2: PHD2 calls the scale changed
        let mut t = MountTransform::new(cal(0.0, PI / 2.0));
        let p = Pointing {
            pier_side: PierSide::East,
            binning: 2,
            ..Pointing::default()
        };
        let adv = t.adjust_for_pointing(&p, true, false);
        assert_eq!(adv, vec![PointingAdvisory::ImageScaleChanged]);
        assert_eq!(t.calibration().x_rate, 0.001);

        // 2 -> 3: the integer division hides the change
        let mut c = cal(0.0, PI / 2.0);
        c.binning = 2;
        let mut t = MountTransform::new(c);
        let p = Pointing {
            pier_side: PierSide::East,
            binning: 3,
            ..Pointing::default()
        };
        let adv = t.adjust_for_pointing(&p, true, false);
        assert!(!adv.contains(&PointingAdvisory::ImageScaleChanged));
        assert!((t.calibration().x_rate - 0.002 * 2.0 / 3.0).abs() < 1e-15);
    }

    #[test]
    fn pulses_follow_phd2_directions_and_rounding() {
        let t = MountTransform::new(cal(0.0, PI / 2.0));
        let (ra, dec) = t.pulses(Point::new(1.0, -0.0015));
        assert_eq!((ra.direction, ra.duration_ms), (Direction::West, 500));
        assert_eq!((dec.direction, dec.duration_ms), (Direction::North, 1));
        assert_eq!(round_half_up(500.5), 501);
        assert_eq!(round_half_up(2.5), 3);
        assert_eq!(round_half_up(0.49), 0);
        let (ra, dec) = t.pulses(Point::new(-0.5, 0.3));
        assert_eq!((ra.direction, ra.duration_ms), (Direction::East, 250));
        assert_eq!((dec.direction, dec.duration_ms), (Direction::South, 100));
        // zero goes East and North, with no length
        let (ra, dec) = t.pulses(Point::new(0.0, 0.0));
        assert_eq!((ra.direction, ra.duration_ms), (Direction::East, 0));
        assert_eq!((dec.direction, dec.duration_ms), (Direction::North, 0));
    }

    #[test]
    fn orthogonality_error_is_distance_from_ninety_degrees() {
        let c = cal(0.0, 100.0_f64.to_radians());
        assert!((c.orthogonality_error() - 10.0).abs() < 1e-9);
        let c = cal(0.0, -80.0_f64.to_radians());
        assert!((c.orthogonality_error() - 10.0).abs() < 1e-9);
    }
}
