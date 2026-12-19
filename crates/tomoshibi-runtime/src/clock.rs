// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! Time for the runtime: a steady clock for the guider, wall time for logs
//! and events, and waiting between frames.
//!
//! The runtime reads no clock of its own. [`SystemClock`] is the real one;
//! the synthetic rig's clock lets a whole session run in moments.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::command::Request;

pub trait Clock: Send + Sync {
    /// Milliseconds on a steady clock.
    fn now_ms(&self) -> u64;
    /// Seconds since the Unix epoch.
    fn unix_time(&self) -> f64;
    /// The time as written in guide logs.
    fn timestamp(&self) -> String {
        format_utc(self.unix_time())
    }
    /// Waits up to `ms` for a message. A simulated clock lets the time
    /// pass at once.
    fn wait_for(&self, ms: u64, rx: &Receiver<Request>) -> Result<Request, RecvTimeoutError>;
}

/// The computer's clocks.
#[derive(Clone, Copy, Debug)]
pub struct SystemClock {
    start: Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn unix_time(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }

    fn wait_for(&self, ms: u64, rx: &Receiver<Request>) -> Result<Request, RecvTimeoutError> {
        rx.recv_timeout(Duration::from_millis(ms))
    }
}

/// Unix time as `YYYY-MM-DD HH:MM:SS` in UTC.
pub fn format_utc(unix_time: f64) -> String {
    let secs = unix_time.max(0.0).floor() as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's days-to-civil
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc() {
        assert_eq!(format_utc(0.0), "1970-01-01 00:00:00");
        assert_eq!(format_utc(951_782_400.0), "2000-02-29 00:00:00");
        assert_eq!(format_utc(1_797_637_445.9), "2026-12-18 23:44:05");
    }
}
