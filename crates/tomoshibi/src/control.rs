// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/phdcontrol.cpp and src/phdcontrol.h (PhdController), at commit
// 9174a18.
//
// Created by Andy Galasso
// Copyright (c) 2013 Andy Galasso
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! Guiding with settling: PHD2's controller, which carries out the "guide"
//! and "dither" requests an imaging program sends and reports when guiding
//! has settled.
//!
//! [`Controller::guide`] chooses a star if none is selected, calibrates if
//! the mount needs it, starts guiding, and waits for the guide error to
//! stay within a tolerance for a while. [`Controller::dither`] moves the
//! lock position and waits the same way. The caller hands each frame to
//! the [`Guider`] and then to [`Controller::update`], which reports
//! progress and, at the end, the outcome.
//!
//! Requests are taken between frames and carried on from the next frame,
//! where PHD2 starts on them at once; the only difference is that a star
//! is chosen from the next frame rather than the last. PHD2's sticky lock
//! position option and its handling of adaptive optics and a second mount
//! are not ported.

use crate::calibration::{CalibrationSettings, DecGuideMode};
use crate::dither::Ditherer;
use crate::frame::{GuideFrame, Rect};
use crate::guider::{Guider, GuiderState, LockMoveError};
use crate::mount::GuideMount;
use crate::transform::Point;

/// When to call guiding settled, as PHD2's `SettleParams`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettleParams {
    /// The guide error must be within this many pixels.
    pub tolerance_px: f64,
    /// For this many whole seconds. Zero settles on the first frame within
    /// tolerance.
    pub settle_time_s: u32,
    /// Give up after this many whole seconds.
    pub timeout_s: u32,
    /// Call it settled after this many frames, whatever the error. PHD2's
    /// event server uses 99999, which leaves it to the time.
    pub frames: u32,
}

impl SettleParams {
    /// Settle parameters as PHD2's event server takes them: a tolerance, a
    /// settle time and a timeout, with no frame limit.
    pub fn new(tolerance_px: f64, settle_time_s: u32, timeout_s: u32) -> Self {
        Self {
            tolerance_px,
            settle_time_s,
            timeout_s,
            frames: 99_999,
        }
    }
}

/// PHD2's `SETTLING_TIME_DISABLED`: settle times of this many seconds mean
/// no settling. A one-way Dec guide mode is then not lifted for a dither.
pub const SETTLING_TIME_DISABLED: u32 = 9999;

/// Options for [`Controller::guide`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GuideOptions {
    /// Drop the calibration and calibrate again.
    pub force_recalibration: bool,
    /// Look for a star only within this rectangle.
    pub roi: Option<Rect>,
}

/// Why a request failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlFailure {
    /// Another request is in progress.
    Busy,
    /// Three tries at choosing a star failed.
    NoGuideStar,
    CouldNotStartCalibration,
    /// Calibration failed. PHD2 waits on in this case, until the client
    /// gives up; the port reports it.
    CalibrationFailed,
    CouldNotStartGuiding,
    /// The guide error did not settle in time.
    SettleTimeout,
    /// Guiding stopped while settling. PHD2 hears of this from its stop
    /// command; the port sees the guider stop.
    GuidingStopped,
    /// [`Controller::abort`] was called.
    Aborted,
    /// A dither needs guiding to be under way.
    NotGuiding,
    /// The dither could not move the lock position.
    LockMove(LockMoveError),
}

/// Progress while settling, as PHD2's `Settling` event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettlingProgress {
    /// The guide error, in pixels.
    pub distance: f64,
    /// Seconds within tolerance so far.
    pub time_s: f64,
    pub settle_time_s: u32,
    /// Whether the star was found on this frame.
    pub star_locked: bool,
}

/// The end of a request, as PHD2's `SettleDone` event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettleDone {
    /// `None` on success.
    pub error: Option<ControlFailure>,
    /// Frames seen while settling.
    pub frames: u32,
    /// Of those, frames on which the star was lost.
    pub dropped_frames: u32,
}

