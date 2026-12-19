//! tomoshibi is a telescope autoguiding engine, ported to Rust from PHD2.
//!
//! The crate opens no device and reads no clock. A caller gives it guide
//! frames and gets star measurements and corrections back, so the same
//! code runs against a camera, a recording or a synthetic frame.
//!
//! What is here so far:
//!
//! - [`star::find`], PHD2's guide star measurement.
//! - [`algorithm`], the Identity, Hysteresis, ResistSwitch, Lowpass and
//!   Lowpass2 guide algorithms.
//! - [`stats::WindowedAxisStats`], the running statistics the Lowpass
//!   algorithms use.
//!
//! The port reproduces PHD2's behaviour before it improves on it. Where it
//! differs, the item's documentation says so. See `NOTICE.md` for the
//! source of each file.

pub mod algorithm;
pub mod frame;
pub mod star;
pub mod stats;

pub use frame::{FrameError, GuideFrame, Rect};
pub use star::{FindMode, FindResult, Star};
