//! The setup expert end to end on synthetic mounts of each kind: a fresh
//! calibration, graded; the Guiding Assistant's sampling and backlash
//! measurement; and the settings it applies to the profile and the mount.

mod common;
use common::*;

use tomoshibi::calibration::CalibrationFailure;
use tomoshibi::expert::{ExpertFailure, ExpertOptions, ExpertPhase, ExpertReport, SetupExpert};
use tomoshibi::profile::{AlgorithmConfig, MountClass, RigProfile};
use tomoshibi::setup::{CalibrationGrade, GradeReason, new_profile};

/// A 516 mm guide scope with 3.75 um pixels: 1.5"/px, as the synthetic
/// mount's default image scale.
fn profile(class: MountClass) -> RigProfile {
    profile_at(class, 0.5)
}

/// The same at a guide speed, as a multiple of sidereal.
fn profile_at(class: MountClass, guide_speed: f64) -> RigProfile {
    let mut p = new_profile(
        "Synthetic",
        516,
        3.75,
        1,
        guide_speed,
        class == MountClass::Encoder,
    );
    p.exposure_ms = EXPOSURE_MS;
    p.apply_mount_class(class);
    p
}

fn rig(profile: &RigProfile, params: MountParams, seed: u64) -> Rig {
    let params = MountParams {
        image_scale: profile.pixel_scale().unwrap(),
        guide_rate: 15.0 * profile.guide_speed,
        ..params
    };
    let mut rig = Rig::new(
        params,
        profile.guider_settings(),
        profile.mount_settings(),
        seed,
    );
    rig.guide_mount = profile.build_mount();
    rig
}

/// Runs frames until the expert is done.
fn run(rig: &mut Rig, expert: &mut SetupExpert, max_frames: usize) -> ExpertPhase {
    for _ in 0..max_frames {
        let r = rig.step();
        let now = rig.mount.time_ms();
        let phase = expert.update(&r, &mut rig.guider, &mut rig.guide_mount, now);
        if expert.is_done() {
            return phase;
        }
    }
    panic!("not done after {max_frames} frames: {:?}", expert.phase());
}

fn setup_run(
    profile: &mut RigProfile,
    params: MountParams,
    seed: u64,
    options: ExpertOptions,
) -> (Rig, ExpertReport) {
    let mut rig = rig(profile, params, seed);
    rig.select();
    let mut expert =
        SetupExpert::start(profile, options, &mut rig.guider, &mut rig.guide_mount).unwrap();
    let phase = run(&mut rig, &mut expert, 600);
    assert_eq!(phase, ExpertPhase::Measured, "{:?}", expert.failure());
    let report = expert
        .finish(
            profile,
            &mut rig.guider,
            &mut rig.guide_mount,
            "2026-12-18 21:30",
        )
        .unwrap();
    (rig, report)
}

/// Guiding goes on after the run, with the guide output back on.
fn guides_after(rig: &mut Rig) {
    assert!(rig.guider.is_guiding());
    assert!(rig.guide_mount.guiding_enabled());
    let pulses: usize = (0..20).map(|_| rig.step().pulses.len()).sum();
    assert!(pulses > 0);
}

#[test]
fn a_worm_gear_mount_gets_min_move_and_backlash_compensation() {
    let mut p = profile(MountClass::WormGear);
    let params = MountParams {
        camera_angle: 20.0,
        declination: 10.0,
        dec_drift: 0.02,
        pe_amplitude: 4.0,
        pe_period: 480.0,
        // 6" of slack: 4 px
        dec_backlash: 6.0,
        seeing: 0.3,
        ..MountParams::default()
    };
    let (mut rig, report) = setup_run(&mut p, params, 3, ExpertOptions::default());

    assert_eq!(
        report.calibration.grade,
        CalibrationGrade::Good,
        "{report:?}"
    );
    assert!(report.measurements.elapsed_s >= 150);
    let recs = &report.recommendations;

    // min-move from the measurements, on the profile and the mount
    assert_eq!(p.x_algorithm.min_move(), Some(recs.ra_min_move));
    assert_eq!(p.y_algorithm.min_move(), Some(recs.dec_min_move));
    assert_eq!(rig.guide_mount.x_algorithm().min_move(), recs.ra_min_move);
    assert_eq!(rig.guide_mount.y_algorithm().min_move(), recs.dec_min_move);

    // 4 px of slack reads about 2.9 px by PHD2's formula: 570-odd ms at
    // the 5 px/s Dec rate
    let ms = recs.backlash_comp_ms.expect("backlash compensation");
    assert!((450..=700).contains(&ms), "{recs:?}");
    assert!(p.backlash.enabled);
    assert_eq!(p.backlash.pulse_ms, ms);
    assert!(rig.guide_mount.backlash().is_enabled());
    assert_eq!(rig.guide_mount.backlash().pulse_width(), ms);
    assert!(
        report
            .changes
            .iter()
            .any(|c| c.text().starts_with("Dec backlash compensation off -> "))
    );

    // the run is in the profile's history
    assert_eq!(p.history.len(), 1);
    let h = &p.history[0];
    assert_eq!(h.when, "2026-12-18 21:30");
    assert_eq!(h.calibration, "Good");
    assert!(h.measurements.iter().any(|l| l.starts_with("Dec drift ")));
    assert_eq!(h.changes.len(), report.changes.len());

    guides_after(&mut rig);
}

