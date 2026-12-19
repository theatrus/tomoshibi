//! A reader for PHD2 guide logs, and replay of a log through the guide
//! algorithms.
//!
//! A guide log row holds the error PHD2 measured on each axis and the
//! correction its guide algorithm returned. The log header holds the
//! algorithm's settings. So a log is a test vector: feed the logged errors
//! to this crate's algorithm with the logged settings, and the corrections
//! should match the logged ones to the log's three decimal places.
//!
//! The reader is original work. It follows the format that PHD2's
//! `guidinglog.cpp` writes. It is lenient: it keeps what it understands
//! and counts the rows it does not.

use crate::algorithm::{GuideAlgorithm, Hysteresis, Lowpass, Lowpass2, ResistSwitch, ZFilter};

/// A parsed guide log file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GuideLog {
    /// The first line, `PHD2 version ..., Log version ...` or another
    /// program's line like it, when the file has one.
    pub version_line: Option<String>,
    pub sessions: Vec<GuideSession>,
    pub calibrations: Vec<CalibrationRun>,
}

/// One stretch of guiding, from `Guiding Begins` to `Guiding Ends`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GuideSession {
    /// The start time as written, `YYYY-MM-DD HH:MM:SS` in local time.
    pub started: String,
    /// The end time. `None` when the log stops without one.
    pub ended: Option<String>,
    /// The header lines as written.
    pub header: Vec<String>,
    pub settings: SessionSettings,
    pub entries: Vec<Entry>,
    /// Rows that could not be read.
    pub skipped_rows: usize,
}

/// Values read from a session header. Each is `None` when the header does
/// not give it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionSettings {
    /// Arc-seconds per guide camera pixel.
    pub pixel_scale: Option<f64>,
    pub exposure_ms: Option<f64>,
    pub search_region: Option<f64>,
    /// Calibration angles in degrees and rates in pixels per second.
    pub x_angle: Option<f64>,
    pub x_rate: Option<f64>,
    pub y_angle: Option<f64>,
    pub y_rate: Option<f64>,
    pub max_ra_duration: Option<f64>,
    pub max_dec_duration: Option<f64>,
    pub lock_position: Option<(f64, f64)>,
    /// The right ascension algorithm.
    pub x_algorithm: Option<AlgorithmSettings>,
    /// The declination algorithm.
    pub y_algorithm: Option<AlgorithmSettings>,
}

/// A guide algorithm and its settings, as a log header states them.
#[derive(Clone, Debug, PartialEq)]
pub enum AlgorithmSettings {
    /// PHD2's "None": the whole error is corrected.
    None,
    Hysteresis {
        hysteresis: f64,
        aggression: f64,
        min_move: f64,
    },
    ResistSwitch {
        min_move: f64,
        /// As a fraction; the log writes a percentage.
        aggression: f64,
        fast_switch: bool,
    },
    Lowpass {
        slope_weight: f64,
        min_move: f64,
    },
    Lowpass2 {
        aggressiveness: f64,
        min_move: f64,
    },
    ZFilter {
        exp_factor: f64,
        min_move: f64,
    },
    /// An algorithm this crate does not have, or settings it cannot read.
    Unsupported {
        name: String,
    },
}

/// One line of a session after its header.
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Step(GuideStep),
    Drop(FrameDrop),
    /// An `INFO:` line, without the prefix.
    Info(String),
}

/// What a guide row moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountKind {
    Mount,
    /// An adaptive optics unit.
    Ao,
}

pub use crate::direction::Direction;

/// One guide step: a frame with a star and the correction made.
#[derive(Clone, Debug, PartialEq)]
pub struct GuideStep {
    pub frame: u32,
    /// Seconds since guiding started.
    pub time: f64,
    pub mount: MountKind,
    /// The star's offset from the lock position on the camera, in pixels.
    pub dx: f64,
    pub dy: f64,
    /// The offset along each mount axis: the guide algorithm's input.
    pub ra_raw: f64,
    pub dec_raw: f64,
    /// The guide algorithm's output.
    pub ra_guide: f64,
    pub dec_guide: f64,
    /// Pulse lengths in milliseconds.
    pub ra_duration: i32,
    pub ra_direction: Option<Direction>,
    pub dec_duration: i32,
    pub dec_direction: Option<Direction>,
    /// Adaptive optics steps.
    pub x_step: Option<i32>,
    pub y_step: Option<i32>,
    pub star_mass: f64,
    pub snr: f64,
    pub error_code: i32,
}

/// A frame on which the star was not found.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameDrop {
    pub frame: u32,
    pub time: f64,
    pub star_mass: f64,
    pub snr: f64,
    pub error_code: i32,
    pub status: String,
}

