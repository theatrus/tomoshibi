// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/cam_ascom.cpp (CameraASCOM::Connect and CameraASCOM::Capture, and
// ASCOM_Image), at commit 9174a18.
//
// cam_ascom.cpp:
// Created by Craig Stark.
// Copyright (c) 2010 Craig Stark
// Copyright (c) 2013-2020 Andy Galasso
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence; see LICENSES/PHD2.txt.
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! An ASCOM camera as a guide camera: full frames at binning 1, as PHD2
//! takes them before it has a subframe to ask for.

use std::thread::sleep;
use std::time::{Duration, Instant};

use tomoshibi::GuideFrame;
use tomoshibi_runtime::device::{CameraProperties, DeviceError, GuideCamera};

use crate::member::{Arg, Backend};

/// Settings for an ASCOM camera.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CameraOptions {
    /// Sets the camera's gain on connecting, when it has one.
    pub gain: Option<i32>,
}

pub struct AscomCamera<B: Backend> {
    backend: B,
    options: CameraOptions,
    connected: bool,
    props: CameraProperties,
    shutter_closed: bool,
    /// The driver returns its image array with the axes swapped.
    swap_axes: bool,
}

impl<B: Backend> AscomCamera<B> {
    pub fn new(backend: B, options: CameraOptions) -> Self {
        let name = backend.describe();
        Self {
            backend,
            options,
            connected: false,
            props: CameraProperties {
                name,
                width: 0,
                height: 0,
                pixel_size_um: None,
                gain: None,
                has_shutter: false,
            },
            shutter_closed: false,
            swap_axes: false,
        }
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    fn open(&mut self) -> Result<(), DeviceError> {
        let b = &mut self.backend;
        b.put("Connected", Arg::Bool(true))?;
        let width = b.get("CameraXSize")?.as_i64()?;
        let height = b.get("CameraYSize")?.as_i64()?;
        if width <= 0 || height <= 0 || width > 65536 || height > 65536 {
            return Err(DeviceError::Failed(format!(
                "the camera reports a {width}x{height} sensor"
            )));
        }
        let name = b
            .get("Name")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|_| b.describe());
        // Optional members: PHD2 carries on without them.
        let pixel_size_um = b.get("PixelSizeX").and_then(|v| v.as_f64()).ok();
        let has_shutter = b
            .get("HasShutter")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if let Some(gain) = self.options.gain {
            b.put(
                "Gain",
                Arg::Short(gain.clamp(i16::MIN as i32, i16::MAX as i32) as i16),
            )?;
        }
        let gain = b
            .get("Gain")
            .and_then(|v| v.as_i64())
            .ok()
            .map(|g| g as i32);
        // A full frame at binning 1. Drivers that cannot bin keep 1.
        let _ = b.put("BinX", Arg::Short(1));
        let _ = b.put("BinY", Arg::Short(1));
        b.put("StartX", Arg::Int(0))?;
        b.put("StartY", Arg::Int(0))?;
        b.put("NumX", Arg::Int(width as i32))?;
        b.put("NumY", Arg::Int(height as i32))?;
        self.props = CameraProperties {
            name,
            width: width as usize,
            height: height as usize,
            pixel_size_um: pixel_size_um.filter(|p| *p > 0.0),
            gain,
            has_shutter,
        };
        self.swap_axes = false;
        Ok(())
    }
}

impl<B: Backend> GuideCamera for AscomCamera<B> {
    fn connect(&mut self) -> Result<(), DeviceError> {
        if self.connected {
            return Ok(());
        }
        match self.open() {
            Ok(()) => {
                self.connected = true;
                Ok(())
            }
            Err(e) => {
                let _ = self.backend.put("Connected", Arg::Bool(false));
                Err(e)
            }
        }
    }

    fn disconnect(&mut self) {
        if self.connected {
            let _ = self.backend.put("Connected", Arg::Bool(false));
            self.connected = false;
        }
    }

    fn is_connected(&self) -> bool {
        self.connected
    }

    fn properties(&self) -> CameraProperties {
        self.props.clone()
    }

    fn capture(&mut self, exposure_ms: u32, timeout_ms: u32) -> Result<GuideFrame, DeviceError> {
        if !self.connected {
            return Err(DeviceError::NotConnected);
        }
        let dark = self.props.has_shutter && self.shutter_closed;
        self.backend.call(
            "StartExposure",
            &[
                ("Duration", Arg::Float(f64::from(exposure_ms) / 1000.0)),
                ("Light", Arg::Bool(!dark)),
            ],
        )?;
        let started = Instant::now();
        let deadline = Duration::from_millis(u64::from(exposure_ms) + u64::from(timeout_ms));
        // Sleep until near the end of the exposure, then poll every 20 ms.
        if exposure_ms > 100 {
            sleep(Duration::from_millis(u64::from(exposure_ms) - 100));
        }
        loop {
            sleep(Duration::from_millis(20));
            if self.backend.get("ImageReady")?.as_bool()? {
                break;
            }
            if started.elapsed() > deadline {
                // PHD2 disconnects a camera whose frame never comes.
                self.disconnect();
                return Err(DeviceError::Timeout);
            }
        }
        let mut image = self.backend.image()?;
        let (w, h) = (self.props.width, self.props.height);
        // Some drivers give the array's axes the other way round; PHD2
        // takes the pixels in order and swaps the sizes.
        if !self.swap_axes && image.width == h && image.height == w && w != h {
            self.swap_axes = true;
        }
        if self.swap_axes {
            std::mem::swap(&mut image.width, &mut image.height);
        }
        GuideFrame::new(image.width, image.height, image.pixels)
            .map_err(|e| DeviceError::Failed(format!("{e:?}")))
    }

    fn set_shutter_closed(&mut self, closed: bool) {
        self.shutter_closed = closed;
    }
}

impl<B: Backend> Drop for AscomCamera<B> {
    fn drop(&mut self) {
        self.disconnect();
    }
}
