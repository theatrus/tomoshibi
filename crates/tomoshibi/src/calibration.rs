// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/scope.cpp (Scope::BeginCalibration, Scope::UpdateCalibrationState
// and Scope::SanityCheckCalibration) and src/scope.h, at commit 9174a18.
//
// scope.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
//
// scope.h:
// Created by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! Mount calibration.
//!
//! A [`Calibrator`] runs PHD2's calibration. It is given the star's
//! position after each exposure and answers with the next guide pulse,
//! until it has a [`Calibration`] or gives up. The steps:
//!
//! 1. **West** in fixed pulses until the star has moved the calibration
//!    distance. This gives the RA angle and rate.
//! 2. **East** by the same total, in pulses as long as safely possible,
//!    to bring the star back.
//! 3. **Backlash**: North until three pulses in a row each move the star
//!    at least 60% of the expected distance, without reversing.
//! 4. **North** until the star has moved the calibration distance. This
//!    gives the Dec angle and rate.
//! 5. **South** by the same total, then up to three small nudges South
//!    toward the starting point.
//!
//! The calibrator opens no device and reads no clock.

use std::f64::consts::PI;

use crate::direction::Direction;
use crate::guide_log::CalibrationStep;
use crate::transform::{
    Calibration, DEC_COMP_LIMIT, GuideParity, MountTransform, Point, Pointing, UNCALIBRATED_RATE,
    norm_angle,
};

const MAX_CALIBRATION_STEPS: i32 = 60;
const CAL_ALERT_MIN_STEPS: usize = 4;
const CAL_ALERT_ORTHOGONALITY_TOLERANCE: f64 = 12.5;
const CAL_ALERT_DEC_RATE_DIFFERENCE: f64 = 0.20;
const CAL_ALERT_AXIS_RATES_TOLERANCE: f64 = 0.20;
const MAX_NUDGES: i32 = 3;
const NUDGE_TOLERANCE: f64 = 2.0;
const BL_BACKLASH_MIN_COUNT: i32 = 3;
const BL_MAX_CLEARING_TIME: i32 = 60_000;
const BL_MIN_CLEARING_DISTANCE: f64 = 3.0;

/// How Dec is guided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DecGuideMode {
    /// Not at all. Dec is not calibrated.
    None,
    Auto,
    NorthOnly,
    SouthOnly,
}

/// Calibration settings. `Default` gives PHD2's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalibrationSettings {
    /// Length of each calibration pulse, in milliseconds.
    pub step_ms: i32,
    /// How far the star must move on each axis, in pixels.
    pub distance: f64,
    /// The longest RA and Dec pulses allowed, in milliseconds.
    pub max_ra_ms: i32,
    pub max_dec_ms: i32,
    pub dec_guide_mode: DecGuideMode,
    /// Take the Dec axis to be perpendicular to RA, and measure only its
    /// sense and rate.
    pub assume_orthogonal: bool,
    /// Return East and South in long pulses rather than calibration-size
    /// ones.
    pub fast_recenter: bool,
    /// The most the star may move in one pulse, in pixels: PHD2's search
    /// region.
    pub max_move_pixels: i32,
    /// Whether the mount takes pulse-guide commands, rather than ST-4.
    /// PHD2 checks the East moves only for ST-4 mounts.
    pub can_pulse_guide: bool,
    /// The mount's RA and Dec guide speeds, when it reports them. Any
    /// unit; only their ratio is used.
    pub guide_speeds: Option<(f64, f64)>,
}

impl Default for CalibrationSettings {
    fn default() -> Self {
        Self {
            step_ms: 750,
            distance: 25.0,
            max_ra_ms: 2500,
            max_dec_ms: 2500,
            dec_guide_mode: DecGuideMode::Auto,
            assume_orthogonal: false,
            fast_recenter: true,
            max_move_pixels: crate::star::DEFAULT_SEARCH_REGION,
            can_pulse_guide: true,
            guide_speeds: None,
        }
    }
}

