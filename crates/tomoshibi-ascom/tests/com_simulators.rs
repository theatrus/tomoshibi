// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! The COM path against the ASCOM Platform's camera and telescope
//! simulators. Skipped where they are not installed, as on CI.
#![cfg(windows)]

use std::time::{Duration, Instant};

use tomoshibi::Direction;
use tomoshibi::transform::GuidePulse;
use tomoshibi_ascom::com::{ComBackend, registered};
use tomoshibi_ascom::{AscomCamera, AscomMount, Backend, CameraOptions};
use tomoshibi_runtime::device::{GuideCamera, GuideOutput};

#[test]
fn the_ascom_camera_simulator_takes_frames() {
    if !registered("ASCOM.Simulator.Camera") {
        eprintln!("ASCOM.Simulator.Camera is not installed; skipped");
        return;
    }
    let backend = ComBackend::new("ASCOM.Simulator.Camera").unwrap();
    let mut camera = AscomCamera::new(backend, CameraOptions::default());
    camera.connect().unwrap();
    let p = camera.properties();
    assert!(p.width > 0 && p.height > 0, "{p:?}");
    let frame = camera.capture(100, 5000).unwrap();
    assert_eq!((frame.width(), frame.height()), (p.width, p.height));
    let lit = frame.data().iter().filter(|p| **p > 0).count();
    assert!(lit > 0, "the simulator's frame is blank");
    camera.disconnect();
}

#[test]
fn the_ascom_telescope_simulator_pulse_guides() {
    if !registered("ASCOM.Simulator.Telescope") {
        eprintln!("ASCOM.Simulator.Telescope is not installed; skipped");
        return;
    }
    let backend = ComBackend::new("ASCOM.Simulator.Telescope").unwrap();
    let mut mount = AscomMount::new(backend);
    mount.connect().unwrap();
    // The simulator may start parked; guiding needs it unparked and tracking.
    let b = mount.backend_mut();
    if b.get("AtPark").and_then(|v| v.as_bool()).unwrap_or(false) {
        b.call("Unpark", &[]).unwrap();
    }
    b.put("Tracking", tomoshibi_ascom::Arg::Bool(true)).unwrap();
    for direction in [Direction::North, Direction::East] {
        let started = Instant::now();
        mount
            .pulse(
                GuidePulse {
                    direction,
                    duration_ms: 200,
                },
                3000,
            )
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(200));
    }
    let r = mount.report().unwrap();
    assert!(
        r.pointing.declination.is_some() && r.coordinates.is_some(),
        "{r:?}"
    );
    assert!(r.guide_speeds.is_some(), "{r:?}");
    mount.disconnect();
}

#[test]
fn unknown_prog_ids_are_reported() {
    assert!(!registered("Tomoshibi.Not.A.Driver"));
    assert!(ComBackend::new("Tomoshibi.Not.A.Driver").is_err());
}
