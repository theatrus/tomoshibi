// Ported from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// contributions/MPI_IS_gaussian_process/tools/math_tools.cpp
// (compute_spectrum, hamming_window, stdandard_deviation), at commit
// 9174a18. The LDLT solver follows the algorithm of Eigen's LDLT, which
// that code uses, and the FFT stands in for Eigen's FFT.
//
// math_tools.cpp:
// Copyright 2014-2017, Max Planck Society.
// All rights reserved.
// Authors: Edgar D. Klenske, Stephan Wenninger, Raffi Enficiaud.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/MPI-IS-GP.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! Linear algebra and spectral tools for the Gaussian process.
//!
//! PHD2 uses Eigen. These are the few pieces the Gaussian process needs,
//! written out: a dense matrix, Eigen's pivoted LDLT, a radix-2 FFT, and
//! the spectrum and window of PHD2's `math_tools`.

/// A dense row-major matrix.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Matrix {
    pub rows: usize,
    pub cols: usize,
    pub data: Vec<f64>,
}

impl Matrix {
    pub fn zeros(rows: usize, cols: usize) -> Self {
        Self {
            rows,
            cols,
            data: vec![0.0; rows * cols],
        }
    }

    pub fn from_fn(rows: usize, cols: usize, mut f: impl FnMut(usize, usize) -> f64) -> Self {
        let mut data = Vec::with_capacity(rows * cols);
        for r in 0..rows {
            for c in 0..cols {
                data.push(f(r, c));
            }
        }
        Self { rows, cols, data }
    }

    #[inline]
    pub fn get(&self, r: usize, c: usize) -> f64 {
        self.data[r * self.cols + c]
    }

    #[inline]
    pub fn set(&mut self, r: usize, c: usize, v: f64) {
        self.data[r * self.cols + c] = v;
    }

    /// `self * v`.
    pub fn mul_vec(&self, v: &[f64]) -> Vec<f64> {
        debug_assert_eq!(v.len(), self.cols);
        (0..self.rows)
            .map(|r| {
                let row = &self.data[r * self.cols..(r + 1) * self.cols];
                row.iter().zip(v).map(|(a, b)| a * b).sum()
            })
            .collect()
    }

    /// `self * other`.
    pub fn mul(&self, other: &Matrix) -> Matrix {
        debug_assert_eq!(self.cols, other.rows);
        let mut out = Matrix::zeros(self.rows, other.cols);
        for r in 0..self.rows {
            for k in 0..self.cols {
                let a = self.get(r, k);
                if a == 0.0 {
                    continue;
                }
                for c in 0..other.cols {
                    out.data[r * other.cols + c] += a * other.get(k, c);
                }
            }
        }
        out
    }

    pub fn transpose(&self) -> Matrix {
        Matrix::from_fn(self.cols, self.rows, |r, c| self.get(c, r))
    }

    pub fn column(&self, c: usize) -> Vec<f64> {
        (0..self.rows).map(|r| self.get(r, c)).collect()
    }
}

/// Eigen's LDLT: `P A Pᵀ = L D Lᵀ` with symmetric pivoting, for a
/// symmetric matrix, of which only the lower triangle is read.
#[derive(Clone, Debug)]
pub(crate) struct Ldlt {
    n: usize,
    /// L below the diagonal and D on it.
    lu: Matrix,
    transpositions: Vec<usize>,
}

