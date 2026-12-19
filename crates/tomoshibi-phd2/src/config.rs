// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! The configuration file.
//!
//! NINA starts a PHD2 with nothing but `-i=N`, so everything else comes
//! from a file: `--config PATH`, else `tomoshibi-phd2.toml` beside the
//! program, else `tomoshibi/phd2.toml` in the user's configuration folder.
//! With no file the guider runs a synthetic camera and mount.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use tomoshibi::profile::{MountClass, RigProfile};

/// The whole file.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where profiles with their saved calibrations are kept; the
    /// configuration folder's `tomoshibi` folder by default.
    pub state_dir: Option<PathBuf>,
    /// Where the guide and debug logs go; `logs` in the state folder by
    /// default.
    pub log_dir: Option<PathBuf>,
    /// The address to listen on instead of every interface.
    pub bind: Option<String>,
    #[serde(default, rename = "profile")]
    pub profiles: Vec<ProfileConfig>,
}

/// One rig. Each PHD2 instance takes the first profile that names it, or
/// the first with no instance.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProfileConfig {
    pub name: String,
    pub instance: Option<u32>,
    pub camera: CameraConfig,
    #[serde(default)]
    pub mount: MountConfig,
    /// The kind of mount, for PHD2's starting settings: `worm`,
    /// `strain-wave` or `encoder`.
    pub mount_class: Option<String>,
    pub focal_length_mm: Option<u32>,
    /// Overrides the camera's pixel size.
    pub pixel_size_um: Option<f64>,
    /// A colour guide camera.
    pub bayer: Option<bool>,
    pub exposure_ms: Option<u32>,
    /// The mount's guide speed as a multiple of sidereal.
    pub guide_speed: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "driver", rename_all = "kebab-case", deny_unknown_fields)]
pub enum CameraConfig {
    /// A synthetic star field over the synthetic mount.
    Synthetic,
    /// A camera through PulsarFab regain.
    Regain {
        /// The model as regain lists it; the first camera found if unset.
        model: Option<String>,
        serial: Option<String>,
        /// regain's SDK-free USB backend rather than the vendor SDK.
        #[serde(default)]
        direct: bool,
        #[serde(default)]
        sdk_fallback: bool,
        gain: Option<i64>,
        offset: Option<i64>,
        /// The folder holding `regain-device`; the program's own folder
        /// by default.
        worker_dir: Option<PathBuf>,
        /// The vendor SDK library; the ZWO library in the worker folder
        /// by default.
        sdk: Option<PathBuf>,
        /// regain's simulated camera, which opens no hardware.
        #[serde(default)]
        simulate: bool,
    },
    /// An ASCOM camera driver by ProgID, as PHD2 uses it (Windows).
    Ascom { prog_id: String, gain: Option<i32> },
    /// An Alpaca camera: `HOST:PORT` and its device number.
    Alpaca {
        address: String,
        #[serde(default)]
        device: u32,
        gain: Option<i32>,
    },
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(tag = "driver", rename_all = "kebab-case", deny_unknown_fields)]
pub enum MountConfig {
    /// Accepts pulses and moves nothing, until mount drivers come.
    #[default]
    Stub,
    /// The synthetic mount under the synthetic camera.
    Synthetic,
    /// An ASCOM telescope driver by ProgID, as PHD2 uses it (Windows).
    Ascom { prog_id: String },
    /// An Alpaca telescope: `HOST:PORT` and its device number.
    Alpaca {
        address: String,
        #[serde(default)]
        device: u32,
    },
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, String> {
        let config: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        for p in &config.profiles {
            if p.mount == MountConfig::Synthetic && p.camera != CameraConfig::Synthetic {
                return Err(format!(
                    "profile {:?}: the synthetic mount moves only the synthetic camera's stars",
                    p.name
                ));
            }
            if !cfg!(windows)
                && (matches!(p.camera, CameraConfig::Ascom { .. })
                    || matches!(p.mount, MountConfig::Ascom { .. }))
            {
                return Err(format!(
                    "profile {:?}: ASCOM drivers need Windows; use driver = \"alpaca\"",
                    p.name
                ));
            }
            if let Some(c) = &p.mount_class {
                mount_class(c).map_err(|e| format!("profile {:?}: {e}", p.name))?;
            }
        }
        Ok(config)
    }

