//! Lock position shift and the backlash measurement end to end on
//! synthetic frames.

mod common;
use common::*;

use tomoshibi::backlash::{BacklashMeasurementResult, MeasurementQuality};
use tomoshibi::guider::{LockShift, ShiftUnits};
use tomoshibi::transform::Point;

fn still_mount() -> MountParams {
    MountParams {
        camera_angle: 0.0,
        seeing: 0.2,
        ..MountParams::default()
    }
}

fn guiding(params: MountParams, settings: GuiderSettings, seed: u64) -> Rig {
    let mut rig = Rig::new(params, settings, GuideMountSettings::default(), seed);
    rig.calibrate_and_guide();
    for _ in 0..5 {
        rig.step();
    }
    rig
}

fn shift(rate: Point, units: ShiftUnits, mount_coords: bool) -> Option<LockShift> {
    Some(LockShift {
        rate,
        units,
        mount_coords,
    })
}

#[test]
fn a_lock_shift_carries_the_mount_along_at_the_rate() {
    let mut rig = guiding(still_mount(), GuiderSettings::default(), 1);
    // 360 px an hour across the camera: 0.1 px/s
    rig.guider.set_lock_shift(
        shift(Point::new(360.0, -180.0), ShiftUnits::Pixels, false),
        &rig.guide_mount,
    );
    rig.guider.enable_lock_shift(true);
    let start = rig.guider.lock_position().unwrap();
    let t0 = rig.mount.time_ms();
    for _ in 0..60 {
        rig.step();
    }
    let dt = (rig.mount.time_ms() - t0) as f64 / 1000.0;
    let lock = rig.guider.lock_position().unwrap();
    // the lock moves with frame time; the last frame was taken one
    // exposure before the mount's clock reads now
    let moved = lock - start;
    assert!(
        (moved.x - 0.1 * dt).abs() < 0.6,
        "moved {moved:?} in {dt:.0} s"
    );
    assert!(
        (moved.y + 0.05 * dt).abs() < 0.3,
        "moved {moved:?} in {dt:.0} s"
    );
    assert!(moved.x > 10.0);
    // and the mount follows
    assert!(rig.true_error() < 0.6, "{:.2} px behind", rig.true_error());
    assert!(
        !rig.events
            .iter()
            .any(|e| matches!(e, GuiderEvent::LockShiftLimitReached))
    );
}

#[test]
fn an_ephemeris_rate_is_turned_into_camera_pixels() {
    let params = MountParams {
        camera_angle: 30.0,
        declination: 60.0,
        ..still_mount()
    };
    let mut rig = guiding(
        params,
        GuiderSettings {
            pixel_scale: 1.5,
            ..GuiderSettings::default()
        },
        2,
    );
    // 54 arc-seconds an hour in RA and 27 in Dec
    rig.guider.set_lock_shift(
        shift(Point::new(54.0, 27.0), ShiftUnits::Arcsec, true),
        &rig.guide_mount,
    );
    let rate = rig.guider.lock_shift_camera_rate().unwrap();
    // RA shrinks by cos 60, then 1.5"/px, per second
    let expected_len = (27.0_f64.hypot(27.0)) / 1.5 / 3600.0;
    assert!(
        (rate.length() - expected_len).abs() < 0.03 * expected_len,
        "{rate:?}"
    );
    // set while guiding, so it takes effect at once once enabled
    rig.guider.enable_lock_shift(true);
    for _ in 0..10 {
        rig.step();
    }
    assert!(rig.guider.lock_shift_enabled());
}