/// One calibration, from `Calibration Begins` to its last step.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CalibrationRun {
    pub started: String,
    pub header: Vec<String>,
    pub steps: Vec<CalibrationStep>,
    /// Lines after the column header that are not steps.
    pub notes: Vec<String>,
}

/// One calibration step.
#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationStep {
    /// `West`, `East`, `Backlash`, `North` or `South`.
    pub direction: String,
    pub step: i32,
    pub dx: f64,
    pub dy: f64,
    pub x: f64,
    pub y: f64,
    pub dist: f64,
}

const GUIDING_BEGINS: &str = "Guiding Begins at ";
const GUIDING_ENDS: &str = "Guiding Ends at ";
const CALIBRATION_BEGINS: &str = "Calibration Begins at ";
const GUIDE_COLUMNS: &str = "Frame,Time,mount,";
const CALIBRATION_COLUMNS: &str = "Direction,Step,";

enum Section {
    Outside,
    GuideHeader,
    GuideRows,
    CalibrationHeader,
    CalibrationRows,
}

impl GuideLog {
    /// Reads a guide log. Text that is not understood is skipped.
    pub fn parse(text: &str) -> GuideLog {
        let mut log = GuideLog::default();
        let mut section = Section::Outside;

        for raw in text.lines() {
            let line = raw.trim_end();

            if let Some(started) = line.strip_prefix(GUIDING_BEGINS) {
                log.sessions.push(GuideSession {
                    started: started.to_string(),
                    ..GuideSession::default()
                });
                section = Section::GuideHeader;
                continue;
            }
            if let Some(started) = line.strip_prefix(CALIBRATION_BEGINS) {
                log.calibrations.push(CalibrationRun {
                    started: started.to_string(),
                    ..CalibrationRun::default()
                });
                section = Section::CalibrationHeader;
                continue;
            }

            match section {
                Section::Outside => {
                    if log.version_line.is_none()
                        && (line.starts_with("PHD2 version") || line.contains(", Log version "))
                    {
                        log.version_line = Some(line.to_string());
                    }
                }
                Section::GuideHeader => {
                    let session = log.sessions.last_mut().expect("in a session");
                    if line.starts_with(GUIDE_COLUMNS) {
                        session.settings = SessionSettings::from_header(&session.header);
                        section = Section::GuideRows;
                    } else if !line.is_empty() {
                        session.header.push(line.to_string());
                    }
                }
                Section::GuideRows => {
                    let session = log.sessions.last_mut().expect("in a session");
                    if let Some(ended) = line.strip_prefix(GUIDING_ENDS) {
                        session.ended = Some(ended.to_string());
                        section = Section::Outside;
                    } else if let Some(info) = line.strip_prefix("INFO: ") {
                        session.entries.push(Entry::Info(info.to_string()));
                    } else if line.starts_with(|c: char| c.is_ascii_digit()) {
                        match parse_row(line) {
                            Some(entry) => session.entries.push(entry),
                            None => session.skipped_rows += 1,
                        }
                    }
                }
                Section::CalibrationHeader => {
                    let run = log.calibrations.last_mut().expect("in a calibration");
                    if line.starts_with(CALIBRATION_COLUMNS) {
                        section = Section::CalibrationRows;
                    } else if !line.is_empty() {
                        run.header.push(line.to_string());
                    }
                }
                Section::CalibrationRows => {
                    let run = log.calibrations.last_mut().expect("in a calibration");
                    if line.is_empty() {
                        section = Section::Outside;
                    } else if let Some(step) = parse_calibration_step(line) {
                        run.steps.push(step);
                    } else {
                        run.notes.push(line.to_string());
                    }
                }
            }
        }

        log
    }
}

impl GuideSession {
    /// The guide steps, without dropped frames and notes.
    pub fn steps(&self) -> impl Iterator<Item = &GuideStep> {
        self.entries.iter().filter_map(|e| match e {
            Entry::Step(s) => Some(s),
            _ => None,
        })
    }
}

impl SessionSettings {
    fn from_header(header: &[String]) -> Self {
        let find = |key: &str| header.iter().find_map(|l| number_after(l, key));
        let lock_position = header.iter().find_map(|l| {
            let rest = &l[l.find("Lock position = ")? + "Lock position = ".len()..];
            let (x, rest) = leading_number(rest)?;
            let (y, _) = leading_number(rest.strip_prefix(',')?.trim_start())?;
            Some((x, y))
        });

        Self {
            pixel_scale: find("Pixel scale = "),
            exposure_ms: header
                .iter()
                .find_map(|l| leading_number(l.strip_prefix("Exposure = ")?))
                .map(|(v, _)| v),
            search_region: find("Search region = "),
            x_angle: find("xAngle = "),
            x_rate: find("xRate = "),
            y_angle: find("yAngle = "),
            y_rate: find("yRate = "),
            max_ra_duration: find("Max RA duration = "),
            max_dec_duration: find("Max DEC duration = "),
            lock_position,
            x_algorithm: algorithm_from_header(header, "X guide algorithm = "),
            y_algorithm: algorithm_from_header(header, "Y guide algorithm = "),
        }
    }
}