    /// The profile for a PHD2 instance, or the synthetic rig if the file
    /// has none.
    pub fn profile_for(&self, instance: u32) -> ProfileConfig {
        self.profiles
            .iter()
            .find(|p| p.instance == Some(instance))
            .or_else(|| self.profiles.iter().find(|p| p.instance.is_none()))
            .cloned()
            .unwrap_or_else(ProfileConfig::synthetic)
    }
}

impl ProfileConfig {
    /// A synthetic camera on a synthetic mount.
    pub fn synthetic() -> Self {
        Self {
            name: "Synthetic".into(),
            instance: None,
            camera: CameraConfig::Synthetic,
            mount: MountConfig::Synthetic,
            mount_class: None,
            focal_length_mm: Some(206),
            pixel_size_um: None,
            bayer: None,
            exposure_ms: Some(1000),
            guide_speed: Some(0.5),
        }
    }

    /// The saved profile with this file's settings on top. A new profile
    /// starts from PHD2's settings for the kind of mount.
    pub fn apply(&self, saved: Option<RigProfile>) -> RigProfile {
        let mut p = saved.unwrap_or_else(|| {
            let mut p = RigProfile::default();
            if let Some(c) = &self.mount_class {
                p.apply_mount_class(mount_class(c).expect("checked when parsed"));
            }
            p
        });
        p.name = self.name.clone();
        if let Some(f) = self.focal_length_mm {
            p.focal_length_mm = f;
        }
        if let Some(px) = self.pixel_size_um {
            p.pixel_size_um = px;
        }
        if let Some(b) = self.bayer {
            p.bayer = b;
        }
        if let Some(ms) = self.exposure_ms {
            p.exposure_ms = ms;
        }
        if let Some(s) = self.guide_speed {
            p.guide_speed = s;
        }
        p
    }
}

fn mount_class(name: &str) -> Result<MountClass, String> {
    match name.to_ascii_lowercase().as_str() {
        "worm" | "worm-gear" => Ok(MountClass::WormGear),
        "strain-wave" | "harmonic" => Ok(MountClass::StrainWave),
        "encoder" | "encoders" => Ok(MountClass::Encoder),
        "unknown" => Ok(MountClass::Unknown),
        _ => Err(format!(
            "unknown mount class {name:?}: use worm, strain-wave or encoder"
        )),
    }
}

/// The user's configuration folder: `%APPDATA%` on Windows,
/// `~/Library/Application Support` on macOS, else `$XDG_CONFIG_HOME` or
/// `~/.config`.
pub fn config_home() -> Option<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(windows) {
        var("APPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|h| h.join(".config")))
    }
}

