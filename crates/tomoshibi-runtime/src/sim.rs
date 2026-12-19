// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! A synthetic rig: a camera, a guide output and a clock over one
//! simulated mount and sky, with faults to inject.
//!
//! Time is the mount's: an exposure, a pulse or a pause between frames
//! moves it on at once, so a night's session runs in moments. In real
//! time ([`SimRig::realtime`]) the camera and output take as long as real
//! ones, and the mount keeps up with the wall clock, for use with the
//! system clock.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tomoshibi::calibration::Coordinates;
use tomoshibi::transform::{GuidePulse, PierSide, Pointing};
use tomoshibi::{Direction, GuideFrame};
use tomoshibi_synth::mount::{GuideDirection, MountParams, Side, SyntheticMount};
use tomoshibi_synth::{Scene, StarSpec};

use crate::clock::Clock;
use crate::command::Request;
use crate::device::{CameraProperties, DeviceError, GuideCamera, GuideOutput, MountReport};

/// Faults to inject. Counts go down as the faults happen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Faults {
    /// Captures that hang until the driver gives up.
    pub camera_stalls: u32,
    /// Captures that fail at once.
    pub camera_errors: u32,
    /// Camera connects that fail.
    pub camera_connect_failures: u32,
    /// Pulses that fail at once.
    pub pulse_errors: u32,
    /// Pulses that hang until the driver gives up.
    pub pulse_hangs: u32,
    /// While set, every pulse is refused because the mount is slewing.
    pub slewing: bool,
}

/// The simulated sky and equipment.
pub struct SimSky {
    pub mount: SyntheticMount,
    pub width: usize,
    pub height: usize,
    /// Where the guide star is when the mount has not moved.
    pub star_x: f64,
    pub star_y: f64,
    /// Star flux per second of exposure, in ADU.
    pub flux_per_s: f64,
    pub sigma: f64,
    pub background: f64,
    pub transparency: f64,
    /// The sensor's fixed pattern in ADU, added to every frame.
    pub sensor_pattern: Option<Vec<i32>>,
    pub faults: Faults,
    /// The guide speeds the mount reports, if any.
    pub guide_speeds: Option<(f64, f64)>,
    /// Whether the mount reports where it points.
    pub reports_pointing: bool,
    pub has_shutter: bool,
    pub pixel_size_um: Option<f64>,
    /// Unix time when the mount's clock reads zero.
    pub unix_epoch: f64,
    /// When the mount's clock read zero, in real time; `None` for
    /// simulated time.
    pub realtime: Option<Instant>,
    shutter_closed: bool,
    camera_connected: bool,
    output_connected: bool,
    frame_seed: u64,
    /// Pulses carried out, for tests.
    pub pulses: Vec<GuidePulse>,
    /// Frames rendered, for tests.
    pub frames: u32,
}

impl SimSky {
    /// The mount's pointing, as the guide output reports it.
    pub fn pointing(&self) -> (Pointing, Coordinates) {
        let p = self.mount.params();
        let (ra, dec) = self.mount.coordinates(6.0, p.declination);
        (
            Pointing {
                declination: Some(p.declination.to_radians()),
                right_ascension: Some((ra * 15.0).to_radians()),
                pier_side: match p.side {
                    Side::East => PierSide::East,
                    Side::West => PierSide::West,
                },
                rotator_angle: None,
                binning: 1,
            },
            Coordinates { ra, dec },
        )
    }

    fn render(&mut self, exposure_ms: u32) -> GuideFrame {
        let mut scene = Scene::new(self.width, self.height, self.background).with_noise(8.0, 1.0);
        if !self.shutter_closed {
            let (ox, oy) = self.mount.star_offset();
            scene = scene.with_star(StarSpec {
                x: self.star_x + ox,
                y: self.star_y + oy,
                flux: self.flux_per_s * f64::from(exposure_ms) / 1000.0 * self.transparency,
                sigma: self.sigma,
            });
        }
        self.frame_seed += 1;
        self.frames += 1;
        let mut data = scene.render(self.frame_seed);
        if let Some(pattern) = &self.sensor_pattern {
            for (v, p) in data.iter_mut().zip(pattern) {
                *v = (i32::from(*v) + p).clamp(0, 65_535) as u16;
            }
        }
        GuideFrame::new(self.width, self.height, data).expect("frame")
    }
}

/// Handles to one simulated sky.
#[derive(Clone)]
pub struct SimRig {
    sky: Arc<Mutex<SimSky>>,
}

impl SimRig {
    /// A 240 by 240 camera with a bright star in the middle.
    pub fn new(params: MountParams, seed: u64) -> Self {
        let sky = SimSky {
            mount: SyntheticMount::new(params, seed),
            width: 240,
            height: 240,
            star_x: 120.0,
            star_y: 120.0,
            flux_per_s: 20_000.0,
            sigma: 1.6,
            background: 800.0,
            transparency: 1.0,
            sensor_pattern: None,
            faults: Faults::default(),
            guide_speeds: None,
            reports_pointing: true,
            has_shutter: false,
            pixel_size_um: Some(3.75),
            unix_epoch: 1_797_638_400.0,
            realtime: None,
            shutter_closed: false,
            camera_connected: false,
            output_connected: false,
            frame_seed: seed.wrapping_mul(7919),
            pulses: Vec::new(),
            frames: 0,
        };
        Self {
            sky: Arc::new(Mutex::new(sky)),
        }
    }

    /// Runs the rig in real time from now, for use with the system clock.
    pub fn realtime(self) -> Self {
        self.sky().realtime = Some(Instant::now());
        self
    }

