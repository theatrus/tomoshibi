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

    /// Clears the history. PHD2 does this when guiding starts and after a
    /// dither.
    fn reset(&mut self);
}
