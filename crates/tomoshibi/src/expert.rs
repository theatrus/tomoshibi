//! The setup expert: measures a rig and sets it up, in one run, from the
//! pieces PHD2 offers one at a time.
//!
//! This is original work, built on ported parts: PHD2's calibration
//! assistant and step calculator ([`setup`](crate::setup)), calibration,
//! and the Guiding Assistant ([`assistant`](crate::assistant)).
//!
//! A run goes:
//!
//! 1. [`plan`]: before anything moves, the calibration assistant's advice
//!    on where to calibrate and the slews to get there, and its check of
//!    the guide speed and calibration step. The caller slews; the crate
//!    drives no mount.
//! 2. [`SetupExpert::start`]: a fresh calibration with the profile's
//!    settings, graded as PHD2's calibration assistant grades it. A poor
//!    calibration ends the run, unless the options say to go on.
//! 3. Guiding settles for a few frames, then the Guiding Assistant samples
//!    with the guide output off, for [`ExpertOptions::sample_secs`].
//! 4. The Dec backlash measurement, where the mount class calls for it.
//! 5. [`SetupExpert::finish`]: the assistant's recommendations. Min-move
//!    and backlash compensation are applied to the profile and the mount;
//!    the exposure is brought into the recommended range; the rest,
//!    such as polar alignment or focus, is left as advice. The run is
//!    added to the profile's history.
//!
//! Hand every frame's report to [`SetupExpert::update`] while it runs.

use crate::assistant::{
    GaMeasurements, GaRecommendations, GaSetup, GuidingAssistant, Recommendation,
};
use crate::calibration::{CalibrationFailure, sanity_check};
use crate::guider::{FrameReport, Guider, GuiderEvent, GuiderState};
use crate::mount::GuideMount;
use crate::profile::{BacklashSettings, RigProfile, SetupRecord};
use crate::setup::{
    CalibrationEvaluation, CalibrationGrade, CalibrationTarget, PositionAdvice, SetupAdvice,
    SlewPlan, check_calibration_setup, evaluate_calibration, position_advice, recommend_target,
    slew_plan,
};

/// Where the scope points, and the mount's guide rates, for [`plan`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlanInputs {
    /// Hours.
    pub hour_angle: f64,
    /// Local sidereal time, hours.
    pub lst: f64,
    pub declination_deg: f64,
    pub latitude: Option<f64>,
    /// The mount's guide rates in degrees per second, Dec `None` for an
    /// RA-only device, when it reports them.
    pub guide_rates: Option<(f64, Option<f64>)>,
}

/// What to do before the run.
#[derive(Clone, Debug, PartialEq)]
pub struct SetupPlan {
    pub target: CalibrationTarget,
    /// Why to move before calibrating, if the scope is not near the
    /// equator.
    pub position: Option<PositionAdvice>,
    /// The slews to the target, when the position calls for moving.
    pub slews: Option<SlewPlan>,
    /// The guide speed or calibration step needs attention.
    pub setup: Option<SetupAdvice>,
}

impl SetupPlan {
    /// Sets the recommended calibration step on the profile, when the
    /// check found the current one more than 30% off. Returns whether it
    /// changed.
    pub fn apply(&self, profile: &mut RigProfile) -> bool {
        if let Some(SetupAdvice::StepCanBeImproved { recommended_ms }) = self.setup {
            profile.calibration_step_ms = recommended_ms;
            true
        } else {
            false
        }
    }
}

/// The calibration assistant's advice for calibrating from where the scope
/// points now.
pub fn plan(profile: &RigProfile, inputs: &PlanInputs) -> SetupPlan {
    let target = recommend_target(inputs.hour_angle, inputs.latitude);
    let position = position_advice(inputs.declination_deg);
    let slews = position.is_some().then(|| {
        slew_plan(
            target,
            inputs.lst,
            inputs.hour_angle,
            inputs.declination_deg,
        )
    });
    // the step is checked at the declination calibration will run at
    let cal_dec = if slews.is_some() {
        target.declination_deg
    } else {
        inputs.declination_deg
    };
    let setup = inputs
        .guide_rates
        .and_then(|(ra, dec)| check_calibration_setup(profile, ra, dec, cal_dec));
    SetupPlan {
        target,
        position,
        slews,
        setup,
    }
}

