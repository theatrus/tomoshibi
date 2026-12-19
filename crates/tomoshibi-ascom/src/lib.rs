// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! ASCOM cameras and mounts for tomoshibi, so it can stand in for PHD2
//! with the same equipment.
//!
//! The camera and mount logic ([`AscomCamera`], [`AscomMount`]) is written
//! once against [`Backend`], the ASCOM members by name. Two backends
//! carry them:
//!
//! - [`alpaca::AlpacaBackend`]: Alpaca over HTTP, on every platform.
//! - `com::ComBackend` (Windows only): a COM driver by ProgID, called
//!   through `IDispatch` on its own single-threaded apartment, as PHD2
//!   calls its ASCOM drivers.

pub mod alpaca;
mod camera;
#[cfg(windows)]
pub mod com;
mod member;
mod mount;

pub use camera::{AscomCamera, CameraOptions};
pub use member::{Arg, Backend, Image, Value};
pub use mount::AscomMount;
