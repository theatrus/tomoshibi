//! Synthetic guide camera frames with known star positions.
//!
//! A [`Scene`] describes a frame: its size, background, noise, stars and
//! hot pixels. [`Scene::render`] draws it as 16-bit pixels. The same scene
//! and seed always give the same pixels, so a test can state the true
//! position of every star and check a measurement against it.
//!
//! Positions follow the guider's convention: `(3.0, 5.0)` is the centre of
//! pixel `(3, 5)`.
//!
//! [`mount::SyntheticMount`] moves the star as a mount would, under guide
//! pulses, drift, periodic error and seeing.
//!
//! This crate is original work and contains no PHD2 code.

pub mod mount;

/// A seeded random number generator (xoshiro256**).
#[derive(Clone, Debug)]
pub struct Rng {
    s: [u64; 4],
    spare: Option<f64>,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        // splitmix64 spreads the seed over the state
        let mut z = seed;
        let mut next = || {
            z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut x = z;
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            x ^ (x >> 31)
        };
        Self {
            s: [next(), next(), next(), next()],
            spare: None,
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        let result = self.s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        result
    }

    /// Uniform in `[0, 1)`.
    pub fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Normal with mean 0 and standard deviation 1.
    pub fn gaussian(&mut self) -> f64 {
        if let Some(v) = self.spare.take() {
            return v;
        }
        // Box-Muller; 1 - u keeps the logarithm's argument above zero
        let u1 = 1.0 - self.uniform();
        let u2 = self.uniform();
        let r = (-2.0 * u1.ln()).sqrt();
        let theta = std::f64::consts::TAU * u2;
        self.spare = Some(r * theta.sin());
        r * theta.cos()
    }
}

/// A star with a round Gaussian profile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StarSpec {
    /// True position in pixels.
    pub x: f64,
    pub y: f64,
    /// Total signal over the whole star, in ADU.
    pub flux: f64,
    /// Width of the profile as a standard deviation, in pixels. The full
    /// width at half maximum is 2.355 times this.
    pub sigma: f64,
}

/// A pixel that reads a fixed value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotPixel {
    pub x: usize,
    pub y: usize,
    pub value: u16,
}

/// A synthetic guide frame.
#[derive(Clone, Debug)]
pub struct Scene {
    pub width: usize,
    pub height: usize,
    /// Background level in ADU.
    pub background: f64,
    /// Read noise as a standard deviation, in ADU.
    pub read_noise: f64,
    /// Camera gain in electrons per ADU, which sets the shot noise. Zero
    /// turns shot noise off.
    pub gain: f64,
    /// Pixels above this level are clipped to it.
    pub saturation: u16,
    pub stars: Vec<StarSpec>,
    pub hot_pixels: Vec<HotPixel>,
}

impl Scene {
    /// A frame with a flat background and no noise, stars or hot pixels.
    pub fn new(width: usize, height: usize, background: f64) -> Self {
        Self {
            width,
            height,
            background,
            read_noise: 0.0,
            gain: 0.0,
            saturation: u16::MAX,
            stars: Vec::new(),
            hot_pixels: Vec::new(),
        }
    }

    pub fn with_star(mut self, star: StarSpec) -> Self {
        self.stars.push(star);
        self
    }

    pub fn with_hot_pixel(mut self, x: usize, y: usize, value: u16) -> Self {
        self.hot_pixels.push(HotPixel { x, y, value });
        self
    }

    /// Sets the read noise in ADU and the gain in electrons per ADU.
    pub fn with_noise(mut self, read_noise: f64, gain: f64) -> Self {
        self.read_noise = read_noise;
        self.gain = gain;
        self
    }

    pub fn with_saturation(mut self, saturation: u16) -> Self {
        self.saturation = saturation;
        self
    }

    /// Draws the frame in row order. The seed selects the noise.
    pub fn render(&self, seed: u64) -> Vec<u16> {
        let mut signal = vec![self.background; self.width * self.height];

        for star in &self.stars {
            self.add_star(&mut signal, star);
        }

        let mut rng = Rng::new(seed);
        let mut out = Vec::with_capacity(signal.len());
        for &level in &signal {
            let mut v = level;
            if self.gain > 0.0 {
                // shot noise: the variance in ADU is the level over the gain
                v += (level.max(0.0) / self.gain).sqrt() * rng.gaussian();
            }
            if self.read_noise > 0.0 {
                v += self.read_noise * rng.gaussian();
            }
            let clipped = v.round().clamp(0.0, f64::from(self.saturation));
            out.push(clipped as u16);
        }

        for hot in &self.hot_pixels {
            if hot.x < self.width && hot.y < self.height {
                out[hot.y * self.width + hot.x] = hot.value;
            }
        }

        out
    }