/// Options for a run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExpertOptions {
    /// How long the Guiding Assistant samples. PHD2 asks for at least two
    /// minutes.
    pub sample_secs: u32,
    /// Guide frames to let guiding settle before sampling.
    pub settle_frames: usize,
    /// Whether to measure Dec backlash; `None` follows the mount class.
    pub measure_backlash: Option<bool>,
    /// Go on after a calibration graded poor.
    pub continue_on_poor_calibration: bool,
}

impl Default for ExpertOptions {
    fn default() -> Self {
        Self {
            sample_secs: 150,
            settle_frames: 5,
            measure_backlash: None,
            continue_on_poor_calibration: false,
        }
    }
}

/// Where a run is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpertPhase {
    Calibrating,
    Settling,
    Sampling,
    MeasuringBacklash,
    /// Measured; call [`SetupExpert::finish`].
    Measured,
    Failed,
}

/// Why a run stopped short.
#[derive(Clone, Debug, PartialEq)]
pub enum ExpertFailure {
    /// No star is selected to calibrate on.
    NoStar,
    CalibrationFailed(CalibrationFailure),
    /// The calibration was graded poor: redo it, following the plan.
    PoorCalibration(CalibrationEvaluation),
    /// Guiding stopped, or the calibration was found invalid, before the
    /// measurements finished.
    GuidingStopped,
}

/// One setting the run changed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    RaMinMove {
        from: f64,
        to: f64,
    },
    DecMinMove {
        from: f64,
        to: f64,
    },
    /// Dec backlash compensation: `None` is off.
    BacklashComp {
        from: Option<i32>,
        to: Option<i32>,
    },
    ExposureMs {
        from: u32,
        to: u32,
    },
}

impl Change {
    pub fn text(&self) -> String {
        let blc = |v: Option<i32>| v.map_or("off".to_string(), |ms| format!("{ms} ms"));
        match *self {
            Change::RaMinMove { from, to } => format!("RA min-move {from:.3} -> {to:.3} px"),
            Change::DecMinMove { from, to } => format!("Dec min-move {from:.3} -> {to:.3} px"),
            Change::BacklashComp { from, to } => {
                format!("Dec backlash compensation {} -> {}", blc(from), blc(to))
            }
            Change::ExposureMs { from, to } => format!("Exposure {from} -> {to} ms"),
        }
    }
}

/// What a finished run found and did.
#[derive(Clone, Debug, PartialEq)]
pub struct ExpertReport {
    pub calibration: CalibrationEvaluation,
    pub measurements: GaMeasurements,
    pub recommendations: GaRecommendations,
    pub changes: Vec<Change>,
    /// The recommendations left to the user, in PHD2's words.
    pub advice: Vec<String>,
}

/// A setup run. See the [module documentation](self).
#[derive(Debug)]
pub struct SetupExpert {
    options: ExpertOptions,
    phase: ExpertPhase,
    failure: Option<ExpertFailure>,
    measure_backlash: bool,
    exposure_ms: u32,
    evaluation: Option<CalibrationEvaluation>,
    calibration_issue: crate::calibration::CalibrationIssue,
    calibration_details: Option<crate::calibration::CalibrationDetails>,
    declination: Option<f64>,
    guide_frames: usize,
    sample_start_ms: u64,
    ga: Option<GuidingAssistant>,
}

impl SetupExpert {
    /// Starts a run: sets the guider up from the profile, clears the
    /// mount's calibration and starts a fresh one. A star must be
    /// selected. Build the mount with
    /// [`RigProfile::build_mount`](crate::profile::RigProfile::build_mount).
    pub fn start(
        profile: &RigProfile,
        options: ExpertOptions,
        guider: &mut Guider,
        mount: &mut GuideMount,
    ) -> Result<Self, ExpertFailure> {
        let settings = profile.guider_settings();
        guider.settings.search_region = settings.search_region;
        guider.settings.multi_star = settings.multi_star;
        guider.settings.mass_change_threshold = settings.mass_change_threshold;
        guider.settings.pixel_scale = settings.pixel_scale;
        mount.clear_calibration();
        guider
            .start_guiding(profile.calibration_settings(), mount)
            .map_err(|_| ExpertFailure::NoStar)?;
        Ok(Self {
            options,
            phase: ExpertPhase::Calibrating,
            failure: None,
            measure_backlash: options
                .measure_backlash
                .unwrap_or(profile.mount_class.measures_backlash()),
            exposure_ms: profile.exposure_ms,
            evaluation: None,
            calibration_issue: crate::calibration::CalibrationIssue::None,
            calibration_details: None,
            declination: None,
            guide_frames: 0,
            sample_start_ms: 0,
            ga: None,
        })
    }

