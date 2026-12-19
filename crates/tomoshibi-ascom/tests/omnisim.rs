// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! The Alpaca path against ASCOM's OmniSimulator, found by discovery.
//! Run with `cargo test -p tomoshibi-ascom --test omnisim -- --ignored`
//! while the OmniSimulator is running.

use std::time::Duration;

use tomoshibi::Direction;
use tomoshibi::transform::GuidePulse;
use tomoshibi_ascom::alpaca::{AlpacaBackend, discover};
use tomoshibi_ascom::{AscomCamera, AscomMount, Backend, CameraOptions};
use tomoshibi_runtime::device::{GuideCamera, GuideOutput};

#[test]
#[ignore = "needs the ASCOM OmniSimulator running"]
fn omnisim_camera_and_telescope_over_alpaca() {
    let found = discover(Duration::from_secs(2)).unwrap();
    let find = |kind: &str| {
        found
            .iter()
            .find(|d| d.device_type.eq_ignore_ascii_case(kind))
            .unwrap_or_else(|| panic!("no Alpaca {kind} found in {found:?}"))
            .clone()
    };
    let cam = find("Camera");
    let mut camera = AscomCamera::new(
        AlpacaBackend::new(&cam.address, "camera", cam.number).unwrap(),
        CameraOptions::default(),
    );
    camera.connect().unwrap();
    let p = camera.properties();
    let frame = camera.capture(200, 10000).unwrap();
    assert_eq!((frame.width(), frame.height()), (p.width, p.height));
    assert!(frame.data().iter().any(|v| *v > 0));
    camera.disconnect();

    let scope = find("Telescope");
    let mut mount =
        AscomMount::new(AlpacaBackend::new(&scope.address, "telescope", scope.number).unwrap());
    mount.connect().unwrap();
    let b = mount.backend_mut();
    if b.get("AtPark").and_then(|v| v.as_bool()).unwrap_or(false) {
        b.call("Unpark", &[]).unwrap();
    }
    b.put("Tracking", tomoshibi_ascom::Arg::Bool(true)).unwrap();
    mount
        .pulse(
            GuidePulse {
                direction: Direction::South,
                duration_ms: 250,
            },
            3000,
        )
        .unwrap();
    assert!(mount.report().unwrap().coordinates.is_some());
    mount.disconnect();
}