/// The scope's RA and Dec, read from the mount when it can report them.
/// They give the guide parity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coordinates {
    /// Right ascension in hours.
    pub ra: f64,
    /// Declination in degrees.
    pub dec: f64,
}

/// What the calibrator asks for next.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Send this guide pulse, take an exposure, and call
    /// [`Calibrator::update`] with the star's new position.
    Pulse {
        direction: Direction,
        duration_ms: i32,
    },
    /// Calibration is done.
    Complete(Box<CalibrationResult>),
    /// Calibration failed. Its state is cleared.
    Failed(CalibrationFailure),
}

/// Why calibration failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrationFailure {
    /// "RA Calibration Failed: star did not move enough".
    RaDidNotMove,
    /// "Backlash Clearing Failed: star did not move enough".
    BacklashNotCleared,
    /// "DEC Calibration Failed: star did not move enough".
    DecDidNotMove,
    /// The calibrator was called after it finished or failed.
    NotRunning,
}

/// Something calibration found that the user should know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrationAdvisory {
    /// Little or no East movement: check the guide cable. Shown by PHD2.
    LittleEastMovement,
    /// Little South movement, often Dec backlash. PHD2 logs this but no
    /// longer shows it.
    LittleSouthMovement,
}

/// A calibration result and what was measured on the way.
#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationResult {
    pub calibration: Calibration,
    pub details: CalibrationDetails,
    pub advisories: Vec<CalibrationAdvisory>,
}

impl CalibrationResult {
    /// The result as a transform ready for guiding.
    pub fn transform(&self) -> MountTransform {
        MountTransform::new(self.calibration)
    }
}

/// What calibration measured, for the sanity checks and for display.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CalibrationDetails {
    /// Star offsets during the West and East moves, from the start, as
    /// PHD2 records them (start less current).
    pub ra_steps: Vec<(f64, f64)>,
    /// The same for the North and South moves.
    pub dec_steps: Vec<(f64, f64)>,
    /// West pulses used to measure the RA rate.
    pub ra_step_count: usize,
    /// North pulses used to measure the Dec rate.
    pub dec_step_count: usize,
    /// Distance of the axes from perpendicular, in degrees.
    pub orthogonality_error: f64,
    /// Image scale in arc-seconds per pixel, when known.
    pub image_scale: Option<f64>,
    /// Guide speeds as given in the settings.
    pub guide_speeds: Option<(f64, f64)>,
}

/// A problem the sanity checks found in a finished calibration. Only the
/// first in this order is reported, as in PHD2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CalibrationIssue {
    None,
    /// Fewer than four steps on an axis: accuracy is questionable.
    Steps,
    /// The axes are more than 12.5 degrees from perpendicular.
    Orthogonality,
    /// The RA to Dec rate ratio is more than 0.20 from cos(declination).
    Rates,
    /// The Dec rate is more than 20% from the previous calibration's.
    Different,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Cleared,
    GoWest,
    GoEast,
    ClearBacklash,
    GoNorth,
    GoSouth,
    NudgeSouth,
    Complete,
}

/// PHD2's calibration procedure.
#[derive(Clone, Debug)]
pub struct Calibrator {
    settings: CalibrationSettings,
    state: State,
    steps: i32,
    initial_location: Point,
    starting_location: Option<Point>,
    starting_coords: Option<Coordinates>,
    east_starting_location: Point,
    south_starting_location: Point,
    last_location: Point,
    recenter_remaining: i32,
    recenter_duration: i32,
    ra_steps: i32,
    dec_steps: i32,
    bl_marker: Point,
    bl_expected_step: f64,
    bl_max_clearing_pulses: i32,
    bl_last_cum_distance: f64,
    bl_accepted_moves: i32,
    bl_distance_moved: f64,
    north_dir_cos: (f64, f64),
    total_south_amt: f64,
    x_rate: f64,
    y_rate: f64,
    x_angle: f64,
    y_angle: f64,
    ra_parity: GuideParity,
    dec_parity: GuideParity,
    details: CalibrationDetails,
    advisories: Vec<CalibrationAdvisory>,
    log: Vec<CalibrationStep>,
    axis_results: Vec<AxisResult>,
}