/// Reads one axis's algorithm. PHD2 writes its name, a comma and its
/// settings. An algorithm with no settings leaves the line unfinished, so
/// the other axis can follow on the same line.
fn algorithm_from_header(header: &[String], key: &str) -> Option<AlgorithmSettings> {
    let line = header.iter().find(|l| l.contains(key))?;
    let mut rest = &line[line.find(key)? + key.len()..];
    if let Some(next) = rest.find("Y guide algorithm = ") {
        rest = &rest[..next];
    }
    let (name, summary) = match rest.split_once(',') {
        Some((n, s)) => (n.trim(), s),
        None => (rest.trim(), ""),
    };
    let get = |k: &str| number_after(summary, k);

    let parsed = match name {
        "None" => Some(AlgorithmSettings::None),
        "Hysteresis" => (|| {
            Some(AlgorithmSettings::Hysteresis {
                hysteresis: get("Hysteresis = ")?,
                aggression: get("Aggression = ")?,
                min_move: get("Minimum move = ")?,
            })
        })(),
        "Resist Switch" => (|| {
            Some(AlgorithmSettings::ResistSwitch {
                min_move: get("Minimum move = ")?,
                aggression: get("Aggression = ")? / 100.0,
                // logs from before the setting existed do not name it;
                // the behaviour then was the one now called enabled
                fast_switch: !summary.contains("FastSwitch = disabled"),
            })
        })(),
        "Lowpass" => (|| {
            Some(AlgorithmSettings::Lowpass {
                slope_weight: get("Slope weight = ")?,
                min_move: get("Minimum move = ")?,
            })
        })(),
        "Lowpass2" => (|| {
            Some(AlgorithmSettings::Lowpass2 {
                aggressiveness: get("Aggressiveness = ")?,
                min_move: get("Minimum move = ")?,
            })
        })(),
        "ZFilter" => (|| {
            Some(AlgorithmSettings::ZFilter {
                exp_factor: get("Exp-factor=")?,
                min_move: get("Minimum move = ")?,
            })
        })(),
        _ => None,
    };

    Some(parsed.unwrap_or_else(|| AlgorithmSettings::Unsupported {
        name: name.to_string(),
    }))
}

/// The number at the start of `text`, and the text after it.
fn leading_number(text: &str) -> Option<(f64, &str)> {
    let end = text
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || (i == 0 && (c == '-' || c == '+'))))
        .map_or(text.len(), |(i, _)| i);
    let value = text[..end].parse().ok()?;
    Some((value, &text[end..]))
}

/// The number that follows `key` in `text`.
fn number_after(text: &str, key: &str) -> Option<f64> {
    let rest = &text[text.find(key)? + key.len()..];
    leading_number(rest.trim_start()).map(|(v, _)| v)
}

/// Splits a row on commas, keeping quoted fields whole.
fn split_fields(line: &str) -> Vec<&str> {
    let mut fields = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => {
                fields.push(line[start..i].trim_matches('"'));
                start = i + 1;
            }
            _ => {}
        }
    }
    fields.push(line[start..].trim_matches('"'));
    fields
}

fn direction(field: &str) -> Option<Direction> {
    match field {
        "N" => Some(Direction::North),
        "S" => Some(Direction::South),
        "E" => Some(Direction::East),
        "W" => Some(Direction::West),
        _ => None,
    }
}

