// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// contributions/MPI_IS_gaussian_process/src/gaussian_process.cpp (GP:
// infer, inferSD, predictProjected, setHyperParameters,
// getHyperParameters) and src/covariance_functions.cpp
// (PeriodicSquareExponential, PeriodicSquareExponential2), at commit
// 9174a18.
//
// gaussian_process.cpp, covariance_functions.cpp:
// Copyright 2014-2017, Max Planck Society.
// All rights reserved.
// Authors: Edgar D. Klenske, Stephan Wenninger, Raffi Enficiaud.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/MPI-IS-GP.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! The Gaussian process behind Predictive PEC.
//!
//! The process is fixed to what the guider uses: heteroscedastic noise,
//! an explicit linear trend, and an output projection. Inference uses the
//! sum of a long-range squared-exponential kernel, a periodic kernel and a
//! short-range squared-exponential kernel; prediction leaves the
//! short-range kernel out, so that the guider predicts the gear error and
//! not the short-term wander.

use super::math::{Ldlt, Matrix};

/// Number of hyperparameters: the log noise, six kernel parameters and
/// the period.
pub(crate) const NUM_GP_PARAMETERS: usize = 8;

/// Log hyperparameters, as PHD2's GP keeps them: the noise standard
/// deviation, the long-range length scale and signal deviation, the
/// periodic length scale and signal deviation, the short-range length
/// scale and signal deviation, and the period.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Kernel {
    ls_se0: f64,
    sv_se0: f64,
    ls_p: f64,
    sv_p: f64,
    ls_se1: f64,
    sv_se1: f64,
    period: f64,
}

impl Kernel {
    fn from_log(h: &[f64; NUM_GP_PARAMETERS]) -> Self {
        Self {
            ls_se0: h[1].exp(),
            sv_se0: (2.0 * h[2]).exp(),
            ls_p: h[3].exp(),
            sv_p: (2.0 * h[4]).exp(),
            ls_se1: h[5].exp(),
            sv_se1: (2.0 * h[6]).exp(),
            period: h[7].exp(),
        }
    }

    /// PHD2's `PeriodicSquareExponential2::evaluate` for one pair, or
    /// without the short-range term, `PeriodicSquareExponential`'s.
    #[inline]
    fn evaluate(&self, x: f64, y: f64, short_range: bool) -> f64 {
        // PHD2 forms the squared distance from mean-centred values; for
        // scalars that is (x - y)², up to rounding
        let d2 = (x - y) * (x - y);
        let periodic = ((std::f64::consts::PI / self.period) * d2.sqrt()).sin() / self.ls_p;
        let mut k = self.sv_se0 * ((-0.5 / self.ls_se0.powi(2)) * d2).exp()
            + self.sv_p * (-2.0 * periodic * periodic).exp();
        if short_range {
            k += self.sv_se1 * ((-0.5 / self.ls_se1.powi(2)) * d2).exp();
        }
        k
    }

    fn matrix(&self, x: &[f64], y: &[f64], short_range: bool) -> Matrix {
        Matrix::from_fn(x.len(), y.len(), |r, c| {
            self.evaluate(x[r], y[c], short_range)
        })
    }
}

/// PHD2's `GP` as the guider configures it.
#[derive(Clone, Debug)]
pub(crate) struct Gp {
    log_hyper: [f64; NUM_GP_PARAMETERS],
    data_loc: Vec<f64>,
    data_out: Vec<f64>,
    data_var: Vec<f64>,
    chol_gram: Option<Ldlt>,
    alpha: Vec<f64>,
    /// The trend's features at the data: ones and the locations.
    feature_vectors: Matrix,
    chol_feature: Option<Ldlt>,
    beta: [f64; 2],
}

impl Gp {
    pub fn new() -> Self {
        Self {
            // PHD2's kernels start with zero parameters and the largest
            // double as the log period
            log_hyper: [-1e20, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, f64::MAX],
            data_loc: Vec::new(),
            data_out: Vec::new(),
            data_var: Vec::new(),
            chol_gram: None,
            alpha: Vec::new(),
            feature_vectors: Matrix::zeros(2, 0),
            chol_feature: None,
            beta: [0.0; 2],
        }
    }

    fn kernel(&self) -> Kernel {
        Kernel::from_log(&self.log_hyper)
    }

    /// PHD2's `GP::infer`, heteroscedastic, with the explicit trend.
    fn infer(&mut self) {
        let k = self.kernel();
        let n = self.data_loc.len();
        let mut gram = k.matrix(&self.data_loc, &self.data_loc, true);
        for (i, var) in self.data_var.iter().enumerate().take(n) {
            gram.set(i, i, gram.get(i, i) + var);
        }
        let chol = Ldlt::new(&gram);
        self.alpha = chol.solve(&self.data_out);

        self.feature_vectors =
            Matrix::from_fn(2, n, |r, c| if r == 0 { 1.0 } else { self.data_loc[c] });
        let k_inv_ft = chol.solve_matrix(&self.feature_vectors.transpose());
        let feature_matrix = self.feature_vectors.mul(&k_inv_ft);
        let chol_feature = Ldlt::new(&feature_matrix);
        // (F K⁻¹ Fᵀ)⁻¹ F α
        let f_alpha = self.feature_vectors.mul_vec(&self.alpha);
        let beta = chol_feature.solve(&f_alpha);
        self.beta = [beta[0], beta[1]];
        self.chol_gram = Some(chol);
        self.chol_feature = Some(chol_feature);
    }