    /// Adds one star, integrating its profile over each pixel.
    fn add_star(&self, signal: &mut [f64], star: &StarSpec) {
        if star.sigma <= 0.0 || star.flux <= 0.0 {
            return;
        }
        let reach = (6.0 * star.sigma).ceil() + 1.0;
        let x0 = ((star.x - reach).floor().max(0.0)) as usize;
        let y0 = ((star.y - reach).floor().max(0.0)) as usize;
        let x1 = ((star.x + reach).ceil().max(0.0) as usize).min(self.width.saturating_sub(1));
        let y1 = ((star.y + reach).ceil().max(0.0) as usize).min(self.height.saturating_sub(1));
        if self.width == 0 || self.height == 0 || x0 > x1 || y0 > y1 {
            return;
        }

        let scale = 1.0 / (star.sigma * std::f64::consts::SQRT_2);
        // the share of the star's light that falls between a - 0.5 and
        // a + 0.5 along one axis
        let share = |pixel: usize, centre: f64| {
            let lo = (pixel as f64 - 0.5 - centre) * scale;
            let hi = (pixel as f64 + 0.5 - centre) * scale;
            0.5 * (erf(hi) - erf(lo))
        };

        for y in y0..=y1 {
            let fy = share(y, star.y);
            for x in x0..=x1 {
                signal[y * self.width + x] += star.flux * share(x, star.x) * fy;
            }
        }
    }
}

/// The error function, to about 1.2e-7.
///
/// This is the Chebyshev fit to the complementary error function given in
/// Numerical Recipes, section 6.2.
pub fn erf(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let poly = -z * z - 1.265_512_23
        + t * (1.000_023_68
            + t * (0.374_091_96
                + t * (0.096_784_18
                    + t * (-0.186_288_06
                        + t * (0.278_868_07
                            + t * (-1.135_203_98
                                + t * (1.488_515_87 + t * (-0.822_152_23 + t * 0.170_872_77))))))));
    let erfc = t * poly.exp();
    if x >= 0.0 { 1.0 - erfc } else { erfc - 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn erf_matches_known_values() {
        assert!(erf(0.0).abs() < 2e-7);
        assert!((erf(0.5) - 0.520_499_877_8).abs() < 2e-7);
        assert!((erf(1.0) - 0.842_700_792_9).abs() < 2e-7);
        assert!((erf(-1.0) + 0.842_700_792_9).abs() < 2e-7);
        assert!((erf(3.0) - 0.999_977_909_5).abs() < 2e-7);
    }

    #[test]
    fn the_same_seed_gives_the_same_frame() {
        let scene = Scene::new(32, 32, 100.0)
            .with_noise(3.0, 1.0)
            .with_star(StarSpec {
                x: 16.2,
                y: 15.7,
                flux: 20_000.0,
                sigma: 1.5,
            });
        assert_eq!(scene.render(7), scene.render(7));
        assert_ne!(scene.render(7), scene.render(8));
    }

    #[test]
    fn a_star_keeps_its_flux_and_centre() {
        let star = StarSpec {
            x: 20.3,
            y: 18.6,
            flux: 50_000.0,
            sigma: 1.8,
        };
        let scene = Scene::new(40, 40, 0.0).with_star(star);
        let mut signal = vec![0.0; 40 * 40];
        scene.add_star(&mut signal, &star);

        let total: f64 = signal.iter().sum();
        let mut cx = 0.0;
        let mut cy = 0.0;
        for y in 0..40 {
            for x in 0..40 {
                cx += x as f64 * signal[y * 40 + x];
                cy += y as f64 * signal[y * 40 + x];
            }
        }
        assert!((total - star.flux).abs() / star.flux < 1e-4);
        assert!((cx / total - star.x).abs() < 1e-4);
        assert!((cy / total - star.y).abs() < 1e-4);
    }

    #[test]
    fn noise_has_the_stated_spread() {
        let scene = Scene::new(200, 200, 1000.0).with_noise(5.0, 0.0);
        let px = scene.render(1);
        let n = px.len() as f64;
        let mean = px.iter().map(|&p| f64::from(p)).sum::<f64>() / n;
        let var = px
            .iter()
            .map(|&p| (f64::from(p) - mean).powi(2))
            .sum::<f64>()
            / n;
        assert!((mean - 1000.0).abs() < 0.2);
        assert!((var.sqrt() - 5.0).abs() < 0.2);
    }

    #[test]
    fn hot_pixels_and_saturation_are_applied() {
        let scene = Scene::new(16, 16, 100.0)
            .with_saturation(4000)
            .with_star(StarSpec {
                x: 8.0,
                y: 8.0,
                flux: 1_000_000.0,
                sigma: 1.5,
            })
            .with_hot_pixel(2, 3, 60_000);
        let px = scene.render(0);
        assert_eq!(px[3 * 16 + 2], 60_000);
        assert_eq!(px[8 * 16 + 8], 4000);
    }
}
