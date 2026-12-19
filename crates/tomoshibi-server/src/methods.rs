// Ported in part from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/event_server.cpp (the methods, their parameters, results and
// errors), at commit 9174a18.
//
// event_server.cpp:
// Created by Andy Galasso.
// Copyright (c) 2013 Andy Galasso.
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! PHD2's JSON-RPC methods, on a tomoshibi session.

use serde_json::Value;

use tomoshibi::calibration::DecGuideMode;
use tomoshibi::control::{ControlFailure, SettleParams};
use tomoshibi::exposure::{ExposureDelay, VariableDelay};
use tomoshibi::guider::{LockShift, ShiftUnits};
use tomoshibi::transform::{GuideParity, GuidePulse};
use tomoshibi::{Direction, Rect};
use tomoshibi_runtime::command::{Answer, Status};
use tomoshibi_runtime::{AppState, Command, CommandError, ExposureSetting, Handle, Reply};

use crate::format::{Obj, base64, f, g, point, s};

pub const INVALID_REQUEST: i32 = -32600;
pub const METHOD_NOT_FOUND: i32 = -32601;
pub const INVALID_PARAMS: i32 = -32602;
pub const INTERNAL_ERROR: i32 = -32603;
pub const PARSE_ERROR: i32 = -32700;

/// PHD2's exposure choices, in milliseconds. The last is its custom
/// value, 30 s unless changed.
pub const EXPOSURE_DURATIONS: [u32; 22] = [
    10, 20, 50, 100, 200, 500, 1000, 1500, 2000, 2500, 3000, 3500, 4000, 4500, 5000, 6000, 7000,
    8000, 9000, 10000, 15000, 30000,
];

/// Methods PHD2 has that need equipment or settings tomoshibi does not
/// yet have. They are answered with an error.
pub const UNSUPPORTED: [&str; 9] = [
    "get_algo_param_names",
    "get_algo_param",
    "set_algo_param",
    "save_image",
    "get_cooler_status",
    "set_cooler_state",
    "get_ccd_temperature",
    "export_config_settings",
    "set_limit_frame",
];

/// A method's result as JSON, or an error code and message.
pub type MethodResult = Result<String, (i32, String)>;

fn err<T>(code: i32, msg: &str) -> Result<T, (i32, String)> {
    Err((code, msg.to_owned()))
}

/// PHD2's `Params`: names bound by position or by key.
pub struct Params<'a> {
    value: Option<&'a Value>,
    names: &'static [&'static str],
}

impl<'a> Params<'a> {
    pub fn new(value: Option<&'a Value>, names: &'static [&'static str]) -> Self {
        Self { value, names }
    }

    pub fn present(&self) -> bool {
        self.value.is_some()
    }

    fn get(&self, i: usize) -> Option<&'a Value> {
        match self.value? {
            Value::Array(a) => a.get(i),
            Value::Object(o) => o.get(self.names[i]),
            _ => None,
        }
    }
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64()
}

fn float(v: &Value) -> Option<f64> {
    v.as_f64()
}

/// A bool, or an int where nonzero is true.
fn boolean(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) if n.is_i64() || n.is_u64() => Some(n.as_f64() != Some(0.0)),
        _ => None,
    }
}

/// Exactly four ints.
fn rect(v: &Value) -> Option<Rect> {
    let a = v.as_array()?;
    if a.len() != 4 {
        return None;
    }
    let n: Vec<i32> = a
        .iter()
        .map(|x| x.as_i64().and_then(|x| i32::try_from(x).ok()))
        .collect::<Option<_>>()?;
    Some(Rect {
        x: n[0],
        y: n[1],
        width: n[2],
        height: n[3],
    })
}

