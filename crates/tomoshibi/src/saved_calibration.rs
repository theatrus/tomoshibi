// Ported in part from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/mount.cpp (what Mount::SetCalibration and SaveCalibrationDetails
// store, and the guide speed and pixel size checks of
// AdjustCalibrationForScopePointing), src/myframe.cpp (load_calibration)
// and src/guider.cpp (CheckCalibrationAutoLoad), at commit 9174a18.
//
// mount.cpp, guider.cpp:
// Created by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// myframe.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// Refactored by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! A calibration kept between sessions, as PHD2 keeps the last one in its
//! profile and restores it when the equipment connects.
//!
//! The record holds what PHD2 stores: the calibration itself, with its
//! declination, pier side, rotator angle, binning and parities; what was
//! measured on the way; the sanity check's verdict; and when and where it
//! was first made. Restoring it puts the calibration back on the guide
//! mount. When guiding starts, the mount adjusts it for where the scope
//! points (a meridian flip, a rotator turn, binning, declination), as with
//! a fresh one; [`SavedCalibration::refresh`] then stores the adjusted
//! calibration, as PHD2 stores each change.
//!
//! Differences from PHD2:
//!
//! - The record is a value the caller stores, serialisable with the
//!   `serde` feature; PHD2 writes it to its profile.
//! - The guide speed and pixel size checks are made when the calibration
//!   is restored, and come back as advisories. PHD2 makes them each time
//!   guiding starts and shows alerts.

use crate::calibration::{CalibrationDetails, CalibrationIssue, CalibrationResult};
use crate::mount::GuideMount;
use crate::transform::{Calibration, PierSide};

/// A calibration as stored between sessions.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SavedCalibration {
    pub calibration: Calibration,
    pub details: CalibrationDetails,
    pub issue: CalibrationIssue,
    /// When the calibration was last stored, as the caller writes it.
    pub timestamp: String,
    /// When it was made, before any flip or adjustment.
    pub original_timestamp: String,
    /// The pier side and binning it was made with.
    pub original_pier_side: PierSide,
    pub original_binning: u16,
    /// The guide scope's focal length then; zero for unknown.
    pub focal_length_mm: u32,
}

/// Something found when restoring a calibration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RestoreAdvisory {
    /// A guide speed differs by more than 5% from the one the calibration
    /// was made with. Recalibrate, or set the speeds back. The speeds are
    /// in the units the calibration settings use.
    GuideSpeedsChanged {
        calibrated: (f64, f64),
        current: (f64, f64),
    },
    /// The camera reports a pixel size 1 um or more from the profile's.
    /// PHD2 takes the camera's and recalibrates.
    PixelSizeChanged { profile_um: f64, camera_um: f64 },
    /// The calibration has no pier side, so a meridian flip cannot be
    /// corrected for. Recalibrate.
    NoPierSide,
}

/// What the restore checks compare with.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RestoreContext {
    /// The mount's guide speeds now, if it reports them.
    pub guide_speeds: Option<(f64, f64)>,
    /// The pixel size the profile gives, and the one the camera reports.
    pub profile_pixel_size_um: Option<f64>,
    pub camera_pixel_size_um: Option<f64>,
    /// Whether the mount reports its pier side.
    pub pier_side_known: bool,
}

impl SavedCalibration {
    /// A record of a calibration just finished.
    pub fn new(
        result: &CalibrationResult,
        issue: CalibrationIssue,
        when: &str,
        focal_length_mm: u32,
    ) -> Self {
        Self {
            calibration: result.calibration,
            details: result.details.clone(),
            issue,
            timestamp: when.to_owned(),
            original_timestamp: when.to_owned(),
            original_pier_side: result.calibration.pier_side,
            original_binning: result.calibration.binning,
            focal_length_mm,
        }
    }

    /// PHD2's restore checks, of what may have changed since the
    /// calibration was made.
    pub fn check(&self, ctx: &RestoreContext) -> Vec<RestoreAdvisory> {
        let mut out = Vec::new();
        if let (Some(cal), Some(cur)) = (self.details.guide_speeds, ctx.guide_speeds)
            && cal.0 > 0.0
            && cal.1 > 0.0
            && ((1.0 - cur.0 / cal.0).abs() > 0.05 || (1.0 - cur.1 / cal.1).abs() > 0.05)
        {
            out.push(RestoreAdvisory::GuideSpeedsChanged {
                calibrated: cal,
                current: cur,
            });
        }
        if let (Some(p), Some(c)) = (ctx.profile_pixel_size_um, ctx.camera_pixel_size_um)
            && (c - p).abs() >= 1.0
        {
            out.push(RestoreAdvisory::PixelSizeChanged {
                profile_um: p,
                camera_um: c,
            });
        }
        if ctx.pier_side_known && self.calibration.pier_side == PierSide::Unknown {
            out.push(RestoreAdvisory::NoPierSide);
        }
        out
    }

