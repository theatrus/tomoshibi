//! Guide algorithms.
//!
//! An algorithm takes one axis's error for a frame and returns the
//! correction to make. Both are distances along the mount's axis in guide
//! camera pixels, as PHD2 measures them. Each axis has its own instance,
//! because every algorithm but [`Identity`] keeps history.
//!
//! PHD2's defaults are Hysteresis for right ascension and ResistSwitch for
//! declination.
//!
//! PHD2's algorithms are told when guiding starts, stops, pauses, resumes
//! or dithers. The trait keeps PHD2's default responses, which clear the
//! history on a stop, a resume, a dither and guiding being turned back on.
//!
//! Predictive PEC needs the frame's time, exposure and star, the RA rate
//! and where the scope points; the mount passes these to every algorithm
//! each frame through [`GuideAlgorithm::set_context`], and the others
//! ignore them.
//!
//! Settings follow PHD2's rules. A setter returns `false` when it refuses a
//! value, and then applies the fallback PHD2 applies.

pub mod gaussian_process;
mod hysteresis;
mod identity;
mod lowpass;
mod lowpass2;
mod resist_switch;
mod zfilter;
pub mod zfilter_design;

pub use gaussian_process::PredictivePec;
pub use hysteresis::Hysteresis;
pub use identity::Identity;
pub use lowpass::Lowpass;
pub use lowpass2::Lowpass2;
pub use resist_switch::ResistSwitch;
pub use zfilter::ZFilter;

use crate::transform::PierSide;

/// What a frame tells the algorithms besides the error.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlgorithmContext {
    /// When the frame was taken, in milliseconds on any steady clock.
    pub time_ms: u64,
    /// The exposure length, which Predictive PEC predicts across.
    pub exposure_ms: u32,
    /// The guide star's signal-to-noise ratio; zero with no star.
    pub snr: f64,
    /// Pixels the RA axis moves per second of sidereal gear time: the RA
    /// guide rate over the guide speed as a multiple of sidereal. `None`
    /// without a calibration.
    pub ra_gear_rate: Option<f64>,
    /// Right ascension in radians, when the mount reports it.
    pub right_ascension: Option<f64>,
    pub pier_side: PierSide,
}

impl Default for AlgorithmContext {
    fn default() -> Self {
        Self {
            time_ms: 0,
            exposure_ms: 1000,
            snr: 0.0,
            ra_gear_rate: None,
            right_ascension: None,
            pier_side: PierSide::Unknown,
        }
    }
}

/// One axis's guide algorithm.
pub trait GuideAlgorithm {
    /// PHD2's name for the algorithm.
    fn name(&self) -> &'static str;

    /// The name PHD2 writes in its guide log header and settings, as its
    /// `GuideAlgorithmName`: "None" for Identity, "Resist Switch" for
    /// ResistSwitch, and otherwise [`name`](Self::name).
    fn log_name(&self) -> &'static str {
        self.name()
    }

    /// The settings as PHD2 writes them after the name in its guide log
    /// header, as its `GetSettingsSummary`, ending in a new line. Empty
    /// for an algorithm without settings.
    fn settings_summary(&self) -> String {
        String::new()
    }

    /// Returns the correction for this frame's error and updates history.
    fn result(&mut self, input: f64) -> f64;

    /// Clears the history.
    fn reset(&mut self);

    /// The smallest correction the algorithm makes, in pixels, or -1 for
    /// an algorithm without one, as PHD2's `GetMinMove`.
    fn min_move(&self) -> f64 {
        -1.0
    }

    /// The frame's time, exposure, star and pointing, given before
    /// [`result`](Self::result) or [`deduce_result`](Self::deduce_result)
    /// each frame. Only Predictive PEC uses it.
    fn set_context(&mut self, _ctx: &AlgorithmContext) {}

    /// The correction to make when there is no measurement, because the
    /// star was lost or guiding is paused. Zero for every algorithm but
    /// Predictive PEC, as in PHD2.
    fn deduce_result(&mut self) -> f64 {
        0.0
    }

    // The notifications below follow PHD2's `GuideAlgorithm` and keep its
    // defaults, which every algorithm ported so far uses.

    fn guiding_started(&mut self) {}

    fn guiding_stopped(&mut self) {
        self.reset();
    }

    fn guiding_paused(&mut self) {}

    fn guiding_resumed(&mut self) {
        self.reset();
    }

    /// The lock position moved by `amount` pixels along this axis.
    fn guiding_dithered(&mut self, _amount: f64) {
        self.reset();
    }

    fn guiding_dither_settle_done(&mut self, _success: bool) {}

    /// A move of `amount` pixels was made around the algorithm.
    fn direct_move_applied(&mut self, _amount: f64) {}

    /// Guiding was turned back on. History gathered while it was off is
    /// dropped.
    fn guiding_enabled(&mut self) {
        self.reset();
    }

    fn guiding_disabled(&mut self) {}
}
