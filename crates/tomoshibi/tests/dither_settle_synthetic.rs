//! Dithering, settling and backlash compensation end to end on synthetic
//! frames, through PHD2's controller as an imaging program drives it.

mod common;
use common::*;

use tomoshibi::backlash::BacklashComp;
use tomoshibi::dither::{DitherMode, DitherSettings, Ditherer};
use tomoshibi::mount::MoveKind;
use tomoshibi::transform::Point;

fn quiet_mount() -> MountParams {
    MountParams {
        camera_angle: 37.0,
        declination: 25.0,
        ra_drift: 0.03,
        dec_drift: -0.02,
        seeing: 0.4,
        ..MountParams::default()
    }
}

fn rig(params: MountParams, mount_settings: GuideMountSettings, seed: u64) -> Rig {
    Rig::new(params, GuiderSettings::default(), mount_settings, seed)
}

/// Runs the controller until it reports the end, and returns that with
/// every report on the way.
fn run_until_done(
    rig: &mut Rig,
    ctl: &mut Controller,
    max_frames: usize,
) -> (SettleDone, Vec<(FrameReport, ControlReport)>) {
    let mut seen = Vec::new();
    for _ in 0..max_frames {
        let (r, c) = rig.step_controlled(ctl);
        let done = c.done;
        seen.push((r, c));
        if let Some(done) = done {
            return (done, seen);
        }
    }
    panic!("the controller never finished");
}

/// A guide request from nothing: choose a star, calibrate, guide, settle.
fn guide_and_settle(rig: &mut Rig, ctl: &mut Controller) {
    let now = rig.mount.time_ms();
    ctl.guide(
        GuideOptions::default(),
        CalibrationSettings::default(),
        SettleParams::new(1.0, 6, 120),
        &mut rig.guider,
        &mut rig.guide_mount,
        now,
    )
    .unwrap();
    let (done, _) = run_until_done(rig, ctl, 300);
    assert!(done.succeeded(), "{done:?}");
}

#[test]
fn a_guide_request_chooses_a_star_calibrates_and_settles() {
    let mut rig = rig(quiet_mount(), GuideMountSettings::default(), 1);
    let mut ctl = Controller::new();
    let now = rig.mount.time_ms();
    ctl.guide(
        GuideOptions::default(),
        CalibrationSettings::default(),
        SettleParams::new(1.0, 6, 120),
        &mut rig.guider,
        &mut rig.guide_mount,
        now,
    )
    .unwrap();
    assert!(!ctl.is_idle());

    let (done, seen) = run_until_done(&mut rig, &mut ctl, 300);
    assert!(done.succeeded(), "{done:?}");
    assert!(rig.guider.is_guiding());
    assert!(rig.guide_mount.is_calibrated());
    assert!(seen.iter().any(|(_, c)| c.settle_begin));
    assert!(seen.iter().any(|(_, c)| c.settling.is_some()));
    // settled for 6 s on 2 s frames takes at least 4 frames
    assert!(done.frames >= 4, "{done:?}");
    assert!(ctl.is_idle() && !rig.guider.is_settling());

    // a second request while guiding goes straight to settling
    let now = rig.mount.time_ms();
    let c = ctl
        .guide(
            GuideOptions::default(),
            CalibrationSettings::default(),
            SettleParams::new(1.0, 0, 60),
            &mut rig.guider,
            &mut rig.guide_mount,
            now,
        )
        .unwrap();
    assert!(c.settle_begin);
    let (done, _) = run_until_done(&mut rig, &mut ctl, 10);
    assert!(done.succeeded());
    assert_eq!(
        done.frames, 1,
        "settle time 0 settles on the first frame in range"
    );
}

