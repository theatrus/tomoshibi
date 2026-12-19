//! Calibration end to end on synthetic frames: a synthetic mount moves the
//! star, each frame is rendered and measured, and the calibrator steers
//! the mount. The recovered angles and rates are checked against the
//! mount's true ones, and the result is used to guide the star home.

use std::f64::consts::PI;

use tomoshibi::calibration::{
    Action, CalibrationAdvisory, CalibrationFailure, CalibrationIssue, CalibrationResult,
    CalibrationSettings, Calibrator, Coordinates, DecGuideMode, sanity_check,
};
use tomoshibi::guide_log::CalibrationStep;
use tomoshibi::star::{self, DEFAULT_MAX_HFD, DEFAULT_MIN_HFD, DEFAULT_SEARCH_REGION};
use tomoshibi::transform::{GuideParity, MountTransform, PierSide, Point, Pointing, norm_angle};
use tomoshibi::{Direction, FindMode, FindResult, GuideFrame};
use tomoshibi_synth::mount::{GuideDirection, MountParams, Side, SyntheticMount};
use tomoshibi_synth::{Scene, StarSpec};

const W: usize = 200;
const H: usize = 200;
const HOME: (f64, f64) = (100.0, 100.0);
const EXPOSURE_MS: u64 = 1000;
const RA0: f64 = 6.0;
const DEC0: f64 = 20.0;

/// A rig: the synthetic mount and a camera looking through it.
struct Rig {
    mount: SyntheticMount,
    frame_seed: u64,
    /// Where the star was last measured, to search around.
    last: (i32, i32),
}

impl Rig {
    fn new(params: MountParams, seed: u64) -> Self {
        Self {
            mount: SyntheticMount::new(params, seed),
            frame_seed: seed.wrapping_mul(1000),
            last: (HOME.0 as i32, HOME.1 as i32),
        }
    }

    /// Exposes a frame and measures the star.
    fn expose(&mut self) -> Point {
        self.mount.wait(EXPOSURE_MS);
        let (dx, dy) = self.mount.star_offset();
        let scene = Scene::new(W, H, 800.0)
            .with_noise(8.0, 1.0)
            .with_star(StarSpec {
                x: HOME.0 + dx,
                y: HOME.1 + dy,
                flux: 40_000.0,
                sigma: 1.6,
            });
        self.frame_seed += 1;
        let frame = GuideFrame::new(W, H, scene.render(self.frame_seed)).unwrap();
        let s = star::find(
            &frame,
            DEFAULT_SEARCH_REGION,
            self.last.0,
            self.last.1,
            FindMode::Centroid,
            DEFAULT_MIN_HFD,
            DEFAULT_MAX_HFD,
            0,
        );
        assert_eq!(s.result, FindResult::Ok, "lost the star at {:?}", (dx, dy));
        self.last = (s.x.round() as i32, s.y.round() as i32);
        Point::new(s.x, s.y)
    }

    fn pulse(&mut self, direction: Direction, ms: i32) {
        let d = match direction {
            Direction::North => GuideDirection::North,
            Direction::South => GuideDirection::South,
            Direction::East => GuideDirection::East,
            Direction::West => GuideDirection::West,
        };
        self.mount.pulse(d, ms.max(0) as u32);
    }

    fn coordinates(&self) -> Coordinates {
        let (ra, dec) = self.mount.coordinates(RA0, DEC0);
        Coordinates { ra, dec }
    }

    fn pointing(&self) -> Pointing {
        let p = self.mount.params();
        Pointing {
            declination: Some(p.declination.to_radians()),
            right_ascension: None,
            pier_side: match p.side {
                Side::East => PierSide::East,
                Side::West => PierSide::West,
            },
            rotator_angle: None,
            binning: 1,
        }
    }

    /// Runs a calibration to its end.
    fn calibrate(
        &mut self,
        settings: CalibrationSettings,
    ) -> (Result<CalibrationResult, CalibrationFailure>, usize) {
        let (result, frames, _) = self.calibrate_logged(settings);
        (result, frames)
    }

