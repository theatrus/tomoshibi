// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/guidinglog.cpp and src/guidinglog.h, with the settings summaries it
// writes from src/myframe.cpp (GetSettingsSummary, PixelScaleSummary,
// ExposureDurationSummary), src/guider_multistar.cpp (GetSettingsSummary,
// StarStatusStr), src/camera.cpp (GetSettingsSummary), src/mount.cpp
// (GetSettingsSummary, ParityStr, GuideAlgorithmName), src/scope.cpp
// (GetSettingsSummary, CalibrationSettingsSummary, GuideSpeedSummary,
// DecGuideModeStr), src/mount.h (CalibrationIssueString) and
// src/image_math.h (norm), at commit 9174a18.
//
// guidinglog.cpp, guidinglog.h:
// Created by Bret McKee
// Copyright (c) 2012-2013 Bret McKee
// All rights reserved.
//
// myframe.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// Refactored by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// guider_multistar.cpp:
// Original guider_onestar Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
// guider_onestar completely refactored by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
// guider_multistar extensions created by Bruce Waddington
// Copyright (c) 2020 Bruce Waddington
// All rights reserved.
//
// camera.cpp, scope.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
//
// mount.cpp, mount.h:
// Created by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// image_math.h:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// Copyright (c) 2015-2024 openphdguiding.org
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! A writer for guide logs in PHD2's format, which PHD2 Log Viewer reads,
//! and which [`guide_log`](crate::guide_log) reads back and replays.
//!
//! [`GuideLogWriter`] writes what PHD2's `GuidingLog` writes: a header
//! for each calibration and each stretch of guiding, giving the settings,
//! then a row for each calibration step, guide step and dropped frame, and
//! `INFO:` lines for dithers, settling and other events. Hand it every
//! [`FrameReport`] with [`frame`](GuideLogWriter::frame) and it follows
//! the guider: calibration starting and finishing, guiding starting, lost
//! stars and dead-reckoning moves. Call the other methods for what the
//! guider does not report, such as guiding stopping or a dither.
//!
//! The crate opens no file and reads no clock, so the writer writes to
//! any [`Write`] and takes the time from the caller: milliseconds on the
//! frames' clock for the time column, and the local time, written as
//! `YYYY-MM-DD HH:MM:SS`, for the section lines. Settings PHD2 keeps
//! outside the guider and mount, such as the camera's name or the
//! profile, come in a [`LogSetup`].
//!
//! The first line names the program writing the log, not PHD2. PHD2 Log
//! Viewer takes no notice of that line.

use std::io::{self, Write};

use crate::Direction;
use crate::calibration::{CalibrationDetails, CalibrationFailure, CalibrationIssue, DecGuideMode};
use crate::guider::{FrameReport, Guider, GuiderEvent, GuiderState};
use crate::mount::GuideMount;
use crate::star::FindResult;
use crate::transform::{GuideParity, PierSide};

/// The log format version PHD2 writes.
pub const LOG_VERSION: &str = "2.5";

/// The guide step columns.
pub const GUIDE_COLUMNS: &str = "Frame,Time,mount,dx,dy,RARawDistance,DECRawDistance,RAGuideDistance,DECGuideDistance,RADuration,RADirection,DECDuration,DECDirection,XStep,YStep,StarMass,SNR,ErrorCode";

/// The calibration step columns.
pub const CALIBRATION_COLUMNS: &str = "Direction,Step,dx,dy,x,y,Dist";

/// PHD2's image noise reduction choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NoiseReduction {
    #[default]
    None,
    Mean2x2,
    Median3x3,
}

/// The guide camera, as PHD2's camera summary gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct CameraInfo {
    pub name: String,
    /// The gain, for a camera with gain control.
    pub gain: Option<i32>,
    /// The full frame size in pixels.
    pub width: usize,
    pub height: usize,
    /// The exposure of the dark frame in use, in milliseconds.
    pub dark_exposure_ms: Option<u32>,
    pub defect_map: bool,
    pub pixel_size_um: Option<f64>,
}

/// The exposure settings, as PHD2's exposure summary gives them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExposureInfo {
    pub duration_ms: u32,
    /// Automatic exposure: shortest and longest in milliseconds, and the
    /// target SNR.
    pub auto: Option<(u32, u32, f64)>,
    /// Variable delay between frames: short and long, in milliseconds.
    pub variable_delay: Option<(u32, u32)>,
}

/// Whether there is a rotator, and where it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum RotatorPosition {
    #[default]
    None,
    Unknown,
    /// Degrees.
    At(f64),
}

/// Where the scope points, for the headers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointingInfo {
    /// Right ascension in hours.
    pub ra_hours: f64,
    /// Declination in degrees.
    pub dec_degrees: f64,
    /// Local sidereal time in hours.
    pub lst_hours: f64,
    pub pier_side: PierSide,
    pub rotator: RotatorPosition,
    /// The site's latitude in degrees, for altitude and azimuth.
    pub latitude: Option<f64>,
}

/// What the log headers need from outside the guider and mount.
#[derive(Clone, Debug, PartialEq)]
pub struct LogSetup {
    /// PHD2's equipment profile name.
    pub profile: String,
    pub dither_ra_only: bool,
    pub dither_scale: f64,
    pub noise_reduction: NoiseReduction,
    /// The pause between frames, in milliseconds.
    pub time_lapse_ms: u32,
    /// Whether a client can drive the guider remotely.
    pub server_enabled: bool,
    /// Arc-seconds per pixel. PHD2 writes exactly 1.0 as "unspecified".
    pub pixel_scale: f64,
    pub binning: u32,
    /// Zero for unknown.
    pub focal_length_mm: u32,
    pub camera: Option<CameraInfo>,
    pub exposure: ExposureInfo,
    pub mount_name: String,
    pub mount_connected: bool,
    /// The mount's guide speeds in arc-seconds per second, when it
    /// reports them.
    pub guide_speeds: Option<(f64, f64)>,
    pub pointing: Option<PointingInfo>,
}

