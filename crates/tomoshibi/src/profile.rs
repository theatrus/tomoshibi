//! A rig profile: the settings of one guide rig in one place, from which
//! the guider, the guide mount and calibration are set up, and which a
//! caller can store between nights.
//!
//! This is original work. PHD2 keeps the same settings in its equipment
//! profiles; [`setup::new_profile`](crate::setup::new_profile) fills a
//! profile the way PHD2's new-profile wizard does.
//!
//! [`MountClass`] gives starting points for kinds of mount. They are
//! tomoshibi's, not PHD2's, except for the high-resolution encoder
//! settings, which follow PHD2's wizard and Guiding Assistant. The setup
//! expert measures the rig and replaces them where it can.
//!
//! With the `serde` feature the profile can be serialised.

use crate::algorithm::{
    GuideAlgorithm, Hysteresis, Identity, Lowpass, Lowpass2, PredictivePec, ResistSwitch, ZFilter,
};
use crate::backlash::BacklashComp;
use crate::calibration::{CalibrationSettings, DecGuideMode};
use crate::exposure::{AutoExposure, ExposureDelay};
use crate::guider::GuiderSettings;
use crate::image::{NoiseReduction, hw_and_sw_binning};
use crate::mount::{GuideMount, GuideMountSettings};
use crate::pipeline::PipelineSettings;
use crate::saved_calibration::SavedCalibration;

/// What drives the mount, which decides the starting settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MountClass {
    /// Unknown: PHD2's defaults.
    #[default]
    Unknown,
    /// Worm and wheel, as in most German equatorial mounts: smooth periodic
    /// error at the worm period, and backlash in Dec.
    WormGear,
    /// Strain-wave (harmonic) gearing: larger and faster periodic error in
    /// RA, and little Dec backlash.
    StrainWave,
    /// High-resolution axis encoders, which take out most periodic error:
    /// PHD2's encoder settings.
    Encoder,
}

impl MountClass {
    /// The exposure range to aim for, in milliseconds. The Guiding
    /// Assistant's recommendation takes over once measured.
    pub fn exposure_range_ms(self) -> (u32, u32) {
        match self {
            // PHD2's Guiding Assistant: 2 to 4 s, or 4 to 8 s with encoders
            MountClass::Unknown | MountClass::WormGear => (2000, 4000),
            MountClass::Encoder => (4000, 8000),
            // fast periodic error wants a faster loop
            MountClass::StrainWave => (1000, 2000),
        }
    }

    pub fn has_hp_encoders(self) -> bool {
        self == MountClass::Encoder
    }

    /// Whether the setup expert measures Dec backlash.
    pub fn measures_backlash(self) -> bool {
        self != MountClass::Encoder
    }
}

/// A guide algorithm and its settings.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AlgorithmConfig {
    /// PHD2's "None": the whole error is corrected.
    None,
    Hysteresis {
        hysteresis: f64,
        aggression: f64,
        min_move: f64,
    },
    ResistSwitch {
        min_move: f64,
        /// As a fraction.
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
    PredictivePec {
        control_gain: f64,
        prediction_gain: f64,
        min_move: f64,
    },
}

impl AlgorithmConfig {
    /// Hysteresis with PHD2's defaults.
    pub fn hysteresis() -> Self {
        let a = Hysteresis::default();
        AlgorithmConfig::Hysteresis {
            hysteresis: a.hysteresis(),
            aggression: a.aggression(),
            min_move: a.min_move(),
        }
    }

    /// ResistSwitch with PHD2's defaults.
    pub fn resist_switch() -> Self {
        let a = ResistSwitch::default();
        AlgorithmConfig::ResistSwitch {
            min_move: a.min_move(),
            aggression: a.aggression(),
            fast_switch: a.fast_switch(),
        }
    }

    /// Lowpass2 with PHD2's defaults.
    pub fn lowpass2() -> Self {
        let a = Lowpass2::default();
        AlgorithmConfig::Lowpass2 {
            aggressiveness: a.aggressiveness(),
            min_move: a.min_move(),
        }
    }