#[test]
fn a_dither_recenters_in_large_steps_then_settles() {
    let mut rig = rig(quiet_mount(), GuideMountSettings::default(), 2);
    let mut ctl = Controller::new();
    guide_and_settle(&mut rig, &mut ctl);

    let lock_before = rig.guider.lock_position().unwrap();
    let mut ditherer = Ditherer::new(DitherSettings::default(), 5);
    let now = rig.mount.time_ms();
    let (delta, c) = ctl
        .dither(
            20.0,
            false,
            SettleParams::new(1.5, 6, 120),
            &mut ditherer,
            &mut rig.guider,
            &mut rig.guide_mount,
            now,
        )
        .unwrap();
    assert!(c.settle_begin && ctl.is_settling() && rig.guider.is_settling());
    assert!(delta.x.abs() <= 20.0 && delta.y.abs() <= 20.0 && delta.length() > 5.0);
    let lock_after = rig.guider.lock_position().unwrap();
    // the transform is a rotation here, so the move keeps its length
    assert!(((lock_after - lock_before).length() - delta.length()).abs() < 0.1);
    assert!(rig.guider.is_recentering());

    let (done, seen) = run_until_done(&mut rig, &mut ctl, 100);
    assert!(done.succeeded(), "{done:?}");
    let recovery: Vec<_> = seen
        .iter()
        .filter_map(|(r, _)| r.step.filter(|s| s.kind == MoveKind::Recovery))
        .collect();
    // steps of 0.7 of the 15 px search region
    let expected = (delta.length() / 10.5).ceil() as usize;
    assert!(
        recovery.len() == expected || recovery.len() == expected + 1,
        "{} recovery steps for {:.1} px",
        recovery.len(),
        delta.length()
    );
    assert!(
        recovery
            .iter()
            .all(|s| s.mount_offset.length() <= 10.5 + 1e-9)
    );
    assert!(!rig.guider.is_recentering());
    assert!(rig.true_error() < 1.5, "{:.2} px off", rig.true_error());
}

#[test]
fn without_fast_recentering_the_algorithms_bring_it_back() {
    let mut rig = Rig::new(
        quiet_mount(),
        GuiderSettings {
            fast_recenter: false,
            ..GuiderSettings::default()
        },
        GuideMountSettings::default(),
        3,
    );
    let mut ctl = Controller::new();
    guide_and_settle(&mut rig, &mut ctl);
    let mut ditherer = Ditherer::new(DitherSettings::default(), 9);
    let now = rig.mount.time_ms();
    ctl.dither(
        6.0,
        false,
        SettleParams::new(1.5, 6, 200),
        &mut ditherer,
        &mut rig.guider,
        &mut rig.guide_mount,
        now,
    )
    .unwrap();
    assert!(!rig.guider.is_recentering());
    let (done, seen) = run_until_done(&mut rig, &mut ctl, 120);
    assert!(done.succeeded(), "{done:?}");
    assert!(
        seen.iter()
            .all(|(r, _)| r.step.is_none_or(|s| s.kind != MoveKind::Recovery))
    );
}

#[test]
fn settling_times_out_when_the_tolerance_cannot_be_met() {
    let mut rig = rig(quiet_mount(), GuideMountSettings::default(), 4);
    let mut ctl = Controller::new();
    guide_and_settle(&mut rig, &mut ctl);
    let mut ditherer = Ditherer::new(DitherSettings::default(), 1);
    let now = rig.mount.time_ms();
    ctl.dither(
        5.0,
        false,
        SettleParams::new(0.001, 10, 20),
        &mut ditherer,
        &mut rig.guider,
        &mut rig.guide_mount,
        now,
    )
    .unwrap();
    let (done, seen) = run_until_done(&mut rig, &mut ctl, 50);
    assert_eq!(done.error, Some(ControlFailure::SettleTimeout));
    // 20 s on frames of 2 s and their pulses: about ten frames
    assert!((8..=11).contains(&seen.len()), "{} frames", seen.len());
    // guiding carries on
    assert!(rig.guider.is_guiding() && !rig.guider.is_settling());
}

#[test]
fn ra_only_guiding_dithers_in_ra_alone() {
    let mut rig = rig(
        quiet_mount(),
        GuideMountSettings {
            dec_guide_mode: DecGuideMode::None,
            ..GuideMountSettings::default()
        },
        5,
    );
    let mut ctl = Controller::new();
    guide_and_settle(&mut rig, &mut ctl);
    let mut ditherer = Ditherer::new(DitherSettings::default(), 2);
    for _ in 0..3 {
        let now = rig.mount.time_ms();
        let (delta, _) = ctl
            .dither(
                5.0,
                false,
                SettleParams::new(1.5, 4, 100),
                &mut ditherer,
                &mut rig.guider,
                &mut rig.guide_mount,
                now,
            )
            .unwrap();
        assert_eq!(delta.y, 0.0);
        let (done, _) = run_until_done(&mut rig, &mut ctl, 60);
        assert!(done.succeeded(), "{done:?}");
    }
}

