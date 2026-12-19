// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! What the runtime needs from a guide camera and a guide output.
//!
//! A driver for real equipment implements these traits. A driver that can
//! hang should give up by itself after the timeout it is passed, as PHD2's
//! drivers do; [`crate::watchdog`] wraps one that cannot, so that a stuck
//! call cannot stall the frame loop.

use std::fmt;

use tomoshibi::GuideFrame;
use tomoshibi::calibration::Coordinates;
use tomoshibi::transform::{GuidePulse, Pointing};

/// Why a device call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceError {
    NotConnected,
    /// The device did not finish in time.
    Timeout,
    /// The mount is slewing, so it cannot guide.
    Slewing,
    Failed(String),
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeviceError::NotConnected => f.write_str("not connected"),
            DeviceError::Timeout => f.write_str("timed out"),
            DeviceError::Slewing => f.write_str("the mount is slewing"),
            DeviceError::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for DeviceError {}

/// What a camera reports about itself.
#[derive(Clone, Debug, PartialEq)]
pub struct CameraProperties {
    pub name: String,
    /// The full frame size in pixels, at binning 1.
    pub width: usize,
    pub height: usize,
    pub pixel_size_um: Option<f64>,
    pub gain: Option<i32>,
    /// Whether the camera has a shutter, so that darks can be taken
    /// without covering the scope.
    pub has_shutter: bool,
}

/// A guide camera.
pub trait GuideCamera: Send {
    fn connect(&mut self) -> Result<(), DeviceError>;
    fn disconnect(&mut self);
    fn is_connected(&self) -> bool;
    fn properties(&self) -> CameraProperties;
    /// Takes a frame. A driver gives up with [`DeviceError::Timeout`] when
    /// the frame has not arrived `timeout_ms` after the exposure should
    /// have ended, as PHD2's drivers do.
    fn capture(&mut self, exposure_ms: u32, timeout_ms: u32) -> Result<GuideFrame, DeviceError>;
    /// Closes or opens the shutter, for darks. Cameras without one ignore
    /// this, and the scope must be covered.
    fn set_shutter_closed(&mut self, _closed: bool) {}
}

/// What a mount reports about where it points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MountReport {
    pub pointing: Pointing,
    pub coordinates: Option<Coordinates>,
    /// The guide speeds in RA and Dec, in the units of
    /// [`tomoshibi::calibration::CalibrationSettings::guide_speeds`].
    pub guide_speeds: Option<(f64, f64)>,
}

/// Where guide pulses go: a mount's pulse guide or ST-4 port.
pub trait GuideOutput: Send {
    fn name(&self) -> String;
    fn connect(&mut self) -> Result<(), DeviceError>;
    fn disconnect(&mut self);
    fn is_connected(&self) -> bool;
    /// Sends a pulse and returns when it has finished. A driver gives up
    /// with [`DeviceError::Timeout`] after `timeout_ms`, and reports
    /// [`DeviceError::Slewing`] when the mount is slewing.
    fn pulse(&mut self, pulse: GuidePulse, timeout_ms: u32) -> Result<(), DeviceError>;
    /// Where the mount points, if it can say.
    fn report(&mut self) -> Option<MountReport> {
        None
    }
}

/// How long PHD2's ASCOM driver waits past a pulse's length for the mount
/// to finish it: a one second grace period and a second more.
pub const PULSE_TIMEOUT_GRACE_MS: u32 = 2000;
