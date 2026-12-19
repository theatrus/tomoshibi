// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/myframe.cpp and src/guider_multistar.cpp, at commit 9174a18.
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
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! How long to expose, and how long to wait between frames: PHD2's
//! automatic exposure and its time lapse and variable delay.
//!
//! The caller takes the frames, so these only answer with durations.

use crate::guider::{FrameReport, Guider, GuiderEvent};
use crate::log_writer::ExposureInfo;
use crate::mount::GuideMount;

/// PHD2's automatic exposure: it steers the exposure toward a target star
/// SNR, between a shortest and a longest exposure.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AutoExposure {
    pub min_ms: u32,
    pub max_ms: u32,
    pub target_snr: f64,
}

impl Default for AutoExposure {
    /// PHD2's defaults: 1 to 5 s, SNR 6.
    fn default() -> Self {
        Self {
            min_ms: 1000,
            max_ms: 5000,
            target_snr: 6.0,
        }
    }
}

impl AutoExposure {
    /// The exposure to start with, and to go back to when the star is lost:
    /// the longest.
    pub fn reset(&self) -> u32 {
        self.max_ms
    }

    /// The next exposure after one of `current_ms` measured a star at
    /// `snr`. Taking SNR to grow with the square root of the exposure, it
    /// moves a fifth of the way toward the exposure that would reach the
    /// target when the star is too faint, and 15% of the way when it is
    /// brighter than needed. Below SNR 1 it goes back to the longest.
    pub fn adjust(&self, current_ms: u32, snr: f64) -> u32 {
        if snr < 1.0 {
            return self.max_ms;
        }
        let r = self.target_snr / snr;
        let exp = f64::from(current_ms);
        let new_exp = exp * r * r;
        const ALPHA_SLOW: f64 = 0.15;
        const ALPHA_FAST: f64 = 0.20;
        let alpha = if snr < self.target_snr {
            ALPHA_FAST
        } else {
            ALPHA_SLOW
        };
        let exp = exp + alpha * (new_exp - exp);
        let ms = (exp + 0.5).floor();
        if ms < f64::from(self.min_ms) {
            self.min_ms
        } else if ms > f64::from(self.max_ms) {
            self.max_ms
        } else {
            ms as u32
        }
    }

    /// The next exposure after a frame, as PHD2 follows each one: adjusted
    /// when the star was measured, back to the longest when it was lost,
    /// and unchanged when there was no star to look for.
    pub fn next(&self, current_ms: u32, report: &FrameReport) -> u32 {
        if report
            .events
            .iter()
            .any(|e| matches!(e, GuiderEvent::StarLost(_)))
        {
            return self.reset();
        }
        match &report.star {
            Some(star) if star.was_found() => self.adjust(current_ms, star.snr),
            _ => current_ms,
        }
    }
}

/// PHD2's variable delay: a short wait between frames while anything is
/// happening, and a long one while guiding is quiet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct VariableDelay {
    pub short_ms: u32,
    pub long_ms: u32,
}

impl Default for VariableDelay {
    /// PHD2's defaults: 1 s and 10 s.
    fn default() -> Self {
        Self {
            short_ms: 1000,
            long_ms: 10_000,
        }
    }
}

/// The wait between frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ExposureDelay {
    /// PHD2's time lapse: a fixed wait, used when the variable delay is
    /// off. 0 by default.
    pub time_lapse_ms: u32,
    /// The variable delay, when on. PHD2 turns it off while the Guiding
    /// Assistant samples.
    pub variable: Option<VariableDelay>,
}

/// What the variable delay looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelayState {
    pub guiding: bool,
    /// No dither, settling or other controlled operation in progress.
    pub controller_idle: bool,
    pub recentering: bool,
    /// The guide output is on.
    pub guide_output_enabled: bool,
}

impl DelayState {
    /// The state from the guider and the mount; whether a controlled
    /// operation is in progress is the caller's.
    pub fn of(guider: &Guider, mount: &GuideMount, controller_idle: bool) -> Self {
        Self {
            guiding: guider.is_guiding(),
            controller_idle,
            recentering: guider.is_recentering(),
            guide_output_enabled: mount.guiding_enabled(),
        }
    }
}

impl ExposureDelay {
    /// The wait before the next frame: PHD2's `GetExposureDelay`. The long
    /// delay only while guiding, idle, not recentering and with the guide
    /// output on.
    pub fn delay_ms(&self, state: DelayState) -> u32 {
        match self.variable {
            None => self.time_lapse_ms,
            Some(v) => {
                let quiet = state.guiding
                    && state.controller_idle
                    && !state.recentering
                    && state.guide_output_enabled;
                if quiet {
                    v.long_ms.max(v.short_ms)
                } else {
                    v.short_ms
                }
            }
        }
    }
}

/// The exposure settings for the guide log's header.
pub fn exposure_info(
    duration_ms: u32,
    auto: Option<&AutoExposure>,
    delay: &ExposureDelay,
) -> ExposureInfo {
    ExposureInfo {
        duration_ms,
        auto: auto.map(|a| (a.min_ms, a.max_ms, a.target_snr)),
        variable_delay: delay
            .variable
            .map(|v| (v.short_ms, v.long_ms.max(v.short_ms))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_exposure_moves_toward_the_target() {
        let a = AutoExposure::default();
        // SNR 3 at 2 s: 4x the exposure would reach 6; a fifth of the way
        // from 2000 toward 8000 is 3200
        assert_eq!(a.adjust(2000, 3.0), 3200);
        // SNR 12 at 4 s: a quarter would do; 15% of the way down to 1000
        // is 3550
        assert_eq!(a.adjust(4000, 12.0), 3550);
        // limits
        assert_eq!(a.adjust(4800, 2.0), 5000);
        assert_eq!(a.adjust(1000, 60.0), 1000);
        // too faint to judge
        assert_eq!(a.adjust(1500, 0.5), 5000);
        assert_eq!(a.reset(), 5000);
    }

    #[test]
    fn the_variable_delay_is_long_only_while_quiet() {
        let quiet = DelayState {
            guiding: true,
            controller_idle: true,
            recentering: false,
            guide_output_enabled: true,
        };
        let fixed = ExposureDelay {
            time_lapse_ms: 500,
            variable: None,
        };
        assert_eq!(fixed.delay_ms(quiet), 500);
        let var = ExposureDelay {
            time_lapse_ms: 500,
            variable: Some(VariableDelay::default()),
        };
        assert_eq!(var.delay_ms(quiet), 10_000);
        for busy in [
            DelayState {
                guiding: false,
                ..quiet
            },
            DelayState {
                controller_idle: false,
                ..quiet
            },
            DelayState {
                recentering: true,
                ..quiet
            },
            DelayState {
                guide_output_enabled: false,
                ..quiet
            },
        ] {
            assert_eq!(var.delay_ms(busy), 1000);
        }
        // the long delay is never shorter than the short one
        let odd = ExposureDelay {
            time_lapse_ms: 0,
            variable: Some(VariableDelay {
                short_ms: 3000,
                long_ms: 2000,
            }),
        };
        assert_eq!(odd.delay_ms(quiet), 3000);
        let info = exposure_info(2000, Some(&AutoExposure::default()), &odd);
        assert_eq!(info.auto, Some((1000, 5000, 6.0)));
        assert_eq!(info.variable_delay, Some((3000, 3000)));
    }
}
