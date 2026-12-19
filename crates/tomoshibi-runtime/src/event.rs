// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! What a session tells its listeners. The events follow PHD2's event
//! server, which `tomoshibi-server` speaks, with a few more for the
//! runtime's own work: saved calibrations, failed pulses and dark runs.

use tomoshibi::control::{SettleDone, SettlingProgress};
use tomoshibi::guide_log::CalibrationStep;
use tomoshibi::guider::FrameReport;
use tomoshibi::saved_calibration::{RestoreAdvisory, SavedCalibration};
use tomoshibi::transform::{GuidePulse, Point};
use tomoshibi::{FindResult, Star};

use crate::device::DeviceError;

/// The state a client sees, as PHD2's `EXPOSED_STATE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppState {
    Stopped,
    Selected,
    Calibrating,
    Guiding,
    LostLock,
    Paused,
    Looping,
}

impl AppState {
    /// The name PHD2's event server uses.
    pub fn name(self) -> &'static str {
        match self {
            AppState::Stopped => "Stopped",
            AppState::Selected => "Selected",
            AppState::Calibrating => "Calibrating",
            AppState::Guiding => "Guiding",
            AppState::LostLock => "LostLock",
            AppState::Paused => "Paused",
            AppState::Looping => "Looping",
        }
    }
}

/// How serious an alert is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertKind {
    Info,
    Question,
    Warning,
    Error,
}

/// A guide step, with what PHD2's `GuideStep` event carries.
#[derive(Clone, Debug, PartialEq)]
pub struct GuideStepEvent {
    pub frame: u32,
    /// Seconds since guiding started.
    pub time_s: f64,
    pub report: FrameReport,
    /// The guide error, smoothed, in pixels.
    pub avg_dist: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    AppState(AppState),
    /// A frame taken while not calibrating or guiding, and the star on
    /// it if one was looked for.
    LoopingExposures {
        frame: u32,
        star: Option<Star>,
    },
    LoopingExposuresStopped,
    StarSelected(Point),
    LockPositionSet(Point),
    LockPositionLost,
    LockPositionShiftLimitReached,
    StartCalibration,
    Calibrating(CalibrationStep),
    CalibrationComplete,
    CalibrationFailed(String),
    CalibrationDataFlipped,
    /// A calibration to keep: new, or changed by a flip or an adjustment
    /// for where the scope points. The host stores it in the profile.
    CalibrationSaved(Box<SavedCalibration>),
    /// The saved calibration was put back, with what the checks found.
    CalibrationRestored(Vec<RestoreAdvisory>),
    StartGuiding,
    GuideStep(Box<GuideStepEvent>),
    StarLost {
        frame: u32,
        time_s: f64,
        star_mass: f64,
        snr: f64,
        hfd: f64,
        avg_dist: f64,
        result: FindResult,
    },
    GuidingStopped,
    Paused,
    Resumed,
    SettleBegin,
    Settling(SettlingProgress),
    SettleDone(SettleDone),
    GuidingDithered {
        dx: f64,
        dy: f64,
    },
    Alert {
        message: String,
        kind: AlertKind,
    },
    /// A pulse the guide output did not carry out.
    PulseFailed {
        pulse: GuidePulse,
        error: DeviceError,
    },
    /// The camera or the guide output was connected or disconnected.
    EquipmentChanged {
        camera: bool,
        output: bool,
    },
    /// A dark or defect map run took a frame.
    JobProgress {
        done: u32,
        total: u32,
    },
    DarksComplete {
        exposures_ms: Vec<u32>,
    },
    DefectMapComplete {
        defects: usize,
    },
    JobFailed(String),
    SingleFrameComplete {
        error: Option<String>,
    },
}

/// An event and when it happened.
#[derive(Clone, Debug, PartialEq)]
pub struct EventRecord {
    /// Counts the session's events from 1, so that a reply can be held
    /// back until the events its command caused have gone out.
    pub seq: u64,
    /// Seconds since the Unix epoch.
    pub unix_time: f64,
    pub event: Event,
}
