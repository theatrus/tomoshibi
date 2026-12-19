// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! PulsarFab regain cameras as tomoshibi guide cameras.
//!
//! [`RegainCamera`] drives a camera through `regain-core`'s camera
//! session, which runs the camera's driver in a `regain-device` worker
//! process of its own and recovers failed exposures and downloads. The
//! worker must come from the same regain commit as `regain-core`; this
//! crate builds one (the `worker` feature), to be installed beside the
//! program that uses the adapter.
//!
//! The adapter takes full frames at binning 1, as 16-bit pixels, with the
//! width a multiple of 8 and the height a multiple of 2, as regain's
//! Alpaca camera does. A capture that does not finish within the exposure
//! and the guider's timeout is given up: the session and its worker are
//! closed, and the guider's reconnect follows, as PHD2's camera timeout.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use regain_core::{
    CancellationToken, Diagnostic, Exposure, RecoveryOptions, Runtime, Selection, Session,
};
use serde_json::{Value, json};
use tomoshibi::GuideFrame;
use tomoshibi_runtime::device::{CameraProperties, DeviceError, GuideCamera};

/// regain's control number for gain.
pub const CONTROL_GAIN: i32 = 0;
/// regain's control number for offset.
pub const CONTROL_OFFSET: i32 = 5;

/// How long connecting may take, worker start and recovery included.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// How long closing may take before the worker is left to be killed.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

/// Which camera, and how to reach it.
#[derive(Clone, Debug)]
pub struct RegainSettings {
    /// The folder holding `regain-device`.
    pub worker_dir: PathBuf,
    /// The vendor SDK library, for the SDK backend.
    pub sdk: PathBuf,
    /// The camera's model name as regain lists it, such as
    /// `ZWO ASI120MM Mini`; `None` takes the first camera found.
    pub model: Option<String>,
    pub serial: Option<String>,
    /// regain's SDK-free USB backend rather than the vendor SDK.
    pub direct: bool,
    /// Falls back to the SDK when the direct backend fails.
    pub sdk_fallback: bool,
    pub gain: Option<i64>,
    pub offset: Option<i64>,
    /// regain's simulated camera, which opens no hardware.
    pub simulate: bool,
}

impl RegainSettings {
    /// The first camera found, through the vendor SDK, with the worker in
    /// `worker_dir` and the SDK library beside it.
    pub fn new(worker_dir: PathBuf) -> Self {
        let sdk = worker_dir.join(default_sdk_library());
        Self {
            worker_dir,
            sdk,
            model: None,
            serial: None,
            direct: false,
            sdk_fallback: false,
            gain: None,
            offset: None,
            simulate: false,
        }
    }

    fn runtime(&self) -> Runtime {
        Runtime {
            directory: self.worker_dir.clone(),
            sdk: self.sdk.clone(),
            simulate: self.simulate,
            sdk_simulation: self.simulate.then(|| json!({"instant": false})),
        }
    }
}

/// The ZWO SDK library's file name on this platform.
pub fn default_sdk_library() -> &'static str {
    if cfg!(windows) {
        "ASICamera2.dll"
    } else if cfg!(target_os = "macos") {
        "libASICamera2.dylib"
    } else {
        "libASICamera2.so"
    }
}

/// A camera found by [`list_cameras`].
#[derive(Clone, Debug, PartialEq)]
pub struct FoundCamera {
    pub model: String,
    pub serial: Option<String>,
}

fn log_nothing() -> Diagnostic {
    Arc::new(|_, _, _| {})
}

fn executor() -> Result<tokio::runtime::Runtime, DeviceError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| DeviceError::Failed(format!("could not start the camera runtime: {e}")))
}

fn failed(e: anyhow::Error) -> DeviceError {
    DeviceError::Failed(format!("{e:#}"))
}