    /// Predictive PEC with PHD2's defaults.
    pub fn predictive_pec() -> Self {
        let a = PredictivePec::default();
        AlgorithmConfig::PredictivePec {
            control_gain: a.control_gain(),
            prediction_gain: a.prediction_gain(),
            min_move: a.min_move(),
        }
    }

    /// The minimum move, for an algorithm that has one.
    pub fn min_move(&self) -> Option<f64> {
        match *self {
            AlgorithmConfig::None => None,
            AlgorithmConfig::Hysteresis { min_move, .. }
            | AlgorithmConfig::ResistSwitch { min_move, .. }
            | AlgorithmConfig::Lowpass { min_move, .. }
            | AlgorithmConfig::Lowpass2 { min_move, .. }
            | AlgorithmConfig::ZFilter { min_move, .. }
            | AlgorithmConfig::PredictivePec { min_move, .. } => Some(min_move),
        }
    }

    /// Sets the minimum move, for an algorithm that has one.
    pub fn set_min_move(&mut self, value: f64) {
        match self {
            AlgorithmConfig::None => {}
            AlgorithmConfig::Hysteresis { min_move, .. }
            | AlgorithmConfig::ResistSwitch { min_move, .. }
            | AlgorithmConfig::Lowpass { min_move, .. }
            | AlgorithmConfig::Lowpass2 { min_move, .. }
            | AlgorithmConfig::ZFilter { min_move, .. }
            | AlgorithmConfig::PredictivePec { min_move, .. } => *min_move = value,
        }
    }

    /// The algorithm, with PHD2's fallback for any value it refuses.
    pub fn build(&self) -> Box<dyn GuideAlgorithm + Send> {
        match *self {
            AlgorithmConfig::None => Box::new(Identity),
            AlgorithmConfig::Hysteresis {
                hysteresis,
                aggression,
                min_move,
            } => Box::new(Hysteresis::new(min_move, hysteresis, aggression)),
            AlgorithmConfig::ResistSwitch {
                min_move,
                aggression,
                fast_switch,
            } => Box::new(ResistSwitch::new(min_move, aggression, fast_switch)),
            AlgorithmConfig::Lowpass {
                slope_weight,
                min_move,
            } => Box::new(Lowpass::new(min_move, slope_weight)),
            AlgorithmConfig::Lowpass2 {
                aggressiveness,
                min_move,
            } => Box::new(Lowpass2::new(min_move, aggressiveness)),
            AlgorithmConfig::ZFilter {
                exp_factor,
                min_move,
            } => Box::new(ZFilter::new(min_move, exp_factor)),
            AlgorithmConfig::PredictivePec {
                control_gain,
                prediction_gain,
                min_move,
            } => {
                let mut a = PredictivePec::default();
                a.set_control_gain(control_gain);
                a.set_prediction_gain(prediction_gain);
                a.set_min_move(min_move);
                Box::new(a)
            }
        }
    }
}

/// Dec backlash compensation settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BacklashSettings {
    pub enabled: bool,
    pub pulse_ms: i32,
    /// Bounds for PHD2's automatic adjustment; zero for its defaults.
    pub floor_ms: i32,
    pub ceiling_ms: i32,
}

/// What a setup run found and changed, kept with the profile.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SetupRecord {
    /// When, as the caller writes it.
    pub when: String,
    /// The calibration's grade and the reasons for it.
    pub calibration: String,
    /// The Guiding Assistant's measurements, as text.
    pub measurements: Vec<String>,
    /// The settings changed, as text.
    pub changes: Vec<String>,
    /// Recommendations left to the user, as text.
    pub advice: Vec<String>,
}