impl Default for LogSetup {
    fn default() -> Self {
        Self {
            profile: String::new(),
            dither_ra_only: false,
            dither_scale: 1.0,
            noise_reduction: NoiseReduction::None,
            time_lapse_ms: 0,
            server_enabled: false,
            pixel_scale: 1.0,
            binning: 1,
            focal_length_mm: 0,
            camera: None,
            exposure: ExposureInfo {
                duration_ms: 1000,
                auto: None,
                variable_delay: None,
            },
            mount_name: String::new(),
            mount_connected: true,
            guide_speeds: None,
            pointing: None,
        }
    }
}

/// The last calibration, as the mount header states it.
#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationRecord {
    /// Declination at calibration, in radians.
    pub declination: Option<f64>,
    pub details: CalibrationDetails,
    pub issue: CalibrationIssue,
    /// When it was made, as the caller writes it.
    pub timestamp: String,
}

/// The counts PHD2 writes at the end of a log, and reads back to carry
/// them on when it appends to the file.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LogSummary {
    pub calibrations: u32,
    pub guiding_runs: u32,
    /// Seconds of guiding.
    pub guiding_secs: f64,
    pub assistant_runs: u32,
}

impl LogSummary {
    /// Reads the summary from the end of a log, as PHD2 does: from a line
    /// starting `Log Summary: ` in the last 128 bytes.
    pub fn read(text: &str) -> Option<LogSummary> {
        let mut start = text.len().saturating_sub(128);
        while !text.is_char_boundary(start) {
            start += 1;
        }
        let line = text[start..]
            .lines()
            .find(|l| l.starts_with("Log Summary: "))?;
        let field = |key: &str| -> Option<&str> {
            let rest = &line[line.find(key)? + key.len()..];
            Some(rest.split_whitespace().next().unwrap_or(""))
        };
        let uint = |key: &str| field(key).and_then(|v| v.parse().ok()).unwrap_or(0);
        Some(LogSummary {
            calibrations: uint("calcnt:"),
            guiding_runs: uint("gcnt:"),
            guiding_secs: field("gdur:").and_then(|v| v.parse().ok()).unwrap_or(0.0),
            assistant_runs: uint("gacnt:"),
        })
    }

    fn line(&self) -> String {
        format!(
            "Log Summary: calcnt:{} gcnt:{} gdur:{:.0} gacnt:{}\n",
            self.calibrations, self.guiding_runs, self.guiding_secs, self.assistant_runs
        )
    }
}

/// Writes a guide log in PHD2's format. See the
/// [module documentation](self).
#[derive(Debug)]
pub struct GuideLogWriter<W: Write> {
    out: W,
    /// Settings for the headers. Change them as they change.
    pub setup: LogSetup,
    program: String,
    enabled: bool,
    /// Whether anything worth keeping has been written, as PHD2's
    /// `m_keepFile`.
    keep: bool,
    is_guiding: bool,
    in_calibration: bool,
    in_guiding: bool,
    calibration_steps_written: usize,
    axis_results_written: usize,
    guiding_started_ms: u64,
    frame_counter: u32,
    summary: LogSummary,
    calibration: Option<CalibrationRecord>,
}

impl<W: Write> GuideLogWriter<W> {
    /// Starts a log, as PHD2's `EnableLogging`: writes the first line,
    /// naming `program` (such as `tomoshibi version 0.1 [linux]`) and the
    /// local time `now`.
    pub fn new(out: W, setup: LogSetup, program: &str, now: &str) -> io::Result<Self> {
        let mut w = Self {
            out,
            setup,
            program: program.to_string(),
            enabled: false,
            keep: false,
            is_guiding: false,
            in_calibration: false,
            in_guiding: false,
            calibration_steps_written: 0,
            axis_results_written: 0,
            guiding_started_ms: 0,
            frame_counter: 0,
            summary: LogSummary::default(),
            calibration: None,
        };
        w.enable(now)?;
        Ok(w)
    }

    /// Carries on the counts of a log being appended to, as read by
    /// [`LogSummary::read`]. A file with content is kept.
    pub fn continue_summary(&mut self, summary: LogSummary) {
        self.summary = summary;
        self.keep = true;
    }

    pub fn summary(&self) -> LogSummary {
        self.summary
    }

    /// Whether anything worth keeping has been written. PHD2 deletes a log
    /// file that has none when it closes.
    pub fn has_content(&self) -> bool {
        self.keep
    }

    /// The frame number of the last frame, counted from the writer's
    /// start, as PHD2 counts from the start of capture.
    pub fn frame_counter(&self) -> u32 {
        self.frame_counter
    }

    pub fn set_frame_counter(&mut self, n: u32) {
        self.frame_counter = n;
    }

    /// The calibration the mount header states. It is set when a
    /// calibration completes; set it for a calibration restored from
    /// before, or to give the sanity check's issue.
    pub fn set_calibration_record(&mut self, record: Option<CalibrationRecord>) {
        self.calibration = record;
    }

    pub fn calibration_record(&self) -> Option<&CalibrationRecord> {
        self.calibration.as_ref()
    }