impl Ldlt {
    /// Eigen's left-looking `ldlt_inplace::unblocked`. Each step pivots on
    /// the largest remaining diagonal entry; as in Eigen, the entries not
    /// yet reached hold the original diagonal, not the Schur complement's.
    pub fn new(a: &Matrix) -> Self {
        assert_eq!(a.rows, a.cols);
        let n = a.rows;
        let mut m = a.clone();
        let mut transpositions: Vec<usize> = (0..n).collect();
        let mut temp = vec![0.0; n];
        for k in 0..n {
            // the largest diagonal entry in the corner, the first if tied
            let mut biggest = k;
            let mut biggest_value = m.get(k, k).abs();
            for i in k + 1..n {
                let v = m.get(i, i).abs();
                if v > biggest_value {
                    biggest = i;
                    biggest_value = v;
                }
            }
            transpositions[k] = biggest;
            if biggest != k {
                // swap within the lower triangle, as Eigen does
                for j in 0..k {
                    let t = m.get(k, j);
                    m.set(k, j, m.get(biggest, j));
                    m.set(biggest, j, t);
                }
                for i in biggest + 1..n {
                    let t = m.get(i, k);
                    m.set(i, k, m.get(i, biggest));
                    m.set(i, biggest, t);
                }
                let t = m.get(k, k);
                m.set(k, k, m.get(biggest, biggest));
                m.set(biggest, biggest, t);
                for i in k + 1..biggest {
                    let t = m.get(i, k);
                    m.set(i, k, m.get(biggest, i));
                    m.set(biggest, i, t);
                }
            }

            let rs = n - k - 1;
            if k > 0 {
                for (j, t) in temp.iter_mut().enumerate().take(k) {
                    *t = m.get(j, j) * m.get(k, j);
                }
                let s: f64 = (0..k).map(|j| m.get(k, j) * temp[j]).sum();
                m.set(k, k, m.get(k, k) - s);
                for i in k + 1..n {
                    let s: f64 = (0..k).map(|j| m.get(i, j) * temp[j]).sum();
                    m.set(i, k, m.get(i, k) - s);
                }
            }

            let akk = m.get(k, k);
            let pivot_is_valid = akk.abs() > 0.0;
            if k == 0 && !pivot_is_valid {
                // an all-zero diagonal: nothing more to do
                for (j, t) in transpositions.iter_mut().enumerate() {
                    *t = j;
                }
                break;
            }
            if rs > 0 && pivot_is_valid {
                for i in k + 1..n {
                    m.set(i, k, m.get(i, k) / akk);
                }
            }
        }
        Self {
            n,
            lu: m,
            transpositions,
        }
    }

    /// Solves `A x = b`. A zero pivot gives a zero component, as with
    /// Eigen's pseudo-inverse of D.
    pub fn solve(&self, b: &[f64]) -> Vec<f64> {
        let n = self.n;
        debug_assert_eq!(b.len(), n);
        let mut x = b.to_vec();
        for (k, &t) in self.transpositions.iter().enumerate().take(n) {
            x.swap(k, t);
        }
        // L y = P b, L unit lower triangular
        for i in 0..n {
            let s: f64 = (0..i).map(|j| self.lu.get(i, j) * x[j]).sum();
            x[i] -= s;
        }
        let tolerance = f64::MIN_POSITIVE;
        for (i, xi) in x.iter_mut().enumerate() {
            let d = self.lu.get(i, i);
            if d.abs() > tolerance {
                *xi /= d;
            } else {
                *xi = 0.0;
            }
        }
        // Lᵀ z = y
        for i in (0..n).rev() {
            let s: f64 = (i + 1..n).map(|j| self.lu.get(j, i) * x[j]).sum();
            x[i] -= s;
        }
        for (k, &t) in self.transpositions.iter().enumerate().take(n).rev() {
            x.swap(k, t);
        }
        x
    }

    /// Solves `A X = B` column by column.
    pub fn solve_matrix(&self, b: &Matrix) -> Matrix {
        let mut out = Matrix::zeros(b.rows, b.cols);
        for c in 0..b.cols {
            let x = self.solve(&b.column(c));
            for (r, v) in x.into_iter().enumerate() {
                out.set(r, c, v);
            }
        }
        out
    }
}

