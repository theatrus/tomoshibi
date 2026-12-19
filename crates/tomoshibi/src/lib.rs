//! tomoshibi is a telescope autoguiding engine, ported to Rust from PHD2.
//!
//! The crate opens no device and reads no clock. A caller gives it guide
//! frames and gets star measurements and corrections back, so the same
//! code runs against a camera, a recording or a synthetic frame.
//!
//! What is here so far:
//!
//! - [`star::find`], PHD2's guide star measurement.
//! - [`autofind::auto_find`], PHD2's automatic guide star choice.
//! - [`algorithm`], the Identity, Hysteresis, ResistSwitch, Lowpass,
//!   Lowpass2, Z-filter and Predictive PEC guide algorithms.
//! - [`transform::MountTransform`], PHD2's transform between camera and
//!   mount coordinates, with its adjustments for a meridian flip,
//!   declination, rotator and binning, and the guide pulse lengths.
//! - [`calibration::Calibrator`], PHD2's calibration, given star positions
//!   and answering with guide pulses, and its sanity checks.
//! - [`guider::Guider`], PHD2's guide loop: star tracking, calibration,
//!   lost stars, the mass and jump checks, and multi-star guiding.
//! - [`mount::GuideMount`], PHD2's guide step: the algorithms, the pulse
//!   limits, the Dec guide mode and backlash compensation.
//! - [`backlash::BacklashComp`], PHD2's Dec backlash compensation, and
//!   [`backlash::BacklashMeasurement`], the Guiding Assistant's
//!   measurement of it.
//! - Lock position shift for comets, in [`guider::Guider`].
//! - [`assistant::GuidingAssistant`], PHD2's Guiding Assistant: drift,
//!   seeing, polar alignment error and backlash, and the settings it
//!   recommends from them.
//! - [`dither::Ditherer`], PHD2's random and spiral dithers.
//! - [`control::Controller`], PHD2's guide and dither requests, which wait
//!   for guiding to settle.
//! - [`guide_log`], a reader for PHD2 guide logs that replays them
//!   through the algorithms, to check the port against PHD2's output.
//! - [`log_writer::GuideLogWriter`], PHD2's guide log writer, whose logs
//!   PHD2 Log Viewer and [`guide_log`] read.
//! - [`pipeline::FramePipeline`], the path from a camera frame to the
//!   guider: [`darks`] (the dark library, defect maps and their builder)
//!   and [`image`] (software binning, noise reduction, frame statistics).
//! - [`exposure`], PHD2's automatic exposure, time lapse and variable
//!   delay.
//! - [`saved_calibration::SavedCalibration`], a calibration kept between
//!   sessions, with PHD2's checks when it is restored.
//! - [`setup`], PHD2's calibration step calculator, new-profile settings
//!   and calibration assistant.
//! - [`profile::RigProfile`], a rig's settings in one place, with
//!   starting points for kinds of mount.
//! - [`expert::SetupExpert`], which calibrates, grades the calibration,
//!   runs the Guiding Assistant and applies what it measures.
//! - [`stats`], the running statistics and filters the Lowpass
//!   algorithms, the multi-star guider and the Guiding Assistant use.
//!
//! The port reproduces PHD2's behaviour before it improves on it. Where it
//! differs, the item's documentation says so. See `NOTICE.md` for the
//! source of each file.

pub mod algorithm;
pub mod assistant;
pub mod autofind;
pub mod backlash;
pub mod calibration;
pub mod control;
pub mod darks;
pub mod direction;
pub mod dither;
pub mod expert;
pub mod exposure;
pub mod frame;
pub mod guide_log;
pub mod guider;
pub mod image;
pub mod log_writer;
pub mod mount;
pub mod pipeline;
pub mod profile;
pub mod saved_calibration;
pub mod setup;
pub mod star;
pub mod stats;
pub mod transform;

pub use direction::Direction;
pub use frame::{FrameError, GuideFrame, Rect};
pub use star::{FindMode, FindResult, Star};
