//! The Guiding Assistant end to end on synthetic frames: sampling with the
//! guide output off, the measurements against the synthetic mount's known
//! drift and seeing, the backlash measurement, and the recommendations.

mod common;
use common::*;

use tomoshibi::assistant::{GaError, GaSetup, GuidingAssistant, Recommendation};

const DECLINATION: f64 = 20.0;

fn guiding(params: MountParams, settings: GuiderSettings, seed: u64) -> Rig {
    let mut rig = Rig::new(params, settings, GuideMountSettings::default(), seed);
    rig.calibrate_and_guide();
    for _ in 0..5 {
        rig.step();
    }
    rig
}

fn start(rig: &mut Rig) -> GuidingAssistant {
    let now = rig.mount.time_ms();
    GuidingAssistant::start(&mut rig.guider, &mut rig.guide_mount, EXPOSURE_MS, now).unwrap()
}

/// Samples for `frames` frames, checking that no guide pulse goes out.
fn sample(rig: &mut Rig, ga: &mut GuidingAssistant, frames: usize) {
    for _ in 0..frames {
        let r = rig.step();
        assert!(
            r.pulses.is_empty(),
            "a pulse went out while sampling: {r:?}"
        );
        let now = rig.mount.time_ms();
        assert!(ga.observe(&r, now), "frame not sampled: {r:?}");
    }
}

fn setup(rig: &mut Rig) -> GaSetup {
    let hfd = rig.guider.primary_star().map_or(0.0, |s| s.hfd);
    let mut s = GaSetup::from_mount(
        &mut rig.guide_mount,
        rig.mount.params().image_scale,
        Some(DECLINATION.to_radians()),
        hfd,
    );
    s.focal_length_mm = 500.0;
    s.pixel_size_um = 3.75;
    s
}

#[test]
fn the_assistant_measures_drift_and_seeing_with_guiding_off() {
    let params = MountParams {
        camera_angle: 30.0,
        declination: DECLINATION,
        // 2 px a minute in Dec at 1.5"/px: 12.2' of polar alignment error
        dec_drift: 0.05,
        ra_drift: 0.01,
        pe_amplitude: 4.0,
        pe_period: 300.0,
        seeing: 0.5,
        ..MountParams::default()
    };
    let settings = GuiderSettings {
        multi_star: true,
        ..GuiderSettings::default()
    };
    let mut rig = guiding(params, settings, 11);
    let mut ga = start(&mut rig);
    assert!(!rig.guider.settings.multi_star);
    assert!(!rig.guide_mount.guiding_enabled());

    sample(&mut rig, &mut ga, 75);
    assert_eq!(ga.sample_count(), 75);
    assert!(ga.long_enough());

    let m = ga
        .measurements(params.image_scale, Some(DECLINATION.to_radians()))
        .unwrap();
    let drift = 0.05 * 60.0 / params.image_scale;
    assert!(
        (m.dec_drift_per_min.abs() - drift).abs() < 0.1 * drift,
        "Dec drift {:.3} px/min, expected {drift:.3}",
        m.dec_drift_per_min
    );
    let pae = 3.8197 * drift * params.image_scale / DECLINATION.to_radians().cos();
    assert!(
        (m.polar_alignment_error - pae).abs() < 0.1 * pae,
        "{:.2}' against {pae:.2}'",
        m.polar_alignment_error
    );
    // 0.5" of seeing is 0.33 px; PHD2's 1 s high-pass filter keeps about
    // 0.4 of white noise at a 2 s cadence
    let seeing_px = params.seeing / params.image_scale;
    for rms in [m.ra_rms, m.dec_rms] {
        assert!(
            rms > 0.25 * seeing_px && rms < 0.7 * seeing_px,
            "{rms:.3} px against {seeing_px:.3} px of seeing"
        );
    }
    assert!(m.mean_snr > 10.0);

    let s = setup(&mut rig);
    let recs = ga.recommend(&s);
    // min-move from the drift-corrected Dec spread, the seeing, times 1.65
    // at 1.5"/px, rounded up to 0.05
    assert!(
        recs.dec_min_move > 1.3 * seeing_px && recs.dec_min_move < 2.2 * seeing_px,
        "{recs:?}"
    );
    // multi-star was on, so 0.9 of that, and RA 0.65 of Dec
    assert!((recs.ra_min_move - (recs.dec_min_move * 0.65).max(0.05)).abs() < 1e-12);
    assert!(
        recs.items
            .contains(&Recommendation::PolarAlignment { drift_align: true }),
        "{recs:?}"
    );
    assert!(matches!(recs.items[0], Recommendation::Exposure { .. }));
    assert!(recs.min_exposure_s >= 1.0 && recs.max_exposure_s <= 4.0);
    assert!(
        recs.items
            .contains(&Recommendation::DecMinMove(recs.dec_min_move))
    );

    // stopping gives guiding back, and it corrects again
    ga.stop(&mut rig.guider, &mut rig.guide_mount);
    assert!(rig.guider.settings.multi_star);
    assert!(rig.guide_mount.guiding_enabled());
    let pulses: usize = (0..10).map(|_| rig.step().pulses.len()).sum();
    assert!(pulses > 0);
    let now = rig.mount.time_ms();
    let r = rig.step();
    assert!(!ga.observe(&r, now), "a stopped assistant takes no samples");
}

