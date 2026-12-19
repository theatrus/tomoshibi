//! A synthetic equatorial mount for testing calibration and guiding.
//!
//! A [`SyntheticMount`] keeps the scope's pointing offset on each axis,
//! moves it with guide pulses, and lets it wander with drift, periodic
//! error and seeing. [`SyntheticMount::star_offset`] gives the star's
//! displacement on the guide camera, so a test can place the star in a
//! [`Scene`](crate::Scene), render a frame, and hand it to the guider.
//!
//! Time is virtual: it moves only when a pulse is sent or
//! [`SyntheticMount::wait`] is called, so a run is the same every time.
//!
//! The sign conventions match the guiders this crate tests: a West pulse
//! moves the star along the camera angle, a North pulse moves it a
//! quarter turn further on, and on the West side of the pier the camera
//! is turned half a turn.
//!
//! Original work; the list of effects follows what PHD2's simulator
//! models, but no code is taken from it.

use crate::Rng;

/// A guide pulse direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuideDirection {
    North,
    South,
    East,
    West,
}

/// Which side of the pier the mount is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    East,
    West,
}

/// How the synthetic mount behaves. Angles are in degrees, distances on
/// the sky in arc-seconds, times in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MountParams {
    /// Guide speed in arc-seconds per second. 7.5 is half sidereal.
    pub guide_rate: f64,
    /// Arc-seconds per guide camera pixel.
    pub image_scale: f64,
    /// Angle of the RA axis on the camera, on the East side of the pier.
    pub camera_angle: f64,
    /// Where the Dec axis is from a quarter turn past RA. Zero for
    /// perpendicular axes.
    pub dec_skew: f64,
    /// Declination, which slows RA guide moves by its cosine.
    pub declination: f64,
    pub side: Side,
    /// Whether North and South swap on the West side of the pier, as on
    /// most German mounts.
    pub reverse_dec_on_west: bool,
    /// Pulses move the axis the other way: a reversed guide cable.
    pub ra_reversed: bool,
    pub dec_reversed: bool,
    /// Scales the Dec guide speed. Zero gives a dead Dec axis.
    pub dec_rate_factor: f64,
    /// Slack in the Dec gears that a reversal must take up.
    pub dec_backlash: f64,
    /// Steady drift, in arc-seconds per second.
    pub ra_drift: f64,
    pub dec_drift: f64,
    /// Periodic error in RA: amplitude (half the peak to peak) and period.
    pub pe_amplitude: f64,
    pub pe_period: f64,
    /// Seeing, as the standard deviation of the star's wander on each
    /// axis.
    pub seeing: f64,
}

impl Default for MountParams {
    /// A well-behaved mount with no drift, periodic error, seeing or
    /// backlash.
    fn default() -> Self {
        Self {
            guide_rate: 7.5,
            image_scale: 1.5,
            camera_angle: 0.0,
            dec_skew: 0.0,
            declination: 0.0,
            side: Side::East,
            reverse_dec_on_west: true,
            ra_reversed: false,
            dec_reversed: false,
            dec_rate_factor: 1.0,
            dec_backlash: 0.0,
            ra_drift: 0.0,
            dec_drift: 0.0,
            pe_amplitude: 0.0,
            pe_period: 480.0,
            seeing: 0.0,
        }
    }
}

/// Gear slack: the output follows the input only once the input has
/// moved through the slack.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Slack {
    input: f64,
    output: f64,
    slack: f64,
}

impl Slack {
    fn new(slack: f64) -> Self {
        // start in the middle of the slack, so either direction takes up
        // half of it first
        Self {
            input: 0.0,
            output: 0.0,
            slack,
        }
    }

    fn drive(&mut self, by: f64) {
        self.input += by;
        let half = self.slack / 2.0;
        if self.input > self.output + half {
            self.output = self.input - half;
        } else if self.input < self.output - half {
            self.output = self.input + half;
        }
    }
}

/// A synthetic mount.
#[derive(Clone, Debug)]
pub struct SyntheticMount {
    params: MountParams,
    time_ms: u64,
    /// Guide moves so far, in arc-seconds on the sky.
    ra_guided: f64,
    dec: Slack,
    rng: Rng,
}