fn parse_row(line: &str) -> Option<Entry> {
    let f = split_fields(line);
    if f.len() < 18 {
        return None;
    }
    let frame = f[0].parse().ok()?;
    let time = f[1].parse().ok()?;
    let star_mass = f[15].parse().ok()?;
    let snr = f[16].parse().ok()?;
    let error_code = f[17].parse().ok()?;

    if f[2] == "DROP" {
        return Some(Entry::Drop(FrameDrop {
            frame,
            time,
            star_mass,
            snr,
            error_code,
            status: f.get(18).copied().unwrap_or("").to_string(),
        }));
    }

    let mount = match f[2] {
        "Mount" => MountKind::Mount,
        "AO" => MountKind::Ao,
        _ => return None,
    };
    let int_or_zero = |s: &str| {
        if s.is_empty() {
            Some(0)
        } else {
            s.parse::<i32>().ok()
        }
    };

    Some(Entry::Step(GuideStep {
        frame,
        time,
        mount,
        dx: f[3].parse().ok()?,
        dy: f[4].parse().ok()?,
        ra_raw: f[5].parse().ok()?,
        dec_raw: f[6].parse().ok()?,
        ra_guide: f[7].parse().ok()?,
        dec_guide: f[8].parse().ok()?,
        ra_duration: int_or_zero(f[9])?,
        ra_direction: direction(f[10]),
        dec_duration: int_or_zero(f[11])?,
        dec_direction: direction(f[12]),
        x_step: f[13].parse().ok(),
        y_step: f[14].parse().ok(),
        star_mass,
        snr,
        error_code,
    }))
}

fn parse_calibration_step(line: &str) -> Option<CalibrationStep> {
    let f = split_fields(line);
    if f.len() < 7 {
        return None;
    }
    Some(CalibrationStep {
        direction: f[0].to_string(),
        step: f[1].parse().ok()?,
        dx: f[2].parse().ok()?,
        dy: f[3].parse().ok()?,
        x: f[4].parse().ok()?,
        y: f[5].parse().ok()?,
        dist: f[6].parse().ok()?,
    })
}

/// A mount axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Ra,
    Dec,
}

impl Axis {
    /// The axis name in a log's parameter-change lines.
    fn log_name(self) -> &'static str {
        match self {
            Axis::Ra => "RA",
            Axis::Dec => "DEC",
        }
    }
}

/// One guide algorithm with the settings a log gave it.
#[derive(Clone, Debug)]
pub enum LoggedAlgorithm {
    None,
    Hysteresis(Hysteresis),
    ResistSwitch(ResistSwitch),
    Lowpass(Lowpass),
    Lowpass2(Lowpass2),
    ZFilter(ZFilter),
}

impl AlgorithmSettings {
    /// Builds the algorithm. `None` for one this crate does not have.
    pub fn build(&self) -> Option<LoggedAlgorithm> {
        Some(match *self {
            AlgorithmSettings::None => LoggedAlgorithm::None,
            AlgorithmSettings::Hysteresis {
                hysteresis,
                aggression,
                min_move,
            } => LoggedAlgorithm::Hysteresis(Hysteresis::new(min_move, hysteresis, aggression)),
            AlgorithmSettings::ResistSwitch {
                min_move,
                aggression,
                fast_switch,
            } => {
                LoggedAlgorithm::ResistSwitch(ResistSwitch::new(min_move, aggression, fast_switch))
            }
            AlgorithmSettings::Lowpass {
                slope_weight,
                min_move,
            } => LoggedAlgorithm::Lowpass(Lowpass::new(min_move, slope_weight)),
            AlgorithmSettings::Lowpass2 {
                aggressiveness,
                min_move,
            } => LoggedAlgorithm::Lowpass2(Lowpass2::new(min_move, aggressiveness)),
            AlgorithmSettings::ZFilter {
                exp_factor,
                min_move,
            } => LoggedAlgorithm::ZFilter(ZFilter::new(min_move, exp_factor)),
            AlgorithmSettings::Unsupported { .. } => return None,
        })
    }
}

impl LoggedAlgorithm {
    fn result(&mut self, input: f64) -> f64 {
        match self {
            LoggedAlgorithm::None => input,
            LoggedAlgorithm::Hysteresis(a) => a.result(input),
            LoggedAlgorithm::ResistSwitch(a) => a.result(input),
            LoggedAlgorithm::Lowpass(a) => a.result(input),
            LoggedAlgorithm::Lowpass2(a) => a.result(input),
            LoggedAlgorithm::ZFilter(a) => a.result(input),
        }
    }

    fn reset(&mut self) {
        match self {
            LoggedAlgorithm::None => {}
            LoggedAlgorithm::Hysteresis(a) => a.reset(),
            LoggedAlgorithm::ResistSwitch(a) => a.reset(),
            LoggedAlgorithm::Lowpass(a) => a.reset(),
            LoggedAlgorithm::Lowpass2(a) => a.reset(),
            LoggedAlgorithm::ZFilter(a) => a.reset(),
        }
    }