/// Fast periodic error and no Dec slack.
fn strain_wave_mount() -> MountParams {
    MountParams {
        camera_angle: -35.0,
        declination: 5.0,
        dec_drift: 0.01,
        pe_amplitude: 8.0,
        pe_period: 120.0,
        seeing: 0.3,
        ..MountParams::default()
    }
}

#[test]
fn fast_periodic_error_spoils_a_slow_calibration() {
    // 8" over 120 s moves the star up to 0.42"/s, a twentieth of the
    // 0.5x guide speed: the calibration's legs bend
    let p = profile(MountClass::StrainWave);
    let mut r = rig(&p, strain_wave_mount(), 5);
    r.select();
    let mut expert = SetupExpert::start(
        &p,
        ExpertOptions::default(),
        &mut r.guider,
        &mut r.guide_mount,
    )
    .unwrap();
    assert_eq!(run(&mut r, &mut expert, 300), ExpertPhase::Failed);
    let Some(ExpertFailure::PoorCalibration(eval)) = expert.failure() else {
        panic!("{:?}", expert.failure());
    };
    assert!(
        eval.reasons.contains(&GradeReason::Orthogonality),
        "{eval:?}"
    );
}

#[test]
fn a_strain_wave_mount_keeps_backlash_compensation_off() {
    // at 0.9x the same periodic error is a smaller share of each move
    let mut p = profile_at(MountClass::StrainWave, 0.9);
    assert_eq!(p.exposure_ms, 2000);
    let (mut rig, report) = setup_run(&mut p, strain_wave_mount(), 5, ExpertOptions::default());
    // still bent a little by the periodic error, but usable
    assert_ne!(
        report.calibration.grade,
        CalibrationGrade::Poor,
        "{report:?}"
    );
    // the backlash was measured, and there is none to compensate
    assert_eq!(report.recommendations.backlash_comp_ms, None, "{report:?}");
    assert!(
        report
            .recommendations
            .items
            .contains(&tomoshibi::assistant::Recommendation::BacklashSmall)
    );
    assert!(!p.backlash.enabled);
    assert!(!rig.guide_mount.backlash().is_enabled());
    assert!(
        !report
            .changes
            .iter()
            .any(|c| c.text().starts_with("Dec backlash"))
    );
    // the fast periodic error shows in RA, not in Dec
    assert!(report.measurements.ra_peak_to_peak > 3.0 * report.measurements.dec_rms);
    guides_after(&mut rig);
}

