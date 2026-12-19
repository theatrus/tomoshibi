// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! Runs the tomoshibi guider against equipment.
//!
//! - [`device`]: what the runtime needs from a guide camera and a guide
//!   output.
//! - [`session`]: the frame loop, one frame at a time, with PHD2's fault
//!   handling.
//! - [`command`] and [`event`]: what clients send and hear.
//! - [`runner`]: a session on a thread of its own, driven from any
//!   thread.
//! - [`watchdog`]: devices on threads of their own, so a hung driver
//!   cannot stall the loop.
//! - [`sim`]: a synthetic rig with faults to inject, on simulated time.
//! - [`clock`]: time, real or simulated.

pub mod clock;
pub mod command;
pub mod device;
pub mod event;
pub mod runner;
pub mod session;
pub mod sim;
pub mod stub;
pub mod watchdog;

pub use command::{Command, CommandError, ExposureSetting, Reply, Status};
pub use event::{AppState, Event, EventRecord};
pub use runner::{Handle, Runner};
pub use session::{Session, SessionConfig};
pub use stub::StubOutput;
