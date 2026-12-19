// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/calstep_dialog.cpp (GetCalibrationDistance, GetCalibrationStepSize),
// src/profile_wizard.cpp (WrapUp, SetGuideAlgoParams), src/scope.cpp
// (CheckCalibrationDuration, ValidGuideRates), src/advanced_dialog.cpp
// (PercentChange) and src/calibration_assistant.cpp (PerformSanityChecks,
// GetCalibPositionRecommendations, ShowExplanationMsg, OnSlew,
// UpdateCurrentPosition, EvaluateCalibration), at commit 9174a18.
//
// calstep_dialog.cpp:
// Created by Bruce Waddington
// Copyright (c) 2013 Bruce Waddington
// All rights reserved.
//
// profile_wizard.cpp:
// Created by Bruce Waddington in collaboration with Andy Galasso
// Copyright (c) 2014 Bruce Waddington
// All rights reserved.
//
// scope.cpp, advanced_dialog.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
//
// calibration_assistant.cpp:
// Created by Bruce Waddington
// Copyright (c) 2023 Bruce Waddington
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! PHD2's help for setting a rig up: the calibration step calculator, the
//! settings its new-profile wizard chooses, and its calibration
//! assistant, which says where to calibrate, checks the calibration
//! settings, and grades a finished calibration.
//!
//! The crate drives no mount, so the slews the calibration assistant would
//! make come back as a [`SlewPlan`] for the caller to carry out.

use std::f64::consts::PI;

use crate::calibration::{CalibrationDetails, CalibrationIssue};
use crate::profile::{AlgorithmConfig, MountClass, RigProfile};
use crate::transform::{Calibration, DEC_COMP_LIMIT, UNCALIBRATED_RATE, norm_angle};

/// The calibration steps PHD2 aims for on each axis.
pub const DEFAULT_STEPS: i32 = 12;
/// The fewest steps the step size allows.
pub const MIN_STEPS: f64 = 6.0;
/// The shortest calibration distance, in pixels.
pub const DEFAULT_DISTANCE: i32 = 25;
/// The guide speed PHD2 assumes, as a multiple of sidereal.
pub const DEFAULT_GUIDE_SPEED: f64 = 0.5;
/// Sidereal seconds per second, for guide rates in degrees per second.
pub const SIDEREAL_SECS_PER_SEC: f64 = 0.9973;

/// A guide rate in degrees per second, as mounts report it, as a multiple
/// of sidereal.
pub fn guide_speed_multiple(rate_deg_per_sec: f64) -> f64 {
    rate_deg_per_sec * 3600.0 / (15.0 * SIDEREAL_SECS_PER_SEC)
}

/// PHD2's check that reported guide rates, in degrees per second, are
/// believable: 0.1 to 1.2 sidereal. A Dec rate of -1 sidereal stands for
/// an RA-only device.
pub fn valid_guide_rates(ra_deg_per_sec: f64, dec_deg_per_sec: f64) -> bool {
    let ra = guide_speed_multiple(ra_deg_per_sec);
    if !(ra > 0.1 && ra < 1.2) {
        return false;
    }
    let dec = guide_speed_multiple(dec_deg_per_sec);
    dec == -1.0 || (0.1..=1.2).contains(&dec)
}

fn pixel_scale(focal_length_mm: u32, pixel_size_um: f64, binning: u32) -> f64 {
    crate::assistant::pixel_scale(pixel_size_um, f64::from(focal_length_mm), binning)
}

/// PHD2's calibration distance: 20 arc-seconds, and at least
/// [`DEFAULT_DISTANCE`] pixels.
pub fn calibration_distance(focal_length_mm: u32, pixel_size_um: f64, binning: u32) -> i32 {
    let scale = pixel_scale(focal_length_mm, pixel_size_um, binning);
    f64::from(DEFAULT_DISTANCE).max(20.0 / scale).ceil() as i32
}

