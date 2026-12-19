// Ported in part from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/event_server.cpp (the events and their fields), at commit 9174a18.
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

//! A session's events as PHD2's event server writes them.

use tomoshibi::control::ControlFailure;
use tomoshibi::{Direction, FindResult, Star};
use tomoshibi_runtime::command::Status;
use tomoshibi_runtime::event::AlertKind;
use tomoshibi_runtime::{AppState, Event, EventRecord};

use crate::format::{Obj, f, g, point};

/// The protocol version the server speaks, as PHD2's `Version` event
/// gives it.
pub const PHD_VERSION: &str = "2.6.14";
pub const MSG_VERSION: i64 = 1;

/// What every event starts with.
pub struct Origin<'a> {
    pub host: &'a str,
    pub instance: u32,
    pub mount: &'a str,
}

fn head(name: &str, unix_time: f64, o: &Origin) -> Obj {
    Obj::new()
        .str("Event", name)
        .raw("Timestamp", f(unix_time, 3))
        .str("Host", o.host)
        .int("Inst", i64::from(o.instance))
}

/// PHD2's star `ErrorCode`.
pub fn find_code(r: FindResult) -> i64 {
    match r {
        FindResult::Ok => 0,
        FindResult::Saturated => 1,
        FindResult::LowSnr => 2,
        FindResult::LowMass => 3,
        FindResult::LowHfd => 4,
        FindResult::HighHfd => 5,
        FindResult::TooNearEdge => 6,
        FindResult::MassChange => 7,
        FindResult::Error => 8,
    }
}

fn direction(d: Direction) -> &'static str {
    match d {
        Direction::North => "North",
        Direction::South => "South",
        Direction::East => "East",
        Direction::West => "West",
    }
}

/// The text PHD2's controller gives for a failed settle.
pub fn settle_error(e: ControlFailure) -> &'static str {
    match e {
        ControlFailure::Busy => "Cannot initiate guide while guide is in progress",
        ControlFailure::NoGuideStar => "failed to find a suitable guide star",
        ControlFailure::CouldNotStartCalibration => "could not start calibration",
        ControlFailure::CalibrationFailed => "Calibration failed",
        ControlFailure::CouldNotStartGuiding => "could not start guiding",
        ControlFailure::SettleTimeout => "timed-out waiting for guider to settle",
        ControlFailure::GuidingStopped => "Guiding stopped",
        ControlFailure::Aborted => "Image capture stopped",
        ControlFailure::NotGuiding | ControlFailure::LockMove(_) => "Dither error",
    }
}

fn star_fields(o: Obj, star: Option<&Star>) -> Obj {
    let (mass, snr, hfd) = star.map_or((0.0, 0.0, 0.0), |s| (s.mass, s.snr, s.hfd));
    o.raw("StarMass", f(mass, 0))
        .raw("SNR", f(snr, 2))
        .raw("HFD", f(hfd, 2))
}