impl SyntheticMount {
    pub fn new(params: MountParams, seed: u64) -> Self {
        Self {
            params,
            time_ms: 0,
            ra_guided: 0.0,
            dec: Slack::new(params.dec_backlash),
            rng: Rng::new(seed),
        }
    }

    pub fn params(&self) -> &MountParams {
        &self.params
    }

    /// Virtual time in milliseconds.
    pub fn time_ms(&self) -> u64 {
        self.time_ms
    }

    /// Lets time pass without a pulse, as during an exposure.
    pub fn wait(&mut self, ms: u64) {
        self.time_ms += ms;
    }

    /// Sends a guide pulse. Time passes for its length.
    pub fn pulse(&mut self, direction: GuideDirection, ms: u32) {
        let p = &self.params;
        let seconds = f64::from(ms) / 1000.0;
        let mut direction = direction;
        if p.side == Side::West && p.reverse_dec_on_west {
            direction = match direction {
                GuideDirection::North => GuideDirection::South,
                GuideDirection::South => GuideDirection::North,
                d => d,
            };
        }
        let ra_move = p.guide_rate * seconds * p.declination.to_radians().cos();
        let ra_sign = if p.ra_reversed { -1.0 } else { 1.0 };
        let dec_move = p.guide_rate * p.dec_rate_factor * seconds;
        let dec_sign = if p.dec_reversed { -1.0 } else { 1.0 };
        match direction {
            GuideDirection::West => self.ra_guided += ra_sign * ra_move,
            GuideDirection::East => self.ra_guided -= ra_sign * ra_move,
            GuideDirection::North => self.dec.drive(dec_sign * dec_move),
            GuideDirection::South => self.dec.drive(-dec_sign * dec_move),
        }
        self.time_ms += u64::from(ms);
    }

    /// Moves the mount to the other side of the pier, as a meridian flip.
    pub fn flip(&mut self) {
        self.params.side = match self.params.side {
            Side::East => Side::West,
            Side::West => Side::East,
        };
    }

    fn seconds(&self) -> f64 {
        self.time_ms as f64 / 1000.0
    }

    /// The scope's offset on each axis in arc-seconds, without seeing:
    /// RA positive West, Dec positive North.
    pub fn sky_offset(&self) -> (f64, f64) {
        let p = &self.params;
        let t = self.seconds();
        let pe = if p.pe_period > 0.0 {
            p.pe_amplitude * (std::f64::consts::TAU * t / p.pe_period).sin()
        } else {
            0.0
        };
        (
            self.ra_guided + p.ra_drift * t + pe,
            self.dec.output + p.dec_drift * t,
        )
    }

    /// Where RA and Dec point, from the guide moves alone: RA in hours
    /// from `ra0` (West moves lower it), Dec in degrees from `dec0`.
    pub fn coordinates(&self, ra0: f64, dec0: f64) -> (f64, f64) {
        let p = &self.params;
        let cos_dec = p.declination.to_radians().cos().max(1e-6);
        // ra_guided is a move on the sky; in RA it is larger by 1/cos(dec)
        let ra = ra0 - self.ra_guided / cos_dec / (15.0 * 3600.0);
        let dec = dec0 + self.dec.output / 3600.0;
        (ra, dec)
    }

    /// The star's displacement on the camera in pixels, without seeing.
    pub fn true_offset(&self) -> (f64, f64) {
        let p = &self.params;
        let (ra, dec) = self.sky_offset();
        let mut theta = p.camera_angle.to_radians();
        if p.side == Side::West {
            theta += std::f64::consts::PI;
        }
        let phi = theta + std::f64::consts::FRAC_PI_2 + p.dec_skew.to_radians();
        let ra_px = ra / p.image_scale;
        let dec_px = dec / p.image_scale;
        (
            ra_px * theta.cos() + dec_px * phi.cos(),
            ra_px * theta.sin() + dec_px * phi.sin(),
        )
    }