/// PHD2's drift-corrected spread starts its running mean at the first
/// residual. On this seed the first frame is 0.64 px off, which lifts the
/// spread from 0.33 px to 0.54 px; 1.65 times that, rounded up, is
/// 0.9 px, or 1.35", over PHD2's 1.25" check, so PHD2 falls back to its
/// default for the image scale. The port keeps it.
#[test]
fn phd2s_spread_can_send_min_move_to_the_default() {
    let params = MountParams {
        camera_angle: 30.0,
        declination: DECLINATION,
        dec_drift: 0.05,
        ra_drift: 0.01,
        pe_amplitude: 4.0,
        pe_period: 300.0,
        seeing: 0.5,
        ..MountParams::default()
    };
    let mut rig = guiding(params, GuiderSettings::default(), 3);
    let mut ga = start(&mut rig);
    sample(&mut rig, &mut ga, 75);
    let s = setup(&mut rig);
    let recs = ga.recommend(&s);
    let default = tomoshibi::assistant::smart_default_min_move(500.0, 3.75, 1);
    assert!((recs.dec_min_move - default).abs() < 1e-12, "{recs:?}");
    assert!((recs.ra_min_move - (default * 0.65).max(0.1)).abs() < 1e-12);
}

#[test]
fn the_assistant_measures_backlash_and_recommends_compensation() {
    // 6" of slack is 4 px; PHD2's formula reads 2.875 px of it, at 5 px/s
    // 575 ms, which it rounds down to 570 ms
    let params = MountParams {
        camera_angle: 0.0,
        declination: DECLINATION,
        dec_backlash: 6.0,
        seeing: 0.0,
        ..MountParams::default()
    };
    let mut rig = guiding(params, GuiderSettings::default(), 4);
    let mut ga = start(&mut rig);
    sample(&mut rig, &mut ga, 62);
    assert!(ga.long_enough());

    ga.start_backlash_measurement(&mut rig.guider, &mut rig.guide_mount)
        .unwrap();
    assert!(ga.is_measuring_backlash());
    for _ in 0..300 {
        let r = rig.step();
        let now = rig.mount.time_ms();
        assert!(!ga.observe(&r, now));
        if !ga.is_measuring_backlash() {
            break;
        }
    }
    let b = ga.backlash_result().expect("measured").clone();
    assert_eq!(b.failure, None, "{b:?}");
    assert!((b.backlash_px - 2.875).abs() < 0.15, "{b:?}");

    let s = setup(&mut rig);
    let recs = ga.recommend(&s);
    let comp = recs.backlash_comp_ms.expect("a compensation to apply");
    assert!((540..=600).contains(&comp), "{recs:?}");
    assert_eq!(comp % 10, 0);
    assert!(recs.items.contains(&Recommendation::BacklashComp(comp)));
    // no drift, so no polar alignment warning
    assert!(
        !recs
            .items
            .iter()
            .any(|i| matches!(i, Recommendation::PolarAlignment { .. }))
    );

    ga.stop(&mut rig.guider, &mut rig.guide_mount);
    assert!(ga.apply_backlash_comp(&recs, &mut rig.guide_mount));
    assert!(rig.guide_mount.backlash().is_enabled());
    assert_eq!(rig.guide_mount.backlash().pulse_width(), comp);
    // guiding goes on with compensation
    for _ in 0..10 {
        rig.step();
    }
    assert!(rig.guider.is_guiding());
}

#[test]
fn stopping_during_the_backlash_measurement_gives_guiding_back() {
    let params = MountParams {
        camera_angle: 0.0,
        dec_backlash: 6.0,
        seeing: 0.2,
        ..MountParams::default()
    };
    let mut rig = guiding(params, GuiderSettings::default(), 5);
    let mut ga = start(&mut rig);
    sample(&mut rig, &mut ga, 10);
    assert!(!ga.long_enough());
    ga.start_backlash_measurement(&mut rig.guider, &mut rig.guide_mount)
        .unwrap();
    for _ in 0..4 {
        rig.step();
    }
    ga.stop(&mut rig.guider, &mut rig.guide_mount);
    assert!(!rig.guider.is_measuring_backlash());
    assert!(!ga.is_measuring_backlash());
    assert!(ga.backlash_result().is_some_and(|b| b.failure.is_some()));
    assert!(rig.guide_mount.guiding_enabled());
    // an unfinished measurement gives no backlash recommendation
    let s = setup(&mut rig);
    let recs = ga.recommend(&s);
    assert_eq!(recs.backlash_comp_ms, None);
}

#[test]
fn the_assistant_needs_guiding() {
    let mut rig = Rig::new(
        MountParams::default(),
        GuiderSettings::default(),
        GuideMountSettings::default(),
        1,
    );
    rig.select();
    let now = rig.mount.time_ms();
    let err = GuidingAssistant::start(&mut rig.guider, &mut rig.guide_mount, EXPOSURE_MS, now)
        .unwrap_err();
    assert_eq!(err, GaError::NotGuiding);
    assert!(rig.guide_mount.guiding_enabled());
}