    /// Turns logging back on, as PHD2's `EnableLogging`.
    pub fn enable(&mut self, now: &str) -> io::Result<()> {
        if self.enabled {
            return Ok(());
        }
        self.enabled = true;
        let line = format!(
            "{}, Log version {LOG_VERSION}. Log enabled at {now}\n",
            self.program
        );
        self.write(&line)
    }

    /// Turns logging off, as PHD2's `DisableLogging`.
    pub fn disable(&mut self, now: &str) -> io::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        self.write(&format!("\nLog disabled at {now}\n"))?;
        self.enabled = false;
        Ok(())
    }

    /// Ends the log, as PHD2's `CloseGuideLog`: the summary and the time,
    /// when there is something to keep. Returns the output.
    pub fn close(mut self, now: &str) -> io::Result<W> {
        if self.keep {
            let text = format!("\n{}Log closed at {now}\n", self.summary.line());
            self.out.write_all(text.as_bytes())?;
            self.out.flush()?;
        }
        Ok(self.out)
    }

    fn write(&mut self, text: &str) -> io::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        self.out.write_all(text.as_bytes())?;
        self.out.flush()
    }

    /// Writes what a frame's report shows. `now_ms` is the frame's time on
    /// the frames' clock; `now` is the local time, for section lines.
    pub fn frame(
        &mut self,
        report: &FrameReport,
        guider: &Guider,
        mount: &mut GuideMount,
        now_ms: u64,
        now: &str,
    ) -> io::Result<()> {
        self.frame_counter += 1;

        if report.state == GuiderState::Calibrating && !self.in_calibration {
            self.calibration_started(guider, now)?;
        }
        if self.in_calibration {
            self.calibration_progress(guider)?;
        }

        let lost = report.events.iter().find_map(|e| match e {
            GuiderEvent::StarLost(r) => Some(*r),
            _ => None,
        });

        for e in &report.events {
            match e {
                GuiderEvent::CalibrationComplete(result) => {
                    self.calibration = Some(CalibrationRecord {
                        declination: result.calibration.declination,
                        details: result.details.clone(),
                        issue: CalibrationIssue::None,
                        timestamp: now.to_string(),
                    });
                    self.calibration_complete()?;
                }
                GuiderEvent::CalibrationFailed(why) => self.calibration_failed(*why)?,
                GuiderEvent::StarLost(_) if self.in_calibration => {
                    let star = report.star;
                    let result = lost.unwrap_or(FindResult::Error);
                    self.write(&format!(
                        "INFO: STAR LOST during calibration, Mass= {:.0}, SNR= {:.2}, Error= {}, Status={}\n",
                        star.map_or(0.0, |s| s.mass),
                        star.map_or(0.0, |s| s.snr),
                        result as i32,
                        star_status(result)
                    ))?;
                }
                _ => {}
            }
        }

        if report
            .events
            .iter()
            .any(|e| matches!(e, GuiderEvent::GuidingStarted(_)))
        {
            self.guiding_started(guider, mount, now_ms, now)?;
        }

        if self.in_guiding {
            let time = self.time_since_guiding_started(now_ms);
            if let Some(result) = lost {
                // a mass change or a jump finds the star; a lost star has
                // nothing to report
                let star = report.star;
                self.write(&format!(
                    "{},{:.3},\"DROP\",,,,,,,,,,,,,{:.0},{:.2},{},\"{}\"\n",
                    self.frame_counter,
                    time,
                    star.map_or(0.0, |s| s.mass),
                    star.map_or(0.0, |s| s.snr),
                    result as i32,
                    star_status(result)
                ))?;
            }
            if let Some(step) = &report.step {
                // PHD2 logs its primary star, which keeps its last good
                // measurement, with the error, when the star is lost
                let (mass, snr, error) = guider
                    .primary_star()
                    .map_or((0.0, 0.0, FindResult::Error as i32), |p| {
                        (p.mass, p.snr, p.result as i32)
                    });
                // a dead-reckoning move has no camera offset, and its mount
                // offset is the deduced move, as in PHD2
                let camera = (step.camera_offset.x, step.camera_offset.y);
                let mount_ofs = (step.mount_offset.x, step.mount_offset.y);
                let dir = |m: &crate::mount::AxisMove| {
                    if m.duration_ms > 0 {
                        direction_char(m.direction)
                    } else {
                        ""
                    }
                };
                self.write(&format!(
                    "{},{:.3},\"Mount\",{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{},{},{},{},,,{:.0},{:.2},{}\n",
                    self.frame_counter,
                    time,
                    camera.0,
                    camera.1,
                    mount_ofs.0,
                    mount_ofs.1,
                    step.ra_distance,
                    step.dec_distance,
                    step.ra.duration_ms,
                    dir(&step.ra),
                    step.dec.duration_ms,
                    dir(&step.dec),
                    mass,
                    snr,
                    error
                ))?;
            }
            if report
                .events
                .iter()
                .any(|e| matches!(e, GuiderEvent::LockShiftLimitReached))
            {
                self.lock_shift_changed(guider)?;
            }
            if report.state != GuiderState::Guiding {
                // guiding ended without a stop, as when the calibration
                // was found invalid
                self.guiding_stopped(now_ms, now)?;
            }
        }
        Ok(())
    }

    fn time_since_guiding_started(&self, now_ms: u64) -> f64 {
        now_ms.saturating_sub(self.guiding_started_ms) as f64 / 1000.0
    }

    /// PHD2's `StartCalibration`.
    fn calibration_started(&mut self, guider: &Guider, now: &str) -> io::Result<()> {
        self.is_guiding = true;
        self.in_calibration = true;
        self.calibration_steps_written = 0;
        self.axis_results_written = 0;
        let settings = *guider.calibration_settings();
        let mut text = format!(
            "\nCalibration Begins at {now}\nEquipment Profile = {}\n",
            self.setup.profile
        );
        text += &self.frame_summary();
        text += &guider_summary(guider);
        text += &self.camera_summary();
        text += &format!(
            "Mount = {}, Calibration Step = {} ms, Calibration Distance = {} px, Assume orthogonal axes = {}\n{}\n",
            self.setup.mount_name,
            settings.step_ms,
            settings.distance as i32,
            if settings.assume_orthogonal {
                "yes"
            } else {
                "no"
            },
            self.guide_speed_summary()
        );
        text += &self.pointing_info();
        text += "\n";
        text += &lock_line(guider);
        text += CALIBRATION_COLUMNS;
        text += "\n";
        self.write(&text)?;
        self.keep = true;
        Ok(())
    }

    /// The calibration steps and axis results written since the last
    /// frame.
    fn calibration_progress(&mut self, guider: &Guider) -> io::Result<()> {
        let Some(cal) = guider.calibrator() else {
            return Ok(());
        };
        let log = cal.log().to_vec();
        let results = cal.axis_results().to_vec();
        for (i, step) in log.iter().enumerate().skip(self.calibration_steps_written) {
            // an axis result follows the step that finished it
            while let Some(r) = results.get(self.axis_results_written)
                && r.after_steps <= i
            {
                self.write_axis_result(r)?;
                self.axis_results_written += 1;
            }
            self.write(&format!(
                "{},{},{:.3},{:.3},{:.3},{:.3},{:.3}\n",
                step.direction, step.step, step.dx, step.dy, step.x, step.y, step.dist
            ))?;
            self.calibration_steps_written += 1;
        }
        while let Some(r) = results.get(self.axis_results_written)
            && r.after_steps <= log.len()
        {
            self.write_axis_result(r)?;
            self.axis_results_written += 1;
        }
        Ok(())
    }

    fn write_axis_result(&mut self, r: &crate::calibration::AxisResult) -> io::Result<()> {
        let parity = match r.parity {
            GuideParity::Even => "Even",
            GuideParity::Odd => "Odd",
            GuideParity::Unknown => "N/A",
        };
        self.write(&format!(
            "{} calibration complete. Angle = {:.1} deg, Rate = {:.3} px/sec, Parity = {}\n",
            direction_name(r.direction),
            r.angle.to_degrees(),
            r.rate * 1000.0,
            parity
        ))
    }

    fn calibration_complete(&mut self) -> io::Result<()> {
        self.in_calibration = false;
        self.is_guiding = false;
        self.summary.calibrations += 1;
        let name = self.setup.mount_name.clone();
        self.write(&format!("Calibration complete, mount = {name}.\n"))
    }

    fn calibration_failed(&mut self, why: CalibrationFailure) -> io::Result<()> {
        self.in_calibration = false;
        self.is_guiding = false;
        let msg = match why {
            CalibrationFailure::RaDidNotMove => "RA Calibration Failed: star did not move enough",
            CalibrationFailure::BacklashNotCleared => {
                "Backlash Clearing Failed: star did not move enough"
            }
            CalibrationFailure::DecDidNotMove => "DEC Calibration Failed: star did not move enough",
            CalibrationFailure::NotRunning => return Ok(()),
        };
        self.write(&format!("{msg}\n"))
    }

    /// PHD2's `GuidingStarted`: the section line and the header. Called
    /// from [`frame`](Self::frame) when guiding starts; call it to start a
    /// section when logging begins mid-guiding.
    pub fn guiding_started(
        &mut self,
        guider: &Guider,
        mount: &mut GuideMount,
        now_ms: u64,
        now: &str,
    ) -> io::Result<()> {
        self.is_guiding = true;
        self.in_guiding = true;
        self.in_calibration = false;
        self.guiding_started_ms = now_ms;
        let header = self.guiding_header(guider, mount);
        self.write(&format!("\nGuiding Begins at {now}\n{header}"))?;
        self.keep = true;
        Ok(())
    }

    /// PHD2's `GuidingStopped`.
    pub fn guiding_stopped(&mut self, now_ms: u64, now: &str) -> io::Result<()> {
        if !self.in_guiding {
            return Ok(());
        }
        self.is_guiding = false;
        self.in_guiding = false;
        self.summary.guiding_runs += 1;
        self.summary.guiding_secs += self.time_since_guiding_started(now_ms);
        self.write(&format!("Guiding Ends at {now}\n"))
    }

    /// PHD2's `GuidingHeader`.
    fn guiding_header(&self, guider: &Guider, mount: &mut GuideMount) -> String {
        let mut text = format!("Equipment Profile = {}\n", self.setup.profile);
        text += &self.frame_summary();
        text += &guider_summary(guider);
        text += &self.camera_summary();
        text += &self.mount_summary(mount);
        text += &self.pointing_info();
        text += "\n";
        text += &lock_line(guider);
        text += GUIDE_COLUMNS;
        text += "\n";
        text
    }

    /// PHD2's `MyFrame::GetSettingsSummary`.
    fn frame_summary(&self) -> String {
        let s = &self.setup;
        let scale = if s.pixel_scale == 1.0 {
            "unspecified".to_string()
        } else {
            format!("{:.2} arc-sec/px", s.pixel_scale)
        };
        let focal = if s.focal_length_mm == 0 {
            "unspecified".to_string()
        } else {
            format!("{} mm", s.focal_length_mm)
        };
        format!(
            "Dither = {}, Dither scale = {:.3}, Image noise reduction = {}, Guide-frame time lapse = {}, Server {}\nPixel scale = {scale}, Binning = {}, Focal length = {focal}\n",
            if s.dither_ra_only {
                "RA only"
            } else {
                "both axes"
            },
            s.dither_scale,
            match s.noise_reduction {
                NoiseReduction::None => "none",
                NoiseReduction::Mean2x2 => "2x2 mean",
                NoiseReduction::Median3x3 => "3x3 median",
            },
            s.time_lapse_ms,
            if s.server_enabled {
                "enabled"
            } else {
                "disabled"
            },
            s.binning
        )
    }

    /// PHD2's camera summary and exposure line.
    fn camera_summary(&self) -> String {
        let Some(c) = &self.setup.camera else {
            return String::new();
        };
        let pixel_size = c
            .pixel_size_um
            .map_or("unspecified".to_string(), |p| format!("{p:.1} um"));
        let e = &self.setup.exposure;
        let mut exposure = match e.auto {
            Some((min, max, snr)) => {
                format!("Auto (min = {min} ms, max = {max} ms, SNR = {snr:.2})")
            }
            None => format!("{} ms", e.duration_ms),
        };
        if let Some((short, long)) = e.variable_delay {
            exposure += &format!(", VarDelay (short = {short} ms, long = {long} ms)");
        }
        format!(
            "Camera = {}{}, full size = {} x {}, {}, {}, pixel size = {pixel_size}\nExposure = {exposure}\n",
            c.name,
            c.gain.map_or(String::new(), |g| format!(", gain = {g}")),
            c.width,
            c.height,
            c.dark_exposure_ms
                .filter(|d| *d > 0)
                .map_or("no dark".to_string(), |d| format!(
                    "have dark, dark dur = {d}"
                )),
            if c.defect_map {
                "defect map in use"
            } else {
                "no defect map"
            }
        )
    }

    /// PHD2's `Scope::GetSettingsSummary`, with `Mount::GetSettingsSummary`.
    fn mount_summary(&self, mount: &mut GuideMount) -> String {
        let mut s = format!(
            "Mount = {},{} connected, guiding {}, ",
            self.setup.mount_name,
            if self.setup.mount_connected {
                ""
            } else {
                " not"
            },
            if mount.guiding_enabled() {
                "enabled"
            } else {
                "disabled"
            }
        );
        if let Some(t) = mount.transform() {
            let cal = *t.calibration();
            let x_rate_px = cal.x_rate * 1000.0;
            let y_rate_px = cal.y_rate * 1000.0;
            s += &format!(
                "xAngle = {:.1}, xRate = {:.3}, yAngle = {:.1}, yRate = {:.3}, parity = {}/{}\n",
                cal.x_angle.to_degrees(),
                x_rate_px,
                cal.y_angle.to_degrees(),
                y_rate_px,
                cal.ra_parity.mark(),
                cal.dec_parity.mark()
            );
            let details = self.calibration.as_ref().map(|r| &r.details);
            let scale = details.and_then(|d| d.image_scale).unwrap_or(1.0);
            let x_rate_d0 = match cal.declination {
                Some(dec) => cal.x_rate * 1000.0 / dec.cos() * scale,
                None => cal.x_rate * 1000.0 * scale,
            };
            let ortho = details.map_or("unknown".to_string(), |d| {
                format!("{:.1} deg", d.orthogonality_error)
            });
            s += &format!(
                "Norm rates RA = {:.1}\"/s @ dec 0, Dec = {:.1}\"/s; ortho.err. = {ortho}\n",
                x_rate_d0,
                y_rate_px * scale
            );
        } else {
            s += "not calibrated\n";
        }
        let x = mount.x_algorithm();
        s += &format!(
            "X guide algorithm = {}, {}",
            x.log_name(),
            x.settings_summary()
        );
        let y = mount.y_algorithm();
        s += &format!(
            "Y guide algorithm = {}, {}",
            y.log_name(),
            y.settings_summary()
        );
        let blc = mount.backlash();
        s += &format!(
            "Backlash comp = {}, pulse = {} ms\n",
            if blc.is_enabled() {
                "enabled"
            } else {
                "disabled"
            },
            blc.pulse_width()
        );
        let settings = mount.settings;
        s += &format!(
            "Max RA duration = {}, Max DEC duration = {}, DEC guide mode = {}\n",
            settings.max_ra_ms,
            settings.max_dec_ms,
            dec_guide_mode_str(settings.dec_guide_mode)
        );
        let (cal_dec, issue, timestamp) = match &self.calibration {
            Some(r) => (
                r.declination
                    .map_or("Unknown".to_string(), |d| format!("{:.1}", d.to_degrees())),
                r.issue,
                r.timestamp.as_str(),
            ),
            None => ("Unknown".to_string(), CalibrationIssue::None, ""),
        };
        s += &format!(
            "{}, Cal Dec = {cal_dec}, Last Cal Issue = {}, Timestamp = {timestamp}\n",
            self.guide_speed_summary(),
            issue_str(issue)
        );
        s
    }

    /// PHD2's `GuideSpeedSummary`.
    fn guide_speed_summary(&self) -> String {
        match self.setup.guide_speeds {
            Some((ra, dec)) => {
                format!("RA Guide Speed = {ra:.1} a-s/s, Dec Guide Speed = {dec:.1} a-s/s")
            }
            None => "RA Guide Speed = Unknown, Dec Guide Speed = Unknown".to_string(),
        }
    }

    /// PHD2's `PointingInfo`. PHD2 writes altitude and azimuth from
    /// uninitialised values when the site is unknown; the port writes them
    /// as unknown.
    fn pointing_info(&self) -> String {
        let rotator = match self.setup.pointing.map(|p| p.rotator) {
            None | Some(RotatorPosition::None) => "N/A".to_string(),
            Some(RotatorPosition::Unknown) => "Unknown".to_string(),
            Some(RotatorPosition::At(pos)) => format!("{:.1}", norm(pos, 0.0, 360.0)),
        };
        let Some(p) = self.setup.pointing else {
            return format!(
                "RA/Dec = Unknown, Hour angle = Unknown, Pier side = Unknown, Rotator pos = {rotator}, Alt = Unknown, Az = Unknown"
            );
        };
        let ha = norm(p.lst_hours - p.ra_hours, -12.0, 12.0);
        let mut s = format!(
            "RA = {:.2} hr, Dec = {:.1} deg, Hour angle = {:.2} hr, Pier side = {}, Rotator pos = {rotator}, ",
            p.ra_hours,
            p.dec_degrees,
            ha,
            match p.pier_side {
                PierSide::East => "East",
                PierSide::West => "West",
                PierSide::Unknown => "Unknown",
            }
        );
        match p.latitude {
            Some(lat) => {
                let (alt, az) = alt_az(lat, ha, p.dec_degrees);
                s += &format!("Alt = {alt:.1} deg, Az = {az:.1} deg");
            }
            None => s += "Alt = Unknown, Az = Unknown",
        }
        s
    }

    /// PHD2's `NotifyGuidingDithered`: the dither and the new lock
    /// position.
    pub fn dithered(&mut self, dx: f64, dy: f64, guider: &Guider) -> io::Result<()> {
        if !self.is_guiding {
            return Ok(());
        }
        let lock = guider.lock_position().unwrap_or_default();
        self.write(&format!(
            "INFO: DITHER by {dx:.3}, {dy:.3}, new lock pos = {:.3}, {:.3}\n",
            lock.x, lock.y
        ))
    }

    /// PHD2's `NotifySettlingStateChange`, such as "Settling complete".
    pub fn settling_state_change(&mut self, msg: &str) -> io::Result<()> {
        self.write(&format!("INFO: SETTLING STATE CHANGE, {msg}\n"))
    }

    /// PHD2's `NotifyGACompleted`: counts a Guiding Assistant run.
    pub fn assistant_completed(&mut self) {
        if self.enabled {
            self.summary.assistant_runs += 1;
        }
    }

    /// PHD2's `NotifyGAResult`. As in PHD2, `msg` carries its own line
    /// ending.
    pub fn assistant_result(&mut self, msg: &str) -> io::Result<()> {
        self.write(&format!("INFO: GA Result - {msg}"))
    }

    /// PHD2's `NotifySetLockPosition`.
    pub fn lock_position_set(&mut self, guider: &Guider) -> io::Result<()> {
        if !self.is_guiding {
            return Ok(());
        }
        let lock = guider.lock_position().unwrap_or_default();
        self.write(&format!(
            "INFO: SET LOCK POSITION, new lock pos = {:.3}, {:.3}\n",
            lock.x, lock.y
        ))?;
        self.keep = true;
        Ok(())
    }

    /// PHD2's `NotifyLockShiftParams`, after the lock shift is set,
    /// turned on or off.
    pub fn lock_shift_changed(&mut self, guider: &Guider) -> io::Result<()> {
        if !self.is_guiding {
            return Ok(());
        }
        let enabled = guider.lock_shift_enabled();
        let mut details = String::new();
        if enabled {
            let shift = guider.lock_shift();
            let rate = shift.map_or((0.0, 0.0), |s| (s.rate.x, s.rate.y));
            let cam = guider
                .lock_shift_camera_rate()
                .map_or((0.0, 0.0), |r| (r.x * 3600.0, r.y * 3600.0));
            details = format!(
                "{} rate ({:.2},{:.2}) {}/hr ({:.2},{:.2}) px/hr",
                if shift.is_some_and(|s| s.mount_coords) {
                    "RA,Dec"
                } else {
                    "X,Y"
                },
                rate.0,
                rate.1,
                if shift.is_some_and(|s| s.units == crate::guider::ShiftUnits::Arcsec) {
                    "arc-sec"
                } else {
                    "pixels"
                },
                cam.0,
                cam.1
            );
        }
        self.write(&format!(
            "INFO: LOCK SHIFT, enabled = {} {details}\n",
            i32::from(enabled)
        ))?;
        self.keep = true;
        Ok(())
    }

    /// PHD2's `ServerCommand`: a command from a remote client.
    pub fn server_command(&mut self, cmd: &str) -> io::Result<()> {
        if !self.is_guiding {
            return Ok(());
        }
        self.write(&format!("INFO: Server received {cmd}\n"))?;
        self.keep = true;
        Ok(())
    }

    /// PHD2's `NotifyManualGuide`.
    pub fn manual_guide(&mut self, direction: Direction, duration_ms: i32) -> io::Result<()> {
        if !self.is_guiding {
            return Ok(());
        }
        self.write(&format!(
            "INFO: Manual guide (Mount) {} {duration_ms} ms\n",
            direction_name(direction)
        ))?;
        self.keep = true;
        Ok(())
    }

    /// PHD2's `SetGuidingParam`: a setting changed while guiding, written
    /// as given. PHD2 writes numbers with two places, whole numbers as
    /// they are, and flags as `true` or `false`.
    pub fn guiding_param(&mut self, name: &str, value: &str) -> io::Result<()> {
        if !self.is_guiding {
            return Ok(());
        }
        self.write(&format!(
            "INFO: Guiding parameter change, {name} = {value}\n"
        ))?;
        self.keep = true;
        Ok(())
    }

    /// [`guiding_param`](Self::guiding_param) for a number, as PHD2 writes
    /// it.
    pub fn guiding_param_f64(&mut self, name: &str, value: f64) -> io::Result<()> {
        self.guiding_param(name, &format!("{value:.2}"))
    }
}