    /// Applies a `Guiding parameter change` note. The log writes the
    /// values as PHD2's settings window shows them, so aggression and
    /// hysteresis are percentages. Returns whether the note was for this
    /// algorithm.
    fn apply_change(&mut self, name: &str, value: f64) -> bool {
        match (self, name) {
            (LoggedAlgorithm::Hysteresis(a), "Hysteresis aggression") => {
                a.set_aggression(value / 100.0);
            }
            (LoggedAlgorithm::Hysteresis(a), "Hysteresis hysteresis") => {
                a.set_hysteresis(value / 100.0);
            }
            (LoggedAlgorithm::Hysteresis(a), "Hysteresis minimum move") => {
                a.set_min_move(value);
            }
            (LoggedAlgorithm::ResistSwitch(a), "Resist switch aggression") => {
                a.set_aggression(value / 100.0);
            }
            (LoggedAlgorithm::ResistSwitch(a), "Resist switch minimum move") => {
                a.set_min_move(value);
            }
            (LoggedAlgorithm::Lowpass(a), "Low-pass slope weight") => {
                a.set_slope_weight(value);
            }
            (LoggedAlgorithm::Lowpass(a), "Low-pass minimum move") => {
                a.set_min_move(value);
            }
            (LoggedAlgorithm::Lowpass2(a), "Low-pass2 aggressiveness") => {
                a.set_aggressiveness(value);
            }
            (LoggedAlgorithm::Lowpass2(a), "Low-pass2 minimum move") => {
                a.set_min_move(value);
            }
            (LoggedAlgorithm::ZFilter(a), "ZFilter exposure factor") => {
                a.set_exp_factor(value);
            }
            (LoggedAlgorithm::ZFilter(a), "ZFilter minimum move") => {
                a.set_min_move(value);
            }
            _ => return false,
        }
        true
    }
}

/// One guide step of a replay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplayPoint {
    pub frame: u32,
    /// The logged error: the algorithm's input.
    pub raw: f64,
    /// The correction PHD2 logged.
    pub logged: f64,
    /// The correction this crate's algorithm returned. For a step that
    /// went around the algorithm it is the logged correction.
    pub replayed: f64,
    pub kind: StepKind,
}

/// How PHD2 made a logged step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    /// Through the guide algorithm.
    Algorithm,
    /// PHD2 moved the mount by the whole error, around the algorithm, to
    /// recover from a dither.
    DirectMove,
    /// The star was lost, and PHD2 asked the algorithm for a dead-reckoning
    /// move instead of a correction. Only Predictive PEC gives one; the
    /// others give zero. The row carries the dropped frame's number.
    DeducedMove,
}

impl ReplayPoint {
    pub fn difference(&self) -> f64 {
        self.replayed - self.logged
    }
}

/// Why a session cannot be replayed.
#[derive(Clone, Debug, PartialEq)]
pub enum ReplayError {
    /// The header does not name the axis's algorithm.
    NoAlgorithm,
    /// The algorithm is one this crate does not have.
    Unsupported(String),
}