/// PHD2's calibration step size, in milliseconds: the pulse that moves
/// the star `distance` pixels in `desired_steps` steps at the guide speed
/// (a multiple of sidereal), lengthened for declination but never so long
/// that fewer than [`MIN_STEPS`] steps would do, and rounded up to 50 ms.
pub fn calibration_step_ms(
    focal_length_mm: u32,
    pixel_size_um: f64,
    binning: u32,
    guide_speed: f64,
    desired_steps: i32,
    declination_deg: f64,
    distance: i32,
) -> i32 {
    let scale = pixel_scale(focal_length_mm, pixel_size_um, binning);
    // 15 arc-seconds a second is the sidereal rate
    let total = f64::from(distance) * scale / (15.0 * guide_speed);
    let pulse = total / f64::from(desired_steps) * 1000.0;
    let max_pulse = total / MIN_STEPS * 1000.0;
    let pulse = max_pulse.min(pulse / declination_deg.to_radians().cos());
    // too-small pulses can lead to calibration problems
    (pulse / 50.0).ceil() as i32 * 50
}

/// A new profile as PHD2's new-profile wizard makes it, for a rig with
/// this guide scope and camera, its guide speed and whether it has
/// high-resolution encoders.
///
/// The wizard sets the calibration distance and step, and min-move from
/// the image scale. With encoders it guides both axes with Lowpass2,
/// otherwise Hysteresis in RA and ResistSwitch in Dec. It turns on
/// multi-star guiding, and turns off the mass change check below 2"/px.
pub fn new_profile(
    name: &str,
    focal_length_mm: u32,
    pixel_size_um: f64,
    binning: u32,
    guide_speed: f64,
    high_res_encoders: bool,
) -> RigProfile {
    let distance = calibration_distance(focal_length_mm, pixel_size_um, binning);
    let step = calibration_step_ms(
        focal_length_mm,
        pixel_size_um,
        binning,
        guide_speed,
        DEFAULT_STEPS,
        0.0,
        distance,
    );
    let min_move = crate::assistant::smart_default_min_move(
        f64::from(focal_length_mm),
        pixel_size_um,
        binning,
    );
    let (mut x, mut y) = if high_res_encoders {
        (AlgorithmConfig::lowpass2(), AlgorithmConfig::lowpass2())
    } else {
        (
            AlgorithmConfig::hysteresis(),
            AlgorithmConfig::resist_switch(),
        )
    };
    x.set_min_move(min_move);
    y.set_min_move(min_move);
    let mut p = RigProfile {
        name: name.to_string(),
        mount_class: if high_res_encoders {
            MountClass::Encoder
        } else {
            MountClass::Unknown
        },
        focal_length_mm,
        pixel_size_um,
        binning,
        guide_speed,
        calibration_step_ms: step,
        calibration_distance: distance,
        multi_star: true,
        x_algorithm: x,
        y_algorithm: y,
        ..RigProfile::default()
    };
    if pixel_scale(focal_length_mm, pixel_size_um, binning) < 2.0 {
        p.mass_change_threshold = None;
    }
    p
}

/// Changes PHD2 makes to the calibration settings when calibration starts
/// after the binning or the guide speed changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CalibrationAdjustment {
    pub distance: Option<i32>,
    pub step_ms: Option<i32>,
}

/// PHD2's `CheckCalibrationDuration`, run as calibration starts: a new
/// binning can change the calibration distance, and a new binning or an RA
/// guide rate more than 5% from the last calibration's recalculates the
/// step. Rates are in degrees per second, as mounts report them; the step
/// is not checked before the first calibration or without the mount's
/// rates.
pub fn adjust_calibration(
    profile: &RigProfile,
    last_binning: u32,
    last_ra_rate: Option<f64>,
    ra_rate: Option<f64>,
) -> CalibrationAdjustment {
    let mut adj = CalibrationAdjustment::default();
    let binning_change = profile.binning != last_binning;
    let mut distance = profile.calibration_distance;
    if binning_change {
        let new = calibration_distance(
            profile.focal_length_mm,
            profile.pixel_size_um,
            profile.binning,
        );
        if new != distance {
            distance = new;
            adj.distance = Some(new);
        }
    }
    let (Some(rate), Some(last)) = (ra_rate, last_ra_rate) else {
        return adj;
    };
    if last <= 0.0 {
        return adj;
    }
    if !(binning_change || (1.0 - rate / last).abs() > 0.05) {
        return adj;
    }
    adj.step_ms = Some(calibration_step_ms(
        profile.focal_length_mm,
        profile.pixel_size_um,
        profile.binning,
        guide_speed_multiple(rate),
        DEFAULT_STEPS,
        0.0,
        distance,
    ));
    adj
}