/// The settings of one guide rig. `Default` gives PHD2's defaults with no
/// optics known.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RigProfile {
    pub name: String,
    pub mount_class: MountClass,
    /// Guide scope focal length; zero for unknown.
    pub focal_length_mm: u32,
    /// Guide camera pixel size, unbinned.
    pub pixel_size_um: f64,
    /// The combined binning: the camera's, then software binning beyond
    /// it.
    pub binning: u32,
    /// The camera's largest hardware binning.
    pub max_hw_binning: u32,
    /// A colour guide camera.
    pub bayer: bool,
    pub noise_reduction: NoiseReduction,
    /// The mount's guide speed as a multiple of sidereal.
    pub guide_speed: f64,
    /// The exposure, or the one to start from with automatic exposure.
    pub exposure_ms: u32,
    pub auto_exposure: Option<AutoExposure>,
    pub exposure_delay: ExposureDelay,

    pub calibration_step_ms: i32,
    pub calibration_distance: i32,
    pub assume_orthogonal: bool,
    pub fast_recenter: bool,

    pub search_region: i32,
    pub multi_star: bool,
    /// The star mass change that counts as a lost star, as a fraction;
    /// `None` turns the check off.
    pub mass_change_threshold: Option<f64>,

    pub max_ra_ms: i32,
    pub max_dec_ms: i32,
    pub dec_guide_mode: DecGuideMode,
    pub dec_compensation: bool,
    pub x_algorithm: AlgorithmConfig,
    pub y_algorithm: AlgorithmConfig,
    pub backlash: BacklashSettings,

    /// Setup runs, oldest first.
    pub history: Vec<SetupRecord>,
    /// The last calibration, kept between sessions.
    pub calibration: Option<SavedCalibration>,
    /// Whether to restore it when the equipment connects. `None` until
    /// the first calibration, when PHD2 chooses yes if the mount reports
    /// where it points.
    pub auto_restore_calibration: Option<bool>,
}

impl Default for RigProfile {
    fn default() -> Self {
        let guider = GuiderSettings::default();
        let mount = GuideMountSettings::default();
        let cal = CalibrationSettings::default();
        Self {
            name: String::new(),
            mount_class: MountClass::Unknown,
            focal_length_mm: 0,
            pixel_size_um: 0.0,
            binning: 1,
            max_hw_binning: 1,
            bayer: false,
            noise_reduction: NoiseReduction::None,
            guide_speed: crate::setup::DEFAULT_GUIDE_SPEED,
            exposure_ms: 1000,
            auto_exposure: None,
            exposure_delay: ExposureDelay::default(),
            calibration_step_ms: cal.step_ms,
            calibration_distance: cal.distance as i32,
            assume_orthogonal: cal.assume_orthogonal,
            fast_recenter: cal.fast_recenter,
            search_region: guider.search_region,
            multi_star: guider.multi_star,
            mass_change_threshold: guider.mass_change_threshold,
            max_ra_ms: mount.max_ra_ms,
            max_dec_ms: mount.max_dec_ms,
            dec_guide_mode: mount.dec_guide_mode,
            dec_compensation: mount.dec_compensation,
            x_algorithm: AlgorithmConfig::hysteresis(),
            y_algorithm: AlgorithmConfig::resist_switch(),
            backlash: BacklashSettings {
                enabled: false,
                pulse_ms: 0,
                floor_ms: 0,
                ceiling_ms: 0,
            },
            history: Vec::new(),
            calibration: None,
            auto_restore_calibration: None,
        }
    }
}

impl RigProfile {
    /// The frame pipeline's settings: the combined binning split into
    /// hardware and software binning as PHD2 splits it.
    pub fn pipeline_settings(&self) -> PipelineSettings {
        let combined = self.binning.clamp(1, u32::from(u8::MAX)) as u8;
        let max_hw = self.max_hw_binning.clamp(1, u32::from(u8::MAX)) as u8;
        let (hardware_binning, software_binning) = hw_and_sw_binning(max_hw, combined);
        PipelineSettings {
            hardware_binning,
            software_binning,
            bayer: self.bayer,
            noise_reduction: self.noise_reduction,
        }
    }

    /// The exposure to start with: the longest with automatic exposure.
    pub fn starting_exposure_ms(&self) -> u32 {
        self.auto_exposure.map_or(self.exposure_ms, |a| a.reset())
    }

    /// Arc-seconds per guide pixel, when the optics are known.
    pub fn pixel_scale(&self) -> Option<f64> {
        (self.focal_length_mm > 0 && self.pixel_size_um > 0.0).then(|| {
            crate::assistant::pixel_scale(
                self.pixel_size_um,
                f64::from(self.focal_length_mm),
                self.binning,
            )
        })
    }