/// PHD2's guider settings summary.
fn guider_summary(guider: &Guider) -> String {
    let s = &guider.settings;
    let mut text = format!(
        "Search region = {} px, Star mass tolerance ",
        s.search_region
    );
    match s.mass_change_threshold {
        Some(t) => text += &format!("= {:.1}%", t * 100.0),
        None => text += "disabled",
    }
    if s.multi_star {
        let size = if guider.primary_star().is_some() {
            guider.secondary_count() + 1
        } else {
            0
        };
        // PHD2 leaves a space after the line end here
        text += &format!(", Multi-star mode, list size = {size}\n ");
    } else {
        text += ", Single-star mode\n";
    }
    text
}

fn lock_line(guider: &Guider) -> String {
    let lock = guider.lock_position().unwrap_or_default();
    let star = guider.current_position().unwrap_or_default();
    let hfd = guider.primary_star().map_or(0.0, |s| s.hfd);
    format!(
        "Lock position = {:.3}, {:.3}, Star position = {:.3}, {:.3}, HFD = {hfd:.2} px\n",
        lock.x, lock.y, star.x, star.y
    )
}

/// PHD2's `StarStatusStr`, for a dropped frame.
fn star_status(result: FindResult) -> &'static str {
    match result {
        FindResult::LowSnr => "Star lost - low SNR",
        FindResult::LowMass => "Star lost - low mass",
        FindResult::LowHfd => "Star lost - low HFD",
        FindResult::TooNearEdge => "Star too near edge",
        FindResult::MassChange => "Star lost - mass changed",
        _ => "No star found",
    }
}