/// One axis's calibration finishing, as PHD2 logs it: "West calibration
/// complete. Angle = ..., Rate = ..., Parity = ...".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisResult {
    /// West for RA, North for Dec.
    pub direction: Direction,
    /// Radians.
    pub angle: f64,
    /// Pixels per millisecond.
    pub rate: f64,
    pub parity: GuideParity,
    /// How many entries of [`Calibrator::log`] came before it.
    pub after_steps: usize,
}

impl Calibrator {
    /// Starts calibration with the star at `initial_location`, as PHD2's
    /// `Scope::BeginCalibration`. The first call to
    /// [`update`](Self::update) takes the starting position.
    pub fn new(settings: CalibrationSettings, initial_location: Point) -> Self {
        Self {
            settings,
            state: State::GoWest,
            steps: 0,
            initial_location,
            starting_location: None,
            starting_coords: None,
            east_starting_location: initial_location,
            south_starting_location: initial_location,
            last_location: initial_location,
            recenter_remaining: 0,
            recenter_duration: 0,
            ra_steps: 0,
            dec_steps: 0,
            bl_marker: initial_location,
            bl_expected_step: 0.0,
            bl_max_clearing_pulses: 0,
            bl_last_cum_distance: 0.0,
            bl_accepted_moves: 0,
            bl_distance_moved: 0.0,
            north_dir_cos: (0.0, 0.0),
            total_south_amt: 0.0,
            x_rate: 0.0,
            y_rate: 0.0,
            x_angle: 0.0,
            y_angle: 0.0,
            ra_parity: GuideParity::Unknown,
            dec_parity: GuideParity::Unknown,
            details: CalibrationDetails::default(),
            advisories: Vec::new(),
            log: Vec::new(),
            axis_results: Vec::new(),
        }
    }

    pub fn settings(&self) -> &CalibrationSettings {
        &self.settings
    }

    /// The calibration steps as PHD2 writes them to its guide log.
    pub fn log(&self) -> &[CalibrationStep] {
        &self.log
    }

    /// Each axis's result as it finished, in order.
    pub fn axis_results(&self) -> &[AxisResult] {
        &self.axis_results
    }

    /// Whether the calibrator is still running.
    pub fn is_running(&self) -> bool {
        !matches!(self.state, State::Cleared | State::Complete)
    }

    fn record(&mut self, direction: &str, step: i32, dx: f64, dy: f64, at: Point, dist: f64) {
        self.log.push(CalibrationStep {
            direction: direction.to_string(),
            step,
            dx,
            dy,
            x: at.x,
            y: at.y,
            dist,
        });
    }

    fn fail(&mut self, why: CalibrationFailure) -> Action {
        self.state = State::Cleared;
        Action::Failed(why)
    }

