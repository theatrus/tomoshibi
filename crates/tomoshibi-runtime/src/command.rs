// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! Commands to a session, and their replies.
//!
//! The commands follow what PHD2's event server lets a client do, with a
//! few more for manual control: stopping guiding while looping goes on,
//! and the dark and defect map runs.

use std::fmt;
use std::sync::Arc;
use std::sync::mpsc::Sender;

use tomoshibi::calibration::DecGuideMode;
use tomoshibi::control::{ControlFailure, SettleParams};
use tomoshibi::exposure::ExposureDelay;
use tomoshibi::guider::LockShift;
use tomoshibi::profile::RigProfile;
use tomoshibi::saved_calibration::SavedCalibration;
use tomoshibi::transform::{GuidePulse, Point};
use tomoshibi::{GuideFrame, Rect, Star};

use crate::device::DeviceError;
use crate::event::{AppState, EventRecord};

/// How exposures are chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExposureSetting {
    Fixed(u32),
    /// PHD2's automatic exposure, within the profile's limits.
    Auto,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Connects the camera and the guide output, and restores the saved
    /// calibration if the profile says to.
    Connect,
    Disconnect,
    /// Starts looping exposures.
    Loop,
    /// Stops exposures, and with them calibration or guiding.
    StopCapture,
    /// Chooses a guide star on the last frame.
    FindStar {
        roi: Option<Rect>,
    },
    DeselectStar,
    /// Moves the lock position. Unless `exact`, to the star nearest it.
    SetLockPosition {
        x: f64,
        y: f64,
        exact: bool,
    },
    /// Calibrates if needed, guides and settles, as PHD2's `guide`.
    Guide {
        settle: SettleParams,
        recalibrate: bool,
        roi: Option<Rect>,
    },
    /// Dithers and settles, as PHD2's `dither`.
    Dither {
        pixels: f64,
        ra_only: bool,
        settle: SettleParams,
    },
    /// Pauses or resumes guiding. A full pause stops exposures too.
    SetPaused {
        paused: bool,
        full: bool,
    },
    /// Stops calibration or guiding; looping goes on.
    StopGuiding,
    SetExposure(ExposureSetting),
    ClearCalibration,
    /// Flips the calibration for the other side of the pier.
    FlipCalibration,
    /// A manual pulse, refused while calibrating or guiding.
    GuidePulse(GuidePulse),
    SetGuideOutputEnabled(bool),
    SetDecGuideMode(DecGuideMode),
    /// Sets the lock shift rate, as PHD2's `SetLockPosShiftRate`, without
    /// turning it on or off.
    SetLockShift(LockShift),
    /// Turns lock shift on or off.
    EnableLockShift(bool),
    /// The pause between frames.
    SetExposureDelay(ExposureDelay),
    /// Takes one frame, when not looping.
    CaptureSingleFrame {
        exposure_ms: Option<u32>,
    },
    /// Builds a dark library: `frames` darks at each exposure.
    TakeDarks {
        exposures_ms: Vec<u32>,
        frames: u32,
    },
    /// Builds a defect map from `frames` darks at `exposure_ms`.
    BuildDefectMap {
        exposure_ms: u32,
        frames: u32,
        cold_aggressiveness: u8,
        hot_aggressiveness: u8,
    },
    /// Abandons a dark or defect map run.
    AbortJob,
    /// Puts the profile's saved calibration back on the mount.
    RestoreCalibration,
    Status,
    /// The last frame and the star on it.
    StarImage,
    /// The calibration in use, as it would be saved.
    Calibration,
    /// The profile as it now stands, with the saved calibration, to keep
    /// it between sessions.
    Profile,
    /// Stops the session's thread.
    Shutdown,
}

/// A snapshot of the session.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub app_state: AppState,
    pub camera_connected: bool,
    pub output_connected: bool,
    pub capturing: bool,
    pub paused: bool,
    pub calibrated: bool,
    pub settling: bool,
    pub exposure_ms: u32,
    pub auto_exposure: bool,
    pub lock_position: Option<Point>,
    pub star: Option<Point>,
    pub guide_output_enabled: bool,
    pub dec_guide_mode: DecGuideMode,
    /// The lock shift rate, if one has been set.
    pub lock_shift: Option<LockShift>,
    pub lock_shift_enabled: bool,
    /// The lock shift rate on the camera, in pixels per second, once
    /// guiding has worked it out.
    pub lock_shift_camera_rate: Option<Point>,
    /// Arc-seconds per pixel, if the profile gives the scale.
    pub pixel_scale: Option<f64>,
    pub search_region: i32,
    /// The size of the last frame.
    pub frame_size: Option<(usize, usize)>,
    /// The camera's full frame size, when connected.
    pub camera_frame_size: Option<(usize, usize)>,
    pub camera_name: String,
    pub output_name: String,
    pub profile_name: String,
    pub binning: u32,
    pub exposure_delay: ExposureDelay,
    /// Frames taken since the session began.
    pub frames: u32,
    /// A dark or defect map run under way: frames taken and to take.
    pub job: Option<(u32, u32)>,
}

/// The last frame, as PHD2's `get_star_image` serves it.
#[derive(Clone, Debug)]
pub struct FrameSnapshot {
    pub frame: Arc<GuideFrame>,
    pub number: u32,
    pub star: Option<Star>,
}

impl PartialEq for FrameSnapshot {
    /// The same frame, not just equal pixels.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.frame, &other.frame)
            && self.number == other.number
            && self.star == other.star
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Ok,
    Point(Point),
    Status(Box<Status>),
    Frame(Option<FrameSnapshot>),
    Calibration(Option<Box<SavedCalibration>>),
    Profile(Box<RigProfile>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum CommandError {
    CameraNotConnected,
    OutputNotConnected,
    NotCapturing,
    /// Looping, guiding or a run is under way, which the command cannot
    /// interrupt.
    Busy,
    NotGuiding,
    NotCalibrated,
    /// No frame has been taken yet.
    NoFrame,
    NoStar,
    /// The lock position is outside the frame or too near its edge.
    InvalidLockPosition,
    Control(ControlFailure),
    Device(DeviceError),
    Invalid(String),
    /// The session has stopped.
    Stopped,
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CommandError::CameraNotConnected => f.write_str("camera not connected"),
            CommandError::OutputNotConnected => f.write_str("mount not connected"),
            CommandError::NotCapturing => f.write_str("not capturing"),
            CommandError::Busy => f.write_str("busy"),
            CommandError::NotGuiding => f.write_str("not guiding"),
            CommandError::NotCalibrated => f.write_str("not calibrated"),
            CommandError::NoFrame => f.write_str("no frame yet"),
            CommandError::NoStar => f.write_str("no star found"),
            CommandError::InvalidLockPosition => f.write_str("could not set lock position"),
            CommandError::Control(why) => write!(f, "{why:?}"),
            CommandError::Device(e) => write!(f, "{e}"),
            CommandError::Invalid(why) => f.write_str(why),
            CommandError::Stopped => f.write_str("the session has stopped"),
        }
    }
}

impl std::error::Error for CommandError {}

/// A reply, and how many events the session had sent when it was made:
/// all those its command caused.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub result: Result<Reply, CommandError>,
    pub events_sent: u64,
}

/// What goes to the session's thread.
pub enum Request {
    /// A command, with where to send the reply.
    Command {
        command: Command,
        reply: Option<Sender<Answer>>,
    },
    /// Send events here from now on.
    Subscribe(Sender<EventRecord>),
}
