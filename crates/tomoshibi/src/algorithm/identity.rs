// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/guide_algorithm_identity.cpp, at commit 9174a18.
//
// Created by Bret McKee
// Copyright (c) 2012 Bret McKee
// All rights reserved.
//
// Based upon work by Craig Stark.
// Copyright (c) 2006-2010 Craig Stark.
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

use super::GuideAlgorithm;

/// Returns its input: the whole error is corrected every frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct Identity;

impl GuideAlgorithm for Identity {
    fn name(&self) -> &'static str {
        "Identity"
    }

    fn log_name(&self) -> &'static str {
        "None"
    }

    fn result(&mut self, input: f64) -> f64 {
        input
    }

    fn reset(&mut self) {}
}