    /// Takes the star's position after the last pulse, and the scope's
    /// coordinates if the mount reports them, and returns what to do next.
    /// `pointing` is used when calibration completes.
    pub fn update(
        &mut self,
        location: Point,
        coords: Option<Coordinates>,
        pointing: &Pointing,
    ) -> Action {
        if !self.is_running() {
            if self.state == State::Complete {
                return Action::Failed(CalibrationFailure::NotRunning);
            }
            return self.fail(CalibrationFailure::NotRunning);
        }

        let start = match self.starting_location {
            Some(s) => s,
            None => {
                self.starting_location = Some(location);
                self.starting_coords = coords;
                location
            }
        };

        // PHD2 measures from the start to the current position
        let mut start = start;
        let mut dx = start.dx(location);
        let mut dy = start.dy(location);
        let mut dist = start.distance(location);
        let dist_crit = self.settings.distance;
        let step_ms = self.settings.step_ms;

        loop {
            match self.state {
                State::Cleared | State::Complete => unreachable!("checked above"),

                State::GoWest => {
                    // the step number is the step that just finished
                    self.record("West", self.steps, dx, dy, location, dist);
                    self.details.ra_steps.push((dx, dy));

                    if dist < dist_crit {
                        let over = self.steps > MAX_CALIBRATION_STEPS;
                        self.steps += 1;
                        if over {
                            return self.fail(CalibrationFailure::RaDidNotMove);
                        }
                        return pulse(Direction::West, step_ms);
                    }

                    // West calibration complete
                    self.x_angle = start.angle_from(location);
                    self.x_rate = dist / f64::from(self.steps * step_ms);

                    self.ra_parity = GuideParity::Unknown;
                    if let (Some(s), Some(e)) = (self.starting_coords, coords) {
                        // true westward motion decreases RA
                        let one_arcsec = 24.0 / (360.0 * 60.0 * 60.0); // hours
                        let dra = e.ra - s.ra;
                        if dra < -one_arcsec {
                            self.ra_parity = GuideParity::Even;
                        } else if dra > one_arcsec {
                            self.ra_parity = GuideParity::Odd;
                        }
                    }

                    self.ra_steps = self.steps;
                    self.axis_results.push(AxisResult {
                        direction: Direction::West,
                        angle: self.x_angle,
                        rate: self.x_rate,
                        parity: self.ra_parity,
                        after_steps: self.log.len(),
                    });

                    // return in the longest pulses that will not lose the
                    // star or exceed the maximum
                    self.recenter_remaining = self.steps * step_ms;
                    self.recenter_duration = if self.settings.fast_recenter {
                        let d =
                            (f64::from(self.settings.max_move_pixels) / self.x_rate).floor() as i32;
                        d.min(self.settings.max_ra_ms).max(step_ms)
                    } else {
                        step_ms
                    };
                    self.steps = div_round_up(self.recenter_remaining, self.recenter_duration);
                    self.state = State::GoEast;
                    self.east_starting_location = location;
                }

                State::GoEast => {
                    self.record("East", self.steps, dx, dy, location, dist);
                    self.details.ra_steps.push((dx, dy));

                    if self.recenter_remaining > 0 {
                        let duration = self.recenter_duration.min(self.recenter_remaining);
                        self.recenter_remaining -= duration;
                        self.steps -= 1;
                        self.last_location = location;
                        return pulse(Direction::East, duration);
                    }

                    // without pulse guiding, check for a guide cable fault
                    if !self.settings.can_pulse_guide {
                        let east_dist = self.east_starting_location.distance(location);
                        let west_dist = start.distance(self.east_starting_location);
                        let east_angle = self.east_starting_location.angle_from(location);
                        // the East moves should retrace the West ones to
                        // within 30 degrees
                        if east_dist.abs() < 0.25 * west_dist
                            || norm_angle(east_angle - (self.x_angle + PI)).abs()
                                > 30.0_f64.to_radians()
                        {
                            self.advisories
                                .push(CalibrationAdvisory::LittleEastMovement);
                        }
                    }

                    // set up for clearing backlash
                    self.steps = 0;
                    dist = 0.0;
                    dx = 0.0;
                    dy = 0.0;
                    start = location;
                    self.starting_location = Some(location);

                    if self.settings.dec_guide_mode == DecGuideMode::None {
                        self.state = State::Complete;
                        // an arbitrary angle perpendicular to RA
                        self.y_angle = norm_angle(self.x_angle + PI / 2.0);
                        self.y_rate = UNCALIBRATED_RATE;
                        self.dec_parity = GuideParity::Unknown;
                        // PHD2 finishes on the next frame; this port
                        // finishes now, as nothing is measured there
                        return Action::Complete(Box::new(self.complete(pointing)));
                    }

                    self.state = State::ClearBacklash;
                    self.bl_marker = location;
                    self.starting_coords = coords;
                    self.bl_expected_step = self.x_rate * f64::from(step_ms) * 0.6;
                    if let Some((ra_speed, dec_speed)) = self.settings.guide_speeds
                        && ra_speed != 0.0
                        && ra_speed != dec_speed
                    {
                        self.bl_expected_step *= dec_speed / ra_speed;
                    }
                    self.bl_max_clearing_pulses = 8.max(BL_MAX_CLEARING_TIME / step_ms);
                    self.bl_last_cum_distance = 0.0;
                    self.bl_accepted_moves = 0;
                }

                State::ClearBacklash => {
                    self.record("Backlash", self.steps, dx, dy, location, dist);
                    let bl_delta = self.bl_marker.distance(location);
                    let bl_cum_delta = dist;

                    if self.steps == 0 {
                        // get things moving with the first clearing pulse
                        self.steps = 1;
                        return pulse(Direction::North, step_ms);
                    }

                    // three moves of the expected size, without reversing
                    if bl_delta >= self.bl_expected_step {
                        if self.bl_accepted_moves == 0 || bl_cum_delta > self.bl_last_cum_distance {
                            self.bl_accepted_moves += 1;
                        } else {
                            self.bl_accepted_moves = 0;
                        }
                    } else if bl_cum_delta < self.bl_last_cum_distance {
                        self.bl_accepted_moves = 0;
                    }

                    if self.bl_accepted_moves < BL_BACKLASH_MIN_COUNT {
                        if self.steps < self.bl_max_clearing_pulses && bl_cum_delta < dist_crit {
                            self.steps += 1;
                            self.bl_marker = location;
                            self.starting_coords = coords;
                            self.bl_last_cum_distance = bl_cum_delta;
                            return pulse(Direction::North, step_ms);
                        }
                        // out of attempts: carry on if the star moved at
                        // least 3 px
                        if bl_cum_delta >= BL_MIN_CLEARING_DISTANCE {
                            self.steps = 0;
                            start = location;
                            self.starting_location = Some(location);
                            dx = 0.0;
                            dy = 0.0;
                            dist = 0.0;
                        } else {
                            return self.fail(CalibrationFailure::BacklashNotCleared);
                        }
                    } else {
                        // the last clearing move was big enough: count it as
                        // the first North step
                        let marker = self.bl_marker;
                        self.record("North", 0, 0.0, 0.0, marker, 0.0);
                        self.details.dec_steps.push((0.0, 0.0));

                        self.steps = 1;
                        start = marker;
                        self.starting_location = Some(marker);
                        dx = marker.dx(location);
                        dy = marker.dy(location);
                        dist = marker.distance(location);
                    }

                    // sets the limit for nudging
                    self.bl_distance_moved = self.bl_marker.distance(self.initial_location);
                    self.state = State::GoNorth;
                }

                State::GoNorth => {
                    self.record("North", self.steps, dx, dy, location, dist);
                    self.details.dec_steps.push((dx, dy));

                    if dist < dist_crit {
                        let over = self.steps > MAX_CALIBRATION_STEPS;
                        self.steps += 1;
                        if over {
                            return self.fail(CalibrationFailure::DecDidNotMove);
                        }
                        return pulse(Direction::North, step_ms);
                    }

                    // reversed from the RA calculation, which measured West
                    // but is relative to East
                    if self.settings.assume_orthogonal {
                        let a1 = norm_angle(self.x_angle + PI / 2.0);
                        let a2 = norm_angle(self.x_angle - PI / 2.0);
                        let y_angle = location.angle_from(start);
                        self.y_angle =
                            if norm_angle(a1 - y_angle).abs() < norm_angle(a2 - y_angle).abs() {
                                a1
                            } else {
                                a2
                            };
                        let dec_dist = dist * (y_angle - self.y_angle).cos();
                        self.y_rate = dec_dist / f64::from(self.steps * step_ms);
                    } else {
                        self.y_angle = location.angle_from(start);
                        self.y_rate = dist / f64::from(self.steps * step_ms);
                    }

                    self.dec_steps = self.steps;

                    self.dec_parity = GuideParity::Unknown;
                    if let (Some(s), Some(e)) = (self.starting_coords, coords) {
                        // true northward motion increases Dec
                        let one_arcsec = 1.0 / (60.0 * 60.0); // degrees
                        let ddec = e.dec - s.dec;
                        if ddec > one_arcsec {
                            self.dec_parity = GuideParity::Even;
                        } else if ddec < -one_arcsec {
                            self.dec_parity = GuideParity::Odd;
                        }
                    }
                    self.axis_results.push(AxisResult {
                        direction: Direction::North,
                        angle: self.y_angle,
                        rate: self.y_rate,
                        parity: self.dec_parity,
                        after_steps: self.log.len(),
                    });

                    self.recenter_remaining = self.steps * step_ms;
                    self.recenter_duration = if self.settings.fast_recenter {
                        let d = (0.8 * f64::from(self.settings.max_move_pixels) / self.y_rate)
                            .floor() as i32;
                        d.min(self.settings.max_dec_ms).max(step_ms)
                    } else {
                        step_ms
                    };
                    self.steps = div_round_up(self.recenter_remaining, self.recenter_duration);
                    self.state = State::GoSouth;
                    self.south_starting_location = location;
                }

                State::GoSouth => {
                    self.record("South", self.steps, dx, dy, location, dist);
                    self.details.dec_steps.push((dx, dy));

                    if self.recenter_remaining > 0 {
                        let duration = self.recenter_duration.min(self.recenter_remaining);
                        self.recenter_remaining -= duration;
                        self.steps -= 1;
                        return pulse(Direction::South, duration);
                    }

                    // the South moves should retrace the North ones
                    let south_dist = self.south_starting_location.distance(location);
                    let north_dist = start.distance(self.south_starting_location);
                    let south_angle = location.angle_from(self.south_starting_location);
                    if south_dist.abs() < 0.25 * north_dist
                        || norm_angle(south_angle - (self.y_angle + PI)).abs()
                            > 30.0_f64.to_radians()
                    {
                        self.advisories
                            .push(CalibrationAdvisory::LittleSouthMovement);
                    }

                    self.last_location = location;
                    // direction cosines of the North moves, to check that
                    // nudges go the right way
                    let span = self.initial_location.distance(self.south_starting_location);
                    self.north_dir_cos = (
                        self.initial_location.dx(self.south_starting_location) / span,
                        self.initial_location.dy(self.south_starting_location) / span,
                    );
                    // size and sign of the South moves made
                    self.total_south_amt = mount_coords(
                        self.south_starting_location - self.last_location,
                        self.x_angle,
                        self.y_angle,
                    )
                    .y;
                    self.state = State::NudgeSouth;
                    self.steps = 0;
                }

                State::NudgeSouth => {
                    // Nudge South to within 2 px of the start, at most three
                    // times, and not at all from too far away
                    let nudge_amt = location.distance(self.initial_location);
                    let nudge_dir_cos = (
                        location.dx(self.initial_location) / nudge_amt,
                        location.dy(self.initial_location) / nudge_amt,
                    );
                    // the nudge should be roughly opposite the North moves
                    let cos_theta = nudge_dir_cos.0 * self.north_dir_cos.0
                        + nudge_dir_cos.1 * self.north_dir_cos.1;
                    let theta = cos_theta.acos();
                    if (theta.abs().to_degrees() - 180.0).abs() < 40.0
                        && self.steps <= MAX_NUDGES
                        && nudge_amt > NUDGE_TOLERANCE
                        && nudge_amt < dist_crit + self.bl_distance_moved
                    {
                        let dec_amt = mount_coords(
                            location - self.initial_location,
                            self.x_angle,
                            self.y_angle,
                        )
                        .y;
                        // still short of the target, by matching sign
                        if dec_amt * self.total_south_amt > 0.0 {
                            let dec_amt =
                                dec_amt.abs().min(f64::from(self.settings.max_move_pixels));
                            let pulse_ms = ((dec_amt / self.y_rate).floor() as i32).min(step_ms);
                            self.steps += 1;
                            return pulse(Direction::South, pulse_ms);
                        }
                    }
                    self.state = State::Complete;
                    return Action::Complete(Box::new(self.complete(pointing)));
                }
            }
        }
    }