/// The calibration assistant's check of the guide speed and step size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupAdvice {
    /// 0.2 sidereal or slower.
    GuideSpeedTooSlow,
    /// Below 0.5 sidereal.
    GuideSpeedBelowRecommended,
    /// The step is more than 30% from the recommended one.
    StepCanBeImproved { recommended_ms: i32 },
}

impl SetupAdvice {
    /// PHD2's wording, with its button named "Recalc".
    pub fn text(&self) -> &'static str {
        match self {
            SetupAdvice::GuideSpeedTooSlow => {
                "Your mount guide speed is too slow for effective calibration and guiding. Use the hand-controller or mount driver to increase the guide speed to at least 0.5x sidereal. Then click the 'Recalc' button so PHD2 can compute a correct calibration step-size."
            }
            SetupAdvice::GuideSpeedBelowRecommended => {
                "Your mount guide speed is below the minimum recommended value of 0.5x sidereal. Use the hand-controller or mount driver to increase the guide speed to at least 0.5x sidereal. Then click the 'Recalc' button so PHD2 can compute a correct calibration step-size."
            }
            SetupAdvice::StepCanBeImproved { .. } => {
                "Your current calibration parameters can be adjusted for more accurate results. Click the 'Recalc' button to restore them to the default values."
            }
        }
    }
}

fn percent_change(old: f64, new: f64) -> f64 {
    if old.abs() < 0.0001 {
        // not meaningful, but avoids dividing by zero
        100.0 * new
    } else {
        100.0 * (1.0 - new / old).abs()
    }
}

/// PHD2's `PerformSanityChecks`: given the mount's guide rates in degrees
/// per second (Dec `None` for an RA-only device) and the declination,
/// whether the guide speed or the profile's calibration step needs
/// attention. Unbelievable rates give no advice.
pub fn check_calibration_setup(
    profile: &RigProfile,
    ra_rate: f64,
    dec_rate: Option<f64>,
    declination_deg: f64,
) -> Option<SetupAdvice> {
    // PHD2 marks an RA-only device with a Dec rate of -1 sidereal
    let ra_only = -15.0 * SIDEREAL_SECS_PER_SEC / 3600.0;
    if !valid_guide_rates(ra_rate, dec_rate.unwrap_or(ra_only)) {
        return None;
    }
    let min_rate = dec_rate.map_or(ra_rate, |d| ra_rate.min(d));
    let speed = guide_speed_multiple(min_rate);
    // ignore rounding that is not meaningful
    if speed < 0.5 && percent_change(speed, 0.5) > 5.0 {
        return Some(if speed <= 0.2 {
            SetupAdvice::GuideSpeedTooSlow
        } else {
            SetupAdvice::GuideSpeedBelowRecommended
        });
    }
    let distance = calibration_distance(
        profile.focal_length_mm,
        profile.pixel_size_um,
        profile.binning,
    );
    let recommended = calibration_step_ms(
        profile.focal_length_mm,
        profile.pixel_size_um,
        profile.binning,
        speed,
        DEFAULT_STEPS,
        declination_deg,
        distance,
    );
    // within 30% is good enough
    ((1.0 - f64::from(profile.calibration_step_ms) / f64::from(recommended)).abs() > 0.3).then_some(
        SetupAdvice::StepCanBeImproved {
            recommended_ms: recommended,
        },
    )
}

/// Where the calibration assistant suggests calibrating.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalibrationTarget {
    /// Degrees of hour angle from the meridian; negative is east.
    pub hour_angle_offset_deg: f64,
    pub declination_deg: f64,
}

/// PHD2's default: 5 degrees from the meridian at Dec 0.
pub const DEFAULT_TARGET: CalibrationTarget = CalibrationTarget {
    hour_angle_offset_deg: 5.0,
    declination_deg: 0.0,
};