/// PHD2's `parse_lock_shift_params`: an object, or an array whose first
/// element is that object, with a rate, units and axes.
fn lock_shift_params(params: Option<&Value>) -> Result<LockShift, &'static str> {
    let params = match params {
        Some(Value::Array(a)) => a.first(),
        other => other,
    };
    let field = |k: &str| match params {
        Some(Value::Object(o)) => o.get(k),
        _ => None,
    };
    let rate = field("rate")
        .and_then(Value::as_array)
        .filter(|a| a.len() == 2)
        .and_then(|a| Some((a[0].as_f64()?, a[1].as_f64()?)))
        .ok_or("expected rate value array")?;
    let text = |k: &str| field(k).and_then(Value::as_str).unwrap_or("");
    let units = text("units");
    let units =
        if units.eq_ignore_ascii_case("arcsec/hr") || units.eq_ignore_ascii_case("arc-sec/hr") {
            ShiftUnits::Arcsec
        } else if units.eq_ignore_ascii_case("pixels/hr") {
            ShiftUnits::Pixels
        } else {
            return Err("expected units 'arcsec/hr' or 'pixels/hr'");
        };
    let axes = text("axes");
    let mount_coords = if axes.eq_ignore_ascii_case("RA/Dec") {
        true
    } else if axes.eq_ignore_ascii_case("X/Y") {
        false
    } else {
        return Err("expected axes 'RA/Dec' or 'X/Y'");
    };
    Ok(LockShift {
        rate: tomoshibi::transform::Point::new(rate.0, rate.1),
        units,
        mount_coords,
    })
}

fn settle(v: Option<&Value>) -> Result<SettleParams, (i32, String)> {
    let Some(Value::Object(o)) = v else {
        return err(INVALID_PARAMS, "expected settle object param");
    };
    let get = |k: &str| o.get(k).and_then(float);
    match (get("pixels"), get("time"), get("timeout")) {
        (Some(pixels), Some(time), Some(timeout)) => Ok(SettleParams::new(
            pixels,
            time.floor().max(0.0) as u32,
            timeout.floor().max(0.0) as u32,
        )),
        _ => err(INVALID_PARAMS, "invalid settle params"),
    }
}

fn bool_json(b: bool) -> String {
    if b { "true" } else { "false" }.into()
}

/// Runs commands for the methods.
pub struct Context<'a> {
    pub handle: &'a Handle,
    /// The highest event count any command so far has reported.
    pub events_sent: u64,
}