#[test]
fn a_lock_shift_that_leaves_the_frame_turns_itself_off() {
    let mut rig = guiding(
        still_mount(),
        GuiderSettings {
            multi_star: true,
            ..GuiderSettings::default()
        },
        3,
    );
    rig.guider.set_lock_shift(
        shift(Point::new(36_000.0, 0.0), ShiftUnits::Pixels, false),
        &rig.guide_mount,
    );
    rig.guider.enable_lock_shift(true);
    // comet tracking guides on one star
    assert!(!rig.guider.settings.multi_star);
    for _ in 0..40 {
        rig.step();
        if !rig.guider.lock_shift_enabled() {
            break;
        }
    }
    assert!(
        rig.events
            .iter()
            .any(|e| matches!(e, GuiderEvent::LockShiftLimitReached))
    );
    assert!(!rig.guider.lock_shift_enabled());
    assert!(rig.guider.settings.multi_star, "multi-star mode restored");
}

/// Guides, runs the backlash measurement to its end, and returns its
/// result with the frames it took.
fn measure(params: MountParams, seed: u64) -> (BacklashMeasurementResult, usize, Rig) {
    let mut rig = guiding(params, GuiderSettings::default(), seed);
    rig.guider
        .start_backlash_measurement(0.0, &mut rig.guide_mount)
        .unwrap();
    assert!(rig.guider.is_measuring_backlash());
    for n in 1..300 {
        let r = rig.step();
        assert!(r.step.is_none(), "no guide steps while measuring");
        if let Some(GuiderEvent::BacklashMeasured(result)) = r
            .events
            .iter()
            .find(|e| matches!(e, GuiderEvent::BacklashMeasured(_)))
        {
            return ((**result).clone(), n, rig);
        }
    }
    panic!("the measurement never ended");
}

#[test]
fn the_measurement_finds_the_dec_backlash() {
    // 6 arc-seconds of slack is 4 px at 1.5"/px, and North steps of 750 ms
    // at 5 px/s are 3.75 px. The South steps go 0, -3.5, -3.75, so PHD2's
    // formula gives 3 * 0.9 * 3.75 - 7.25 = 2.875 px: it reads low by
    // design, as a seed for compensation
    let (r, frames, _) = measure(
        MountParams {
            dec_backlash: 6.0,
            seeing: 0.0,
            ..still_mount()
        },
        4,
    );
    assert_eq!(r.failure, None, "{r:?}");
    assert_eq!(r.quality, MeasurementQuality::Valid);
    assert!(
        (r.backlash_px - 2.875).abs() < 0.15,
        "{:.2} px",
        r.backlash_px
    );
    assert!(
        (r.north_rate * 1000.0 - 5.0).abs() < 0.05,
        "{:.3} px/s",
        r.north_rate * 1000.0
    );
    assert_eq!(frames, 32);

    // with seeing, over ten seeds it reads 2.3 to 3.5 px
    let (r, _, mut rig) = measure(
        MountParams {
            dec_backlash: 6.0,
            ..still_mount()
        },
        4,
    );
    assert_eq!(r.failure, None, "{r:?}");
    assert!(
        r.backlash_px > 2.0 && r.backlash_px < 4.0,
        "{:.2} px",
        r.backlash_px
    );
    assert!(!rig.guider.is_measuring_backlash());

    // guiding carries on afterwards
    for _ in 0..20 {
        rig.step();
    }
    assert!(rig.guider.is_guiding());
    assert!(rig.true_error() < 1.0, "{:.2} px off", rig.true_error());
}

#[test]
fn a_mount_without_backlash_measures_close_to_none() {
    let (r, _, _) = measure(still_mount(), 5);
    assert_eq!(r.failure, None, "{r:?}");
    assert!(r.backlash_px < 1.0, "{:.2} px", r.backlash_px);
}

#[test]
fn stopping_guiding_stops_the_measurement() {
    let mut rig = guiding(still_mount(), GuiderSettings::default(), 6);
    rig.guider
        .start_backlash_measurement(0.0, &mut rig.guide_mount)
        .unwrap();
    rig.step();
    rig.guider.stop_guiding(&mut rig.guide_mount);
    let r = rig.step();
    let ended = r
        .events
        .iter()
        .any(|e| matches!(e, GuiderEvent::BacklashMeasured(m) if m.failure.is_some()));
    assert!(ended, "{:?}", r.events);
    assert!(!rig.guider.is_measuring_backlash());
}
