//! The device watchdog, on the computer's clock, with drivers that hang.

use std::thread;
use std::time::{Duration, Instant};

use tomoshibi::transform::GuidePulse;
use tomoshibi::{Direction, GuideFrame};
use tomoshibi_runtime::device::{CameraProperties, DeviceError, GuideCamera, GuideOutput};
use tomoshibi_runtime::watchdog::{WatchedCamera, WatchedOutput};

/// A camera whose captures take `hang` to return.
struct SlowCamera {
    hang: Duration,
    connected: bool,
}

impl GuideCamera for SlowCamera {
    fn connect(&mut self) -> Result<(), DeviceError> {
        self.connected = true;
        Ok(())
    }
    fn disconnect(&mut self) {
        self.connected = false;
    }
    fn is_connected(&self) -> bool {
        self.connected
    }
    fn properties(&self) -> CameraProperties {
        CameraProperties {
            name: "slow".into(),
            width: 8,
            height: 8,
            pixel_size_um: None,
            gain: None,
            has_shutter: false,
        }
    }
    fn capture(&mut self, _exposure_ms: u32, _timeout_ms: u32) -> Result<GuideFrame, DeviceError> {
        thread::sleep(self.hang);
        Ok(GuideFrame::new(8, 8, vec![100; 64]).unwrap())
    }
}

struct StuckOutput;

impl GuideOutput for StuckOutput {
    fn name(&self) -> String {
        "stuck".into()
    }
    fn connect(&mut self) -> Result<(), DeviceError> {
        Ok(())
    }
    fn disconnect(&mut self) {}
    fn is_connected(&self) -> bool {
        true
    }
    fn pulse(&mut self, _pulse: GuidePulse, _timeout_ms: u32) -> Result<(), DeviceError> {
        thread::sleep(Duration::from_millis(1500));
        Ok(())
    }
}

#[test]
fn a_capture_that_hangs_is_given_up_on() {
    let mut camera = WatchedCamera::new(
        SlowCamera {
            hang: Duration::from_millis(1500),
            connected: false,
        },
        Duration::from_millis(300),
    );
    camera.connect().unwrap();
    let t = Instant::now();
    assert_eq!(camera.capture(50, 100).unwrap_err(), DeviceError::Timeout);
    let waited = t.elapsed();
    assert!(
        waited >= Duration::from_millis(150) && waited < Duration::from_millis(1000),
        "{waited:?}"
    );
    // the reconnect queues behind the stuck capture, and times out too
    camera.disconnect();
    assert_eq!(camera.connect().unwrap_err(), DeviceError::Timeout);
    // once the stuck call is over, the camera answers again
    thread::sleep(Duration::from_millis(1500));
    camera.connect().unwrap();
}

#[test]
fn a_quick_capture_comes_through() {
    let mut camera = WatchedCamera::new(
        SlowCamera {
            hang: Duration::from_millis(10),
            connected: false,
        },
        Duration::from_millis(500),
    );
    camera.connect().unwrap();
    assert!(camera.is_connected());
    assert_eq!(camera.capture(50, 200).unwrap().width(), 8);
}

#[test]
fn a_pulse_that_hangs_is_given_up_on() {
    let mut output = WatchedOutput::new(StuckOutput, Duration::from_millis(300));
    let pulse = GuidePulse {
        direction: Direction::East,
        duration_ms: 100,
    };
    let t = Instant::now();
    assert_eq!(output.pulse(pulse, 300).unwrap_err(), DeviceError::Timeout);
    assert!(t.elapsed() < Duration::from_millis(1000));
}