/// PHD2's `GetCalibPositionRecommendations`: 5 degrees from the meridian
/// on the side the scope is on now, so there is no meridian flip, at
/// Dec 0, moved toward the pole where the equator is lower than 30
/// degrees. `hour_angle` is in hours.
pub fn recommend_target(hour_angle: f64, latitude: Option<f64>) -> CalibrationTarget {
    let mut offset = 5;
    if hour_angle <= 0.0 {
        offset = -offset;
    }
    // keep out of the weeds at Dec 0
    let mut dec = 0;
    if let Some(lat) = latitude {
        // PHD2 adds a fraction to an integer, which truncates
        if lat >= 0.0 {
            let eq_altitude = 90.0 - lat;
            if eq_altitude < 30.0 {
                dec = (f64::from(dec) + (30.0 - eq_altitude)) as i32;
            }
        } else {
            let eq_altitude = 90.0 + lat;
            if eq_altitude < 30.0 {
                dec = (f64::from(dec) - (30.0 - eq_altitude)) as i32;
            }
        }
    }
    CalibrationTarget {
        hour_angle_offset_deg: f64::from(offset),
        declination_deg: f64::from(dec),
    }
}

/// Why the calibration assistant suggests moving before calibrating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PositionAdvice {
    /// Beyond 80 degrees.
    NearPole,
    /// Beyond 60 degrees, where Dec compensation stops: a recalibration is
    /// needed after slewing to another target.
    RecalibrateAfterSlew,
    /// Beyond 20 degrees.
    CloserToEquator,
}

impl PositionAdvice {
    /// PHD2's wording, without its sentence on slewing.
    pub fn text(&self) -> &'static str {
        match self {
            PositionAdvice::NearPole => "Calibration is likely to fail this close to the pole.",
            PositionAdvice::RecalibrateAfterSlew => {
                "If you calibrate within 30 degrees of the pole, you will need to recalibrate when you slew to a different target."
            }
            PositionAdvice::CloserToEquator => {
                "Calibration will be more accurate with the scope pointing closer to the celestial equator."
            }
        }
    }
}

/// PHD2's `ShowExplanationMsg`: advice for calibrating at this
/// declination, in degrees. PHD2 then asks for the scope within 20 degrees
/// of Dec 0, or as close as the site allows.
pub fn position_advice(declination_deg: f64) -> Option<PositionAdvice> {
    let dec = declination_deg.abs();
    if dec > 80.0 {
        Some(PositionAdvice::NearPole)
    } else if dec > DEC_COMP_LIMIT.to_degrees() {
        Some(PositionAdvice::RecalibrateAfterSlew)
    } else if dec > 20.0 {
        Some(PositionAdvice::CloserToEquator)
    } else {
        None
    }
}

/// The slews to reach a calibration target.
#[derive(Clone, Debug, PartialEq)]
pub struct SlewPlan {
    /// Right ascension in hours and declination in degrees, in order.
    pub slews: Vec<(f64, f64)>,
    /// The target is on the other side of the meridian, so the mount will
    /// flip.
    pub meridian_flip: bool,
}

/// PHD2's `OnSlew`: the right ascension `target`'s hour angle gives at the
/// local sidereal time `lst` (hours), and the slews to get there from the
/// current hour angle (hours) and declination (degrees). When the slew
/// goes south, or the mount flips, PHD2 stops a degree short and finishes
/// with a slew north, which takes up the Dec backlash the way calibration
/// starts.
pub fn slew_plan(
    target: CalibrationTarget,
    lst: f64,
    hour_angle: f64,
    declination_deg: f64,
) -> SlewPlan {
    let offset = target.hour_angle_offset_deg.abs();
    let target_east = target.hour_angle_offset_deg < 0.0;
    let ra = if target_east {
        norm(lst + offset / 15.0, 0.0, 24.0)
    } else {
        norm(lst - offset / 15.0, 0.0, 24.0)
    };
    let now_west = hour_angle >= 0.0;
    let meridian_flip = now_west == target_east;
    let dec = target.declination_deg;
    let slews = if dec <= declination_deg || meridian_flip {
        // the scope slews sky-south in either hemisphere
        vec![(ra, dec - 1.0), (ra, dec)]
    } else {
        vec![(ra, dec)]
    };
    SlewPlan {
        slews,
        meridian_flip,
    }
}

fn norm(val: f64, start: f64, end: f64) -> f64 {
    let range = end - start;
    val - ((val - start) / range).floor() * range
}

/// How the calibration assistant grades a calibration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CalibrationGrade {
    Good,
    /// Usable; guiding goes on with it.
    Acceptable,
    /// Worth redoing, following the recommendations.
    Poor,
}