impl SettleDone {
    pub fn succeeded(&self) -> bool {
        self.error.is_none()
    }
}

/// What the controller did with a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ControlReport {
    pub settle_begin: bool,
    pub settling: Option<SettlingProgress>,
    pub done: Option<SettleDone>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Setup,
    AttemptStart,
    SelectStar,
    WaitSelected,
    Calibrate,
    CalibrationWait,
    Guide,
    SettleBegin,
    SettleWait,
    Finish,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettleOp {
    Dither,
    Guide,
}

/// PHD2's controller. See the [module documentation](self).
#[derive(Clone, Debug)]
pub struct Controller {
    state: State,
    op: SettleOp,
    options: GuideOptions,
    calibration: CalibrationSettings,
    settle: SettleParams,
    auto_find_attempts_remaining: u32,
    wait_selected_remaining: u32,
    settle_prior_frame_in_range: bool,
    settle_start_ms: u64,
    in_range_start_ms: u64,
    save_dec_guide_mode: DecGuideMode,
    override_dec_guide_mode: bool,
    settle_frame_count: u32,
    dropped_frame_count: u32,
    error: Option<ControlFailure>,
}

impl Default for Controller {
    fn default() -> Self {
        Self::new()
    }
}

impl Controller {
    pub fn new() -> Self {
        Self {
            state: State::Idle,
            op: SettleOp::Guide,
            options: GuideOptions::default(),
            calibration: CalibrationSettings::default(),
            settle: SettleParams::new(1.5, 10, 60),
            auto_find_attempts_remaining: 0,
            wait_selected_remaining: 0,
            settle_prior_frame_in_range: false,
            settle_start_ms: 0,
            in_range_start_ms: 0,
            save_dec_guide_mode: DecGuideMode::Auto,
            override_dec_guide_mode: false,
            settle_frame_count: 0,
            dropped_frame_count: 0,
            error: None,
        }
    }

    /// Whether a settle is under way, as PHD2's `IsSettling`.
    pub fn is_settling(&self) -> bool {
        matches!(self.state, State::SettleBegin | State::SettleWait)
    }

    /// Whether no request is in progress, as PHD2's `IsIdle`.
    pub fn is_idle(&self) -> bool {
        self.state == State::Idle
    }

    /// Starts guiding and settling, as PHD2's `PhdController::Guide`.
    /// `calibration` is used if the mount needs calibrating. The work goes
    /// on in [`update`](Self::update).
    pub fn guide(
        &mut self,
        options: GuideOptions,
        calibration: CalibrationSettings,
        settle: SettleParams,
        guider: &mut Guider,
        mount: &mut GuideMount,
        now_ms: u64,
    ) -> Result<ControlReport, ControlFailure> {
        if self.state != State::Idle {
            return Err(ControlFailure::Busy);
        }
        self.options = options;
        self.calibration = calibration;
        self.op = SettleOp::Guide;
        self.settle = settle;
        self.state = State::Setup;
        Ok(self.run(None, guider, mount, now_ms))
    }

    /// Dithers by `pixels` and settles, as PHD2's `PhdController::Dither`
    /// and `MyFrame::Dither`. `force_ra_only` dithers in RA alone; a Dec
    /// guide mode of None does too, and a one-way Dec guide mode is lifted
    /// to Auto until the settle ends, unless settling is turned off.
    #[allow(clippy::too_many_arguments)]
    pub fn dither(
        &mut self,
        pixels: f64,
        force_ra_only: bool,
        settle: SettleParams,
        ditherer: &mut Ditherer,
        guider: &mut Guider,
        mount: &mut GuideMount,
        now_ms: u64,
    ) -> Result<(Point, ControlReport), ControlFailure> {
        if self.state != State::Idle {
            return Err(ControlFailure::Busy);
        }
        let mut ra_only = ditherer.settings.ra_only || force_ra_only;
        let mut override_dec_guide_mode = false;
        let dgm = mount.settings.dec_guide_mode;
        if !ra_only && dgm != DecGuideMode::Auto {
            if matches!(dgm, DecGuideMode::NorthOnly | DecGuideMode::SouthOnly)
                && settle.settle_time_s != SETTLING_TIME_DISABLED
            {
                // lift the one-way mode while settling, since the dither
                // may go either way
                override_dec_guide_mode = true;
            } else {
                ra_only = true;
            }
        }

        if !guider.is_guiding() {
            return Err(ControlFailure::NotGuiding);
        }
        let delta = ditherer.next(pixels.abs(), ra_only);
        guider
            .move_lock_position(delta, mount)
            .map_err(ControlFailure::LockMove)?;

        self.op = SettleOp::Dither;
        self.settle = settle;
        self.override_dec_guide_mode = override_dec_guide_mode;
        self.save_dec_guide_mode = dgm;
        self.state = State::SettleBegin;
        Ok((delta, self.run(None, guider, mount, now_ms)))
    }