/// Where to look for the file, in order.
pub fn search_paths(exe_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(d) = exe_dir {
        paths.push(d.join("tomoshibi-phd2.toml"));
    }
    if let Some(h) = config_home() {
        paths.push(h.join("tomoshibi").join("phd2.toml"));
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"
        log_dir = "logs"

        [[profile]]
        name = "Guide scope"
        mount_class = "strain-wave"
        focal_length_mm = 240
        exposure_ms = 2000
        camera = { driver = "regain", model = "ZWO ASI120MM Mini", gain = 120 }

        [[profile]]
        name = "Second rig"
        instance = 2
        camera = { driver = "synthetic" }
        mount = { driver = "synthetic" }
    "#;

    #[test]
    fn profiles_are_chosen_by_instance() {
        let c = Config::parse(EXAMPLE).unwrap();
        let one = c.profile_for(1);
        assert_eq!(one.name, "Guide scope");
        assert_eq!(one.mount, MountConfig::Stub);
        let CameraConfig::Regain {
            model,
            gain,
            direct,
            ..
        } = &one.camera
        else {
            panic!("{one:?}");
        };
        assert_eq!(model.as_deref(), Some("ZWO ASI120MM Mini"));
        assert_eq!((*gain, *direct), (Some(120), false));
        assert_eq!(c.profile_for(2).name, "Second rig");
        assert_eq!(c.profile_for(3).name, "Guide scope");
        assert_eq!(Config::default().profile_for(1), ProfileConfig::synthetic());
    }

    #[test]
    fn ascom_and_alpaca_equipment() {
        let text = r#"
            [[profile]]
            name = "ASCOM"
            camera = { driver = "ascom", prog_id = "ASCOM.Simulator.Camera", gain = 100 }
            mount = { driver = "ascom", prog_id = "ASCOM.Simulator.Telescope" }

            [[profile]]
            name = "Alpaca"
            instance = 2
            camera = { driver = "alpaca", address = "192.168.1.5:11111" }
            mount = { driver = "alpaca", address = "192.168.1.5:11111", device = 1 }
        "#;
        let parsed = Config::parse(text);
        if !cfg!(windows) {
            assert!(parsed.unwrap_err().contains("need Windows"));
            return;
        }
        let c = parsed.unwrap();
        assert_eq!(
            c.profile_for(1).camera,
            CameraConfig::Ascom {
                prog_id: "ASCOM.Simulator.Camera".into(),
                gain: Some(100)
            }
        );
        assert_eq!(
            c.profile_for(2).mount,
            MountConfig::Alpaca {
                address: "192.168.1.5:11111".into(),
                device: 1
            }
        );
        assert_eq!(
            c.profile_for(2).camera,
            CameraConfig::Alpaca {
                address: "192.168.1.5:11111".into(),
                device: 0,
                gain: None
            }
        );
        let bad = "[[profile]]\nname = \"x\"\ncamera = { driver = \"synthetic\" }\nmount = { driver = \"alpaca\", address = \"h:1\" }\n";
        assert!(
            Config::parse(bad).is_ok(),
            "a real mount under synthetic stars is allowed"
        );
    }

    #[test]
    fn the_file_overrides_the_saved_profile() {
        let c = Config::parse(EXAMPLE).unwrap();
        let p = c.profile_for(1).apply(None);
        assert_eq!(p.name, "Guide scope");
        assert_eq!(p.mount_class, MountClass::StrainWave);
        assert_eq!((p.focal_length_mm, p.exposure_ms), (240, 2000));
        let saved = RigProfile {
            pixel_size_um: 3.75,
            focal_length_mm: 100,
            ..RigProfile::default()
        };
        let p = c.profile_for(1).apply(Some(saved));
        assert_eq!((p.focal_length_mm, p.pixel_size_um), (240, 3.75));
    }

    #[test]
    fn the_example_file_parses() {
        let c = Config::parse(include_str!("../tomoshibi-phd2.example.toml")).unwrap();
        let p = c.profile_for(1);
        assert_eq!(p.name, "Guide scope");
        assert!(matches!(p.camera, CameraConfig::Regain { .. }));
        assert_eq!(p.mount, MountConfig::Stub);
    }

    #[test]
    fn mistakes_are_reported() {
        for (text, want) in [
            (
                "[[profile]]\nname = \"a\"\ncamera = { driver = \"regain\" }\nmount = { driver = \"synthetic\" }\n",
                "synthetic mount",
            ),
            (
                "[[profile]]\nname = \"a\"\nmount_class = \"fork\"\ncamera = { driver = \"synthetic\" }\n",
                "unknown mount class",
            ),
            (
                "[[profile]]\nname = \"a\"\ncamera = { driver = \"indi\" }\n",
                "unknown variant",
            ),
            (
                "[[profile]]\nname = \"a\"\ncamera = { driver = \"alpaca\" }\n",
                "missing field `address`",
            ),
            ("prolife = 1\n", "unknown field"),
        ] {
            let e = Config::parse(text).unwrap_err();
            assert!(e.contains(want), "{text}: {e}");
        }
    }
}