    /// The sky, to inspect it or inject faults.
    pub fn sky(&self) -> MutexGuard<'_, SimSky> {
        self.sky.lock().expect("sky")
    }

    pub fn camera(&self) -> SimCamera {
        SimCamera { rig: self.clone() }
    }

    pub fn output(&self) -> SimOutput {
        SimOutput { rig: self.clone() }
    }

    pub fn clock(&self) -> SimClock {
        SimClock { rig: self.clone() }
    }
}

pub struct SimCamera {
    rig: SimRig,
}

impl GuideCamera for SimCamera {
    fn connect(&mut self) -> Result<(), DeviceError> {
        let mut sky = self.rig.sky();
        if sky.faults.camera_connect_failures > 0 {
            sky.faults.camera_connect_failures -= 1;
            return Err(DeviceError::Failed("the camera did not answer".into()));
        }
        sky.camera_connected = true;
        Ok(())
    }

    fn disconnect(&mut self) {
        self.rig.sky().camera_connected = false;
    }

    fn is_connected(&self) -> bool {
        self.rig.sky().camera_connected
    }

    fn properties(&self) -> CameraProperties {
        let sky = self.rig.sky();
        CameraProperties {
            name: "Synthetic camera".into(),
            width: sky.width,
            height: sky.height,
            pixel_size_um: sky.pixel_size_um,
            gain: None,
            has_shutter: sky.has_shutter,
        }
    }

    fn capture(&mut self, exposure_ms: u32, timeout_ms: u32) -> Result<GuideFrame, DeviceError> {
        let realtime = self.rig.sky().realtime;
        if let Some(start) = realtime {
            std::thread::sleep(Duration::from_millis(u64::from(exposure_ms)));
            // bring the mount to the start of the exposure; it is waited
            // out below
            let mut sky = self.rig.sky();
            let target =
                (start.elapsed().as_millis() as u64).saturating_sub(u64::from(exposure_ms));
            let now = sky.mount.time_ms();
            if target > now {
                sky.mount.wait(target - now);
            }
        }
        let mut sky = self.rig.sky();
        if !sky.camera_connected {
            return Err(DeviceError::NotConnected);
        }
        if sky.faults.camera_stalls > 0 {
            sky.faults.camera_stalls -= 1;
            sky.mount
                .wait(u64::from(exposure_ms) + u64::from(timeout_ms));
            return Err(DeviceError::Timeout);
        }
        if sky.faults.camera_errors > 0 {
            sky.faults.camera_errors -= 1;
            return Err(DeviceError::Failed("the download failed".into()));
        }
        sky.mount.wait(u64::from(exposure_ms));
        Ok(sky.render(exposure_ms))
    }

    fn set_shutter_closed(&mut self, closed: bool) {
        // without a shutter, the scope is taken to be covered
        self.rig.sky().shutter_closed = closed;
    }
}

pub struct SimOutput {
    rig: SimRig,
}

impl GuideOutput for SimOutput {
    fn name(&self) -> String {
        "Synthetic mount".into()
    }

    fn connect(&mut self) -> Result<(), DeviceError> {
        self.rig.sky().output_connected = true;
        Ok(())
    }

    fn disconnect(&mut self) {
        self.rig.sky().output_connected = false;
    }

    fn is_connected(&self) -> bool {
        self.rig.sky().output_connected
    }

    fn pulse(&mut self, pulse: GuidePulse, timeout_ms: u32) -> Result<(), DeviceError> {
        let mut sky = self.rig.sky();
        if !sky.output_connected {
            return Err(DeviceError::NotConnected);
        }
        if sky.faults.slewing {
            return Err(DeviceError::Slewing);
        }
        if sky.faults.pulse_errors > 0 {
            sky.faults.pulse_errors -= 1;
            return Err(DeviceError::Failed("the mount refused the pulse".into()));
        }
        if sky.faults.pulse_hangs > 0 {
            sky.faults.pulse_hangs -= 1;
            sky.mount.wait(u64::from(timeout_ms));
            return Err(DeviceError::Timeout);
        }
        let direction = match pulse.direction {
            Direction::North => GuideDirection::North,
            Direction::South => GuideDirection::South,
            Direction::East => GuideDirection::East,
            Direction::West => GuideDirection::West,
        };
        sky.mount.pulse(direction, pulse.duration_ms.max(0) as u32);
        sky.pulses.push(pulse);
        if sky.realtime.is_some() {
            drop(sky);
            std::thread::sleep(Duration::from_millis(pulse.duration_ms.max(0) as u64));
        }
        Ok(())
    }

    fn report(&mut self) -> Option<MountReport> {
        let sky = self.rig.sky();
        if !sky.reports_pointing {
            return None;
        }
        let (pointing, coordinates) = sky.pointing();
        Some(MountReport {
            pointing,
            coordinates: Some(coordinates),
            guide_speeds: sky.guide_speeds,
        })
    }
}

/// The simulated mount's clock.
pub struct SimClock {
    rig: SimRig,
}

impl Clock for SimClock {
    fn now_ms(&self) -> u64 {
        self.rig.sky().mount.time_ms()
    }

    fn unix_time(&self) -> f64 {
        let sky = self.rig.sky();
        sky.unix_epoch + sky.mount.time_ms() as f64 / 1000.0
    }

    fn wait_for(&self, ms: u64, rx: &Receiver<Request>) -> Result<Request, RecvTimeoutError> {
        match rx.try_recv() {
            Ok(r) => Ok(r),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(RecvTimeoutError::Disconnected),
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.rig.sky().mount.wait(ms);
                Err(RecvTimeoutError::Timeout)
            }
        }
    }
}