fn direction_char(d: Direction) -> &'static str {
    match d {
        Direction::North => "N",
        Direction::South => "S",
        Direction::East => "E",
        Direction::West => "W",
    }
}

fn direction_name(d: Direction) -> &'static str {
    match d {
        Direction::North => "North",
        Direction::South => "South",
        Direction::East => "East",
        Direction::West => "West",
    }
}

fn dec_guide_mode_str(m: DecGuideMode) -> &'static str {
    match m {
        DecGuideMode::None => "Off",
        DecGuideMode::Auto => "Auto",
        DecGuideMode::NorthOnly => "North",
        DecGuideMode::SouthOnly => "South",
    }
}

fn issue_str(i: CalibrationIssue) -> &'static str {
    match i {
        CalibrationIssue::None => "None",
        CalibrationIssue::Steps => "Steps",
        CalibrationIssue::Orthogonality => "Orthogonality",
        CalibrationIssue::Rates => "Rates",
        CalibrationIssue::Different => "Difference",
    }
}

/// PHD2's `norm`: `val` brought into `[start, end)`.
fn norm(val: f64, start: f64, end: f64) -> f64 {
    let range = end - start;
    let ofs = val - start;
    val - (ofs / range).floor() * range
}

/// PHD2's `GetAltAz`: latitude and declination in degrees, hour angle in
/// hours; altitude and azimuth in degrees.
fn alt_az(latitude: f64, ha: f64, dec: f64) -> (f64, f64) {
    const HRS_TO_RAD: f64 = 0.2617993881;
    let dec_r = dec.to_radians();
    let lat_r = latitude.to_radians();
    let ha_r = ha * HRS_TO_RAD;
    let sin_alt = ha_r.cos() * dec_r.cos() * lat_r.cos() + dec_r.sin() * lat_r.sin();
    let altitude = sin_alt.asin().to_degrees();
    let zen_dist = sin_alt.acos();
    let z_sin = zen_dist.sin();
    if z_sin.abs() < 1e-5 {
        // at the zenith azimuth is arbitrary
        return (90.0, if ha_r.sin() >= 0.0 { 270.0 } else { 90.0 });
    }
    let a_s = dec_r.cos() * ha_r.sin() / z_sin;
    let a_c = (lat_r.sin() * dec_r.cos() * ha_r.cos() - lat_r.cos() * dec_r.sin()) / z_sin;
    if a_c == 0.0 && a_s == 0.0 {
        return (altitude, if dec > 0.0 { 180.0 } else { 0.0 });
    }
    (altitude, a_s.atan2(a_c).to_degrees() + 180.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_and_alt_az_follow_phd2() {
        assert!((norm(13.0, -12.0, 12.0) + 11.0).abs() < 1e-12);
        assert!((norm(-370.0, 0.0, 360.0) - 350.0).abs() < 1e-12);
        // on the meridian, due south of the zenith
        let (alt, az) = alt_az(40.0, 0.0, 10.0);
        assert!((alt - 60.0).abs() < 1e-9);
        assert!((az - 180.0).abs() < 1e-9);
        // at the zenith
        assert_eq!(alt_az(40.0, 0.0, 40.0), (90.0, 270.0));
        // east of the meridian the azimuth is under 180
        let (_, az) = alt_az(40.0, -2.0, 10.0);
        assert!(az < 180.0 && az > 90.0, "{az}");
    }

    #[test]
    fn summary_round_trips() {
        let s = LogSummary {
            calibrations: 2,
            guiding_runs: 3,
            guiding_secs: 1234.4,
            assistant_runs: 1,
        };
        let text = format!(
            "lots of log\n\n{}Log closed at 2026-01-01 00:00:00\n",
            s.line()
        );
        let back = LogSummary::read(&text).unwrap();
        assert_eq!(back.calibrations, 2);
        assert_eq!(back.guiding_runs, 3);
        assert_eq!(back.guiding_secs, 1234.0);
        assert_eq!(back.assistant_runs, 1);
        assert!(LogSummary::read("no summary here").is_none());
        // only the last 128 bytes are searched, as in PHD2
        let far = format!("{}{}", s.line(), "x".repeat(200));
        assert!(LogSummary::read(&far).is_none());
    }

    #[test]
    fn closing_an_empty_log_writes_nothing_more() {
        let w = GuideLogWriter::new(
            Vec::new(),
            LogSetup::default(),
            "tomoshibi version 0.1 [test]",
            "2026-01-01 20:00:00",
        )
        .unwrap();
        assert!(!w.has_content());
        let out = String::from_utf8(w.close("2026-01-01 21:00:00").unwrap()).unwrap();
        assert_eq!(
            out,
            "tomoshibi version 0.1 [test], Log version 2.5. Log enabled at 2026-01-01 20:00:00\n"
        );
    }

    /// A guiding header for an uncalibrated mount with the given
    /// algorithms, read back.
    fn header_with(
        x: Box<dyn crate::algorithm::GuideAlgorithm + Send>,
        y: Box<dyn crate::algorithm::GuideAlgorithm + Send>,
    ) -> (String, crate::guide_log::GuideSession) {
        let guider = Guider::new(crate::guider::GuiderSettings::default());
        let mut mount = GuideMount::with_algorithms(Default::default(), x, y);
        let mut w = GuideLogWriter::new(Vec::new(), LogSetup::default(), "t", "a").unwrap();
        w.guiding_started(&guider, &mut mount, 0, "b").unwrap();
        w.guiding_stopped(1000, "c").unwrap();
        let text = String::from_utf8(w.close("d").unwrap()).unwrap();
        let mut log = crate::guide_log::GuideLog::parse(&text);
        (text, log.sessions.remove(0))
    }

    #[test]
    fn every_algorithm_summary_reads_back() {
        use crate::algorithm::*;
        use crate::guide_log::AlgorithmSettings as A;

        let (text, s) = header_with(
            Box::new(Identity),
            Box::new(Hysteresis::new(0.15, 0.1, 0.8)),
        );
        assert!(text.contains("guiding enabled, not calibrated\nX guide algorithm = None, Y guide algorithm = Hysteresis, Hysteresis = 0.100, Aggression = 0.800, Minimum move = 0.150\n"), "{text}");
        assert_eq!(s.settings.x_algorithm, Some(A::None));
        assert_eq!(
            s.settings.y_algorithm,
            Some(A::Hysteresis {
                hysteresis: 0.1,
                aggression: 0.8,
                min_move: 0.15
            })
        );

        let (text, s) = header_with(
            Box::new(Lowpass::new(0.25, 6.0)),
            Box::new(Lowpass2::new(0.3, 70.0)),
        );
        assert!(
            text.contains(
                "X guide algorithm = Lowpass, Slope weight = 6.000, Minimum move = 0.250\n"
            ),
            "{text}"
        );
        assert_eq!(
            s.settings.x_algorithm,
            Some(A::Lowpass {
                slope_weight: 6.0,
                min_move: 0.25
            })
        );
        assert_eq!(
            s.settings.y_algorithm,
            Some(A::Lowpass2 {
                aggressiveness: 70.0,
                min_move: 0.3
            })
        );

        let (text, s) = header_with(
            Box::new(ZFilter::new(0.2, 4.0)),
            Box::new(ResistSwitch::new(0.2, 1.0, true)),
        );
        assert!(
            text.contains(
                "X guide algorithm = ZFilter, Type=Bessel-4, Exp-factor=4.0, Minimum move = 0.200\n"
            ),
            "{text}"
        );
        assert!(text.contains("Y guide algorithm = Resist Switch, Minimum move = 0.200 Aggression = 100% FastSwitch = enabled\n"), "{text}");
        assert_eq!(
            s.settings.x_algorithm,
            Some(A::ZFilter {
                exp_factor: 4.0,
                min_move: 0.2
            })
        );
        assert_eq!(
            s.settings.y_algorithm,
            Some(A::ResistSwitch {
                min_move: 0.2,
                aggression: 1.0,
                fast_switch: true
            })
        );

        // Predictive PEC's block runs over several lines; the Dec
        // algorithm after it still reads
        let (text, s) = header_with(
            Box::new(PredictivePec::default()),
            Box::new(ResistSwitch::default()),
        );
        assert!(text.contains("X guide algorithm = Predictive PEC, Control gain = 0.600\nPrediction gain = 0.500\nMinimum move = 0.200\nHyperparameters\n\tLength scale long range SE kernel = "), "{text}");
        assert!(
            text.contains("\tAuto-adjust period length = On\nY guide algorithm = Resist Switch, "),
            "{text}"
        );
        assert!(matches!(
            s.settings.y_algorithm,
            Some(A::ResistSwitch { .. })
        ));
    }

    #[test]
    fn a_disabled_log_writes_nothing() {
        let mut w = GuideLogWriter::new(Vec::new(), LogSetup::default(), "t", "a").unwrap();
        w.disable("b").unwrap();
        w.settling_state_change("Settling complete").unwrap();
        w.enable("c").unwrap();
        w.settling_state_change("Settling complete").unwrap();
        let out = String::from_utf8(w.close("d").unwrap()).unwrap();
        assert_eq!(
            out,
            "t, Log version 2.5. Log enabled at a\n\nLog disabled at b\nt, Log version 2.5. Log enabled at c\nINFO: SETTLING STATE CHANGE, Settling complete\n"
        );
    }
}