#[test]
fn an_encoder_mount_keeps_lowpass2_and_skips_the_backlash_measurement() {
    let mut p = profile(MountClass::Encoder);
    assert!(matches!(p.x_algorithm, AlgorithmConfig::Lowpass2 { .. }));
    let params = MountParams {
        declination: 0.0,
        pe_amplitude: 0.3,
        pe_period: 480.0,
        dec_drift: 0.005,
        seeing: 0.4,
        ..MountParams::default()
    };
    let (mut rig, report) = setup_run(&mut p, params, 7, ExpertOptions::default());
    assert_eq!(
        report.calibration.grade,
        CalibrationGrade::Good,
        "{report:?}"
    );
    assert!(matches!(p.x_algorithm, AlgorithmConfig::Lowpass2 { .. }));
    assert!(matches!(p.y_algorithm, AlgorithmConfig::Lowpass2 { .. }));
    assert_eq!(rig.guide_mount.x_algorithm().name(), "Lowpass2");
    // no backlash measurement, so no backlash recommendation
    assert_eq!(report.recommendations.backlash_comp_ms, None);
    assert!(!report.recommendations.items.iter().any(|i| matches!(
        i,
        tomoshibi::assistant::Recommendation::BacklashSmall
            | tomoshibi::assistant::Recommendation::BacklashComp(_)
    )));
    // PHD2 recommends 4 to 8 s with encoders, so 4 s stays
    assert_eq!(p.exposure_ms, 4000);
    assert!(
        !report
            .changes
            .iter()
            .any(|c| c.text().starts_with("Exposure"))
    );
    // and the variable delay to set the cadence, left to the user
    assert!(
        report.advice.iter().any(|a| a.contains("delay")),
        "{:?}",
        report.advice
    );
    guides_after(&mut rig);
}

#[test]
fn a_calibration_near_the_pole_is_poor_and_ends_the_run() {
    let mut p = profile(MountClass::WormGear);
    let params = MountParams {
        declination: 70.0,
        seeing: 0.2,
        ..MountParams::default()
    };
    let mut r = rig(&p, params, 9);
    r.select();
    let mut expert = SetupExpert::start(
        &p,
        ExpertOptions::default(),
        &mut r.guider,
        &mut r.guide_mount,
    )
    .unwrap();
    assert_eq!(run(&mut r, &mut expert, 300), ExpertPhase::Failed);
    let Some(ExpertFailure::PoorCalibration(eval)) = expert.failure() else {
        panic!("{:?}", expert.failure());
    };
    assert!(
        eval.reasons
            .contains(&GradeReason::SkyLocationDecCompDisabled)
    );
    assert!(!r.guider.is_guiding());
    // nothing is applied from a failed run
    let before = p.clone();
    assert!(
        expert
            .finish(&mut p, &mut r.guider, &mut r.guide_mount, "now")
            .is_none()
    );
    assert_eq!(p, before);
}

#[test]
fn a_poor_calibration_can_be_accepted() {
    let p = profile(MountClass::WormGear);
    let params = MountParams {
        declination: 70.0,
        seeing: 0.2,
        ..MountParams::default()
    };
    let mut r = rig(&p, params, 9);
    r.select();
    let options = ExpertOptions {
        continue_on_poor_calibration: true,
        ..ExpertOptions::default()
    };
    let mut expert = SetupExpert::start(&p, options, &mut r.guider, &mut r.guide_mount).unwrap();
    for _ in 0..300 {
        let rep = r.step();
        let now = r.mount.time_ms();
        if expert.update(&rep, &mut r.guider, &mut r.guide_mount, now) == ExpertPhase::Sampling {
            break;
        }
    }
    assert_eq!(expert.phase(), ExpertPhase::Sampling);
    assert_eq!(expert.calibration().unwrap().grade, CalibrationGrade::Poor);
    // the assistant has the guide output off while it samples
    assert!(!r.guide_mount.guiding_enabled());
}

#[test]
fn a_mount_that_does_not_move_fails_calibration() {
    let p = profile(MountClass::Unknown);
    let mut r = rig(&p, MountParams::default(), 2);
    r.apply_pulses = false;
    r.select();
    let mut expert = SetupExpert::start(
        &p,
        ExpertOptions::default(),
        &mut r.guider,
        &mut r.guide_mount,
    )
    .unwrap();
    assert_eq!(run(&mut r, &mut expert, 300), ExpertPhase::Failed);
    assert_eq!(
        expert.failure(),
        Some(&ExpertFailure::CalibrationFailed(
            CalibrationFailure::RaDidNotMove
        ))
    );
}

#[test]
fn the_run_needs_a_star() {
    let p = profile(MountClass::Unknown);
    let mut r = rig(&p, MountParams::default(), 2);
    let e = SetupExpert::start(
        &p,
        ExpertOptions::default(),
        &mut r.guider,
        &mut r.guide_mount,
    );
    assert_eq!(e.err(), Some(ExpertFailure::NoStar));
}