impl Context<'_> {
    fn call(&mut self, c: Command) -> Result<Reply, CommandError> {
        let Answer {
            result,
            events_sent,
        } = self.handle.call_ordered(c);
        self.events_sent = self.events_sent.max(events_sent);
        result
    }

    fn status(&mut self) -> Result<Status, (i32, String)> {
        match self.call(Command::Status) {
            Ok(Reply::Status(s)) => Ok(*s),
            _ => err(1, "internal error"),
        }
    }

    /// Runs a method.
    pub fn run(&mut self, method: &str, params: Option<&Value>) -> Option<MethodResult> {
        let p = |names: &'static [&'static str]| Params::new(params, names);
        let r = match method {
            "get_app_state" => self.status().map(|st| s(st.app_state.name())),
            "get_connected" => self
                .status()
                .map(|st| bool_json(st.camera_connected && st.output_connected)),
            "set_connected" => self.set_connected(&p(&["connected"])),
            "get_calibrated" => self.status().map(|st| bool_json(st.calibrated)),
            "get_paused" => self.status().map(|st| bool_json(st.paused)),
            "set_paused" => self.set_paused(&p(&["paused", "type"])),
            "get_lock_position" => self.status().map(|st| match st.lock_position {
                Some(l) => point(l.x, l.y),
                None => "null".into(),
            }),
            "set_lock_position" => self.set_lock_position(&p(&["x", "y", "exact"])),
            "loop" => self.start_loop(),
            "stop_capture" => {
                let _ = self.call(Command::StopCapture);
                Ok("0".into())
            }
            "guide" => self.guide(&p(&["settle", "recalibrate", "roi"])),
            "dither" => self.dither(&p(&["amount", "raOnly", "settle"])),
            "find_star" => self.find_star(&p(&["roi"])),
            "deselect_star" => {
                let _ = self.call(Command::DeselectStar);
                Ok("0".into())
            }
            "get_exposure" => self.status().map(|st| st.exposure_ms.to_string()),
            "set_exposure" => self.set_exposure(&p(&["exposure"])),
            "get_exposure_durations" => Ok(format!(
                "[{}]",
                EXPOSURE_DURATIONS
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            )),
            "get_pixel_scale" => self.status().map(|st| match st.pixel_scale {
                Some(scale) if scale != 1.0 => g(scale),
                _ => "null".into(),
            }),
            "flip_calibration" => match self.call(Command::FlipCalibration) {
                Ok(_) => Ok("0".into()),
                Err(_) => err(1, "could not flip calibration"),
            },
            "clear_calibration" => self.clear_calibration(params, &p(&["which"])),
            "get_calibration_data" => self.calibration_data(&p(&["which"])),
            "get_settling" => self.status().map(|st| bool_json(st.settling)),
            "guide_pulse" => self.guide_pulse(&p(&["amount", "direction", "which"])),
            "get_dec_guide_mode" => self.status().map(|st| {
                s(match st.dec_guide_mode {
                    DecGuideMode::None => "Off",
                    DecGuideMode::Auto => "Auto",
                    DecGuideMode::NorthOnly => "North",
                    DecGuideMode::SouthOnly => "South",
                })
            }),
            "set_dec_guide_mode" => self.set_dec_guide_mode(&p(&["mode"])),
            "get_guide_output_enabled" => {
                self.status().map(|st| bool_json(st.guide_output_enabled))
            }
            "set_guide_output_enabled" => match p(&["enabled"]).get(0).and_then(boolean) {
                Some(b) => {
                    let _ = self.call(Command::SetGuideOutputEnabled(b));
                    Ok("0".into())
                }
                None => err(INVALID_PARAMS, "expected enabled boolean param"),
            },
            "get_lock_shift_enabled" => self.status().map(|st| bool_json(st.lock_shift_enabled)),
            "set_lock_shift_enabled" => match p(&["enabled"]).get(0).and_then(boolean) {
                Some(b) => {
                    let _ = self.call(Command::EnableLockShift(b));
                    Ok("0".into())
                }
                None => err(INVALID_PARAMS, "expected enabled boolean param"),
            },
            "get_lock_shift_params" => self.get_lock_shift_params(&p(&["axes"])),
            "set_lock_shift_params" => match lock_shift_params(params) {
                Ok(shift) => {
                    let _ = self.call(Command::SetLockShift(shift));
                    Ok("0".into())
                }
                Err(e) => err(INVALID_PARAMS, e),
            },
            "get_star_image" => self.star_image(&p(&["size"])),
            "capture_single_frame" => self.capture_single_frame(&p(&[
                "exposure", "binning", "gain", "subframe", "path", "save",
            ])),
            "get_search_region" => self.status().map(|st| st.search_region.to_string()),
            "get_camera_binning" => self.status().and_then(|st| {
                if st.camera_connected {
                    Ok(st.binning.to_string())
                } else {
                    err(1, "camera not connected")
                }
            }),
            "get_camera_frame_size" => self.status().and_then(|st| match st.camera_frame_size {
                Some((w, h)) => Ok(format!("[{w},{h}]")),
                None => err(1, "camera not connected"),
            }),
            "get_current_equipment" => self.status().map(|st| {
                let dev = |name: &str, connected: bool| {
                    Obj::new()
                        .str("name", name)
                        .bool("connected", connected)
                        .done()
                };
                Obj::new()
                    .raw("camera", dev(&st.camera_name, st.camera_connected))
                    .raw("mount", dev(&st.output_name, st.output_connected))
                    .done()
            }),
            "get_profiles" => self.status().map(|st| {
                format!(
                    "[{}]",
                    Obj::new()
                        .int("id", 1)
                        .str("name", &st.profile_name)
                        .bool("selected", true)
                        .done()
                )
            }),
            "get_profile" => self
                .status()
                .map(|st| Obj::new().int("id", 1).str("name", &st.profile_name).done()),
            "set_profile" => match p(&["id"]).get(0).and_then(int) {
                Some(1) => Ok("0".into()),
                Some(_) => err(1, "invalid profile id"),
                None => err(INVALID_PARAMS, "expected profile id param"),
            },
            "shutdown" => {
                let _ = self.call(Command::Shutdown);
                Ok("0".into())
            }
            "get_use_subframes" => Ok("false".into()),
            "get_variable_delay_settings" => self.status().map(|st| {
                let d = st.exposure_delay;
                let v = d.variable.unwrap_or_default();
                Obj::new()
                    .bool("Enabled", d.variable.is_some())
                    .int("ShortDelaySeconds", i64::from(v.short_ms / 1000))
                    .int("LongDelaySeconds", i64::from(v.long_ms / 1000))
                    .done()
            }),
            "set_variable_delay_settings" => {
                self.set_variable_delay(&p(&["Enabled", "ShortDelaySeconds", "LongDelaySeconds"]))
            }
            "get_limit_frame" => Ok(Obj::new().raw("roi", "null").done()),
            m if UNSUPPORTED.contains(&m) => err(1, &format!("{m} is not supported")),
            _ => return None,
        };
        Some(r)
    }

    fn set_connected(&mut self, p: &Params) -> MethodResult {
        let Some(Value::Bool(want)) = p.get(0) else {
            return err(INVALID_PARAMS, "expected connected boolean param");
        };
        let st = self.status()?;
        let connected = st.camera_connected && st.output_connected;
        if *want {
            if connected {
                return Ok("0".into());
            }
            if st.capturing {
                return err(1, "cannot connect equipment when capture is active");
            }
            let _ = self.call(Command::Connect);
            let st = self.status()?;
            let mut failed = String::new();
            if !st.camera_connected {
                failed.push_str(" camera");
            }
            if !st.output_connected {
                failed.push_str(" mount");
            }
            if failed.is_empty() {
                Ok("0".into())
            } else {
                err(1, &format!("equipment failed to connect:{failed}"))
            }
        } else {
            if !st.camera_connected && !st.output_connected {
                return Ok("0".into());
            }
            if st.capturing {
                return err(1, "cannot disconnect equipment while capture active");
            }
            let _ = self.call(Command::Disconnect);
            Ok("0".into())
        }
    }

    fn set_paused(&mut self, p: &Params) -> MethodResult {
        let Some(paused) = p.get(0).and_then(boolean) else {
            return err(INVALID_PARAMS, "expected bool param at index 0");
        };
        let mut full = false;
        if paused && let Some(t) = p.get(1) {
            match t.as_str() {
                Some(t) => full = t == "full",
                None => return err(INVALID_PARAMS, "expected string param at index 1"),
            }
        }
        let _ = self.call(Command::SetPaused { paused, full });
        Ok("0".into())
    }

    fn set_lock_position(&mut self, p: &Params) -> MethodResult {
        let (Some(x), Some(y)) = (p.get(0).and_then(float), p.get(1).and_then(float)) else {
            return err(INVALID_PARAMS, "expected lock position x, y params");
        };
        let exact = match p.get(2) {
            None => true,
            Some(v) => match boolean(v) {
                Some(b) => b,
                None => return err(INVALID_PARAMS, "expected boolean param at index 2"),
            },
        };
        match self.call(Command::SetLockPosition { x, y, exact }) {
            Ok(_) => Ok("0".into()),
            Err(_) => err(INVALID_REQUEST, "could not set lock position"),
        }
    }

    fn start_loop(&mut self) -> MethodResult {
        let st = self.status()?;
        if matches!(
            st.app_state,
            AppState::Calibrating | AppState::Guiding | AppState::LostLock
        ) {
            let _ = self.call(Command::StopGuiding);
        }
        match self.call(Command::Loop) {
            Ok(_) => Ok("0".into()),
            Err(_) => err(1, "could not start looping"),
        }
    }

    fn guide(&mut self, p: &Params) -> MethodResult {
        let settle = settle(p.get(0))?;
        let recalibrate = match p.get(1) {
            None => false,
            Some(v) => match boolean(v) {
                Some(b) => b,
                None => return err(INVALID_PARAMS, "expected bool value for recalibrate"),
            },
        };
        let roi = match p.get(2) {
            None => None,
            Some(v) => match rect(v) {
                Some(r) => Some(r),
                None => return err(INVALID_PARAMS, "invalid ROI param"),
            },
        };
        match self.call(Command::Guide {
            settle,
            recalibrate,
            roi,
        }) {
            Ok(_) => Ok("0".into()),
            Err(CommandError::CameraNotConnected | CommandError::OutputNotConnected) => {
                err(1, "all equipment must be connected first")
            }
            Err(CommandError::Control(ControlFailure::Busy) | CommandError::Busy) => {
                let st = self.status()?;
                if st.settling && st.app_state == AppState::Guiding {
                    err(1, "Cannot initiate guide while dither is in progress")
                } else {
                    err(1, "Cannot initiate guide while guide is in progress")
                }
            }
            Err(e) => err(1, &e.to_string()),
        }
    }

    fn dither(&mut self, p: &Params) -> MethodResult {
        let Some(amount) = p.get(0).and_then(float) else {
            return err(INVALID_PARAMS, "expected dither amount param");
        };
        let ra_only = match p.get(1) {
            None => false,
            Some(v) => match boolean(v) {
                Some(b) => b,
                None => return err(INVALID_PARAMS, "expected dither raOnly param"),
            },
        };
        let settle = settle(p.get(2))?;
        match self.call(Command::Dither {
            pixels: amount.abs(),
            ra_only,
            settle,
        }) {
            Ok(_) => Ok("0".into()),
            Err(CommandError::Control(ControlFailure::Busy)) => {
                err(1, "Cannot initiate dither while guide is in progress")
            }
            Err(_) => err(1, "Dither error"),
        }
    }

    fn find_star(&mut self, p: &Params) -> MethodResult {
        let roi = match p.get(0) {
            None => None,
            Some(Value::Array(a)) if a.is_empty() => None,
            Some(v) => match rect(v) {
                Some(r) => Some(r),
                None => return err(INVALID_PARAMS, "invalid ROI param"),
            },
        };
        let st = self.status()?;
        if matches!(
            st.app_state,
            AppState::Calibrating | AppState::Guiding | AppState::LostLock
        ) {
            return err(1, "could not find star");
        }
        match self.call(Command::FindStar { roi }) {
            Ok(Reply::Point(pt)) => Ok(point(pt.x, pt.y)),
            _ => err(1, "could not find star"),
        }
    }

    fn set_exposure(&mut self, p: &Params) -> MethodResult {
        let Some(ms) = p.get(0).and_then(int) else {
            return err(INVALID_PARAMS, "expected exposure param");
        };
        let setting = if ms < 0 {
            ExposureSetting::Auto
        } else if EXPOSURE_DURATIONS.contains(&(ms as u32)) {
            ExposureSetting::Fixed(ms as u32)
        } else {
            return err(1, "could not set exposure duration");
        };
        match self.call(Command::SetExposure(setting)) {
            Ok(_) => Ok("0".into()),
            Err(_) => err(1, "could not set exposure duration"),
        }
    }

    fn which(&self, p: &Params) -> Result<&'static str, (i32, String)> {
        match p.get(0) {
            None => Ok("mount"),
            Some(v) => match v.as_str().map(str::to_ascii_lowercase).as_deref() {
                Some("mount") => Ok("mount"),
                Some("ao") => Ok("ao"),
                Some("both") => Ok("both"),
                _ => Err((0, String::new())),
            },
        }
    }

    fn clear_calibration(&mut self, raw: Option<&Value>, p: &Params) -> MethodResult {
        if raw.is_some() && self.which(p).is_err() {
            return err(
                INVALID_PARAMS,
                "expected param \"mount\", \"ao\", or \"both\"",
            );
        }
        // there is no AO, so every choice clears the mount
        match self.call(Command::ClearCalibration) {
            Ok(_) => Ok("0".into()),
            Err(CommandError::Busy) => {
                err(1, "cannot clear calibration while calibrating or guiding")
            }
            Err(e) => err(1, &e.to_string()),
        }
    }

    fn calibration_data(&mut self, p: &Params) -> MethodResult {
        match self.which(p) {
            Ok("mount") => {}
            Ok("ao") => return err(1, "device not connected"),
            _ => return err(1, "invalid 'which' param"),
        }
        let st = self.status()?;
        if !st.output_connected {
            return err(1, "device not connected");
        }
        let cal = match self.call(Command::Calibration) {
            Ok(Reply::Calibration(Some(c))) if st.calibrated => c,
            _ => return Ok(Obj::new().bool("calibrated", false).done()),
        };
        let c = cal.calibration;
        let parity = |p: GuideParity| match p {
            GuideParity::Even => "+",
            GuideParity::Odd => "-",
            GuideParity::Unknown => "?",
        };
        // PHD2 stores an unknown declination as 997 radians
        let dec = c.declination.unwrap_or(997.0).to_degrees();
        Ok(Obj::new()
            .bool("calibrated", true)
            .raw("xAngle", f(c.x_angle.to_degrees(), 1))
            .raw("xRate", f(c.x_rate * 1000.0, 3))
            .str("xParity", parity(c.ra_parity))
            .raw("yAngle", f(c.y_angle.to_degrees(), 1))
            .raw("yRate", f(c.y_rate * 1000.0, 3))
            .str("yParity", parity(c.dec_parity))
            .raw("declination", g(dec))
            .done())
    }

    fn guide_pulse(&mut self, p: &Params) -> MethodResult {
        let Some(amount) = p.get(0).and_then(int) else {
            return err(1, "expected amount param");
        };
        let Some(dir) = p.get(1).and_then(Value::as_str) else {
            return err(1, "expected direction param");
        };
        let mut direction = match dir.to_ascii_lowercase().as_str() {
            "n" | "north" | "up" => Direction::North,
            "s" | "south" | "down" => Direction::South,
            "e" | "east" | "right" => Direction::East,
            "w" | "west" | "left" => Direction::West,
            _ => return err(1, "expected direction param"),
        };
        match p.get(2) {
            None => {}
            Some(v) => match v.as_str().map(str::to_ascii_lowercase).as_deref() {
                Some("mount") => {}
                Some("ao") => return err(1, "device not connected"),
                _ => return err(1, "invalid 'which' param"),
            },
        }
        if amount < 0 {
            direction = match direction {
                Direction::North => Direction::South,
                Direction::South => Direction::North,
                Direction::East => Direction::West,
                Direction::West => Direction::East,
            };
        }
        let duration_ms = i32::try_from(amount.unsigned_abs()).unwrap_or(i32::MAX);
        if duration_ms == 0 {
            return Ok("0".into());
        }
        match self.call(Command::GuidePulse(GuidePulse {
            direction,
            duration_ms,
        })) {
            Ok(_) => Ok("0".into()),
            Err(CommandError::OutputNotConnected) => err(1, "device not connected"),
            Err(CommandError::Busy) => {
                err(1, "cannot issue guide pulse while calibrating or guiding")
            }
            Err(e) => err(1, &e.to_string()),
        }
    }

    fn set_dec_guide_mode(&mut self, p: &Params) -> MethodResult {
        let Some(mode) = p.get(0).and_then(Value::as_str) else {
            return err(1, "expected mode param");
        };
        let mode = match mode.to_ascii_lowercase().as_str() {
            "off" => DecGuideMode::None,
            "auto" => DecGuideMode::Auto,
            "north" => DecGuideMode::NorthOnly,
            "south" => DecGuideMode::SouthOnly,
            _ => return err(1, "invalid dec guide mode param"),
        };
        let _ = self.call(Command::SetDecGuideMode(mode));
        Ok("0".into())
    }

    /// PHD2's `get_lock_shift_params`; with `axes` of `x/y` or `camera`,
    /// the rate the guider works to on the camera, in pixels an hour.
    fn get_lock_shift_params(&mut self, p: &Params) -> MethodResult {
        let st = self.status()?;
        let camera = p
            .get(0)
            .and_then(Value::as_str)
            .is_some_and(|a| a.eq_ignore_ascii_case("x/y") || a.eq_ignore_ascii_case("camera"));
        let shift = if camera {
            st.lock_shift_camera_rate.map(|r| LockShift {
                rate: tomoshibi::transform::Point::new(r.x * 3600.0, r.y * 3600.0),
                units: ShiftUnits::Pixels,
                mount_coords: false,
            })
        } else {
            st.lock_shift
        };
        let mut o = Obj::new().bool("enabled", st.lock_shift_enabled);
        if let Some(l) = shift {
            o = o
                .raw("rate", point(l.rate.x, l.rate.y))
                .str(
                    "units",
                    match l.units {
                        ShiftUnits::Arcsec => "arcsec/hr",
                        ShiftUnits::Pixels => "pixels/hr",
                    },
                )
                .str("axes", if l.mount_coords { "RA/Dec" } else { "X/Y" });
        }
        Ok(o.done())
    }

    fn star_image(&mut self, p: &Params) -> MethodResult {
        let size = match p.get(0) {
            None => 15,
            Some(v) => match int(v) {
                Some(n) if n >= 15 => n,
                _ => return err(INVALID_PARAMS, "invalid image size param"),
            },
        };
        let st = self.status()?;
        let Some(star) = st.star else {
            return err(2, "no star selected");
        };
        let Ok(Reply::Frame(Some(snap))) = self.call(Command::StarImage) else {
            return err(2, "no star selected");
        };
        let frame = &snap.frame;
        let halfw = ((size - 1) / 2).min(31);
        let (cx, cy) = (star.x.round() as i64, star.y.round() as i64);
        let (w, h) = (frame.width() as i64, frame.height() as i64);
        let (x0, y0) = ((cx - halfw).max(0), (cy - halfw).max(0));
        let (x1, y1) = ((cx + halfw + 1).min(w), (cy + halfw + 1).min(h));
        if x1 <= x0 || y1 <= y0 {
            return err(2, "no star selected");
        }
        let data = frame.data();
        let mut bytes = Vec::with_capacity(((x1 - x0) * (y1 - y0) * 2) as usize);
        for y in y0..y1 {
            for x in x0..x1 {
                bytes.extend_from_slice(&data[(y * w + x) as usize].to_le_bytes());
            }
        }
        Ok(Obj::new()
            .int("frame", i64::from(snap.number))
            .int("width", x1 - x0)
            .int("height", y1 - y0)
            .raw("star_pos", point(star.x - x0 as f64, star.y - y0 as f64))
            .str("pixels", &base64(&bytes))
            .done())
    }

    fn capture_single_frame(&mut self, p: &Params) -> MethodResult {
        let st = self.status()?;
        if st.capturing {
            return err(
                1,
                "cannot capture single frame when capture is currently active",
            );
        }
        if !st.camera_connected {
            return err(
                1,
                "cannot capture single frame when camera is not connected",
            );
        }
        let exposure_ms = match p.get(0) {
            None => None,
            Some(v) => match int(v) {
                Some(ms) if (1..=600_000).contains(&ms) => Some(ms as u32),
                _ => return err(INVALID_PARAMS, "expected exposure param"),
            },
        };
        if let Some(v) = p.get(1) {
            match int(v) {
                Some(1) => {}
                Some(n) => {
                    return err(
                        INVALID_PARAMS,
                        &format!("Invalid binning value ({n}). Valid choices are: 1"),
                    );
                }
                None => return err(INVALID_PARAMS, "binning value must be an integer"),
            }
        }
        if let Some(v) = p.get(2)
            && !int(v).is_some_and(|g| (0..=100).contains(&g))
        {
            return err(
                INVALID_PARAMS,
                "invalid gain value: must be between 0 and 100",
            );
        }
        if let Some(v) = p.get(3)
            && rect(v).is_none()
        {
            return err(INVALID_PARAMS, "invalid subframe param");
        }
        if p.get(4).is_some() || p.get(5).and_then(boolean) == Some(true) {
            return err(1, "saving images is not supported");
        }
        match self.call(Command::CaptureSingleFrame { exposure_ms }) {
            Ok(_) => Ok("0".into()),
            Err(_) => err(2, "failed to start exposure"),
        }
    }

    fn set_variable_delay(&mut self, p: &Params) -> MethodResult {
        let (Some(enabled), Some(short), Some(long)) = (
            p.get(0).and_then(boolean),
            p.get(1).and_then(float),
            p.get(2).and_then(float),
        ) else {
            return err(
                INVALID_PARAMS,
                "expected Enabled, ShortDelaySeconds, LongDelaySeconds params)",
            );
        };
        let st = self.status()?;
        let secs = |x: f64| (x.trunc().max(0.0) as u32).saturating_mul(1000);
        let delay = ExposureDelay {
            time_lapse_ms: st.exposure_delay.time_lapse_ms,
            variable: enabled.then_some(VariableDelay {
                short_ms: secs(short),
                long_ms: secs(long),
            }),
        };
        let _ = self.call(Command::SetExposureDelay(delay));
        Ok("0".into())
    }
}

/// A response line.
pub fn response(id: &Value, result: MethodResult) -> String {
    let id = serde_json::to_string(id).unwrap_or_else(|_| "null".into());
    match result {
        Ok(r) => format!("{{\"jsonrpc\":\"2.0\",\"result\":{r},\"id\":{id}}}"),
        Err((code, msg)) => error_line(code, &msg, &id),
    }
}

/// An error response, with the id already written as JSON.
pub fn error_line(code: i32, msg: &str, id_json: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"error\":{{\"code\":{code},\"message\":{}}},\"id\":{id_json}}}",
        s(msg)
    )
}