    fn complete(&mut self, pointing: &Pointing) -> CalibrationResult {
        let calibration = Calibration {
            x_rate: self.x_rate,
            y_rate: self.y_rate,
            x_angle: self.x_angle,
            y_angle: self.y_angle,
            declination: pointing.declination,
            pier_side: pointing.pier_side,
            rotator_angle: pointing.rotator_angle,
            binning: pointing.binning,
            ra_parity: self.ra_parity,
            dec_parity: self.dec_parity,
        };
        let mut details = self.details.clone();
        details.ra_step_count = self.ra_steps.max(0) as usize;
        details.dec_step_count = self.dec_steps.max(0) as usize;
        details.orthogonality_error = calibration.orthogonality_error();
        details.guide_speeds = self.settings.guide_speeds;
        CalibrationResult {
            calibration,
            details,
            advisories: self.advisories.clone(),
        }
    }
}

fn pulse(direction: Direction, duration_ms: i32) -> Action {
    Action::Pulse {
        direction,
        duration_ms,
    }
}

fn div_round_up(x: i32, y: i32) -> i32 {
    (x + y - 1) / y
}

/// A camera vector in mount coordinates, from calibration angles, as
/// PHD2's `MountCoords` in scope.cpp.
fn mount_coords(camera: Point, x_angle: f64, y_angle: f64) -> Point {
    let hyp = camera.length();
    let camera_theta = camera.angle();
    let y_angle_error = norm_angle((x_angle - y_angle) + PI / 2.0);
    let xa = camera_theta - x_angle;
    let ya = camera_theta - (x_angle + y_angle_error);
    Point::new(hyp * xa.cos(), hyp * ya.sin())
}