    pub fn phase(&self) -> ExpertPhase {
        self.phase
    }

    pub fn failure(&self) -> Option<&ExpertFailure> {
        self.failure.as_ref()
    }

    /// The calibration's grade, once calibrated.
    pub fn calibration(&self) -> Option<&CalibrationEvaluation> {
        self.evaluation.as_ref()
    }

    /// Whether the run has nothing more to do with frames.
    pub fn is_done(&self) -> bool {
        matches!(self.phase, ExpertPhase::Measured | ExpertPhase::Failed)
    }

    fn fail(&mut self, why: ExpertFailure, guider: &mut Guider, mount: &mut GuideMount) {
        if let Some(ga) = self.ga.as_mut() {
            ga.stop(guider, mount);
        }
        self.failure = Some(why);
        self.phase = ExpertPhase::Failed;
    }

    /// Takes in a frame's report, after the guider's update. `now_ms` is
    /// the frame's time. Returns the phase.
    pub fn update(
        &mut self,
        report: &FrameReport,
        guider: &mut Guider,
        mount: &mut GuideMount,
        now_ms: u64,
    ) -> ExpertPhase {
        if self.is_done() {
            return self.phase;
        }
        for e in &report.events {
            match e {
                GuiderEvent::CalibrationFailed(why) => {
                    self.fail(ExpertFailure::CalibrationFailed(*why), guider, mount);
                    return self.phase;
                }
                GuiderEvent::CalibrationComplete(result) => {
                    let issue = sanity_check(
                        &result.calibration,
                        &result.details,
                        None,
                        mount.settings.dec_compensation,
                    );
                    let eval = evaluate_calibration(
                        &result.calibration,
                        &result.details,
                        issue,
                        mount.settings.dec_compensation,
                    );
                    self.calibration_issue = issue;
                    self.calibration_details = Some(result.details.clone());
                    self.declination = result.calibration.declination;
                    let poor = eval.grade == CalibrationGrade::Poor;
                    self.evaluation = Some(eval.clone());
                    if poor && !self.options.continue_on_poor_calibration {
                        guider.stop_guiding(mount);
                        self.fail(ExpertFailure::PoorCalibration(eval), guider, mount);
                        return self.phase;
                    }
                }
                GuiderEvent::CalibrationInvalid => {
                    self.fail(ExpertFailure::GuidingStopped, guider, mount);
                    return self.phase;
                }
                _ => {}
            }
        }

        match self.phase {
            ExpertPhase::Calibrating => {
                if report.state == GuiderState::Guiding {
                    self.phase = ExpertPhase::Settling;
                } else if report.state == GuiderState::Selecting {
                    self.fail(ExpertFailure::GuidingStopped, guider, mount);
                }
            }
            ExpertPhase::Settling => {
                if !guider.is_guiding() {
                    self.fail(ExpertFailure::GuidingStopped, guider, mount);
                } else if report.step.is_some() {
                    self.guide_frames += 1;
                    if self.guide_frames >= self.options.settle_frames {
                        match GuidingAssistant::start(guider, mount, self.exposure_ms, now_ms) {
                            Ok(ga) => {
                                self.ga = Some(ga);
                                self.sample_start_ms = now_ms;
                                self.phase = ExpertPhase::Sampling;
                            }
                            Err(_) => self.fail(ExpertFailure::GuidingStopped, guider, mount),
                        }
                    }
                }
            }
            ExpertPhase::Sampling => {
                if !guider.is_guiding() {
                    self.fail(ExpertFailure::GuidingStopped, guider, mount);
                    return self.phase;
                }
                let ga = self.ga.as_mut().expect("sampling");
                ga.observe(report, now_ms);
                let elapsed = now_ms.saturating_sub(self.sample_start_ms) / 1000;
                if elapsed >= u64::from(self.options.sample_secs) && ga.long_enough() {
                    if self.measure_backlash && ga.start_backlash_measurement(guider, mount).is_ok()
                    {
                        self.phase = ExpertPhase::MeasuringBacklash;
                    } else {
                        self.phase = ExpertPhase::Measured;
                    }
                }
            }
            ExpertPhase::MeasuringBacklash => {
                let ga = self.ga.as_mut().expect("measuring");
                ga.observe(report, now_ms);
                if !ga.is_measuring_backlash() {
                    self.phase = ExpertPhase::Measured;
                } else if !guider.is_guiding() {
                    self.fail(ExpertFailure::GuidingStopped, guider, mount);
                }
            }
            ExpertPhase::Measured | ExpertPhase::Failed => {}
        }
        self.phase
    }

