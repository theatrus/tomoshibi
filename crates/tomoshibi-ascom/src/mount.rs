// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/scope_ascom.cpp (ScopeASCOM::Connect, ScopeASCOM::Guide,
// GetGuideRates, GetDeclinationRadians and SideOfPier), at commit 9174a18.
//
// scope_ascom.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
// Modified by Bret McKee
// Copyright (c) 2012-2013 Bret McKee
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence; see LICENSES/PHD2.txt.
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! An ASCOM telescope as a guide output: pulse guiding, with the pointing
//! and guide rates it reports.

use std::thread::sleep;
use std::time::{Duration, Instant};

use tomoshibi::Direction;
use tomoshibi::calibration::Coordinates;
use tomoshibi::transform::{GuidePulse, PierSide, Pointing};
use tomoshibi_runtime::device::{DeviceError, GuideOutput, MountReport};

use crate::member::{Arg, Backend};

pub struct AscomMount<B: Backend> {
    backend: B,
    connected: bool,
    can_pulse_guide: bool,
    name: String,
}

/// ASCOM's `GuideDirections`.
fn ascom_direction(d: Direction) -> i16 {
    match d {
        Direction::North => 0,
        Direction::South => 1,
        Direction::East => 2,
        Direction::West => 3,
    }
}

impl<B: Backend> AscomMount<B> {
    pub fn new(backend: B) -> Self {
        let name = backend.describe();
        Self {
            backend,
            connected: false,
            can_pulse_guide: false,
            name,
        }
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    fn slewing(&mut self) -> Result<bool, DeviceError> {
        self.backend.get("Slewing")?.as_bool()
    }

    fn guiding(&mut self) -> Result<bool, DeviceError> {
        self.backend.get("IsPulseGuiding")?.as_bool()
    }

    fn check_slewing(&mut self) -> Result<(), DeviceError> {
        if self.slewing()? {
            return Err(DeviceError::Slewing);
        }
        Ok(())
    }
}

impl<B: Backend> GuideOutput for AscomMount<B> {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn connect(&mut self) -> Result<(), DeviceError> {
        if self.connected {
            return Ok(());
        }
        self.backend.put("Connected", Arg::Bool(true))?;
        if let Ok(name) = self.backend.get("Name").and_then(|v| v.as_str()) {
            self.name = name;
        }
        // PHD2 connects to a mount without pulse guiding and warns when it
        // is asked to guide.
        self.can_pulse_guide = self
            .backend
            .get("CanPulseGuide")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        self.connected = true;
        Ok(())
    }

    fn disconnect(&mut self) {
        if self.connected {
            // A mount is usually shared with the imaging program: leave
            // it connected unless disconnecting touches only us.
            if self.backend.disconnect_is_private() {
                let _ = self.backend.put("Connected", Arg::Bool(false));
            }
            self.connected = false;
        }
    }

    fn is_connected(&self) -> bool {
        self.connected
    }

    fn pulse(&mut self, pulse: GuidePulse, timeout_ms: u32) -> Result<(), DeviceError> {
        if !self.connected {
            return Err(DeviceError::NotConnected);
        }
        if !self.can_pulse_guide {
            return Err(DeviceError::Failed(
                "the ASCOM driver does not support PulseGuide; check its settings".into(),
            ));
        }
        let duration = pulse.duration_ms.max(0);
        self.check_slewing()?;
        // A pulse still running: wait up to a second for it to end.
        if self.guiding()? {
            let mut stopped = false;
            for _ in 0..20 {
                sleep(Duration::from_millis(50));
                self.check_slewing()?;
                if !self.guiding()? {
                    stopped = true;
                    break;
                }
            }
            if !stopped {
                return Err(DeviceError::Failed(
                    "the mount is still moving after a second".into(),
                ));
            }
        }
        let started = Instant::now();
        self.backend.call(
            "PulseGuide",
            &[
                ("Direction", Arg::Short(ascom_direction(pulse.direction))),
                ("Duration", Arg::Int(duration)),
            ],
        )?;
        // A driver may return as the pulse starts: wait out its length.
        let elapsed = started.elapsed().as_millis() as i64;
        if elapsed < i64::from(duration) {
            sleep(Duration::from_millis(
                (i64::from(duration) - elapsed + 10) as u64,
            ));
        }
        loop {
            if !self.guiding()? {
                return Ok(());
            }
            self.check_slewing()?;
            if started.elapsed() > Duration::from_millis(u64::from(timeout_ms)) {
                return Err(DeviceError::Timeout);
            }
            sleep(Duration::from_millis(20));
        }
    }

    fn report(&mut self) -> Option<MountReport> {
        if !self.connected {
            return None;
        }
        let b = &mut self.backend;
        let dec = b.get("Declination").and_then(|v| v.as_f64()).ok();
        let ra = b.get("RightAscension").and_then(|v| v.as_f64()).ok();
        let pier_side = match b.get("SideOfPier").and_then(|v| v.as_i64()) {
            Ok(0) => PierSide::East,
            Ok(1) => PierSide::West,
            _ => PierSide::Unknown,
        };
        // Degrees per second; any unit will do as only the ratio is used.
        let rates = b
            .get("GuideRateRightAscension")
            .and_then(|v| v.as_f64())
            .and_then(|r| Ok((r, b.get("GuideRateDeclination")?.as_f64()?)))
            .ok()
            .filter(|(r, d)| *r > 0.0 && *d > 0.0)
            .map(|(r, d)| (r * 3600.0, d * 3600.0));
        Some(MountReport {
            pointing: Pointing {
                declination: dec.map(f64::to_radians),
                right_ascension: ra.map(|h| (h * 15.0).to_radians()),
                pier_side,
                ..Pointing::default()
            },
            coordinates: ra.zip(dec).map(|(ra, dec)| Coordinates { ra, dec }),
            guide_speeds: rates,
        })
    }
}

impl<B: Backend> Drop for AscomMount<B> {
    fn drop(&mut self) {
        self.disconnect();
    }
}