/// PHD2's checks on a finished calibration, as
/// `Scope::SanityCheckCalibration`. `previous` is the calibration before
/// this one, if there was one. `dec_comp_enabled` is PHD2's "use Dec
/// compensation" setting; without it the rates are not compared.
pub fn sanity_check(
    new: &Calibration,
    details: &CalibrationDetails,
    previous: Option<(&Calibration, &CalibrationDetails)>,
    dec_comp_enabled: bool,
) -> CalibrationIssue {
    let x_steps = details.ra_step_count;
    let y_steps = details.dec_step_count;

    // too few steps; Dec guiding might be off
    if x_steps < CAL_ALERT_MIN_STEPS || (y_steps < CAL_ALERT_MIN_STEPS && y_steps > 0) {
        return CalibrationIssue::Steps;
    }

    let mut issue = CalibrationIssue::None;

    if new.orthogonality_error() > CAL_ALERT_ORTHOGONALITY_TOLERANCE {
        issue = CalibrationIssue::Orthogonality;
    } else if let Some(dec) = new.declination
        && new.has_dec()
        && dec.abs() <= DEC_COMP_LIMIT
        && dec_comp_enabled
    {
        // the rates should be related by cos(dec)
        let expected = dec.cos();
        let speed_ratio = match details.guide_speeds {
            Some((ra, dec_speed)) if ra > 0.0 => dec_speed / ra,
            _ => 1.0,
        };
        let actual = new.x_rate * speed_ratio / new.y_rate;
        if (expected - actual).abs() > CAL_ALERT_AXIS_RATES_TOLERANCE {
            issue = CalibrationIssue::Rates;
        }
    }

    // a very different result, when the setup looks the same
    if issue == CalibrationIssue::None
        && let Some((old, old_details)) = previous
        && same_scale(old_details.image_scale, details.image_scale)
        && (old.x_angle - new.x_angle).to_degrees().abs() < 5.0
        && new.has_dec()
        && old.has_dec()
        && new.y_rate != 0.0
        && (1.0 - old.y_rate / new.y_rate).abs() > CAL_ALERT_DEC_RATE_DIFFERENCE
    {
        issue = CalibrationIssue::Different;
    }

    issue
}