/// Runs a session's logged errors on one axis through this crate's guide
/// algorithm, with the settings from the session's header.
///
/// The replay follows what the log shows of PHD2's handling:
///
/// - A dither clears the history, and PHD2 then moves the mount by the
///   whole error to recover, around the algorithm. Such a direct move is
///   logged as a step whose corrections equal its errors on both axes.
///   PHD2 writes the log from another thread than the one that guides, so
///   a step measured before the dither can be logged after it. The replay
///   looks for the direct move in the three steps after the dither note
///   and clears the history there; without one it clears at the note.
/// - A `RESUME` from the server clears the history.
/// - Each `Guiding parameter change` note is applied.
/// - Dropped frames do not reach the algorithm. A step logged under a
///   dropped frame's number is a dead-reckoning move, which does not
///   reach it either.
///
/// Some steps can still differ from the logged ones without a fault in
/// the algorithm:
///
/// - The log rounds the errors to three places, so an error within 0.0005
///   of the minimum move can fall on the other side of it.
/// - A step computed just before a parameter change can be logged just
///   after it.
/// - PHD2 clears the history at a pause and resume made from its own
///   window, which the log does not record.
pub fn replay(session: &GuideSession, axis: Axis) -> Result<Vec<ReplayPoint>, ReplayError> {
    let settings = match axis {
        Axis::Ra => &session.settings.x_algorithm,
        Axis::Dec => &session.settings.y_algorithm,
    };
    let settings = settings.as_ref().ok_or(ReplayError::NoAlgorithm)?;
    let mut algorithm = settings.build().ok_or_else(|| match settings {
        AlgorithmSettings::Unsupported { name } => ReplayError::Unsupported(name.clone()),
        _ => ReplayError::NoAlgorithm,
    })?;

    let change_prefix = format!("Guiding parameter change, {} ", axis.log_name());
    let mut points = Vec::new();
    // the entry index of the direct move that follows a dither
    let mut direct_at: Option<usize> = None;
    let mut recovering = false;
    let mut last_drop: Option<u32> = None;

    for (i, entry) in session.entries.iter().enumerate() {
        match entry {
            Entry::Drop(drop) => last_drop = Some(drop.frame),
            Entry::Step(step) if step.mount == MountKind::Mount => {
                let (raw, logged) = match axis {
                    Axis::Ra => (step.ra_raw, step.ra_guide),
                    Axis::Dec => (step.dec_raw, step.dec_guide),
                };
                if direct_at == Some(i) {
                    algorithm.reset();
                    direct_at = None;
                    recovering = true;
                } else {
                    recovering = recovering && is_direct_move(step);
                }
                let kind = if recovering {
                    StepKind::DirectMove
                } else if last_drop == Some(step.frame) {
                    StepKind::DeducedMove
                } else {
                    StepKind::Algorithm
                };
                points.push(ReplayPoint {
                    frame: step.frame,
                    raw,
                    logged,
                    replayed: match kind {
                        StepKind::Algorithm => algorithm.result(raw),
                        _ => logged,
                    },
                    kind,
                });
            }
            Entry::Info(info) if info.starts_with("DITHER by ") => {
                direct_at = session.entries[i + 1..]
                    .iter()
                    .enumerate()
                    .filter_map(|(k, e)| match e {
                        Entry::Step(s) => Some((i + 1 + k, s)),
                        _ => None,
                    })
                    .take(3)
                    .find(|(_, s)| is_direct_move(s))
                    .map(|(k, _)| k);
                if direct_at.is_none() {
                    algorithm.reset();
                }
            }
            Entry::Info(info) if info == "Server received RESUME" => algorithm.reset(),
            Entry::Info(info) => {
                if let Some((name, value)) = info
                    .strip_prefix(change_prefix.as_str())
                    .and_then(|rest| rest.split_once(" = "))
                    && let Ok(value) = value.trim().parse::<f64>()
                {
                    algorithm.apply_change(name, value);
                }
            }
            _ => {}
        }
    }

    Ok(points)
}

