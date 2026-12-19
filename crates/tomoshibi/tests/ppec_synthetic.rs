//! Predictive PEC guiding right ascension on the synthetic mount, against
//! PHD2's default Hysteresis.

mod common;
use common::*;

use tomoshibi::algorithm::{GuideAlgorithm, Hysteresis, PredictivePec, ResistSwitch};
use tomoshibi::dither::{DitherSettings, Ditherer};
use tomoshibi::mount::MoveKind;

/// Frames to learn over: 1200 s, 2.5 periods of the periodic error.
const LEARN: usize = 600;

fn rig(params: MountParams, ra: Box<dyn GuideAlgorithm + Send>, seed: u64) -> Rig {
    let mut rig = Rig::new(
        params,
        GuiderSettings::default(),
        GuideMountSettings::default(),
        seed,
    );
    rig.guide_mount = GuideMount::with_algorithms(
        GuideMountSettings::default(),
        ra,
        Box::new(ResistSwitch::default()),
    );
    rig.calibrate_and_guide();
    rig
}

fn ppec() -> Box<dyn GuideAlgorithm + Send> {
    Box::new(PredictivePec::default())
}

fn hysteresis() -> Box<dyn GuideAlgorithm + Send> {
    Box::new(Hysteresis::default())
}

/// The mount's true RA error now, in pixels. The camera's x axis is RA.
fn ra_error(rig: &Rig) -> f64 {
    let lock = rig.guider.lock_position().unwrap();
    120.0 + rig.mount.true_offset().0 - lock.x
}

/// RMS of the true RA error over `frames` frames.
fn ra_rms(rig: &mut Rig, frames: usize) -> f64 {
    let mut ss = 0.0;
    for _ in 0..frames {
        rig.step();
        ss += ra_error(rig).powi(2);
    }
    (ss / frames as f64).sqrt()
}

/// 15 arc-seconds (10 px) of periodic error over 480 s, which PHD2's
/// default period of 200 s has to learn.
fn pe_mount() -> MountParams {
    MountParams {
        camera_angle: 0.0,
        pe_amplitude: 15.0,
        pe_period: 480.0,
        seeing: 0.3,
        ..MountParams::default()
    }
}

#[test]
fn predictive_pec_beats_hysteresis_on_periodic_error() {
    let mut h = rig(pe_mount(), hysteresis(), 2);
    ra_rms(&mut h, LEARN);
    let h_rms = ra_rms(&mut h, 300);

    let mut p = rig(pe_mount(), ppec(), 2);
    ra_rms(&mut p, LEARN);
    let p_rms = ra_rms(&mut p, 300);

    // over seeds 1 to 5 the ratio is 0.61 to 0.76
    assert!(
        p_rms < 0.8 * h_rms,
        "Predictive PEC {p_rms:.3} px, Hysteresis {h_rms:.3} px"
    );
}

/// Guides on to where the periodic error changes fastest, loses the star
/// for `frames` frames, and returns the RA error after, with whether every
/// lost frame made a deduced RA move.
fn lose_the_star(rig: &mut Rig, frames: usize) -> (f64, bool) {
    let period_ms = (pe_mount().pe_period * 1000.0) as u64;
    while rig.mount.time_ms() % period_ms >= u64::from(EXPOSURE_MS) {
        rig.step();
    }
    rig.transparency = 0.0;
    let mut all_moved = true;
    for _ in 0..frames {
        let r = rig.step();
        assert!(
            r.events
                .iter()
                .any(|e| matches!(e, GuiderEvent::StarLost(_)))
        );
        let moved = r
            .step
            .is_some_and(|s| s.kind == MoveKind::Deduced && s.ra.duration_ms > 0);
        all_moved &= moved;
    }
    rig.transparency = 1.0;
    (ra_error(rig).abs(), all_moved)
}

#[test]
fn with_the_star_lost_predictive_pec_keeps_tracking_the_periodic_error() {
    let mut h = rig(pe_mount(), hysteresis(), 3);
    ra_rms(&mut h, LEARN);
    let (h_err, h_moved) = lose_the_star(&mut h, 6);
    assert!(!h_moved, "Hysteresis makes no deduced moves");

    let mut p = rig(pe_mount(), ppec(), 3);
    ra_rms(&mut p, LEARN);
    let (p_err, p_moved) = lose_the_star(&mut p, 6);
    assert!(p_moved, "a deduced RA move on every lost frame");
    // over seeds 1 to 6: 0.01 to 0.61 px against 1.5 to 1.8 px
    assert!(
        p_err < 0.5 * h_err,
        "after 12 s lost: Predictive PEC {p_err:.2} px, Hysteresis {h_err:.2} px"
    );

    // the star comes back and guiding carries on
    let rms = ra_rms(&mut p, 100);
    assert!(p.guider.is_guiding());
    assert!(rms < 0.4, "{rms:.2} px");
}

#[test]
fn predictive_pec_guides_on_through_a_dither() {
    let mut rig = rig(pe_mount(), ppec(), 4);
    ra_rms(&mut rig, LEARN);
    let before = ra_rms(&mut rig, 100);

    let mut ctl = Controller::new();
    let mut ditherer = Ditherer::new(DitherSettings::default(), 4);
    let now = rig.mount.time_ms();
    ctl.dither(
        5.0,
        true,
        SettleParams::new(1.0, 6, 120),
        &mut ditherer,
        &mut rig.guider,
        &mut rig.guide_mount,
        now,
    )
    .unwrap();
    let mut settled = None;
    for _ in 0..80 {
        let (_, c) = rig.step_controlled(&mut ctl);
        if let Some(done) = c.done {
            settled = Some(done);
            break;
        }
    }
    let done = settled.expect("settling never ended");
    assert!(done.succeeded(), "{done:?}");

    // the model was kept, so guiding is as good as before the dither
    let after = ra_rms(&mut rig, 150);
    assert!(
        after < before.max(0.15) * 1.3,
        "before {before:.3} px, after {after:.3} px"
    );
}