/// An in-place iterative radix-2 FFT of `re` and `im`, whose length must
/// be a power of two. Forward, unscaled, as Eigen's `fwd`.
fn fft_in_place(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    debug_assert!(n.is_power_of_two());
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let angle = -2.0 * std::f64::consts::PI / len as f64;
        let half = len / 2;
        for start in (0..n).step_by(len) {
            for k in 0..half {
                let (s, c) = (angle * k as f64).sin_cos();
                let a = start + k;
                let b = a + half;
                let tr = re[b] * c - im[b] * s;
                let ti = re[b] * s + im[b] * c;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        len <<= 1;
    }
}

/// PHD2's `compute_spectrum`: the power spectrum of `data`, zero-padded to
/// a power of two at least `n` long, without the frequencies below one
/// cycle over the data. Returns the amplitudes and their frequencies in
/// cycles per sample.
pub(crate) fn compute_spectrum(data: &[f64], n: usize) -> (Vec<f64>, Vec<f64>) {
    let n_data = data.len();
    let n = n.max(n_data).max(1).next_power_of_two();
    let mut re = vec![0.0; n];
    let mut im = vec![0.0; n];
    re[..n_data].copy_from_slice(data);
    fft_in_place(&mut re, &mut im);

    let low_index = n.div_ceil(n_data.max(1));
    let count = (n / 2 + 1).saturating_sub(low_index);
    let spectrum = (low_index..low_index + count)
        .map(|i| re[i] * re[i] + im[i] * im[i])
        .collect();
    let frequencies = (low_index..low_index + count)
        .map(|i| i as f64 / n as f64)
        .collect();
    (spectrum, frequencies)
}

/// PHD2's `hamming_window`.
pub(crate) fn hamming_window(n: usize) -> Vec<f64> {
    const ALPHA: f64 = 0.54;
    const BETA: f64 = 0.46;
    (0..n)
        .map(|i| {
            // Eigen's LinSpaced(n, 0, 1); a single point is the end
            let x = if n > 1 {
                i as f64 / (n - 1) as f64
            } else {
                1.0
            };
            ALPHA - BETA * (2.0 * std::f64::consts::PI * x).cos()
        })
        .collect()
}

/// PHD2's `stdandard_deviation`: the sample standard deviation. Only the
/// tests use it, as in PHD2.
#[cfg(test)]
pub(crate) fn standard_deviation(input: &[f64]) -> f64 {
    let n = input.len() as f64;
    let mean = input.iter().sum::<f64>() / n;
    (input.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64, tol: f64) {
        assert!((a - b).abs() < tol, "{a} vs {b}");
    }

    #[test]
    fn ldlt_solves_a_symmetric_system() {
        // a symmetric positive definite matrix whose diagonal makes it
        // pivot
        let a = Matrix::from_fn(4, 4, |r, c| {
            if r == c {
                [2.0, 9.0, 4.0, 7.0][r]
            } else {
                1.0 / (1.0 + r as f64 + c as f64)
            }
        });
        let x_true = [1.0, -2.0, 0.5, 3.0];
        let b = a.mul_vec(&x_true);
        let x = Ldlt::new(&a).solve(&b);
        for (xi, ti) in x.iter().zip(x_true) {
            approx(*xi, ti, 1e-12);
        }
    }

    #[test]
    fn ldlt_solves_an_indefinite_system() {
        let a = Matrix::from_fn(3, 3, |r, c| {
            [[1.0, 2.0, 3.0], [2.0, -4.0, 1.0], [3.0, 1.0, 0.5]][r][c]
        });
        let x_true = [0.25, 1.5, -1.0];
        let b = a.mul_vec(&x_true);
        let x = Ldlt::new(&a).solve(&b);
        for (xi, ti) in x.iter().zip(x_true) {
            approx(*xi, ti, 1e-12);
        }
    }

    #[test]
    fn a_zero_matrix_solves_to_zero() {
        let x = Ldlt::new(&Matrix::zeros(3, 3)).solve(&[1.0, 2.0, 3.0]);
        assert_eq!(x, vec![0.0; 3]);
    }

    #[test]
    fn the_fft_matches_a_direct_transform() {
        let n = 16;
        let data: Vec<f64> = (0..n)
            .map(|i| ((i * 7 % 5) as f64) - 1.5 + 0.1 * i as f64)
            .collect();
        let mut re = data.clone();
        let mut im = vec![0.0; n];
        fft_in_place(&mut re, &mut im);
        for k in 0..n {
            let (mut sr, mut si) = (0.0, 0.0);
            for (t, v) in data.iter().enumerate() {
                let a = -2.0 * std::f64::consts::PI * (k * t) as f64 / n as f64;
                sr += v * a.cos();
                si += v * a.sin();
            }
            approx(re[k], sr, 1e-9);
            approx(im[k], si, 1e-9);
        }
    }

    // math_tools_test.cpp checks the spectrum finds a sine's frequency
    #[test]
    fn the_spectrum_peaks_at_a_sines_frequency() {
        let n = 512;
        let period = 32.0;
        let data: Vec<f64> = (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * i as f64 / period).sin())
            .collect();
        let (amplitudes, frequencies) = compute_spectrum(&data, 4096);
        let peak =
            amplitudes.iter().enumerate().fold(
                0,
                |best, (i, a)| if *a > amplitudes[best] { i } else { best },
            );
        approx(1.0 / frequencies[peak], period, 0.5);
        // nothing below one cycle over the data
        assert!(frequencies[0] >= 1.0 / n as f64);
    }

    #[test]
    fn the_hamming_window_is_symmetric() {
        let w = hamming_window(5);
        approx(w[0], 0.08, 1e-12);
        approx(w[2], 1.0, 1e-12);
        approx(w[4], 0.08, 1e-12);
        approx(w[1], w[3], 1e-12);
    }

    #[test]
    fn standard_deviation_is_the_sample_one() {
        approx(
            standard_deviation(&[1.0, 2.0, 3.0, 4.0]),
            1.290_994_448_7,
            1e-9,
        );
    }
}
