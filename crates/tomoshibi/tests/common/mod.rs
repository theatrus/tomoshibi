//! The synthetic rig the end-to-end tests share: a synthetic mount, a
//! guider and a guide mount, with frames rendered from where the mount
//! points.

#![allow(dead_code, unused_imports)]

pub use tomoshibi::calibration::{CalibrationSettings, DecGuideMode};
pub use tomoshibi::control::{
    ControlFailure, ControlReport, Controller, GuideOptions, SettleDone, SettleParams,
};
pub use tomoshibi::guider::{
    FrameContext, FrameReport, Guider, GuiderEvent, GuiderSettings, GuiderState, Pause,
};
pub use tomoshibi::mount::{GuideMount, GuideMountSettings};
pub use tomoshibi::pipeline::FramePipeline;
pub use tomoshibi::transform::{PierSide, Pointing};
pub use tomoshibi::{Direction, FindResult, GuideFrame};
pub use tomoshibi_synth::mount::{GuideDirection, MountParams, Side, SyntheticMount};
pub use tomoshibi_synth::{Rng, Scene, StarSpec};

pub const W: usize = 240;
pub const H: usize = 240;
pub const EXPOSURE_MS: u32 = 2000;

/// A field star: where it sits relative to the guide star, and how bright.
#[derive(Clone, Copy)]
pub struct FieldStar {
    pub dx: f64,
    pub dy: f64,
    pub flux: f64,
}

pub struct Rig {
    pub mount: SyntheticMount,
    pub guider: Guider,
    pub guide_mount: GuideMount,
    pub field: Vec<FieldStar>,
    /// Seeing that moves each star on its own, in pixels, as across a wide
    /// field.
    pub star_jitter: f64,
    pub jitter_rng: Rng,
    pub frame_seed: u64,
    /// Scales the guide star's flux, as for clouds.
    pub transparency: f64,
    /// Whether to apply pulses to the mount.
    pub apply_pulses: bool,
    pub events: Vec<GuiderEvent>,
    /// The sensor's fixed pattern, added to each frame in ADU: dark
    /// current, hot and cold pixels.
    pub sensor_pattern: Option<Vec<i32>>,
    /// The frame pipeline the camera's frames go through.
    pub pipeline: Option<FramePipeline>,
    /// The exposure; star signal scales with it from `EXPOSURE_MS`.
    pub exposure_ms: u32,
    /// Whether the exposure is chosen automatically.
    pub auto_exposure: bool,
}

impl Rig {
    pub fn new(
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
            sensor_pattern: None,
            pipeline: None,
            exposure_ms: EXPOSURE_MS,
            auto_exposure: false,
        }
    }

    pub fn with_field(mut self, field: Vec<FieldStar>, star_jitter: f64) -> Self {
        self.field = field;
        self.star_jitter = star_jitter;
        self
    }

    pub fn frame(&mut self) -> GuideFrame {
        self.mount.wait(u64::from(self.exposure_ms));
        let signal = f64::from(self.exposure_ms) / f64::from(EXPOSURE_MS);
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
            } * signal;
            scene = scene.with_star(StarSpec {
                x: 120.0 + s.dx + ox + jx,
                y: 120.0 + s.dy + oy + jy,
                flux,
                sigma: 1.6,
            });
        }
        self.frame_seed += 1;
        let mut data = scene.render(self.frame_seed);
        if let Some(pattern) = &self.sensor_pattern {
            add_pattern(&mut data, pattern);
        }
        let frame = GuideFrame::new(W, H, data).unwrap();
        match &self.pipeline {
            Some(p) => p.process(frame, self.exposure_ms, None).frame,
            None => frame,
        }
    }

    pub fn context(&self) -> FrameContext {
        let p = self.mount.params();
        let (ra, dec) = self.mount.coordinates(6.0, p.declination);
        FrameContext {
            time_ms: self.mount.time_ms(),
            exposure_ms: self.exposure_ms,
            auto_exposure: self.auto_exposure,
            coordinates: Some(tomoshibi::calibration::Coordinates { ra, dec }),
            pointing: Pointing {
                declination: Some(p.declination.to_radians()),
                right_ascension: Some((ra * 15.0).to_radians()),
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
    pub fn step(&mut self) -> FrameReport {
        let frame = self.frame();
        self.step_on(&frame)
    }

    /// Takes a frame, hands it to the guider and then to the controller,
    /// and sends the pulses.
    pub fn step_controlled(&mut self, ctl: &mut Controller) -> (FrameReport, ControlReport) {
        let frame = self.frame();
        let report = self.step_on(&frame);
        let now = self.mount.time_ms();
        let c = ctl.update(&frame, &mut self.guider, &mut self.guide_mount, now);
        (report, c)
    }

    /// The camera distance from the star's true position to the lock
    /// position, without seeing.
    pub fn true_error(&self) -> f64 {
        let (ox, oy) = self.mount.true_offset();
        let lock = self.guider.lock_position().expect("lock position");
        (120.0 + ox - lock.x).hypot(120.0 + oy - lock.y)
    }

    fn step_on(&mut self, frame: &GuideFrame) -> FrameReport {
        let ctx = self.context();
        let report = self.guider.update(frame, &ctx, &mut self.guide_mount);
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

    pub fn select(&mut self) {
        let frame = self.frame();
        self.guider
            .auto_select(&frame, None, &self.guide_mount)
            .expect("no star chosen");
        assert_eq!(self.guider.state(), GuiderState::Selected);
    }

    /// Selects a star, calibrates and runs until guiding starts.
    pub fn calibrate_and_guide(&mut self) {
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
    pub fn guide_rms(&mut self, frames: usize) -> f64 {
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

pub fn wobbly_mount() -> MountParams {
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

pub fn count_pulses(r: &FrameReport, dirs: &[Direction]) -> usize {
    r.pulses
        .iter()
        .filter(|p| dirs.contains(&p.direction))
        .count()
}

/// Adds a fixed pattern to rendered pixels, kept within 16 bits.
pub fn add_pattern(data: &mut [u16], pattern: &[i32]) {
    for (v, p) in data.iter_mut().zip(pattern) {
        *v = (i32::from(*v) + p).clamp(0, 65_535) as u16;
    }
}