    /// The guider settings, from PHD2's defaults and the profile.
    pub fn guider_settings(&self) -> GuiderSettings {
        GuiderSettings {
            search_region: self.search_region,
            multi_star: self.multi_star,
            mass_change_threshold: self.mass_change_threshold,
            pixel_scale: self.pixel_scale().unwrap_or(1.0),
            fast_recenter: self.fast_recenter,
            ..GuiderSettings::default()
        }
    }

    /// The guide mount settings.
    pub fn mount_settings(&self) -> GuideMountSettings {
        GuideMountSettings {
            max_ra_ms: self.max_ra_ms,
            max_dec_ms: self.max_dec_ms,
            dec_guide_mode: self.dec_guide_mode,
            dec_compensation: self.dec_compensation,
            ra_guide_speed: (self.guide_speed > 0.0).then_some(self.guide_speed),
            ..GuideMountSettings::default()
        }
    }

    /// The calibration settings.
    pub fn calibration_settings(&self) -> CalibrationSettings {
        CalibrationSettings {
            step_ms: self.calibration_step_ms,
            distance: f64::from(self.calibration_distance),
            max_ra_ms: self.max_ra_ms,
            max_dec_ms: self.max_dec_ms,
            dec_guide_mode: self.dec_guide_mode,
            assume_orthogonal: self.assume_orthogonal,
            fast_recenter: self.fast_recenter,
            max_move_pixels: self.search_region,
            guide_speeds: (self.guide_speed > 0.0).then_some((self.guide_speed, self.guide_speed)),
            ..CalibrationSettings::default()
        }
    }

    /// A guide mount with the profile's settings, algorithms and backlash
    /// compensation, not yet calibrated.
    pub fn build_mount(&self) -> GuideMount {
        let mut mount = GuideMount::with_algorithms(
            self.mount_settings(),
            self.x_algorithm.build(),
            self.y_algorithm.build(),
        );
        self.apply_backlash(&mut mount);
        mount
    }

    /// Puts the profile's algorithms on a mount, keeping its calibration.
    pub fn apply_algorithms(&self, mount: &mut GuideMount) {
        mount.set_x_algorithm(self.x_algorithm.build());
        mount.set_y_algorithm(self.y_algorithm.build());
    }

    /// Puts the profile's backlash compensation on a mount.
    pub fn apply_backlash(&self, mount: &mut GuideMount) {
        let b = self.backlash;
        let mut comp = BacklashComp::new(b.pulse_ms, b.floor_ms, b.ceiling_ms);
        comp.enable(b.enabled && b.pulse_ms > 0);
        mount.set_backlash(comp);
    }