    /// Ends any request with a failure, as PHD2's `AbortController`.
    pub fn abort(
        &mut self,
        guider: &mut Guider,
        mount: &mut GuideMount,
        now_ms: u64,
    ) -> ControlReport {
        if self.state == State::Idle {
            return ControlReport::default();
        }
        self.fail(ControlFailure::Aborted);
        self.run(None, guider, mount, now_ms)
    }

    /// Carries on with the request after the guider has handled `frame`,
    /// as PHD2's `UpdateControllerState` after each exposure.
    pub fn update(
        &mut self,
        frame: &GuideFrame,
        guider: &mut Guider,
        mount: &mut GuideMount,
        now_ms: u64,
    ) -> ControlReport {
        self.run(Some(frame), guider, mount, now_ms)
    }

    fn fail(&mut self, why: ControlFailure) {
        self.error = Some(why);
        self.state = State::Finish;
    }

    fn run(
        &mut self,
        frame: Option<&GuideFrame>,
        guider: &mut Guider,
        mount: &mut GuideMount,
        now_ms: u64,
    ) -> ControlReport {
        let mut report = ControlReport::default();
        loop {
            match self.state {
                State::Idle => break,

                State::Setup => {
                    self.auto_find_attempts_remaining = 3;
                    self.override_dec_guide_mode = false;
                    self.error = None;
                    self.state = State::AttemptStart;
                }

                State::AttemptStart => {
                    let gs = guider.state();
                    if matches!(
                        gs,
                        GuiderState::Calibrating | GuiderState::Calibrated | GuiderState::Guiding
                    ) {
                        if self.options.force_recalibration {
                            self.state = State::Calibrate;
                        } else if matches!(gs, GuiderState::Calibrated | GuiderState::Guiding) {
                            self.state = State::SettleBegin;
                        } else {
                            self.state = State::CalibrationWait;
                            break;
                        }
                    } else if gs == GuiderState::Selected {
                        self.state = State::Calibrate;
                    } else {
                        // frames are coming but no star is selected
                        self.state = State::SelectStar;
                    }
                }

                State::SelectStar => {
                    let Some(frame) = frame else {
                        // wait for a frame to choose from
                        break;
                    };
                    if guider.auto_select(frame, self.options.roi, mount).is_err() {
                        self.auto_find_attempts_remaining -= 1;
                        if self.auto_find_attempts_remaining == 0 {
                            self.fail(ControlFailure::NoGuideStar);
                        } else {
                            guider.reset(mount);
                            self.state = State::AttemptStart;
                            break;
                        }
                    } else {
                        self.state = State::WaitSelected;
                        self.wait_selected_remaining = 3;
                        break;
                    }
                }

                State::WaitSelected => {
                    if guider.state() == GuiderState::Selected {
                        self.state = State::Calibrate;
                    } else {
                        self.wait_selected_remaining -= 1;
                        if self.wait_selected_remaining == 0 {
                            self.state = State::AttemptStart;
                        }
                        break;
                    }
                }

                State::Calibrate => {
                    if self.options.force_recalibration {
                        mount.clear_calibration();
                        // PHD2's StartGuiding calibrates from any state
                        // with a star; the port's starts from a selected
                        // star, so guiding stops first
                        if matches!(
                            guider.state(),
                            GuiderState::Calibrated | GuiderState::Guiding
                        ) {
                            guider.stop_guiding(mount);
                        }
                    }
                    if !mount.is_calibrated() {
                        if guider.state() == GuiderState::Calibrating {
                            self.state = State::CalibrationWait;
                            break;
                        }
                        if guider.start_guiding(self.calibration, mount).is_err() {
                            self.fail(ControlFailure::CouldNotStartCalibration);
                            continue;
                        }
                        self.state = State::CalibrationWait;
                        break;
                    }
                    self.state = State::Guide;
                }

                State::CalibrationWait => {
                    if mount.is_calibrated() {
                        self.state = State::SettleBegin;
                    } else if guider.state() != GuiderState::Calibrating {
                        self.fail(ControlFailure::CalibrationFailed);
                    } else {
                        break;
                    }
                }

                State::Guide => {
                    if !matches!(
                        guider.state(),
                        GuiderState::Calibrated | GuiderState::Guiding
                    ) && guider.start_guiding(self.calibration, mount).is_err()
                    {
                        self.fail(ControlFailure::CouldNotStartGuiding);
                        continue;
                    }
                    self.state = State::SettleBegin;
                    break;
                }

                State::SettleBegin => {
                    report.settle_begin = true;
                    if self.override_dec_guide_mode {
                        mount.set_dec_guide_mode(DecGuideMode::Auto);
                    }
                    self.settle_prior_frame_in_range = false;
                    self.settle_frame_count = 0;
                    self.dropped_frame_count = 0;
                    self.settle_start_ms = now_ms;
                    guider.set_settling(true);
                    self.state = State::SettleWait;
                    break;
                }

                State::SettleWait => {
                    if frame.is_none() {
                        break;
                    }
                    if guider.state() == GuiderState::Calibrated {
                        // guiding starts on the next frame
                        break;
                    }
                    if !guider.is_guiding() {
                        self.fail(ControlFailure::GuidingStopped);
                        continue;
                    }
                    let locked = guider.is_locked();
                    let ra_only = guider.guiding_ra_only(mount);
                    let current_error = guider.current_error(now_ms, ra_only);
                    let in_range = locked && current_error <= self.settle.tolerance_px;
                    let mut time_in_range_ms = 0;

                    self.settle_frame_count += 1;
                    if !locked {
                        self.dropped_frame_count += 1;
                    }

                    if self.settle_frame_count >= self.settle.frames {
                        self.state = State::Finish;
                        continue;
                    }

                    if in_range {
                        if !self.settle_prior_frame_in_range {
                            if self.settle.settle_time_s == 0 {
                                self.state = State::Finish;
                                continue;
                            }
                            self.in_range_start_ms = now_ms;
                        } else {
                            time_in_range_ms = now_ms - self.in_range_start_ms;
                            if time_in_range_ms / 1000 >= u64::from(self.settle.settle_time_s) {
                                self.state = State::Finish;
                                continue;
                            }
                        }
                    }
                    if (now_ms - self.settle_start_ms) / 1000 >= u64::from(self.settle.timeout_s) {
                        self.fail(ControlFailure::SettleTimeout);
                        continue;
                    }
                    report.settling = Some(SettlingProgress {
                        distance: current_error,
                        time_s: time_in_range_ms as f64 / 1000.0,
                        settle_time_s: self.settle.settle_time_s,
                        star_locked: locked,
                    });
                    self.settle_prior_frame_in_range = in_range;
                    break;
                }

                State::Finish => {
                    if self.override_dec_guide_mode {
                        mount.set_dec_guide_mode(self.save_dec_guide_mode);
                        self.override_dec_guide_mode = false;
                    }
                    guider.set_settling(false);
                    let done = SettleDone {
                        error: self.error.take(),
                        frames: self.settle_frame_count,
                        dropped_frames: self.dropped_frame_count,
                    };
                    mount.notify_dither_settle_done(done.succeeded());
                    report.done = Some(done);
                    self.state = State::Idle;
                    break;
                }
            }
        }
        report
    }
}
