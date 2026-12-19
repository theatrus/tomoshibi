//! The guide loop end to end on synthetic frames: the guider chooses a
//! star, calibrates the synthetic mount, and guides it, with every pulse
//! applied to the mount and every frame rendered from where the mount
//! points.

mod common;
use common::*;

#[test]
fn calibrates_then_guides_out_drift_and_periodic_error() {
    let mut rig = Rig::new(
        wobbly_mount(),
        GuiderSettings::default(),
        GuideMountSettings::default(),
        1,
    );
    rig.calibrate_and_guide();
    let completed = rig
        .events
        .iter()
        .filter(|e| matches!(e, GuiderEvent::CalibrationComplete(_)))
        .count();
    let started = rig
        .events
        .iter()
        .filter(|e| matches!(e, GuiderEvent::GuidingStarted(_)))
        .count();
    assert_eq!((completed, started), (1, 1));

    // let the algorithms settle, then measure
    rig.guide_rms(20);
    let guided = rig.guide_rms(150);

    // the same mount, unguided
    let mut free = Rig::new(
        wobbly_mount(),
        GuiderSettings::default(),
        GuideMountSettings::default(),
        1,
    );
    free.apply_pulses = false;
    let unguided = free.guide_rms(150);

    assert!(guided < 0.6, "guided RMS {guided:.2} px");
    assert!(
        guided * 5.0 < unguided,
        "guided {guided:.2} px, unguided {unguided:.2} px"
    );
}

#[test]
fn the_first_frame_after_starting_only_locks() {
    let mut rig = Rig::new(
        wobbly_mount(),
        GuiderSettings::default(),
        GuideMountSettings::default(),
        2,
    );
    rig.calibrate_and_guide();
    rig.guider.stop_guiding(&mut rig.guide_mount);
    assert_eq!(rig.guider.state(), GuiderState::Selected);

    // calibrated now, so starting goes straight to calibrated
    rig.guider
        .start_guiding(CalibrationSettings::default(), &rig.guide_mount)
        .unwrap();
    assert_eq!(rig.guider.state(), GuiderState::Calibrated);
    let first = rig.step();
    assert_eq!(first.state, GuiderState::Guiding);
    assert!(first.pulses.is_empty());
    assert!(first.step.is_none());
    let lock = rig.guider.lock_position().unwrap();
    let star = first.star.unwrap();
    assert_eq!((lock.x, lock.y), (star.x, star.y));
    // the next frame guides
    let second = rig.step();
    assert!(second.step.is_some());
}

#[test]
fn ra_only_guiding_sends_no_dec_pulses() {
    let mount_settings = GuideMountSettings {
        dec_guide_mode: DecGuideMode::None,
        ..GuideMountSettings::default()
    };
    let mut rig = Rig::new(wobbly_mount(), GuiderSettings::default(), mount_settings, 3);
    rig.select();
    let cal = CalibrationSettings {
        dec_guide_mode: DecGuideMode::None,
        ..CalibrationSettings::default()
    };
    rig.guider.start_guiding(cal, &rig.guide_mount).unwrap();
    while !rig.guider.is_guiding() {
        rig.step();
    }
    let mut ra = 0;
    for _ in 0..60 {
        let r = rig.step();
        assert_eq!(count_pulses(&r, &[Direction::North, Direction::South]), 0);
        ra += count_pulses(&r, &[Direction::East, Direction::West]);
    }
    assert!(ra > 10, "{ra} RA pulses");
}

#[test]
fn long_corrections_are_cut_to_the_maximum_and_warned_of() {
    let mount_settings = GuideMountSettings {
        max_ra_ms: 150,
        ..GuideMountSettings::default()
    };
    let params = MountParams {
        ra_drift: 1.5, // far faster than 150 ms pulses can follow
        ..wobbly_mount()
    };
    let mut rig = Rig::new(params, GuiderSettings::default(), mount_settings, 4);
    rig.calibrate_and_guide();
    let mut limited = 0;
    let mut alerted = false;
    for _ in 0..15 {
        if let Some(step) = rig.step().step {
            limited += usize::from(step.ra.limited);
            alerted |= step.ra_limit_alert;
            assert!(step.ra.duration_ms <= 150);
        }
    }
    assert!(limited >= 6, "{limited} limited pulses");
    assert!(alerted);
}

#[test]
fn rides_out_a_cloud_and_picks_the_star_up_again() {
    let mut rig = Rig::new(
        wobbly_mount(),
        GuiderSettings::default(),
        GuideMountSettings::default(),
        5,
    );
    rig.calibrate_and_guide();
    rig.guide_rms(15);

    rig.transparency = 0.0;
    for _ in 0..3 {
        let r = rig.step();
        assert!(
            matches!(r.events.as_slice(), [GuiderEvent::StarLost(_)]),
            "{:?}",
            r.events
        );
        // nothing to deduce for these algorithms, so nothing is sent
        assert!(r.pulses.is_empty());
        assert_eq!(r.state, GuiderState::Guiding);
    }

    rig.transparency = 1.0;
    let mut recovered = None;
    for i in 0..5 {
        let r = rig.step();
        if r.step.is_some() {
            recovered = Some(i);
            break;
        }
    }
    // the drift during the cloud may hold the star off for up to 5 s
    assert!(
        recovered.is_some(),
        "star not picked up: {:?}",
        rig.events.last()
    );
    let rms = rig.guide_rms(30);
    assert!(rms < 0.8, "RMS after the cloud {rms:.2} px");
}