    /// Applies a mount class's starting settings: the algorithms, and the
    /// exposure brought into the class's range.
    pub fn apply_mount_class(&mut self, class: MountClass) {
        self.mount_class = class;
        let min_move = self
            .pixel_scale()
            .map(|_| {
                crate::assistant::smart_default_min_move(
                    f64::from(self.focal_length_mm),
                    self.pixel_size_um,
                    self.binning,
                )
            })
            .unwrap_or(0.2);
        let (x, y) = match class {
            // PHD2's wizard for high-resolution encoders
            MountClass::Encoder => (AlgorithmConfig::lowpass2(), AlgorithmConfig::lowpass2()),
            MountClass::Unknown | MountClass::WormGear | MountClass::StrainWave => (
                AlgorithmConfig::hysteresis(),
                AlgorithmConfig::resist_switch(),
            ),
        };
        self.x_algorithm = x;
        self.y_algorithm = y;
        self.x_algorithm.set_min_move(min_move);
        self.y_algorithm.set_min_move(min_move);
        let (lo, hi) = class.exposure_range_ms();
        self.exposure_ms = self.exposure_ms.clamp(lo, hi);
        if class == MountClass::Encoder || class == MountClass::StrainWave {
            // nothing to take up in Dec until measured
            self.backlash.enabled = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configs_build_the_algorithms_they_name() {
        let configs = [
            (AlgorithmConfig::None, "Identity"),
            (AlgorithmConfig::hysteresis(), "Hysteresis"),
            (AlgorithmConfig::resist_switch(), "ResistSwitch"),
            (
                AlgorithmConfig::Lowpass {
                    slope_weight: 5.0,
                    min_move: 0.2,
                },
                "Lowpass",
            ),
            (AlgorithmConfig::lowpass2(), "Lowpass2"),
            (
                AlgorithmConfig::ZFilter {
                    exp_factor: 4.0,
                    min_move: 0.2,
                },
                "ZFilter",
            ),
            (AlgorithmConfig::predictive_pec(), "Predictive PEC"),
        ];
        for (mut c, name) in configs {
            assert_eq!(c.build().name(), name);
            if c.min_move().is_some() {
                c.set_min_move(0.35);
                assert_eq!(c.min_move(), Some(0.35));
                assert_eq!(c.build().min_move(), 0.35, "{name}");
            }
        }
    }

    #[test]
    fn the_default_profile_gives_phd2s_defaults() {
        let p = RigProfile::default();
        assert_eq!(p.guider_settings(), GuiderSettings::default());
        let c = p.calibration_settings();
        assert_eq!(c.step_ms, 750);
        assert_eq!(c.distance, 25.0);
        assert_eq!(c.guide_speeds, Some((0.5, 0.5)));
        let mut m = p.build_mount();
        assert_eq!(m.x_algorithm().name(), "Hysteresis");
        assert_eq!(m.y_algorithm().name(), "ResistSwitch");
        assert!(!m.backlash().is_enabled());
        assert_eq!(p.pixel_scale(), None);
    }

    #[test]
    fn mount_classes_set_algorithms_and_exposure() {
        let mut p = RigProfile {
            focal_length_mm: 240,
            pixel_size_um: 2.9,
            exposure_ms: 3000,
            ..RigProfile::default()
        };
        p.apply_mount_class(MountClass::StrainWave);
        assert_eq!(p.exposure_ms, 2000);
        // PHD2's smart default for 2.49"/px
        let mm = 0.1515 + 0.1548 / p.pixel_scale().unwrap();
        assert!((p.x_algorithm.min_move().unwrap() - mm).abs() < 1e-12);
        p.apply_mount_class(MountClass::Encoder);
        assert_eq!(p.exposure_ms, 4000);
        assert!(matches!(p.x_algorithm, AlgorithmConfig::Lowpass2 { .. }));
        assert!(matches!(p.y_algorithm, AlgorithmConfig::Lowpass2 { .. }));
        assert!(MountClass::Encoder.has_hp_encoders());
        assert!(!MountClass::Encoder.measures_backlash());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_profile_round_trips_through_json() {
        let mut p = crate::setup::new_profile("Rig", 240, 2.9, 1, 0.5, false);
        p.apply_mount_class(MountClass::StrainWave);
        p.history.push(SetupRecord {
            when: "2026-12-18 21:00".to_string(),
            calibration: "Good".to_string(),
            measurements: vec!["Dec drift 1.2 px/min".to_string()],
            changes: vec![],
            advice: vec![],
        });
        let json = serde_json::to_string(&p).unwrap();
        let back: RigProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn backlash_settings_reach_the_mount() {
        let p = RigProfile {
            backlash: BacklashSettings {
                enabled: true,
                pulse_ms: 450,
                floor_ms: 0,
                ceiling_ms: 0,
            },
            ..RigProfile::default()
        };
        let m = p.build_mount();
        assert!(m.backlash().is_enabled());
        assert_eq!(m.backlash().pulse_width(), 450);
    }
    #[test]
    fn the_profile_splits_binning_as_phd2_does() {
        let mut p = RigProfile {
            binning: 4,
            max_hw_binning: 2,
            ..RigProfile::default()
        };
        let s = p.pipeline_settings();
        assert_eq!((s.hardware_binning, s.software_binning), (2, 2));
        p.max_hw_binning = 1;
        p.binning = 3;
        let s = p.pipeline_settings();
        assert_eq!((s.hardware_binning, s.software_binning), (1, 3));
        assert_eq!(p.starting_exposure_ms(), p.exposure_ms);
        p.auto_exposure = Some(AutoExposure::default());
        assert_eq!(p.starting_exposure_ms(), 5000);
    }
}