/// PHD2 compares the image scales as numbers, using 1.0 when unknown.
fn same_scale(a: Option<f64>, b: Option<f64>) -> bool {
    (a.unwrap_or(1.0) - b.unwrap_or(1.0)).abs() < 0.1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good_cal() -> Calibration {
        Calibration {
            x_rate: 0.004 * 0.5_f64.cos(),
            y_rate: 0.004,
            x_angle: 0.2,
            y_angle: 0.2 + PI / 2.0,
            declination: Some(0.5),
            pier_side: crate::transform::PierSide::East,
            rotator_angle: None,
            binning: 1,
            ra_parity: GuideParity::Even,
            dec_parity: GuideParity::Even,
        }
    }

    fn details(ra: usize, dec: usize) -> CalibrationDetails {
        CalibrationDetails {
            ra_step_count: ra,
            dec_step_count: dec,
            ..CalibrationDetails::default()
        }
    }

    #[test]
    fn sanity_passes_a_good_calibration() {
        assert_eq!(
            sanity_check(&good_cal(), &details(9, 9), None, true),
            CalibrationIssue::None
        );
    }

    #[test]
    fn sanity_flags_few_steps() {
        assert_eq!(
            sanity_check(&good_cal(), &details(3, 9), None, true),
            CalibrationIssue::Steps
        );
        // no Dec steps means Dec guiding is off, which is allowed
        let mut c = good_cal();
        c.y_rate = UNCALIBRATED_RATE;
        assert_eq!(
            sanity_check(&c, &details(9, 0), None, true),
            CalibrationIssue::None
        );
    }

    #[test]
    fn sanity_flags_non_perpendicular_axes() {
        let mut c = good_cal();
        c.y_angle += 13.0_f64.to_radians();
        assert_eq!(
            sanity_check(&c, &details(9, 9), None, true),
            CalibrationIssue::Orthogonality
        );
    }

    #[test]
    fn sanity_flags_rates_that_do_not_fit_the_declination() {
        let mut c = good_cal();
        c.declination = Some(1.0);
        c.x_rate = c.y_rate; // as if at the equator
        assert_eq!(
            sanity_check(&c, &details(9, 9), None, true),
            CalibrationIssue::Rates
        );
        // not checked without Dec compensation
        assert_eq!(
            sanity_check(&c, &details(9, 9), None, false),
            CalibrationIssue::None
        );
    }

    #[test]
    fn sanity_flags_a_changed_dec_rate() {
        let old = good_cal();
        let mut new = good_cal();
        new.y_rate *= 1.5;
        new.x_rate *= 1.5;
        let d = details(9, 9);
        assert_eq!(
            sanity_check(&new, &d, Some((&old, &d)), true),
            CalibrationIssue::Different
        );
    }

    #[test]
    fn mount_coords_matches_the_transform() {
        let c = good_cal();
        let t = MountTransform::new(c);
        let p = Point::new(3.0, -1.5);
        let a = mount_coords(p, c.x_angle, c.y_angle);
        let b = t.camera_to_mount(p);
        assert!((a.x - b.x).abs() < 1e-12 && (a.y - b.y).abs() < 1e-12);
    }
}