/// Whether a step's corrections equal its errors on both axes, as they do
/// when PHD2 moves the mount around the guide algorithms.
fn is_direct_move(step: &GuideStep) -> bool {
    step.ra_guide == step.ra_raw
        && step.dec_guide == step.dec_raw
        && (step.ra_raw != 0.0 || step.dec_raw != 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
PHD2 version 2.6.13 [Windows], Log version 2.5. Log enabled at 2026-01-02 20:00:00

Calibration Begins at 2026-01-02 20:01:00
Equipment Profile = test
Mount = Simulator, Calibration Step = 750 ms, Calibration Distance = 25 px, Assume orthogonal axes = no
Lock position = 100.000, 120.000, Star position = 100.000, 120.000, HFD = 3.10 px
Direction,Step,dx,dy,x,y,Dist
West,0,0.000,0.000,100.000,120.000,0.000
West,1,2.500,0.100,102.500,120.100,2.502
West calibration complete. Angle = 2.3 deg, Rate = 3.336 px/sec, Parity = Even
Calibration complete, mount = Simulator.

Guiding Begins at 2026-01-02 20:05:00
Pixel scale = 3.22 arc-sec/px, Binning = 1, Focal length = 240 mm
Search region = 15 px, Star mass tolerance = 50.0%, Single-star mode
Exposure = 2000 ms
Mount = Simulator,  connected, guiding enabled, xAngle = 174.5, xRate = 2.378, yAngle = 90.8, yRate = 2.227, parity = +/-
X guide algorithm = Hysteresis, Hysteresis = 0.100, Aggression = 0.700, Minimum move = 0.200
Y guide algorithm = Resist Switch, Minimum move = 0.200 Aggression = 90% FastSwitch = enabled
Max RA duration = 2500, Max DEC duration = 2000, DEC guide mode = Auto
Lock position = 631.655, 509.721, Star position = 631.600, 509.700, HFD = 2.92 px
Frame,Time,mount,dx,dy,RARawDistance,DECRawDistance,RAGuideDistance,DECGuideDistance,RADuration,RADirection,DECDuration,DECDirection,XStep,YStep,StarMass,SNR,ErrorCode
1,2.250,\"Mount\",0.856,-0.494,-0.900,-0.308,-0.567,0.000,238,E,0,,,,1762,23.05,0
2,4.109,\"DROP\",,,,,,,,,,,,,0,0.00,3,\"Star lost - low mass, again\"
INFO: DITHER by -4.987, 0.636, new lock pos = 636.680, 509.874
3,6.297,\"Mount\",-0.298,-0.174,0.500,-0.231,0.315,0.000,132,W,0,,,,1352,20.68,0
INFO: Guiding parameter change, RA Hysteresis aggression = 100.00
4,8.300,\"Mount\",-0.298,-0.174,0.500,-0.231,0.450,0.000,189,W,0,,,,1352,20.68,0
not a row
5,bad,\"Mount\",1,2,3
Guiding Ends at 2026-01-02 20:06:00
";

    #[test]
    fn reads_the_sections() {
        let log = GuideLog::parse(LOG);
        assert!(log.version_line.unwrap().starts_with("PHD2 version 2.6.13"));
        assert_eq!(log.calibrations.len(), 1);
        assert_eq!(log.sessions.len(), 1);

        let cal = &log.calibrations[0];
        assert_eq!(cal.started, "2026-01-02 20:01:00");
        assert_eq!(cal.steps.len(), 2);
        assert_eq!(cal.steps[1].direction, "West");
        assert_eq!(cal.steps[1].dist, 2.502);
        assert_eq!(cal.notes.len(), 2);

        let s = &log.sessions[0];
        assert_eq!(s.started, "2026-01-02 20:05:00");
        assert_eq!(s.ended.as_deref(), Some("2026-01-02 20:06:00"));
        assert_eq!(s.entries.len(), 6);
        assert_eq!(s.steps().count(), 3);
        assert_eq!(s.skipped_rows, 1);
    }

    #[test]
    fn reads_the_header_settings() {
        let log = GuideLog::parse(LOG);
        let st = &log.sessions[0].settings;
        assert_eq!(st.pixel_scale, Some(3.22));
        assert_eq!(st.exposure_ms, Some(2000.0));
        assert_eq!(st.search_region, Some(15.0));
        assert_eq!(st.x_angle, Some(174.5));
        assert_eq!(st.x_rate, Some(2.378));
        assert_eq!(st.y_angle, Some(90.8));
        assert_eq!(st.y_rate, Some(2.227));
        assert_eq!(st.max_ra_duration, Some(2500.0));
        assert_eq!(st.max_dec_duration, Some(2000.0));
        assert_eq!(st.lock_position, Some((631.655, 509.721)));
        assert_eq!(
            st.x_algorithm,
            Some(AlgorithmSettings::Hysteresis {
                hysteresis: 0.1,
                aggression: 0.7,
                min_move: 0.2
            })
        );
        assert_eq!(
            st.y_algorithm,
            Some(AlgorithmSettings::ResistSwitch {
                min_move: 0.2,
                aggression: 0.9,
                fast_switch: true
            })
        );
    }

    #[test]
    fn reads_steps_and_drops() {
        let log = GuideLog::parse(LOG);
        let entries = &log.sessions[0].entries;

        let Entry::Step(step) = &entries[0] else {
            panic!("not a step");
        };
        assert_eq!(step.frame, 1);
        assert_eq!(step.time, 2.25);
        assert_eq!(step.mount, MountKind::Mount);
        assert_eq!((step.dx, step.dy), (0.856, -0.494));
        assert_eq!((step.ra_raw, step.dec_raw), (-0.9, -0.308));
        assert_eq!((step.ra_guide, step.dec_guide), (-0.567, 0.0));
        assert_eq!(step.ra_duration, 238);
        assert_eq!(step.ra_direction, Some(Direction::East));
        assert_eq!(step.dec_duration, 0);
        assert_eq!(step.dec_direction, None);
        assert_eq!((step.x_step, step.y_step), (None, None));
        assert_eq!(
            (step.star_mass, step.snr, step.error_code),
            (1762.0, 23.05, 0)
        );

        let Entry::Drop(drop) = &entries[1] else {
            panic!("not a drop");
        };
        assert_eq!(drop.frame, 2);
        assert_eq!(drop.error_code, 3);
        assert_eq!(drop.status, "Star lost - low mass, again");

        assert!(matches!(&entries[2], Entry::Info(i) if i.starts_with("DITHER by")));
    }

    #[test]
    fn replays_with_dither_resets_and_parameter_changes() {
        let log = GuideLog::parse(LOG);
        let points = replay(&log.sessions[0], Axis::Ra).unwrap();
        assert_eq!(points.len(), 3);
        // 0.9 * -0.9 * 0.7
        assert!((points[0].replayed + 0.567).abs() < 1e-12);
        // history cleared by the dither: 0.9 * 0.5 * 0.7
        assert!((points[1].replayed - 0.315).abs() < 1e-12);
        // aggression now 1.0, and the change forgot the last move
        assert!((points[2].replayed - 0.45).abs() < 1e-12);
        for p in &points {
            assert!(p.difference().abs() < 0.001);
        }
    }

    #[test]
    fn a_direct_move_after_a_dither_bypasses_the_algorithm() {
        let text = "\
Guiding Begins at 2026-01-02 20:05:00
X guide algorithm = Hysteresis, Hysteresis = 0.100, Aggression = 0.700, Minimum move = 0.200
Y guide algorithm = Resist Switch, Minimum move = 0.200 Aggression = 100% FastSwitch = enabled
Frame,Time,mount,dx,dy,RARawDistance,DECRawDistance,RAGuideDistance,DECGuideDistance,RADuration,RADirection,DECDuration,DECDirection,XStep,YStep,StarMass,SNR,ErrorCode
1,2.0,\"Mount\",0,0,1.000,0.000,0.630,0.000,0,,0,,,,1000,20.00,0
INFO: DITHER by 4.000, 0.000, new lock pos = 10.000, 10.000
2,4.0,\"Mount\",0,0,0.500,0.000,0.378,0.000,0,,0,,,,1000,20.00,0
3,6.0,\"Mount\",0,0,4.000,1.000,4.000,1.000,0,,0,,,,1000,20.00,0
4,8.0,\"Mount\",0,0,0.500,0.000,0.315,0.000,0,,0,,,,1000,20.00,0
";
        let log = GuideLog::parse(text);
        let points = replay(&log.sessions[0], Axis::Ra).unwrap();
        // step 2 was measured before the dither, so the history is kept:
        // (0.9 * 0.5 + 0.1 * 0.63) * 0.7
        assert!((points[1].replayed - 0.3591).abs() < 1e-12);
        assert_eq!(points[1].kind, StepKind::Algorithm);
        // step 3 is the direct move
        assert_eq!(points[2].kind, StepKind::DirectMove);
        assert_eq!(points[2].replayed, 4.0);
        // the history was cleared at the direct move
        assert!((points[3].replayed - 0.315).abs() < 1e-12);
    }

    #[test]
    fn a_step_under_a_dropped_frame_number_is_a_dead_reckoning_move() {
        let text = "\
Guiding Begins at 2026-01-02 20:05:00
X guide algorithm = Hysteresis, Hysteresis = 0.100, Aggression = 0.700, Minimum move = 0.200
Frame,Time,mount,dx,dy,RARawDistance,DECRawDistance,RAGuideDistance,DECGuideDistance,RADuration,RADirection,DECDuration,DECDirection,XStep,YStep,StarMass,SNR,ErrorCode
1,2.0,\"Mount\",0,0,1.000,0.000,0.630,0.000,0,,0,,,,1000,20.00,0
2,4.0,\"DROP\",,,,,,,,,,,,,1500,21.00,6,\"Star lost - mass changed\"
2,4.1,\"Mount\",0.000,0.000,0.034,0.000,0.034,0.000,14,W,0,,,,1000,20.00,6
3,6.0,\"Mount\",0,0,1.000,0.000,0.6741,0.000,0,,0,,,,1000,20.00,0
";
        let log = GuideLog::parse(text);
        let points = replay(&log.sessions[0], Axis::Ra).unwrap();
        assert_eq!(points[1].kind, StepKind::DeducedMove);
        // the algorithm did not see it: (0.9 * 1.0 + 0.1 * 0.63) * 0.7
        assert!((points[2].replayed - 0.6741).abs() < 1e-12);
    }

    #[test]
    fn an_algorithm_without_settings_shares_its_line() {
        let header = vec![
            "X guide algorithm = None, Y guide algorithm = Lowpass2, \
             Aggressiveness = 80.000, Minimum move = 0.200"
                .to_string(),
        ];
        let st = SessionSettings::from_header(&header);
        assert_eq!(st.x_algorithm, Some(AlgorithmSettings::None));
        assert_eq!(
            st.y_algorithm,
            Some(AlgorithmSettings::Lowpass2 {
                aggressiveness: 80.0,
                min_move: 0.2
            })
        );
    }

    #[test]
    fn an_unknown_algorithm_cannot_be_replayed() {
        let text = "Guiding Begins at 2026-01-02 20:05:00\n\
                    X guide algorithm = Predictive PEC, Control gain = 0.600\n\
                    Frame,Time,mount,dx,dy\n";
        let log = GuideLog::parse(text);
        assert_eq!(
            replay(&log.sessions[0], Axis::Ra),
            Err(ReplayError::Unsupported("Predictive PEC".to_string()))
        );
        assert_eq!(
            replay(&log.sessions[0], Axis::Dec),
            Err(ReplayError::NoAlgorithm)
        );
    }
}
