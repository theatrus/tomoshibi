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
//! Settings follow PHD2's rules. A setter returns `false` when it refuses a
//! value, and then applies the fallback PHD2 applies.

mod hysteresis;
mod identity;
mod lowpass;
mod lowpass2;
mod resist_switch;
mod zfilter;
pub mod zfilter_design;

pub use hysteresis::Hysteresis;
pub use identity::Identity;
pub use lowpass::Lowpass;
pub use lowpass2::Lowpass2;
pub use resist_switch::ResistSwitch;
pub use zfilter::ZFilter;

/// One axis's guide algorithm.
pub trait GuideAlgorithm {
    /// PHD2's name for the algorithm.
    fn name(&self) -> &'static str;

    /// Returns the correction for this frame's error and updates history.
    fn result(&mut self, input: f64) -> f64;

    /// Clears the history.
    fn reset(&mut self);

    /// The smallest correction the algorithm makes, in pixels, or -1 for
    /// an algorithm without one, as PHD2's `GetMinMove`.
    fn min_move(&self) -> f64 {
        -1.0
    }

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