/// The event as a line, or `None` for the runtime's own events, which
/// PHD2 has no counterpart for. PHD2 never sends `AppState` but on
/// connect, so neither does this.
pub fn event_json(rec: &EventRecord, o: &Origin) -> Option<String> {
    let t = rec.unix_time;
    let json = match &rec.event {
        Event::AppState(_) => return None,
        Event::LoopingExposures { frame, star } => {
            let mut obj = head("LoopingExposures", t, o).int("Frame", i64::from(*frame));
            if let Some(s) = star {
                if s.mass != 0.0 {
                    obj = star_fields(obj, Some(s));
                }
                let code = find_code(s.result);
                if code != 0 {
                    obj = obj.int("ErrorCode", code);
                }
            }
            obj.done()
        }
        Event::LoopingExposuresStopped => head("LoopingExposuresStopped", t, o).done(),
        Event::StarSelected(p) => head("StarSelected", t, o)
            .raw("X", f(p.x, 3))
            .raw("Y", f(p.y, 3))
            .done(),
        Event::LockPositionSet(p) => head("LockPositionSet", t, o)
            .raw("X", f(p.x, 3))
            .raw("Y", f(p.y, 3))
            .done(),
        Event::LockPositionLost => head("LockPositionLost", t, o).done(),
        Event::LockPositionShiftLimitReached => head("LockPositionShiftLimitReached", t, o).done(),
        Event::StartCalibration => head("StartCalibration", t, o).str("Mount", o.mount).done(),
        Event::Calibrating(step) => head("Calibrating", t, o)
            .str("Mount", o.mount)
            .str("dir", &step.direction)
            .raw("dist", g(step.dist))
            .raw("dx", g(step.dx))
            .raw("dy", g(step.dy))
            .raw("pos", point(step.x, step.y))
            .int("step", i64::from(step.step))
            .done(),
        Event::CalibrationComplete => head("CalibrationComplete", t, o)
            .str("Mount", o.mount)
            .done(),
        Event::CalibrationFailed(why) => head("CalibrationFailed", t, o)
            .str("Mount", o.mount)
            .str("Reason", why)
            .done(),
        Event::CalibrationDataFlipped => head("CalibrationDataFlipped", t, o)
            .str("Mount", o.mount)
            .done(),
        // PHD2 writes the profile, which sends ConfigurationChange
        Event::CalibrationSaved(_) => head("ConfigurationChange", t, o).done(),
        Event::CalibrationRestored(_) => return None,
        Event::StartGuiding => head("StartGuiding", t, o).done(),
        Event::GuideStep(ev) => {
            let r = &ev.report;
            let step = r.step.as_ref()?;
            let cam = r.camera_offset.unwrap_or(step.camera_offset);
            let mut obj = head("GuideStep", t, o)
                .int("Frame", i64::from(ev.frame))
                .raw("Time", f(ev.time_s, 3))
                .str("Mount", o.mount)
                .raw("dx", f(cam.x, 3))
                .raw("dy", f(cam.y, 3))
                .raw("RADistanceRaw", f(step.mount_offset.x, 3))
                .raw("DECDistanceRaw", f(step.mount_offset.y, 3))
                .raw("RADistanceGuide", f(step.ra_distance, 3))
                .raw("DECDistanceGuide", f(step.dec_distance, 3));
            if step.ra.duration_ms > 0 {
                obj = obj
                    .int("RADuration", i64::from(step.ra.duration_ms))
                    .str("RADirection", direction(step.ra.direction));
            }
            if step.dec.duration_ms > 0 {
                obj = obj
                    .int("DECDuration", i64::from(step.dec.duration_ms))
                    .str("DECDirection", direction(step.dec.direction));
            }
            obj = star_fields(obj, r.star.as_ref()).raw("AvgDist", f(ev.avg_dist, 2));
            if let Some(s) = &r.star {
                let code = find_code(s.result);
                if code != 0 {
                    obj = obj.int("ErrorCode", code);
                }
            }
            if step.ra.limited {
                obj = obj.bool("RALimited", true);
            }
            if step.dec.limited {
                obj = obj.bool("DecLimited", true);
            }
            obj.done()
        }
        Event::StarLost {
            frame,
            time_s,
            star_mass,
            snr,
            hfd,
            avg_dist,
            result,
        } => {
            let mut obj = head("StarLost", t, o)
                .int("Frame", i64::from(*frame))
                .raw("Time", f(*time_s, 3))
                .raw("StarMass", f(*star_mass, 0))
                .raw("SNR", f(*snr, 2))
                .raw("HFD", f(*hfd, 2))
                .raw("AvgDist", f(*avg_dist, 2));
            let code = find_code(*result);
            if code != 0 {
                obj = obj.int("ErrorCode", code);
            }
            obj.done()
        }
        Event::GuidingStopped => head("GuidingStopped", t, o).done(),
        Event::Paused => head("Paused", t, o).done(),
        Event::Resumed => head("Resumed", t, o).done(),
        Event::SettleBegin => head("SettleBegin", t, o).done(),
        Event::Settling(p) => head("Settling", t, o)
            .raw("Distance", f(p.distance, 2))
            .raw("Time", f(p.time_s, 1))
            .raw("SettleTime", f(f64::from(p.settle_time_s), 1))
            .bool("StarLocked", p.star_locked)
            .done(),
        Event::SettleDone(d) => {
            let mut obj = head("SettleDone", t, o).int("Status", i64::from(!d.succeeded()));
            if let Some(e) = d.error {
                obj = obj.str("Error", settle_error(e));
            }
            obj.int("TotalFrames", i64::from(d.frames))
                .int("DroppedFrames", i64::from(d.dropped_frames))
                .done()
        }
        Event::GuidingDithered { dx, dy } => head("GuidingDithered", t, o)
            .raw("dx", f(*dx, 3))
            .raw("dy", f(*dy, 3))
            .done(),
        Event::Alert { message, kind } => head("Alert", t, o)
            .str("Msg", message)
            .str(
                "Type",
                match kind {
                    AlertKind::Info => "info",
                    AlertKind::Question => "question",
                    AlertKind::Warning => "warning",
                    AlertKind::Error => "error",
                },
            )
            .done(),
        Event::SingleFrameComplete { error } => {
            let mut obj = head("SingleFrameComplete", t, o).bool("Success", error.is_none());
            if let Some(e) = error {
                obj = obj.str("Error", e);
            }
            obj.done()
        }
        Event::PulseFailed { .. }
        | Event::EquipmentChanged { .. }
        | Event::JobProgress { .. }
        | Event::DarksComplete { .. }
        | Event::DefectMapComplete { .. }
        | Event::JobFailed(_) => return None,
    };
    Some(json)
}

/// The events PHD2 sends a client on connect, in its order.
pub fn catch_up(status: &Status, unix_time: f64, o: &Origin) -> Vec<String> {
    let t = unix_time;
    let mut out = vec![
        head("Version", t, o)
            .str("PHDVersion", PHD_VERSION)
            .str(
                "PHDSubver",
                concat!("tomoshibi-", env!("CARGO_PKG_VERSION")),
            )
            .bool("OverlapSupport", true)
            .int("MsgVersion", MSG_VERSION)
            .done(),
    ];
    if let Some(p) = status.lock_position {
        out.push(
            head("LockPositionSet", t, o)
                .raw("X", f(p.x, 3))
                .raw("Y", f(p.y, 3))
                .done(),
        );
    }
    if let Some(p) = status.star {
        out.push(
            head("StarSelected", t, o)
                .raw("X", f(p.x, 3))
                .raw("Y", f(p.y, 3))
                .done(),
        );
    }
    if status.calibrated {
        out.push(
            head("CalibrationComplete", t, o)
                .str("Mount", o.mount)
                .done(),
        );
    }
    match status.app_state {
        AppState::Guiding => out.push(head("StartGuiding", t, o).done()),
        AppState::Calibrating => {
            out.push(head("StartCalibration", t, o).str("Mount", o.mount).done())
        }
        AppState::Paused => out.push(head("Paused", t, o).done()),
        _ => {}
    }
    out.push(
        head("AppState", t, o)
            .str("State", status.app_state.name())
            .done(),
    );
    out
}