    /// Ends the run: gives guiding back, applies what was measured to the
    /// profile and the mount, and adds the run to the profile's history.
    /// `when` is the time to record. Returns `None` unless the run has
    /// measured.
    pub fn finish(
        mut self,
        profile: &mut RigProfile,
        guider: &mut Guider,
        mount: &mut GuideMount,
        when: &str,
    ) -> Option<ExpertReport> {
        if self.phase != ExpertPhase::Measured {
            if let Some(ga) = self.ga.as_mut() {
                ga.stop(guider, mount);
            }
            return None;
        }
        let mut ga = self.ga.take().expect("measured");
        ga.stop(guider, mount);

        let pixel_scale = profile.pixel_scale().unwrap_or(1.0);
        let measurements = ga.measurements(pixel_scale, self.declination)?;
        let hfd = guider.primary_star().map_or(0.0, |s| s.hfd);
        let mut setup = GaSetup::from_mount(mount, pixel_scale, self.declination, hfd);
        setup.focal_length_mm = f64::from(profile.focal_length_mm);
        setup.pixel_size_um = profile.pixel_size_um;
        setup.binning = profile.binning;
        setup.max_hw_binning = profile.max_hw_binning.max(1);
        setup.has_hp_encoders = profile.mount_class.has_hp_encoders();
        setup.calibration_issue = self.calibration_issue;
        setup.calibration_details = self.calibration_details.clone();
        let recs = ga.recommend(&setup);

        let mut changes = Vec::new();
        let mut advice = Vec::new();

        // min-move on both axes
        if let Some(from) = profile.x_algorithm.min_move()
            && (from - recs.ra_min_move).abs() > 1e-9
        {
            profile.x_algorithm.set_min_move(recs.ra_min_move);
            changes.push(Change::RaMinMove {
                from,
                to: recs.ra_min_move,
            });
        }
        if let Some(from) = profile.y_algorithm.min_move()
            && (from - recs.dec_min_move).abs() > 1e-9
        {
            profile.y_algorithm.set_min_move(recs.dec_min_move);
            changes.push(Change::DecMinMove {
                from,
                to: recs.dec_min_move,
            });
        }

        // backlash compensation, when measured
        let blc_before = profile
            .backlash
            .enabled
            .then_some(profile.backlash.pulse_ms)
            .filter(|ms| *ms > 0);
        let mut blc_after = blc_before;
        for item in &recs.items {
            match item {
                Recommendation::BacklashComp(_) => {
                    if let Some(ms) = recs.backlash_comp_ms {
                        blc_after = Some(ms);
                    }
                }
                Recommendation::BacklashSmall | Recommendation::BacklashEncoders => {
                    blc_after = None;
                }
                _ => {}
            }
        }
        if blc_after != blc_before {
            profile.backlash = BacklashSettings {
                enabled: blc_after.is_some(),
                pulse_ms: blc_after.unwrap_or(0),
                floor_ms: 0,
                ceiling_ms: 0,
            };
            changes.push(Change::BacklashComp {
                from: blc_before,
                to: blc_after,
            });
        }

        // exposure into the recommended range: PHD2 recommends 4 to 8 s
        // with encoders, and the drift-limited range otherwise
        let range = recs.items.iter().find_map(|i| match *i {
            Recommendation::Exposure { min_s, max_s }
            | Recommendation::ExposureWithVariableDelay { min_s, max_s } => Some((min_s, max_s)),
            _ => None,
        });
        if let Some((min_s, max_s)) = range {
            let lo = (min_s * 1000.0).round() as u32;
            let hi = (max_s * 1000.0).round() as u32;
            let to = profile.exposure_ms.clamp(lo, hi.max(lo));
            if to != profile.exposure_ms {
                changes.push(Change::ExposureMs {
                    from: profile.exposure_ms,
                    to,
                });
                profile.exposure_ms = to;
            }
        }

        // the rest is the user's to act on
        for item in &recs.items {
            match item {
                Recommendation::Exposure { .. }
                | Recommendation::RaMinMove(_)
                | Recommendation::DecMinMove(_)
                | Recommendation::BacklashComp(_)
                | Recommendation::BacklashSmall
                | Recommendation::BacklashEncoders => {}
                other => advice.push(other.text()),
            }
        }

        profile.apply_algorithms(mount);
        profile.apply_backlash(mount);

        let evaluation = self.evaluation.clone().unwrap_or(CalibrationEvaluation {
            grade: CalibrationGrade::Good,
            reasons: Vec::new(),
        });
        profile.history.push(SetupRecord {
            when: when.to_string(),
            calibration: evaluation.text(),
            measurements: measurement_lines(&measurements),
            changes: changes.iter().map(Change::text).collect(),
            advice: advice.clone(),
        });
        Some(ExpertReport {
            calibration: evaluation,
            measurements,
            recommendations: recs,
            changes,
            advice,
        })
    }
}

