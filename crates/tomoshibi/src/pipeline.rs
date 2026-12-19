// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/camera.cpp (GuideCamera::Capture, SubtractDark, SelectDark),
// src/cam_zwo.cpp (the order of dark subtraction and the colour pass) and
// src/worker_thread.cpp (noise reduction and statistics after capture),
// at commit 9174a18.
//
// camera.cpp:
// Created by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
//
// cam_zwo.cpp:
// Created by Robin Glover.
// Copyright (c) 2014 Robin Glover.
// Copyright (c) 2017-2018 Andy Galasso
// All rights reserved.
//
// worker_thread.cpp:
// Created by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! The path from a camera's frame to the frame the guider measures, in
//! PHD2's order:
//!
//! 1. the defect map, or failing that the dark for the exposure;
//! 2. the 2x2 luminance pass for a colour sensor, without binning;
//! 3. software binning;
//! 4. noise reduction;
//! 5. the frame statistics.
//!
//! The first two are what PHD2's camera drivers do on capture, at the
//! camera's own binning.

use crate::darks::{DarkLibrary, DefectMap, SensorOrigin, remove_defects, subtract_dark};
use crate::frame::GuideFrame;
use crate::image::{FrameStats, NoiseReduction, bin_pixels, frame_stats, mean_2x2};
use crate::log_writer::CameraInfo;

/// How frames are processed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PipelineSettings {
    /// The binning the camera does itself.
    pub hardware_binning: u8,
    /// Binning done here, 1 to 4.
    pub software_binning: u8,
    /// A colour sensor, whose frames take the 2x2 luminance pass when not
    /// binned.
    pub bayer: bool,
    pub noise_reduction: NoiseReduction,
}

impl Default for PipelineSettings {
    fn default() -> Self {
        Self {
            hardware_binning: 1,
            software_binning: 1,
            bayer: false,
            noise_reduction: NoiseReduction::None,
        }
    }
}

/// What removed the sensor's fixed pattern from a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Correction {
    None,
    /// The dark of this exposure was subtracted.
    Dark {
        exposure_ms: u32,
    },
    /// The defect map was applied; this many pixels were replaced.
    Defects {
        replaced: usize,
    },
    /// The dark for the exposure does not fit the frame, so none was
    /// subtracted. PHD2 skips it the same way.
    DarkMismatch {
        exposure_ms: u32,
    },
}

/// A frame ready for the guider.
#[derive(Clone, Debug)]
pub struct ProcessedFrame {
    pub frame: GuideFrame,
    pub stats: FrameStats,
    pub correction: Correction,
}

/// The frame pipeline, with its darks and defect map.
#[derive(Clone, Debug, Default)]
pub struct FramePipeline {
    pub settings: PipelineSettings,
    pub darks: DarkLibrary,
    /// Used instead of the darks when present, as in PHD2.
    pub defect_map: Option<DefectMap>,
}

impl FramePipeline {
    pub fn new(settings: PipelineSettings) -> Self {
        Self {
            settings,
            ..Self::default()
        }
    }

    /// Processes a frame from the camera, taken at `exposure_ms` with the
    /// camera's own binning. `origin` is where the frame's first pixel sits
    /// on the sensor when the camera read only part of it.
    pub fn process(
        &self,
        raw: GuideFrame,
        exposure_ms: u32,
        origin: SensorOrigin,
    ) -> ProcessedFrame {
        let mut frame = raw;
        let correction = if let Some(map) = &self.defect_map {
            Correction::Defects {
                replaced: remove_defects(&mut frame, map, origin),
            }
        } else if let Some(dark) = self.darks.select(exposure_ms) {
            match subtract_dark(&mut frame, dark, origin) {
                Ok(()) => Correction::Dark {
                    exposure_ms: dark.exposure_ms,
                },
                Err(_) => Correction::DarkMismatch {
                    exposure_ms: dark.exposure_ms,
                },
            }
        } else {
            Correction::None
        };
        let s = self.settings;
        if s.bayer && s.hardware_binning.max(1) * s.software_binning.max(1) == 1 {
            mean_2x2(&mut frame);
        }
        if s.software_binning > 1 {
            frame = bin_pixels(&frame, s.software_binning);
        }
        s.noise_reduction.apply(&mut frame);
        let stats = frame_stats(&frame);
        ProcessedFrame {
            frame,
            stats,
            correction,
        }
    }

    /// The dark exposure and defect map flags for the guide log's camera
    /// summary, for frames of `exposure_ms`.
    pub fn camera_info(&self, mut info: CameraInfo, exposure_ms: u32) -> CameraInfo {
        info.defect_map = self.defect_map.is_some();
        info.dark_exposure_ms = self.darks.select(exposure_ms).map(|d| d.exposure_ms);
        info
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::darks::DarkFrame;

    fn frame(w: usize, h: usize, data: Vec<u16>) -> GuideFrame {
        GuideFrame::new(w, h, data).unwrap()
    }

    #[test]
    fn the_defect_map_wins_over_the_dark() {
        let mut p = FramePipeline::default();
        p.darks
            .add(DarkFrame::new(frame(3, 3, vec![10; 9]), 2000, 5));
        let mut data = vec![100u16; 9];
        data[4] = 5000;
        let out = p.process(frame(3, 3, data.clone()), 2000, None);
        assert_eq!(out.correction, Correction::Dark { exposure_ms: 2000 });
        assert_eq!(out.frame.data()[4], 5000);
        p.defect_map = Some(DefectMap::from_points(vec![(1, 1)]));
        let out = p.process(frame(3, 3, data), 2000, None);
        assert_eq!(out.correction, Correction::Defects { replaced: 1 });
        assert_eq!(out.frame.data()[4], 100);
        assert_eq!(out.stats.max, 100);
    }

    #[test]
    fn a_dark_that_does_not_fit_is_skipped() {
        let mut p = FramePipeline::default();
        p.darks
            .add(DarkFrame::new(frame(2, 2, vec![10; 4]), 2000, 5));
        let out = p.process(frame(3, 3, vec![100; 9]), 1000, None);
        assert_eq!(
            out.correction,
            Correction::DarkMismatch { exposure_ms: 2000 }
        );
        assert!(out.frame.data().iter().all(|&v| v == 100));
    }

    #[test]
    fn steps_run_in_phd2_order() {
        // a hot pixel on a 4x4 colour sensor, with a dark that holds it:
        // the dark goes first, so the colour pass and binning never see it
        let mut data = vec![200u16; 16];
        data[5] = 9000;
        let mut dark = vec![100u16; 16];
        dark[5] = 8900;
        let mut p = FramePipeline::new(PipelineSettings {
            bayer: true,
            software_binning: 2,
            ..PipelineSettings::default()
        });
        p.darks.add(DarkFrame::new(frame(4, 4, dark), 1000, 1));
        let out = p.process(frame(4, 4, data), 1000, None);
        assert_eq!((out.frame.width(), out.frame.height()), (2, 2));
        // 200 + pedestal 100 - 100 everywhere; binned with no colour pass
        // because of the binning
        assert!(
            out.frame.data().iter().all(|&v| v == 200),
            "{:?}",
            out.frame.data()
        );
        assert_eq!(out.frame.pedestal, 100);
        let info = p.camera_info(
            CameraInfo {
                name: "Synthetic".into(),
                gain: None,
                width: 4,
                height: 4,
                dark_exposure_ms: None,
                defect_map: false,
                pixel_size_um: None,
            },
            800,
        );
        assert_eq!(info.dark_exposure_ms, Some(1000));
        assert!(!info.defect_map);
    }
}