/// What kept a calibration from being good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GradeReason {
    /// Too few or too many steps.
    Steps,
    /// The axes are more than 5 degrees from perpendicular.
    Orthogonality,
    /// The RA and Dec rates do not differ by the cosine of the declination.
    Rates,
    /// Beyond 60 degrees, where Dec compensation stops.
    SkyLocationDecCompDisabled,
    /// Beyond 20 degrees.
    SkyLocation,
}

impl GradeReason {
    /// PHD2's word for it.
    pub fn text(&self) -> &'static str {
        match self {
            GradeReason::Steps => "Steps",
            GradeReason::Orthogonality => "Orthogonality",
            GradeReason::Rates => "Rates",
            GradeReason::SkyLocationDecCompDisabled => "Sky location (Dec comp disabled)",
            GradeReason::SkyLocation => "Sky location",
        }
    }
}

/// A calibration's grade and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibrationEvaluation {
    pub grade: CalibrationGrade,
    pub reasons: Vec<GradeReason>,
}

impl CalibrationEvaluation {
    /// The grade and reasons, as PHD2 writes them: "Good", or
    /// "Acceptable (Rates, Sky location)".
    pub fn text(&self) -> String {
        let grade = match self.grade {
            CalibrationGrade::Good => "Good",
            CalibrationGrade::Acceptable => "Acceptable",
            CalibrationGrade::Poor => "Poor",
        };
        if self.reasons.is_empty() {
            grade.to_string()
        } else {
            let reasons: Vec<_> = self.reasons.iter().map(GradeReason::text).collect();
            format!("{grade} ({})", reasons.join(", "))
        }
    }
}