#[test]
fn a_one_way_dec_mode_is_lifted_while_settling() {
    let mut rig = rig(
        quiet_mount(),
        GuideMountSettings {
            dec_guide_mode: DecGuideMode::NorthOnly,
            ..GuideMountSettings::default()
        },
        6,
    );
    let mut ctl = Controller::new();
    guide_and_settle(&mut rig, &mut ctl);
    let mut ditherer = Ditherer::new(
        DitherSettings {
            mode: DitherMode::Spiral,
            ..DitherSettings::default()
        },
        1,
    );
    let now = rig.mount.time_ms();
    ctl.dither(
        5.0,
        false,
        SettleParams::new(1.5, 4, 100),
        &mut ditherer,
        &mut rig.guider,
        &mut rig.guide_mount,
        now,
    )
    .unwrap();
    assert_eq!(rig.guide_mount.settings.dec_guide_mode, DecGuideMode::Auto);
    let (done, _) = run_until_done(&mut rig, &mut ctl, 60);
    assert!(done.succeeded(), "{done:?}");
    assert_eq!(
        rig.guide_mount.settings.dec_guide_mode,
        DecGuideMode::NorthOnly
    );

    // with settling turned off, the dither is RA only instead
    let now = rig.mount.time_ms();
    let (delta, _) = ctl
        .dither(
            5.0,
            false,
            SettleParams {
                settle_time_s: tomoshibi::control::SETTLING_TIME_DISABLED,
                frames: 3,
                ..SettleParams::new(99.0, 0, 9999)
            },
            &mut ditherer,
            &mut rig.guider,
            &mut rig.guide_mount,
            now,
        )
        .unwrap();
    assert_eq!(delta.y, 0.0);
    assert_eq!(
        rig.guide_mount.settings.dec_guide_mode,
        DecGuideMode::NorthOnly
    );
    let (done, _) = run_until_done(&mut rig, &mut ctl, 10);
    assert_eq!((done.error, done.frames), (None, 3));
}

#[test]
fn a_dither_off_the_frame_is_reflected_back_onto_it() {
    let params = MountParams {
        camera_angle: 0.0,
        seeing: 0.3,
        ..MountParams::default()
    };
    let mut rig = rig(params, GuideMountSettings::default(), 7);
    let mut ctl = Controller::new();
    guide_and_settle(&mut rig, &mut ctl);
    let lock = rig.guider.lock_position().unwrap();

    // RA lies along the camera's x axis here. 80 px along it leaves room
    // for only about 23 px more that way, so the next 60 px goes back
    let first = rig
        .guider
        .move_lock_position(Point::new(80.0, 0.0), &mut rig.guide_mount)
        .unwrap();
    let out = first.x - lock.x;
    assert!((out.abs() - 80.0).abs() < 1.0, "{first:?} from {lock:?}");
    let second = rig
        .guider
        .move_lock_position(Point::new(60.0, 0.0), &mut rig.guide_mount)
        .unwrap();
    let back = second.x - first.x;
    assert!(
        (back.abs() - 60.0).abs() < 1.0 && back.signum() != out.signum(),
        "{second:?} from {first:?}"
    );
    assert!((second.y - lock.y).abs() < 3.0);
}

