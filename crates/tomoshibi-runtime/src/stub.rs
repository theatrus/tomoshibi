// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! A guide output with no mount behind it.
//!
//! It accepts every pulse and moves nothing, taking the pulse's length to
//! do so, as a mount's synchronous guide pulse does. With it a real camera
//! can loop, find a star and take darks; calibration fails, because the
//! star never moves.

use std::time::Duration;

use tomoshibi::transform::GuidePulse;

use crate::device::{DeviceError, GuideOutput};

/// A guide output that moves nothing.
#[derive(Debug, Default)]
pub struct StubOutput {
    connected: bool,
    /// Pulses accepted since the output was made.
    pub pulses: u64,
}

impl StubOutput {
    pub fn new() -> Self {
        Self::default()
    }
}

impl GuideOutput for StubOutput {
    fn name(&self) -> String {
        "Stub mount (moves nothing)".into()
    }

    fn connect(&mut self) -> Result<(), DeviceError> {
        self.connected = true;
        Ok(())
    }

    fn disconnect(&mut self) {
        self.connected = false;
    }

    fn is_connected(&self) -> bool {
        self.connected
    }

    fn pulse(&mut self, pulse: GuidePulse, _timeout_ms: u32) -> Result<(), DeviceError> {
        if !self.connected {
            return Err(DeviceError::NotConnected);
        }
        std::thread::sleep(Duration::from_millis(pulse.duration_ms.max(0) as u64));
        self.pulses += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tomoshibi::Direction;

    #[test]
    fn pulses_need_a_connection_and_are_counted() {
        let mut out = StubOutput::new();
        let pulse = GuidePulse {
            direction: Direction::West,
            duration_ms: 5,
        };
        assert_eq!(out.pulse(pulse, 100), Err(DeviceError::NotConnected));
        out.connect().unwrap();
        out.pulse(pulse, 100).unwrap();
        assert_eq!(out.pulses, 1);
        assert!(out.report().is_none());
    }
}
