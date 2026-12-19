//! The guide loop end to end on synthetic frames: the guider chooses a
//! star, calibrates the synthetic mount, and guides it, with every pulse
//! applied to the mount and every frame rendered from where the mount
//! points.

use tomoshibi::calibration::{CalibrationSettings, DecGuideMode};
use tomoshibi::guider::{
    FrameContext, FrameReport, Guider, GuiderEvent, GuiderSettings, GuiderState, Pause,
};
use tomoshibi::mount::{GuideMount, GuideMountSettings};
use tomoshibi::transform::{PierSide, Pointing};
use tomoshibi::{Direction, FindResult, GuideFrame};
use tomoshibi_synth::mount::{GuideDirection, MountParams, Side, SyntheticMount};
use tomoshibi_synth::{Rng, Scene, StarSpec};

const W: usize = 240;
const H: usize = 240;
const EXPOSURE_MS: u32 = 2000;

/// A field star: where it sits relative to the guide star, and how bright.
#[derive(Clone, Copy)]
struct FieldStar {
    dx: f64,
    dy: f64,
    flux: f64,
}

struct Rig {
    mount: SyntheticMount,
    guider: Guider,
    guide_mount: GuideMount,
    field: Vec<FieldStar>,
    /// Seeing that moves each star on its own, in pixels, as across a wide
    /// field.
    star_jitter: f64,
    jitter_rng: Rng,
    frame_seed: u64,
    /// Scales the guide star's flux, as for clouds.
    transparency: f64,
    /// Whether to apply pulses to the mount.
    apply_pulses: bool,
    events: Vec<GuiderEvent>,
}

impl Rig {
    fn new(
        params: MountParams,
        settings: GuiderSettings,
        mount_settings: GuideMountSettings,
        seed: u64,
    ) -> Self {
        Self {
            mount: SyntheticMount::new(params, seed),
            guider: Guider::new(settings),
            guide_mount: GuideMount::new(mount_settings),
            field: vec![FieldStar {
                dx: 0.0,
                dy: 0.0,
                flux: 40_000.0,
            }],
            star_jitter: 0.0,
            jitter_rng: Rng::new(seed ^ 0x5eed),
            frame_seed: seed.wrapping_mul(7919),
            transparency: 1.0,
            apply_pulses: true,
            events: Vec::new(),
        }
    }

    fn with_field(mut self, field: Vec<FieldStar>, star_jitter: f64) -> Self {
        self.field = field;
        self.star_jitter = star_jitter;
        self
    }

    fn frame(&mut self) -> GuideFrame {
        self.mount.wait(u64::from(EXPOSURE_MS));
        let (ox, oy) = self.mount.star_offset();
        let mut scene = Scene::new(W, H, 800.0).with_noise(8.0, 1.0);
        for (i, s) in self.field.iter().enumerate() {
            let (jx, jy) = if self.star_jitter > 0.0 {
                (
                    self.star_jitter * self.jitter_rng.gaussian(),
                    self.star_jitter * self.jitter_rng.gaussian(),
                )
            } else {
                (0.0, 0.0)
            };
            let flux = if i == 0 {
                s.flux * self.transparency
            } else {
                s.flux
            };
            scene = scene.with_star(StarSpec {
                x: 120.0 + s.dx + ox + jx,
                y: 120.0 + s.dy + oy + jy,
                flux,
                sigma: 1.6,
            });
        }
        self.frame_seed += 1;
        GuideFrame::new(W, H, scene.render(self.frame_seed)).unwrap()
    }

    fn context(&self) -> FrameContext {
        let p = self.mount.params();
        let (ra, dec) = self.mount.coordinates(6.0, p.declination);
        FrameContext {
            time_ms: self.mount.time_ms(),
            exposure_ms: EXPOSURE_MS,
            coordinates: Some(tomoshibi::calibration::Coordinates { ra, dec }),
            pointing: Pointing {
                declination: Some(p.declination.to_radians()),
                pier_side: match p.side {
                    Side::East => PierSide::East,
                    Side::West => PierSide::West,
                },
                rotator_angle: None,
                binning: 1,
            },
        }
    }

    /// Takes a frame, hands it to the guider, and sends the pulses.
    fn step(&mut self) -> FrameReport {
        let frame = self.frame();
        let ctx = self.context();
        let report = self.guider.update(&frame, &ctx, &mut self.guide_mount);
        if self.apply_pulses {
            for p in &report.pulses {
                let d = match p.direction {
                    Direction::North => GuideDirection::North,
                    Direction::South => GuideDirection::South,
                    Direction::East => GuideDirection::East,
                    Direction::West => GuideDirection::West,
                };
                self.mount.pulse(d, p.duration_ms as u32);
            }
        }
        self.events.extend(report.events.iter().cloned());
        report
    }

    fn select(&mut self) {
        let frame = self.frame();
        self.guider
            .auto_select(&frame, None, &self.guide_mount)
            .expect("no star chosen");
        assert_eq!(self.guider.state(), GuiderState::Selected);
    }

    /// Selects a star, calibrates and runs until guiding starts.
    fn calibrate_and_guide(&mut self) {
        self.select();
        self.guider
            .start_guiding(CalibrationSettings::default(), &self.guide_mount)
            .unwrap();
        for _ in 0..200 {
            self.step();
            if self.guider.is_guiding() {
                return;
            }
            assert_ne!(
                self.guider.state(),
                GuiderState::Selecting,
                "calibration failed: {:?}",
                self.events
            );
        }
        panic!("guiding never started");
    }

    /// Guides for `frames` frames and returns the RMS of the mount's true
    /// pointing about its mean over them, in pixels: the usual guiding
    /// RMS, without the seeing in the frames.
    fn guide_rms(&mut self, frames: usize) -> f64 {
        let mut pts = Vec::with_capacity(frames);
        for _ in 0..frames {
            self.step();
            pts.push(self.mount.true_offset());
        }
        let n = frames as f64;
        let mx = pts.iter().map(|p| p.0).sum::<f64>() / n;
        let my = pts.iter().map(|p| p.1).sum::<f64>() / n;
        let ss: f64 = pts
            .iter()
            .map(|p| (p.0 - mx).powi(2) + (p.1 - my).powi(2))
            .sum();
        (ss / n).sqrt()
    }
}

fn wobbly_mount() -> MountParams {
    MountParams {
        camera_angle: 37.0,
        declination: 25.0,
        ra_drift: 0.08,
        dec_drift: -0.05,
        pe_amplitude: 6.0,
        pe_period: 300.0,
        seeing: 0.5,
        ..MountParams::default()
    }
}

fn count_pulses(r: &FrameReport, dirs: &[Direction]) -> usize {
    r.pulses
        .iter()
        .filter(|p| dirs.contains(&p.direction))
        .count()
}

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