    /// The star's displacement on the camera in pixels, with seeing drawn
    /// afresh for each call.
    pub fn star_offset(&mut self) -> (f64, f64) {
        let (x, y) = self.true_offset();
        let s = self.params.seeing / self.params.image_scale;
        if s > 0.0 {
            (x + s * self.rng.gaussian(), y + s * self.rng.gaussian())
        } else {
            (x, y)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9
    }

    #[test]
    fn pulses_move_along_the_camera_angle() {
        let p = MountParams {
            camera_angle: 90.0,
            ..MountParams::default()
        };
        let mut m = SyntheticMount::new(p, 1);
        // 1 s at 7.5"/s over 1.5"/px is 5 px
        m.pulse(GuideDirection::West, 1000);
        assert!(close(m.true_offset(), (0.0, 5.0)));
        m.pulse(GuideDirection::North, 1000);
        assert!(close(m.true_offset(), (-5.0, 5.0)));
        m.pulse(GuideDirection::East, 1000);
        m.pulse(GuideDirection::South, 1000);
        assert!(close(m.true_offset(), (0.0, 0.0)));
        assert_eq!(m.time_ms(), 4000);
    }

    #[test]
    fn ra_moves_shrink_with_declination() {
        let p = MountParams {
            declination: 60.0,
            ..MountParams::default()
        };
        let mut m = SyntheticMount::new(p, 1);
        m.pulse(GuideDirection::West, 1000);
        assert!((m.true_offset().0 - 2.5).abs() < 1e-9);
    }

    #[test]
    fn backlash_eats_the_first_move_after_a_reversal() {
        let p = MountParams {
            dec_backlash: 6.0,
            ..MountParams::default()
        };
        let mut m = SyntheticMount::new(p, 1);
        // half the slack is taken up first: 7.5" in, 4.5" out
        m.pulse(GuideDirection::North, 1000);
        assert!((m.sky_offset().1 - 4.5).abs() < 1e-9);
        // reversing takes up all 6" before moving
        m.pulse(GuideDirection::South, 1000);
        assert!((m.sky_offset().1 - 3.0).abs() < 1e-9);
        m.pulse(GuideDirection::South, 1000);
        assert!((m.sky_offset().1 + 4.5).abs() < 1e-9);
    }

    #[test]
    fn the_west_side_turns_the_camera_and_reverses_dec() {
        let p = MountParams {
            side: Side::West,
            ..MountParams::default()
        };
        let mut m = SyntheticMount::new(p, 1);
        m.pulse(GuideDirection::West, 1000);
        assert!(close(m.true_offset(), (-5.0, 0.0)));
        m.pulse(GuideDirection::North, 1000);
        // reversed Dec, turned camera: back to the East side's direction
        assert!(close(m.true_offset(), (-5.0, 5.0)));
    }

    #[test]
    fn drift_and_periodic_error_follow_time() {
        let p = MountParams {
            ra_drift: 0.5,
            dec_drift: -0.25,
            pe_amplitude: 3.0,
            pe_period: 40.0,
            ..MountParams::default()
        };
        let mut m = SyntheticMount::new(p, 1);
        m.wait(10_000);
        let (ra, dec) = m.sky_offset();
        assert!((ra - (5.0 + 3.0)).abs() < 1e-9);
        assert!((dec + 2.5).abs() < 1e-9);
    }

    #[test]
    fn coordinates_follow_guide_moves() {
        let mut m = SyntheticMount::new(MountParams::default(), 1);
        m.pulse(GuideDirection::West, 2000);
        m.pulse(GuideDirection::North, 2000);
        let (ra, dec) = m.coordinates(5.0, 20.0);
        assert!(ra < 5.0);
        assert!((dec - (20.0 + 15.0 / 3600.0)).abs() < 1e-12);
    }

    #[test]
    fn seeing_is_seeded() {
        let p = MountParams {
            seeing: 1.0,
            ..MountParams::default()
        };
        let mut a = SyntheticMount::new(p, 7);
        let mut b = SyntheticMount::new(p, 7);
        assert_eq!(a.star_offset(), b.star_offset());
        assert_ne!(a.star_offset(), (0.0, 0.0));
    }
}