    /// Runs a calibration to its end, keeping its log.
    fn calibrate_logged(
        &mut self,
        settings: CalibrationSettings,
    ) -> (
        Result<CalibrationResult, CalibrationFailure>,
        usize,
        Vec<CalibrationStep>,
    ) {
        let start = self.expose();
        let mut cal = Calibrator::new(settings, start);
        let mut location = start;
        for frames in 1..1000 {
            let coords = self.coordinates();
            let pointing = self.pointing();
            match cal.update(location, Some(coords), &pointing) {
                Action::Pulse {
                    direction,
                    duration_ms,
                } => self.pulse(direction, duration_ms),
                Action::Complete(result) => return (Ok(*result), frames, cal.log().to_vec()),
                Action::Failed(why) => return (Err(why), frames, cal.log().to_vec()),
            }
            location = self.expose();
        }
        panic!("calibration did not end");
    }
}

fn expected_rates(p: &MountParams) -> (f64, f64) {
    let ra = p.guide_rate * p.declination.to_radians().cos() / p.image_scale / 1000.0;
    let dec = p.guide_rate * p.dec_rate_factor / p.image_scale / 1000.0;
    (ra, dec)
}

fn angle_error_deg(a: f64, b: f64) -> f64 {
    norm_angle(a - b).abs().to_degrees()
}

fn assert_calibration(result: &CalibrationResult, p: &MountParams, angle_tol: f64, rate_tol: f64) {
    let c = &result.calibration;
    let theta = p.camera_angle.to_radians();
    // calibration measures RA from the end of the West moves back to the
    // start, so it points East
    let xa = angle_error_deg(c.x_angle, theta + PI);
    let ya = angle_error_deg(c.y_angle, theta + PI / 2.0 + p.dec_skew.to_radians());
    assert!(xa < angle_tol, "x angle off by {xa} deg");
    assert!(ya < angle_tol, "y angle off by {ya} deg");
    let (ra, dec) = expected_rates(p);
    let re = (c.x_rate / ra - 1.0).abs();
    let de = (c.y_rate / dec - 1.0).abs();
    assert!(re < rate_tol, "RA rate off by {:.1}%", re * 100.0);
    assert!(de < rate_tol, "Dec rate off by {:.1}%", de * 100.0);
}

/// Guides the star back to `lock` with the calibration: the offset is the
/// star less the lock position, turned into mount distances and pulses as
/// PHD2 does, without a guide algorithm.
fn guide_home(rig: &mut Rig, t: &MountTransform, lock: Point, steps: usize) -> f64 {
    let mut star = rig.expose();
    for _ in 0..steps {
        let mount = t.camera_to_mount(star - lock);
        let (ra, dec) = t.pulses(mount);
        rig.pulse(ra.direction, ra.duration_ms);
        rig.pulse(dec.direction, dec.duration_ms);
        star = rig.expose();
    }
    star.distance(lock)
}

#[test]
fn calibrates_an_ideal_mount() {
    let p = MountParams {
        camera_angle: 30.0,
        declination: 20.0,
        ..MountParams::default()
    };
    let mut rig = Rig::new(p, 1);
    let (result, frames) = rig.calibrate(CalibrationSettings::default());
    let result = result.expect("calibration failed");
    assert_calibration(&result, &p, 1.0, 0.03);

    let c = &result.calibration;
    assert_eq!(c.ra_parity, GuideParity::Even);
    assert_eq!(c.dec_parity, GuideParity::Even);
    assert_eq!(c.pier_side, PierSide::East);
    assert!(result.advisories.is_empty(), "{:?}", result.advisories);
    assert_eq!(
        sanity_check(c, &result.details, None, true),
        CalibrationIssue::None
    );
    // 25 px at 5 px * cos(20) per 750 ms step on RA, 3.75 px on Dec
    assert_eq!(result.details.ra_step_count, 8);
    assert_eq!(result.details.dec_step_count, 7);
    assert!(frames < 40, "{frames} frames");

    // East and South bring the star back near the start
    let back = rig.expose().distance(Point::new(HOME.0, HOME.1));
    assert!(back < 2.5, "ended {back} px from home");
}

#[test]
fn the_calibration_guides_the_star_home() {
    let p = MountParams {
        camera_angle: -70.0,
        declination: 35.0,
        ..MountParams::default()
    };
    let mut rig = Rig::new(p, 2);
    let (result, _) = rig.calibrate(CalibrationSettings::default());
    let t = result.unwrap().transform();
    let lock = rig.expose();

    // push the star off in a direction the guider has not seen
    rig.pulse(Direction::West, 900);
    rig.pulse(Direction::South, 1300);
    assert!(rig.expose().distance(lock) > 5.0);

    let miss = guide_home(&mut rig, &t, lock, 2);
    assert!(miss < 0.3, "{miss} px from the lock position");
}