/// The cameras regain can see, without opening any.
pub fn list_cameras(settings: &RegainSettings) -> Result<Vec<FoundCamera>, DeviceError> {
    let rt = executor()?;
    let token = CancellationToken::new();
    let rows = rt
        .block_on(async {
            tokio::time::timeout(
                CONNECT_TIMEOUT,
                settings
                    .runtime()
                    .list(settings.direct, log_nothing(), &token),
            )
            .await
        })
        .map_err(|_| DeviceError::Timeout)?
        .map_err(failed)?;
    Ok(rows
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|r| {
                    Some(FoundCamera {
                        model: r["name"].as_str()?.to_owned(),
                        serial: r["serial"].as_str().map(str::to_owned),
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

/// A regain camera.
pub struct RegainCamera {
    settings: RegainSettings,
    log: Diagnostic,
    rt: tokio::runtime::Runtime,
    session: Option<Session>,
    props: CameraProperties,
    shutter_closed: bool,
}

impl RegainCamera {
    /// `log` receives regain's diagnostics: level, event and message.
    pub fn new(settings: RegainSettings, log: Diagnostic) -> Result<Self, DeviceError> {
        let name = settings
            .model
            .clone()
            .unwrap_or_else(|| "regain camera".into());
        Ok(Self {
            settings,
            log,
            rt: executor()?,
            session: None,
            props: CameraProperties {
                name,
                width: 0,
                height: 0,
                pixel_size_um: None,
                gain: None,
                has_shutter: false,
            },
            shutter_closed: false,
        })
    }

    /// Whether the open camera has a colour sensor.
    pub fn is_colour(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.snapshot().info["color"] == true)
    }

    fn close(&mut self) {
        if let Some(mut session) = self.session.take() {
            let _ = self
                .rt
                .block_on(async { tokio::time::timeout(CLOSE_TIMEOUT, session.close()).await });
        }
    }

    fn open(&mut self) -> Result<Session, DeviceError> {
        let (model, serial) = match &self.settings.model {
            Some(m) => (m.clone(), self.settings.serial.clone()),
            None => {
                let found = list_cameras(&self.settings)?;
                let first = found
                    .into_iter()
                    .find(|c| self.settings.serial.is_none() || c.serial == self.settings.serial)
                    .ok_or_else(|| DeviceError::Failed("regain found no camera".into()))?;
                (first.model, first.serial)
            }
        };
        let selection = Selection {
            name: model,
            serial,
            direct: self.settings.direct,
            sdk_fallback: self.settings.sdk_fallback,
            recovery: RecoveryOptions::default(),
        };
        let mut session =
            Session::new(selection, self.settings.runtime(), self.log.clone()).map_err(failed)?;
        let token = CancellationToken::new();
        let gain = self.settings.gain;
        let offset = self.settings.offset;
        let opened = self.rt.block_on(async {
            tokio::time::timeout(CONNECT_TIMEOUT, async {
                session.connect(&token).await?;
                if let Some(g) = gain {
                    Session::queue_control(&session.status, CONTROL_GAIN, g)?;
                }
                if let Some(o) = offset {
                    Session::queue_control(&session.status, CONTROL_OFFSET, o)?;
                }
                session.refresh(&token).await
            })
            .await
        });
        match opened {
            Ok(Ok(())) => Ok(session),
            Ok(Err(e)) => {
                let _ = self
                    .rt
                    .block_on(async { tokio::time::timeout(CLOSE_TIMEOUT, session.close()).await });
                Err(failed(e))
            }
            Err(_) => {
                token.cancel();
                let _ = self
                    .rt
                    .block_on(async { tokio::time::timeout(CLOSE_TIMEOUT, session.close()).await });
                Err(DeviceError::Timeout)
            }
        }
    }
}

/// The camera's properties from regain's camera description.
fn properties(info: &Value, values_gain: Option<i64>) -> CameraProperties {
    let dim = |k: &str| info[k].as_u64().unwrap_or(0) as usize;
    CameraProperties {
        name: info["name"].as_str().unwrap_or("regain camera").to_owned(),
        width: dim("width") / 8 * 8,
        height: dim("height") / 2 * 2,
        pixel_size_um: info["pixelSize"].as_f64().filter(|p| *p > 0.0),
        gain: values_gain.and_then(|g| i32::try_from(g).ok()),
        has_shutter: info["shutter"] == true,
    }
}

/// regain's 16-bit little-endian pixels as a guide frame.
fn frame(width: u32, height: u32, pixels: &[u8]) -> Result<GuideFrame, DeviceError> {
    let (w, h) = (width as usize, height as usize);
    if pixels.len() != w * h * 2 {
        return Err(DeviceError::Failed(format!(
            "regain sent {} bytes for a {w}x{h} frame",
            pixels.len()
        )));
    }
    let data = pixels
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b))
        .collect();
    GuideFrame::new(w, h, data).map_err(|e| DeviceError::Failed(format!("{e:?}")))
}

impl GuideCamera for RegainCamera {
    fn connect(&mut self) -> Result<(), DeviceError> {
        if self.session.is_some() {
            return Ok(());
        }
        let session = self.open()?;
        let status = session.snapshot();
        self.props = properties(&status.info, status.values.get(&CONTROL_GAIN).copied());
        self.session = Some(session);
        Ok(())
    }

    fn disconnect(&mut self) {
        self.close();
    }

    fn is_connected(&self) -> bool {
        self.session.is_some()
    }

    fn properties(&self) -> CameraProperties {
        self.props.clone()
    }

    fn capture(&mut self, exposure_ms: u32, timeout_ms: u32) -> Result<GuideFrame, DeviceError> {
        let exposure = Exposure {
            width: self.props.width as u32,
            height: self.props.height as u32,
            bin: 1,
            x: 0,
            y: 0,
            microseconds: u64::from(exposure_ms) * 1000,
            dark: self.shutter_closed,
        };
        let Some(session) = self.session.as_mut() else {
            return Err(DeviceError::NotConnected);
        };
        let token = CancellationToken::new();
        let limit = Duration::from_millis(u64::from(exposure_ms) + u64::from(timeout_ms));
        let result = self.rt.block_on(async {
            tokio::time::timeout(limit, session.capture(exposure, &token)).await
        });
        match result {
            Ok(Ok(f)) => frame(f.exposure.width, f.exposure.height, &f.pixels),
            Ok(Err(e)) => Err(failed(e)),
            Err(_) => {
                token.cancel();
                self.close();
                Err(DeviceError::Timeout)
            }
        }
    }

    fn set_shutter_closed(&mut self, closed: bool) {
        self.shutter_closed = closed;
    }
}

impl Drop for RegainCamera {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_rounded_as_regain_alpaca_rounds_them() {
        let info = json!({"name": "ZWO ASI120MM Mini", "width": 1281, "height": 961,
            "pixelSize": 3.75, "shutter": false});
        let p = properties(&info, Some(120));
        assert_eq!((p.width, p.height), (1280, 960));
        assert_eq!(p.pixel_size_um, Some(3.75));
        assert_eq!(p.gain, Some(120));
        assert!(!p.has_shutter);
        assert_eq!(
            properties(&json!({"pixelSize": 0.0}), None).pixel_size_um,
            None
        );
    }

    #[test]
    fn pixels_are_little_endian() {
        let f = frame(2, 1, &[0x34, 0x12, 0xff, 0x00]).unwrap();
        assert_eq!(f.data(), &[0x1234, 0x00ff]);
        assert!(frame(2, 2, &[0; 4]).is_err());
    }
}