#[test]
fn stopping_guiding_ends_the_settle_and_abort_ends_any_request() {
    let mut rig = rig(quiet_mount(), GuideMountSettings::default(), 8);
    let mut ctl = Controller::new();
    guide_and_settle(&mut rig, &mut ctl);
    let mut ditherer = Ditherer::new(DitherSettings::default(), 3);

    let now = rig.mount.time_ms();
    ctl.dither(
        5.0,
        false,
        SettleParams::new(1.5, 10, 100),
        &mut ditherer,
        &mut rig.guider,
        &mut rig.guide_mount,
        now,
    )
    .unwrap();
    rig.step_controlled(&mut ctl);
    rig.guider.stop_guiding(&mut rig.guide_mount);
    let (_, c) = rig.step_controlled(&mut ctl);
    assert_eq!(
        c.done.map(|d| d.error),
        Some(Some(ControlFailure::GuidingStopped))
    );

    // a dither needs guiding
    let now = rig.mount.time_ms();
    let r = ctl.dither(
        5.0,
        false,
        SettleParams::new(1.5, 10, 100),
        &mut ditherer,
        &mut rig.guider,
        &mut rig.guide_mount,
        now,
    );
    assert_eq!(r.unwrap_err(), ControlFailure::NotGuiding);

    // guiding again, then abort a settle, and refuse a second request
    let now = rig.mount.time_ms();
    ctl.guide(
        GuideOptions::default(),
        CalibrationSettings::default(),
        SettleParams::new(1.0, 30, 100),
        &mut rig.guider,
        &mut rig.guide_mount,
        now,
    )
    .unwrap();
    rig.step_controlled(&mut ctl);
    let now = rig.mount.time_ms();
    let busy = ctl.dither(
        5.0,
        false,
        SettleParams::new(1.5, 10, 100),
        &mut ditherer,
        &mut rig.guider,
        &mut rig.guide_mount,
        now,
    );
    assert_eq!(busy.unwrap_err(), ControlFailure::Busy);
    let c = ctl.abort(&mut rig.guider, &mut rig.guide_mount, now);
    assert_eq!(c.done.map(|d| d.error), Some(Some(ControlFailure::Aborted)));
    assert!(ctl.is_idle() && !rig.guider.is_settling());
}

#[test]
fn a_forced_recalibration_calibrates_again() {
    let mut rig = rig(quiet_mount(), GuideMountSettings::default(), 9);
    let mut ctl = Controller::new();
    guide_and_settle(&mut rig, &mut ctl);
    let completed = |rig: &Rig| {
        rig.events
            .iter()
            .filter(|e| matches!(e, GuiderEvent::CalibrationComplete(_)))
            .count()
    };
    assert_eq!(completed(&rig), 1);
    let now = rig.mount.time_ms();
    ctl.guide(
        GuideOptions {
            force_recalibration: true,
            roi: None,
        },
        CalibrationSettings::default(),
        SettleParams::new(1.0, 4, 120),
        &mut rig.guider,
        &mut rig.guide_mount,
        now,
    )
    .unwrap();
    let (done, _) = run_until_done(&mut rig, &mut ctl, 300);
    assert!(done.succeeded(), "{done:?}");
    assert_eq!(completed(&rig), 2);
}

/// Dithers North and then South, so the second dither reverses Dec through
/// the mount's backlash, and returns the true error once fast recentering
/// is done.
fn error_after_a_dec_reversal(backlash: Option<BacklashComp>) -> f64 {
    let params = MountParams {
        camera_angle: 0.0,
        dec_backlash: 6.0,
        seeing: 0.2,
        ..MountParams::default()
    };
    let mut rig = rig(params, GuideMountSettings::default(), 10);
    let mut ctl = Controller::new();
    guide_and_settle(&mut rig, &mut ctl);
    if let Some(b) = backlash {
        rig.guide_mount.set_backlash(b);
    }
    // mount Dec positive is a South correction; move the lock both ways
    for dy in [12.0, -12.0] {
        rig.guider
            .move_lock_position(Point::new(0.0, dy), &mut rig.guide_mount)
            .unwrap();
        while rig.guider.is_recentering() {
            rig.step();
        }
        if dy > 0.0 {
            for _ in 0..15 {
                rig.step();
            }
        }
    }
    rig.true_error()
}

#[test]
fn backlash_compensation_takes_up_the_slack_on_a_dec_reversal() {
    // 6 arc-seconds of slack is 4 px at 1.5"/px; at 7.5"/s it takes 800 ms
    let without = error_after_a_dec_reversal(None);
    let mut blc = BacklashComp::new(800, 0, 0);
    blc.enable(true);
    let with = error_after_a_dec_reversal(Some(blc));
    assert!(without > 2.5, "without compensation {without:.2} px");
    assert!(with < 1.0, "with compensation {with:.2} px");
}

#[test]
fn backlash_compensation_is_off_in_a_one_way_dec_mode() {
    let mut mount = GuideMount::new(GuideMountSettings::default());
    let mut blc = BacklashComp::new(3000, 0, 0);
    blc.enable(true);
    mount.set_backlash(blc);
    assert!(mount.backlash().is_enabled());
    // the longest Dec pulse grows to fit the compensation
    assert_eq!(mount.settings.max_dec_ms, 3000);
    mount.set_dec_guide_mode(DecGuideMode::SouthOnly);
    assert!(!mount.backlash().is_enabled());
}