/// The measurements as short lines for the history.
fn measurement_lines(m: &GaMeasurements) -> Vec<String> {
    let mut lines = vec![
        format!(
            "Sampled {} s, {} frames, SNR {:.0}",
            m.elapsed_s, m.samples, m.mean_snr
        ),
        format!(
            "High-frequency RMS RA {:.2} px, Dec {:.2} px",
            m.ra_rms, m.dec_rms
        ),
        format!(
            "RA peak to peak {:.2} px, drift {:.2} px/min",
            m.ra_peak_to_peak, m.ra_drift_per_min
        ),
        format!("Dec drift {:.2} px/min", m.dec_drift_per_min),
    ];
    if m.declination_known {
        lines.push(format!(
            "Polar alignment error {:.1}'",
            m.polar_alignment_error
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::{DEFAULT_TARGET, SIDEREAL_SECS_PER_SEC, new_profile};

    fn rate(x: f64) -> f64 {
        x * 15.0 * SIDEREAL_SECS_PER_SEC / 3600.0
    }

    #[test]
    fn the_plan_moves_the_scope_only_when_far_from_the_equator() {
        let p = new_profile("Rig", 240, 2.9, 1, 0.5, false);
        let near = PlanInputs {
            hour_angle: 1.0,
            lst: 10.0,
            declination_deg: 10.0,
            latitude: Some(37.0),
            guide_rates: Some((rate(0.5), Some(rate(0.5)))),
        };
        let plan_near = plan(&p, &near);
        assert_eq!(plan_near.target, DEFAULT_TARGET);
        assert_eq!(plan_near.position, None);
        assert_eq!(plan_near.slews, None);
        assert_eq!(plan_near.setup, None);

        let far = PlanInputs {
            declination_deg: 70.0,
            ..near
        };
        let plan_far = plan(&p, &far);
        assert_eq!(
            plan_far.position,
            Some(PositionAdvice::RecalibrateAfterSlew)
        );
        let slews = plan_far.slews.unwrap();
        assert_eq!(slews.slews.last().unwrap().1, 0.0);

        // a 0.9x guide speed wants a shorter step, which the plan applies
        let fast = PlanInputs {
            guide_rates: Some((rate(0.9), Some(rate(0.9)))),
            ..near
        };
        let plan_fast = plan(&p, &fast);
        let mut q = p.clone();
        assert!(plan_fast.apply(&mut q));
        assert_eq!(q.calibration_step_ms, 400);
        assert!(!plan_near.apply(&mut q));
    }
}