#[test]
fn a_jump_in_star_mass_drops_the_frame() {
    let mut rig = Rig::new(
        wobbly_mount(),
        GuiderSettings::default(),
        GuideMountSettings::default(),
        6,
    );
    rig.calibrate_and_guide();
    rig.guide_rms(10);
    rig.transparency = 3.0;
    let r = rig.step();
    assert_eq!(
        r.events,
        vec![GuiderEvent::StarLost(FindResult::MassChange)]
    );
    assert!(r.step.is_none());
    rig.transparency = 1.0;
    assert!(rig.step().step.is_some());
}

#[test]
fn no_guide_steps_while_paused() {
    let mut rig = Rig::new(
        wobbly_mount(),
        GuiderSettings::default(),
        GuideMountSettings::default(),
        7,
    );
    rig.calibrate_and_guide();
    rig.guide_rms(5);
    rig.guider.set_paused(Pause::Looping, &mut rig.guide_mount);
    for _ in 0..5 {
        let r = rig.step();
        assert!(r.star.is_some());
        assert!(r.pulses.is_empty());
    }
    rig.guider.set_paused(Pause::None, &mut rig.guide_mount);
    assert!(rig.step().step.is_some());
}

#[test]
fn a_lost_star_before_guiding_is_looked_for_where_it_was() {
    let mut rig = Rig::new(
        MountParams::default(),
        GuiderSettings::default(),
        GuideMountSettings::default(),
        8,
    );
    rig.select();
    rig.transparency = 0.0;
    rig.step();
    assert_eq!(rig.guider.state(), GuiderState::Selecting);
    assert!(rig.guider.lock_position().is_none());
    rig.transparency = 1.0;
    let r = rig.step();
    assert!(matches!(
        r.events.as_slice(),
        [GuiderEvent::StarSelected(_)]
    ));
    assert_eq!(rig.guider.state(), GuiderState::Selected);
}

fn field() -> Vec<FieldStar> {
    let mut f = vec![FieldStar {
        dx: 0.0,
        dy: 0.0,
        flux: 30_000.0,
    }];
    for (dx, dy) in [
        (-70.0, -60.0),
        (65.0, -55.0),
        (-60.0, 70.0),
        (70.0, 60.0),
        (5.0, -80.0),
        (-80.0, 5.0),
    ] {
        f.push(FieldStar {
            dx,
            dy,
            flux: 25_000.0,
        });
    }
    f
}

#[test]
fn multi_star_guiding_uses_the_other_stars() {
    let params = MountParams {
        seeing: 0.0,
        ..wobbly_mount()
    };
    let settings = GuiderSettings {
        multi_star: true,
        ..GuiderSettings::default()
    };
    let mut rig =
        Rig::new(params, settings, GuideMountSettings::default(), 9).with_field(field(), 0.5);
    rig.calibrate_and_guide();
    assert!(
        rig.guider.secondary_count() >= 4,
        "{} secondary stars",
        rig.guider.secondary_count()
    );
    rig.guide_rms(20);
    let mut used = 0;
    let mut refined_frames = 0;
    for _ in 0..60 {
        let r = rig.step();
        used = used.max(r.stars_used);
        refined_frames += usize::from(r.stars_used > 1);
    }
    assert!(used >= 4, "at most {used} stars used");
    assert!(
        refined_frames > 30,
        "{refined_frames} frames used several stars"
    );
}

#[test]
fn multi_star_guiding_is_steadier_when_each_star_wanders() {
    let params = MountParams {
        seeing: 0.0,
        ..wobbly_mount()
    };
    let run = |multi_star: bool, seed: u64| {
        let settings = GuiderSettings {
            multi_star,
            ..GuiderSettings::default()
        };
        let mut rig = Rig::new(params, settings, GuideMountSettings::default(), seed)
            .with_field(field(), 0.6);
        rig.calibrate_and_guide();
        rig.guide_rms(20);
        rig.guide_rms(150)
    };
    // one seed can tie; four together cannot be luck
    let single: f64 = (10..14).map(|seed| run(false, seed)).sum::<f64>() / 4.0;
    let multi: f64 = (10..14).map(|seed| run(true, seed)).sum::<f64>() / 4.0;
    assert!(
        multi < 0.9 * single,
        "multi-star {multi:.3} px, single {single:.3} px"
    );
}