#[test]
fn calibrates_through_drift_periodic_error_and_seeing() {
    let p = MountParams {
        camera_angle: 152.0,
        declination: -15.0,
        ra_drift: 0.05,
        dec_drift: -0.03,
        pe_amplitude: 4.0,
        pe_period: 480.0,
        seeing: 0.8,
        ..MountParams::default()
    };
    for seed in 10..15 {
        let mut rig = Rig::new(p, seed);
        let (result, _) = rig.calibrate(CalibrationSettings::default());
        let result = result.expect("calibration failed");
        assert_calibration(&result, &p, 4.0, 0.12);
    }
}

#[test]
fn clears_dec_backlash_before_measuring() {
    let p = MountParams {
        camera_angle: 10.0,
        dec_backlash: 15.0, // 10 px of slack
        ..MountParams::default()
    };
    let mut rig = Rig::new(p, 3);
    let (result, _, log) = rig.calibrate_logged(CalibrationSettings::default());
    let result = result.expect("calibration failed");
    // the rate is measured after the slack is gone
    assert_calibration(&result, &p, 1.5, 0.05);
    let clearing = log.iter().filter(|s| s.direction == "Backlash").count();
    // the first pulse only takes up slack, then three good moves
    assert!(clearing >= 4, "{clearing} clearing steps");

    // without slack, three moves are enough
    let p = MountParams {
        dec_backlash: 0.0,
        ..p
    };
    let mut rig = Rig::new(p, 3);
    let (_, _, log) = rig.calibrate_logged(CalibrationSettings::default());
    let quick = log.iter().filter(|s| s.direction == "Backlash").count();
    assert!(quick < clearing, "{quick} vs {clearing}");
}

#[test]
fn large_backlash_shows_as_little_south_movement() {
    let p = MountParams {
        camera_angle: 10.0,
        dec_backlash: 60.0, // 40 px, more than the North moves
        ..MountParams::default()
    };
    let mut rig = Rig::new(p, 4);
    let (result, _) = rig.calibrate(CalibrationSettings::default());
    let result = result.expect("calibration failed");
    assert!(
        result
            .advisories
            .contains(&CalibrationAdvisory::LittleSouthMovement),
        "{:?}",
        result.advisories
    );
}

#[test]
fn reversed_dec_wiring_gives_odd_parity() {
    let p = MountParams {
        camera_angle: 45.0,
        dec_reversed: true,
        ..MountParams::default()
    };
    let mut rig = Rig::new(p, 5);
    let (result, _) = rig.calibrate(CalibrationSettings::default());
    let c = result.expect("calibration failed").calibration;
    assert_eq!(c.ra_parity, GuideParity::Even);
    assert_eq!(c.dec_parity, GuideParity::Odd);
    // North now moves the star the other way
    assert!(angle_error_deg(c.y_angle, (45.0_f64 - 90.0).to_radians()) < 1.0);
}

#[test]
fn reversed_ra_wiring_gives_odd_parity_and_still_guides() {
    let p = MountParams {
        camera_angle: 45.0,
        ra_reversed: true,
        ..MountParams::default()
    };
    let mut rig = Rig::new(p, 6);
    let (result, _) = rig.calibrate(CalibrationSettings::default());
    let result = result.expect("calibration failed");
    assert_eq!(result.calibration.ra_parity, GuideParity::Odd);
    let t = result.transform();
    let lock = rig.expose();
    rig.pulse(Direction::East, 1200);
    rig.pulse(Direction::North, 600);
    let miss = guide_home(&mut rig, &t, lock, 2);
    assert!(miss < 0.3, "{miss} px from the lock position");
}

#[test]
fn a_dead_dec_axis_fails_backlash_clearing() {
    let p = MountParams {
        dec_rate_factor: 0.0,
        ..MountParams::default()
    };
    let mut rig = Rig::new(p, 7);
    let (result, frames) = rig.calibrate(CalibrationSettings::default());
    assert_eq!(result.unwrap_err(), CalibrationFailure::BacklashNotCleared);
    // PHD2 tries for 60 s of pulses: 80 at 750 ms
    assert!(frames > 80, "{frames} frames");
}