    /// Puts the calibration back on the guide mount, with the checks'
    /// findings. A pixel size change, which PHD2 answers by clearing the
    /// calibration, leaves the mount uncalibrated.
    pub fn restore(&self, mount: &mut GuideMount, ctx: &RestoreContext) -> Vec<RestoreAdvisory> {
        let advisories = self.check(ctx);
        if advisories
            .iter()
            .any(|a| matches!(a, RestoreAdvisory::PixelSizeChanged { .. }))
        {
            mount.clear_calibration();
        } else {
            mount.set_calibration(self.calibration);
        }
        advisories
    }

    /// Stores the mount's calibration if it changed, as after a flip or a
    /// binning or rotator adjustment. Whether it changed. PHD2 never
    /// stores the declination adjustment of the RA rate, which the mount
    /// keeps apart.
    pub fn refresh(&mut self, mount: &GuideMount, when: &str) -> bool {
        match mount.transform() {
            Some(t) if *t.calibration() != self.calibration => {
                self.calibration = *t.calibration();
                self.timestamp = when.to_owned();
                true
            }
            _ => false,
        }
    }
}

/// PHD2's choice for a profile that has not yet said whether to restore
/// calibrations: yes when the mount reports where it points, since only
/// then can a restored calibration be adjusted for a flip or a new
/// declination.
pub fn default_auto_restore(mount_reports_position: bool) -> bool {
    mount_reports_position
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::GuideMountSettings;
    use crate::transform::GuideParity;

    fn result() -> CalibrationResult {
        CalibrationResult {
            calibration: Calibration {
                x_rate: 0.005,
                y_rate: 0.0048,
                x_angle: 0.3,
                y_angle: 0.3 + std::f64::consts::FRAC_PI_2,
                declination: Some(0.1),
                pier_side: PierSide::East,
                rotator_angle: None,
                binning: 1,
                ra_parity: GuideParity::Even,
                dec_parity: GuideParity::Even,
            },
            details: CalibrationDetails {
                guide_speeds: Some((0.5, 0.5)),
                ..CalibrationDetails::default()
            },
            advisories: Vec::new(),
        }
    }

    #[test]
    fn restore_puts_the_calibration_back() {
        let saved =
            SavedCalibration::new(&result(), CalibrationIssue::None, "2026-12-19 02:00", 240);
        let mut mount = GuideMount::new(GuideMountSettings::default());
        let ctx = RestoreContext {
            guide_speeds: Some((0.51, 0.5)),
            pier_side_known: true,
            ..RestoreContext::default()
        };
        assert!(saved.restore(&mut mount, &ctx).is_empty());
        assert_eq!(mount.transform().unwrap().calibration(), &saved.calibration);
    }

    #[test]
    fn the_checks_catch_changed_speeds_and_pixels() {
        let mut saved = SavedCalibration::new(&result(), CalibrationIssue::None, "t", 240);
        let ctx = RestoreContext {
            guide_speeds: Some((0.9, 0.9)),
            profile_pixel_size_um: Some(3.75),
            camera_pixel_size_um: Some(5.2),
            pier_side_known: true,
        };
        let adv = saved.check(&ctx);
        assert_eq!(adv.len(), 2, "{adv:?}");
        let mut mount = GuideMount::new(GuideMountSettings::default());
        saved.restore(&mut mount, &ctx);
        assert!(!mount.is_calibrated());
        saved.calibration.pier_side = PierSide::Unknown;
        assert_eq!(
            saved.check(&RestoreContext {
                pier_side_known: true,
                ..RestoreContext::default()
            }),
            vec![RestoreAdvisory::NoPierSide]
        );
    }

    #[test]
    fn refresh_stores_a_flip_and_keeps_the_original() {
        let mut saved = SavedCalibration::new(&result(), CalibrationIssue::None, "first", 240);
        let mut mount = GuideMount::new(GuideMountSettings::default());
        saved.restore(&mut mount, &RestoreContext::default());
        assert!(!saved.refresh(&mount, "second"));
        assert!(mount.flip_calibration());
        assert!(saved.refresh(&mount, "third"));
        assert_eq!(saved.calibration.pier_side, PierSide::West);
        assert_eq!(saved.timestamp, "third");
        assert_eq!(saved.original_timestamp, "first");
        assert_eq!(saved.original_pier_side, PierSide::East);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn the_record_round_trips_through_json() {
        let saved = SavedCalibration::new(&result(), CalibrationIssue::Steps, "t", 240);
        let json = serde_json::to_string(&saved).unwrap();
        let back: SavedCalibration = serde_json::from_str(&json).unwrap();
        assert_eq!(back, saved);
    }
}
