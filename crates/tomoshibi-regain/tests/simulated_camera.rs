// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! The adapter against regain's simulated camera, through a real worker
//! process. No hardware is opened.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tomoshibi::profile::RigProfile;
use tomoshibi_regain::{RegainCamera, RegainSettings, list_cameras};
use tomoshibi_runtime::clock::SystemClock;
use tomoshibi_runtime::device::{DeviceError, GuideCamera};
use tomoshibi_runtime::{
    AppState, Command, Event, ExposureSetting, Reply, Runner, Session, SessionConfig, StubOutput,
};

fn settings() -> RegainSettings {
    let worker = PathBuf::from(env!("CARGO_BIN_EXE_regain-device"));
    let mut s = RegainSettings::new(worker.parent().unwrap().to_path_buf());
    s.simulate = true;
    s.sdk = Path::new("unused").into();
    s
}

fn camera(s: RegainSettings) -> RegainCamera {
    RegainCamera::new(s, Arc::new(|_, _, _| {})).unwrap()
}

#[test]
fn the_simulated_camera_is_listed_opened_and_captured() {
    let found = list_cameras(&settings()).unwrap();
    assert!(
        found.iter().any(|c| c.model == "ZWO Simulated"),
        "{found:?}"
    );

    let mut cam = camera(settings());
    assert!(!cam.is_connected());
    assert_eq!(
        cam.capture(10, 1000).unwrap_err(),
        DeviceError::NotConnected
    );
    cam.connect().unwrap();
    let p = cam.properties();
    assert_eq!(p.name, "ZWO Simulated");
    assert_eq!((p.width, p.height), (960, 640));
    assert_eq!(p.pixel_size_um, Some(3.76));
    assert!(cam.is_colour());
    for _ in 0..2 {
        let f = cam.capture(50, 15_000).unwrap();
        assert_eq!((f.width(), f.height()), (960, 640));
    }
    cam.set_shutter_closed(true);
    cam.capture(50, 15_000).unwrap();
    cam.disconnect();
    assert!(!cam.is_connected());
    // a reconnect opens a fresh worker
    cam.connect().unwrap();
    cam.capture(50, 15_000).unwrap();
}

#[test]
fn a_named_camera_that_is_not_there_fails_to_connect() {
    let mut s = settings();
    s.model = Some("ZWO ASI000 Missing".into());
    let mut cam = camera(s);
    assert!(matches!(cam.connect(), Err(DeviceError::Failed(_))));
    assert!(!cam.is_connected());
}

#[test]
fn a_session_loops_on_the_simulated_camera_with_the_stub_mount() {
    let mut profile = RigProfile {
        name: "regain".into(),
        focal_length_mm: 240,
        ..RigProfile::default()
    };
    profile.pixel_size_um = 0.0;
    let session = Session::new(
        SessionConfig::new(profile),
        Box::new(camera(settings())),
        Box::new(StubOutput::new()),
        Arc::new(SystemClock::default()),
    );
    let runner = Runner::spawn(session, Arc::new(SystemClock::default()));
    let handle = runner.handle();
    let events = handle.subscribe().unwrap();
    handle.call(Command::Connect).unwrap();
    handle
        .call(Command::SetExposure(ExposureSetting::Fixed(100)))
        .unwrap();
    handle.call(Command::Loop).unwrap();
    let mut frames = 0;
    while frames < 3 {
        let rec = events
            .recv_timeout(Duration::from_secs(30))
            .expect("no frames from the simulated camera");
        if let Event::LoopingExposures { .. } = rec.event {
            frames += 1;
        }
    }
    let Reply::Status(status) = handle.call(Command::Status).unwrap() else {
        panic!("no status");
    };
    assert_eq!(status.app_state, AppState::Looping);
    assert_eq!(status.camera_frame_size, Some((960, 640)));
    // the profile took the camera's pixel size: 3.76 um at 240 mm
    let scale = status.pixel_scale.unwrap();
    assert!((scale - 3.23).abs() < 0.01, "{scale}");
    handle.call(Command::StopCapture).unwrap();
    runner.shutdown();
}