/// PHD2's `EvaluateCalibration`, which grades a finished calibration from
/// its steps, the axes' angle, the ratio of the rates and the declination.
/// `issue` is the sanity check's finding on it, from
/// [`calibration::sanity_check`](crate::calibration::sanity_check).
///
/// PHD2 judges a rate ratio acceptable by its distance from 1 rather than
/// from the cosine of the declination: the expected ratio it compares
/// against is a copy that is never set. The port keeps that. An unknown
/// declination grades as poor, as in PHD2, whose stand-in value is far
/// beyond 60 degrees.
pub fn evaluate_calibration(
    cal: &Calibration,
    details: &CalibrationDetails,
    issue: CalibrationIssue,
    dec_comp_enabled: bool,
) -> CalibrationEvaluation {
    const CAL_ALERT_MINSTEPS: usize = 4;
    const CAL_ALERT_ORTHOGONALITY_TOLERANCE: f64 = 12.5;
    const CAL_ALERT_AXISRATES_TOLERANCE: f64 = 0.20;
    // PHD2's stand-in for an unknown declination, in degrees
    const UNKNOWN_DECLINATION: f64 = 997.0;

    let mut reasons = Vec::new();
    // an alert already raised on this calibration
    let mut acceptable = matches!(issue, CalibrationIssue::None | CalibrationIssue::Different);

    // PHD2's expected ratio, never set from the declination
    let shadowed_expected_ratio = 1.0;
    let mut rates_meaningful = false;
    let mut actual_ratio = 1.0;
    if let Some(dec) = cal.declination
        && cal.y_rate != UNCALIBRATED_RATE
        && dec.abs() <= DEC_COMP_LIMIT
        && dec_comp_enabled
    {
        // for mounts whose RA and Dec guide speeds differ
        let speed_ratio = match details.guide_speeds {
            Some((ra, dec_speed)) if ra > 0.0 => dec_speed / ra,
            _ => 1.0,
        };
        actual_ratio = cal.x_rate * speed_ratio / cal.y_rate;
        rates_meaningful = true;
    }

    let ra = details.ra_step_count;
    let dec = details.dec_step_count;
    // not too few, not too many; Dec guiding might be off
    // PHD2 also checks dec > 0 in the first test, which the count of 8
    // already implies
    let mut good = (ra >= 2 * CAL_ALERT_MINSTEPS || dec >= 2 * CAL_ALERT_MINSTEPS)
        && (ra <= 30 || (dec <= 30 && dec > 0));
    if !good {
        reasons.push(GradeReason::Steps);
    }

    // distance from the nearest multiple of 90 degrees
    let non_ortho = (norm_angle(cal.x_angle - cal.y_angle).abs() - PI / 2.0)
        .abs()
        .to_degrees();
    if non_ortho > 5.0 {
        reasons.push(GradeReason::Orthogonality);
        good = false;
        acceptable = acceptable && non_ortho <= CAL_ALERT_ORTHOGONALITY_TOLERANCE;
    }
    let dec_rad = cal.declination.unwrap_or(UNKNOWN_DECLINATION.to_radians());
    if rates_meaningful && (dec_rad.cos() - actual_ratio).abs() > 0.1 {
        reasons.push(GradeReason::Rates);
        good = false;
        acceptable = acceptable
            && (shadowed_expected_ratio - actual_ratio).abs() < CAL_ALERT_AXISRATES_TOLERANCE;
    }
    let dec_deg = cal
        .declination
        .map_or(UNKNOWN_DECLINATION, f64::to_degrees)
        .abs();
    if dec_deg > 60.0 {
        good = false;
        acceptable = false;
        reasons.push(GradeReason::SkyLocationDecCompDisabled);
    } else if dec_deg > 20.0 {
        good = false;
        reasons.push(GradeReason::SkyLocation);
    }

    let grade = if good {
        CalibrationGrade::Good
    } else if acceptable {
        CalibrationGrade::Acceptable
    } else {
        CalibrationGrade::Poor
    };
    CalibrationEvaluation { grade, reasons }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transform::{GuideParity, PierSide};

    #[test]
    fn step_size_follows_phd2s_calculator() {
        // 240 mm, 2.9 um: 2.49"/px, so the 25 px minimum distance
        assert_eq!(calibration_distance(240, 2.9, 1), 25);
        // 25 px * 2.4924"/px / 7.5"/s = 8.308 s; /12 = 692 ms -> 700
        assert_eq!(calibration_step_ms(240, 2.9, 1, 0.5, 12, 0.0, 25), 700);
        // at Dec 60 it doubles, but no more than 8.308 s / 6 = 1385 ms
        assert_eq!(calibration_step_ms(240, 2.9, 1, 0.5, 12, 60.0, 25), 1400);
        assert_eq!(calibration_step_ms(240, 2.9, 1, 0.5, 12, 70.0, 25), 1400);
        // a long guide scope: 20" is more than 25 px
        // 1000 mm, 3.76 um: 0.7756"/px; 20 / 0.7756 = 25.8 -> 26
        assert_eq!(calibration_distance(1000, 3.76, 1), 26);
        // binned 2x2 halves the distance in pixels, back to the minimum
        assert_eq!(calibration_distance(1000, 3.76, 2), 25);
    }

    #[test]
    fn the_wizard_profile_matches_phd2s() {
        let p = new_profile("Test", 240, 2.9, 1, 0.5, false);
        assert_eq!(p.calibration_distance, 25);
        assert_eq!(p.calibration_step_ms, 700);
        assert!(p.multi_star);
        // 2.49"/px keeps the mass change check
        assert!(p.mass_change_threshold.is_some());
        let mm = (0.1515 + 0.1548 / p.pixel_scale().unwrap()).max(0.15);
        assert_eq!(p.x_algorithm.min_move(), Some(mm));
        assert_eq!(p.y_algorithm.min_move(), Some(mm));
        assert!(matches!(p.x_algorithm, AlgorithmConfig::Hysteresis { .. }));
        assert!(matches!(
            p.y_algorithm,
            AlgorithmConfig::ResistSwitch { .. }
        ));

        let p = new_profile("Encoders", 1000, 3.76, 1, 0.5, true);
        assert!(p.mass_change_threshold.is_none());
        assert!(matches!(p.x_algorithm, AlgorithmConfig::Lowpass2 { .. }));
        assert!(matches!(p.y_algorithm, AlgorithmConfig::Lowpass2 { .. }));
        assert_eq!(p.mount_class, MountClass::Encoder);
    }

    /// Degrees per second for a multiple of sidereal.
    fn rate(x: f64) -> f64 {
        x * 15.0 * SIDEREAL_SECS_PER_SEC / 3600.0
    }

    #[test]
    fn the_setup_check_flags_slow_guide_speeds_and_odd_steps() {
        let p = new_profile("Test", 240, 2.9, 1, 0.5, false);
        assert_eq!(
            check_calibration_setup(&p, rate(0.5), Some(rate(0.5)), 0.0),
            None
        );
        // 0.49 is within 5% of 0.5
        assert_eq!(
            check_calibration_setup(&p, rate(0.49), Some(rate(0.49)), 0.0),
            None
        );
        assert_eq!(
            check_calibration_setup(&p, rate(0.4), Some(rate(0.5)), 0.0),
            Some(SetupAdvice::GuideSpeedBelowRecommended)
        );
        assert_eq!(
            check_calibration_setup(&p, rate(0.15), None, 0.0),
            Some(SetupAdvice::GuideSpeedTooSlow)
        );
        // unbelievable rates are ignored
        assert_eq!(check_calibration_setup(&p, rate(2.0), None, 0.0), None);
        // at 0.9x the step should be 400 ms; 700 is 75% off
        assert_eq!(
            check_calibration_setup(&p, rate(0.9), Some(rate(0.9)), 0.0),
            Some(SetupAdvice::StepCanBeImproved {
                recommended_ms: 400
            })
        );
    }

    #[test]
    fn calibration_is_adjusted_after_a_binning_or_speed_change() {
        let p = new_profile("Test", 1000, 3.76, 1, 0.5, false);
        assert_eq!(p.calibration_distance, 26);
        // nothing changed
        assert_eq!(
            adjust_calibration(&p, 1, Some(rate(0.5)), Some(rate(0.5))),
            CalibrationAdjustment::default()
        );
        // no step check before the first calibration
        assert_eq!(
            adjust_calibration(&p, 2, None, Some(rate(0.5))),
            CalibrationAdjustment::default()
        );
        // binning went from 2 to 1: the distance is recomputed (26 was
        // kept, so no change) and so is the step
        let a = adjust_calibration(&p, 2, Some(rate(0.5)), Some(rate(0.5)));
        assert_eq!(a.distance, None);
        assert_eq!(
            a.step_ms,
            Some(calibration_step_ms(1000, 3.76, 1, 0.5, 12, 0.0, 26))
        );
        // a guide speed change of more than 5%
        let a = adjust_calibration(&p, 1, Some(rate(0.5)), Some(rate(0.9)));
        assert_eq!(
            a.step_ms,
            Some(calibration_step_ms(
                1000,
                3.76,
                1,
                guide_speed_multiple(rate(0.9)),
                12,
                0.0,
                26
            ))
        );
    }

    #[test]
    fn the_target_stays_on_this_side_and_above_the_horizon() {
        assert_eq!(recommend_target(1.0, Some(37.0)), DEFAULT_TARGET);
        let east = recommend_target(-0.5, Some(37.0));
        assert_eq!(east.hour_angle_offset_deg, -5.0);
        assert_eq!(east.declination_deg, 0.0);
        // at 70 N the equator is 20 degrees up: move 10 degrees north
        assert_eq!(recommend_target(1.0, Some(70.0)).declination_deg, 10.0);
        // 65.5 S: 5.5 degrees, truncated to 5, south
        assert_eq!(recommend_target(1.0, Some(-65.5)).declination_deg, -5.0);
        // an unknown site keeps Dec 0
        assert_eq!(recommend_target(1.0, None).declination_deg, 0.0);
    }

    #[test]
    fn position_advice_by_declination() {
        assert_eq!(position_advice(10.0), None);
        assert_eq!(
            position_advice(-30.0),
            Some(PositionAdvice::CloserToEquator)
        );
        assert_eq!(
            position_advice(65.0),
            Some(PositionAdvice::RecalibrateAfterSlew)
        );
        assert_eq!(position_advice(85.0), Some(PositionAdvice::NearPole));
    }

    #[test]
    fn slews_finish_northward() {
        // west of the meridian at Dec 40, to 5 degrees west at Dec 0: south,
        // so stop a degree short
        let p = slew_plan(DEFAULT_TARGET, 10.0, 1.0, 40.0);
        assert!(!p.meridian_flip);
        assert_eq!(p.slews.len(), 2);
        assert!((p.slews[0].0 - (10.0 - 5.0 / 15.0)).abs() < 1e-12);
        assert_eq!(p.slews[0].1, -1.0);
        assert_eq!(p.slews[1].1, 0.0);
        // from Dec -20 the slew is north already
        let p = slew_plan(DEFAULT_TARGET, 10.0, 1.0, -20.0);
        assert_eq!(p.slews.len(), 1);
        // east of the meridian with a west target: a flip, two slews
        let p = slew_plan(DEFAULT_TARGET, 0.1, -1.0, -20.0);
        assert!(p.meridian_flip);
        assert_eq!(p.slews.len(), 2);
        // RA wraps
        let east = CalibrationTarget {
            hour_angle_offset_deg: -15.0,
            declination_deg: 0.0,
        };
        let p = slew_plan(east, 23.5, -1.0, -20.0);
        assert!((p.slews[0].0 - 0.5).abs() < 1e-12);
    }

    fn cal(
        x_angle_deg: f64,
        y_angle_deg: f64,
        x_rate: f64,
        y_rate: f64,
        dec: Option<f64>,
    ) -> Calibration {
        Calibration {
            x_rate,
            y_rate,
            x_angle: x_angle_deg.to_radians(),
            y_angle: y_angle_deg.to_radians(),
            declination: dec.map(f64::to_radians),
            pier_side: PierSide::West,
            rotator_angle: None,
            binning: 1,
            ra_parity: GuideParity::Even,
            dec_parity: GuideParity::Even,
        }
    }

    fn details(ra: usize, dec: usize) -> CalibrationDetails {
        CalibrationDetails {
            ra_step_count: ra,
            dec_step_count: dec,
            ..CalibrationDetails::default()
        }
    }

    #[test]
    fn calibrations_are_graded_as_phd2_grades_them() {
        let d = details(12, 12);
        let good = cal(10.0, 100.0, 0.005, 0.005, Some(5.0));
        let e = evaluate_calibration(&good, &d, CalibrationIssue::None, true);
        assert_eq!(e.grade, CalibrationGrade::Good, "{e:?}");
        assert_eq!(e.text(), "Good");

        // 30 degrees: acceptable, for the sky location
        let c = cal(
            10.0,
            100.0,
            0.005 * 30f64.to_radians().cos(),
            0.005,
            Some(30.0),
        );
        let e = evaluate_calibration(&c, &d, CalibrationIssue::None, true);
        assert_eq!(e.text(), "Acceptable (Sky location)");

        // 8 degrees off perpendicular: acceptable; 15: poor
        let c = cal(10.0, 108.0, 0.005, 0.005, Some(0.0));
        assert_eq!(
            evaluate_calibration(&c, &d, CalibrationIssue::None, true).text(),
            "Acceptable (Orthogonality)"
        );
        let c = cal(10.0, 115.0, 0.005, 0.005, Some(0.0));
        assert_eq!(
            evaluate_calibration(&c, &d, CalibrationIssue::None, true).grade,
            CalibrationGrade::Poor
        );

        // too few steps
        let e = evaluate_calibration(&good, &details(6, 6), CalibrationIssue::None, true);
        assert_eq!(e.text(), "Acceptable (Steps)");
        // an alert already raised makes any flaw poor
        let e = evaluate_calibration(&good, &details(6, 6), CalibrationIssue::Steps, true);
        assert_eq!(e.grade, CalibrationGrade::Poor);

        // PHD2 judges an acceptable rate ratio against 1, not cos(dec): at
        // Dec 15 a true ratio of cos(15) = 0.966 is good, while a ratio of
        // 0.85 is 0.116 off cos(15), so not good, and 0.15 from 1, so still
        // acceptable
        let c = cal(10.0, 100.0, 0.0085, 0.01, Some(15.0));
        let e = evaluate_calibration(&c, &d, CalibrationIssue::None, true);
        assert_eq!(e.text(), "Acceptable (Rates)");
        // at 0.75, 0.25 from 1: poor
        let c = cal(10.0, 100.0, 0.0075, 0.01, Some(15.0));
        assert_eq!(
            evaluate_calibration(&c, &d, CalibrationIssue::None, true).grade,
            CalibrationGrade::Poor
        );
        // without Dec compensation the rates are not compared
        assert_eq!(
            evaluate_calibration(&c, &d, CalibrationIssue::None, false).grade,
            CalibrationGrade::Good
        );

        // an unknown declination is poor, as in PHD2
        let c = cal(10.0, 100.0, 0.005, 0.005, None);
        assert_eq!(
            evaluate_calibration(&c, &d, CalibrationIssue::None, true).text(),
            "Poor (Sky location (Dec comp disabled))"
        );
    }
}