    /// PHD2's `GP::inferSD`: infer on the `n` points that covary most
    /// with `prediction_point`, or with the last location if it is `None`.
    pub fn infer_sd(
        &mut self,
        loc: &[f64],
        out: &[f64],
        n: usize,
        var: &[f64],
        prediction_point: Option<f64>,
    ) {
        let k = self.kernel();
        let p = prediction_point
            .filter(|p| !p.is_nan())
            .unwrap_or_else(|| *loc.last().expect("data"));
        if n < loc.len() {
            let covariance: Vec<f64> = loc.iter().map(|&x| k.evaluate(x, p, true)).collect();
            let mut index: Vec<usize> = (0..loc.len()).collect();
            // PHD2's std::sort is not stable; ties are rare here
            index.sort_by(|&a, &b| covariance[b].total_cmp(&covariance[a]));
            index.truncate(n);
            self.data_loc = index.iter().map(|&i| loc[i]).collect();
            self.data_out = index.iter().map(|&i| out[i]).collect();
            self.data_var = index.iter().map(|&i| var[i]).collect();
        } else {
            self.data_loc = loc.to_vec();
            self.data_out = out.to_vec();
            self.data_var = var.to_vec();
        }
        self.infer();
    }

    /// PHD2's `GP::clearData`.
    pub fn clear_data(&mut self) {
        self.chol_gram = None;
        self.data_loc.clear();
        self.data_out.clear();
    }

    /// PHD2's `GP::predictProjected`: the mean at `locations` under the
    /// projection kernel, which leaves out the short-range term.
    pub fn predict_projected(&self, locations: &[f64]) -> Vec<f64> {
        let Some(chol) = self
            .chol_gram
            .as_ref()
            .filter(|_| !self.data_loc.is_empty())
        else {
            return vec![0.0; locations.len()];
        };
        let k = self.kernel();
        let mixed = k.matrix(locations, &self.data_loc, false);
        let mut m = mixed.mul_vec(&self.alpha);
        // γ = K⁻¹ mixedᵀ, R = φ - F γ, m += Rᵀ β
        let gamma = chol.solve_matrix(&mixed.transpose());
        let f_gamma = self.feature_vectors.mul(&gamma);
        for (j, mj) in m.iter_mut().enumerate() {
            let r0 = 1.0 - f_gamma.get(0, j);
            let r1 = locations[j] - f_gamma.get(1, j);
            *mj += r0 * self.beta[0] + r1 * self.beta[1];
        }
        m
    }

    /// PHD2's `GP::setHyperParameters`, in log space.
    pub fn set_hyperparameters(&mut self, log_hyper: [f64; NUM_GP_PARAMETERS]) {
        self.log_hyper = log_hyper;
        if !self.data_loc.is_empty() {
            self.infer();
        }
    }

    /// PHD2's `GP::getHyperParameters`, in log space.
    pub fn hyperparameters(&self) -> [f64; NUM_GP_PARAMETERS] {
        self.log_hyper
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gp_with(period: f64) -> Gp {
        let mut gp = Gp::new();
        // noise 1, long-range 500 / 10, periodic 10 / 10, short-range 5 / 1
        let ls_p = 4.0 * (10.0 * std::f64::consts::PI / period).sin();
        gp.set_hyperparameters([
            0.0,
            500f64.ln(),
            10f64.ln(),
            ls_p.ln(),
            10f64.ln(),
            5f64.ln(),
            1f64.ln(),
            period.ln(),
        ]);
        gp
    }

    // gaussian_process_test.cpp: a GP with no data predicts zero
    #[test]
    fn with_no_data_it_predicts_zero() {
        let gp = gp_with(100.0);
        assert_eq!(gp.predict_projected(&[1.0, 2.0]), vec![0.0, 0.0]);
    }

    #[test]
    fn it_follows_a_sine_it_was_given() {
        let mut gp = gp_with(100.0);
        let loc: Vec<f64> = (0..120).map(|i| i as f64 * 2.5).collect();
        let out: Vec<f64> = loc
            .iter()
            .map(|t| 5.0 * (2.0 * std::f64::consts::PI * t / 100.0).sin())
            .collect();
        let var = vec![0.01; loc.len()];
        gp.infer_sd(&loc, &out, 200, &var, None);
        // a period on from the data, the projection carries the sine on
        let at = [310.0, 320.0];
        let p = gp.predict_projected(&at);
        for (t, v) in at.iter().zip(p) {
            let truth = 5.0 * (2.0 * std::f64::consts::PI * t / 100.0).sin();
            assert!((v - truth).abs() < 0.5, "{t}: {v} vs {truth}");
        }
    }

    #[test]
    fn it_carries_a_linear_trend_on() {
        let mut gp = gp_with(100.0);
        let loc: Vec<f64> = (0..80).map(|i| i as f64 * 5.0).collect();
        let out: Vec<f64> = loc.iter().map(|t| 0.25 * t + 3.0).collect();
        let var = vec![0.01; loc.len()];
        gp.infer_sd(&loc, &out, 200, &var, None);
        let p = gp.predict_projected(&[600.0, 700.0]);
        assert!(((p[1] - p[0]) - 25.0).abs() < 1.0, "{p:?}");
    }

    #[test]
    fn it_keeps_the_points_nearest_the_prediction() {
        let mut gp = gp_with(1000.0);
        let loc: Vec<f64> = (0..50).map(|i| i as f64).collect();
        let out = vec![0.0; 50];
        let var = vec![1.0; 50];
        gp.infer_sd(&loc, &out, 10, &var, Some(100.0));
        let mut kept = gp.data_loc.clone();
        kept.sort_by(f64::total_cmp);
        assert_eq!(kept, (40..50).map(|i| i as f64).collect::<Vec<_>>());
    }
}