#[test]
fn a_dead_ra_axis_fails() {
    let p = MountParams {
        guide_rate: 0.0,
        ..MountParams::default()
    };
    let mut rig = Rig::new(p, 8);
    let (result, frames) = rig.calibrate(CalibrationSettings::default());
    assert_eq!(result.unwrap_err(), CalibrationFailure::RaDidNotMove);
    // PHD2 checks the count before adding to it, so 61 pulses go out and
    // the 62nd frame fails
    assert_eq!(frames, 62);
}

#[test]
fn skips_dec_when_dec_guiding_is_off() {
    let p = MountParams {
        camera_angle: 20.0,
        ..MountParams::default()
    };
    let mut rig = Rig::new(p, 9);
    let settings = CalibrationSettings {
        dec_guide_mode: DecGuideMode::None,
        ..CalibrationSettings::default()
    };
    let (result, _) = rig.calibrate(settings);
    let result = result.expect("calibration failed");
    let c = &result.calibration;
    assert!(!c.has_dec());
    assert_eq!(result.details.dec_step_count, 0);
    assert!(angle_error_deg(c.y_angle, c.x_angle + PI / 2.0) < 1e-9);
    assert_eq!(
        sanity_check(c, &result.details, None, true),
        CalibrationIssue::None
    );
}

#[test]
fn skewed_axes_fail_the_orthogonality_check() {
    let p = MountParams {
        camera_angle: 0.0,
        dec_skew: 20.0,
        ..MountParams::default()
    };
    let mut rig = Rig::new(p, 11);
    let (result, _) = rig.calibrate(CalibrationSettings::default());
    let result = result.expect("calibration failed");
    assert_calibration(&result, &p, 1.5, 0.05);
    assert_eq!(
        sanity_check(&result.calibration, &result.details, None, true),
        CalibrationIssue::Orthogonality
    );

    // assuming perpendicular axes snaps Dec to a quarter turn from RA
    let mut rig = Rig::new(p, 11);
    let settings = CalibrationSettings {
        assume_orthogonal: true,
        ..CalibrationSettings::default()
    };
    let (result, _) = rig.calibrate(settings);
    let c = result.expect("calibration failed").calibration;
    assert!(c.orthogonality_error() < 1e-9);
}

#[test]
fn a_meridian_flip_keeps_guiding_without_recalibrating() {
    let p = MountParams {
        camera_angle: 25.0,
        declination: 10.0,
        ..MountParams::default()
    };
    let mut rig = Rig::new(p, 12);
    let (result, _) = rig.calibrate(CalibrationSettings::default());
    let mut t = result.unwrap().transform();

    rig.mount.flip();
    let advisories = t.adjust_for_pointing(&rig.pointing(), true, false);
    assert!(advisories.is_empty(), "{advisories:?}");
    assert_eq!(t.calibration().pier_side, PierSide::West);

    let lock = rig.expose();
    rig.pulse(Direction::West, 1000);
    rig.pulse(Direction::North, 1000);
    assert!(rig.expose().distance(lock) > 5.0);
    let miss = guide_home(&mut rig, &t, lock, 2);
    assert!(miss < 0.3, "{miss} px from the lock position");
}

#[test]
fn dec_compensation_carries_a_calibration_to_another_declination() {
    let p = MountParams {
        camera_angle: 60.0,
        declination: 0.0,
        ..MountParams::default()
    };
    let mut rig = Rig::new(p, 13);
    let (result, _) = rig.calibrate(CalibrationSettings::default());
    let mut t = result.unwrap().transform();

    // slew to Dec 50: RA moves shrink by cos(50)
    let p = MountParams {
        declination: 50.0,
        ..p
    };
    let mut rig = Rig::new(p, 14);
    t.adjust_for_pointing(&rig.pointing(), true, false);
    let (ra, _) = expected_rates(&p);
    assert!((t.x_rate() / ra - 1.0).abs() < 0.03);

    let lock = rig.expose();
    rig.pulse(Direction::East, 2000);
    let miss = guide_home(&mut rig, &t, lock, 2);
    assert!(miss < 0.3, "{miss} px from the lock position");
}
