//! Calibrates and guides on synthetic frames for ten minutes, with a
//! dither and a passing cloud, and writes the guide log in PHD2's format,
//! for PHD2 Log Viewer or the `replay_log` example.
//!
//! ```sh
//! cargo run --example synthetic_guide_log -- synthetic_GuideLog.txt
//! ```

#[path = "../tests/common/mod.rs"]
mod common;
use common::*;

use std::fs::File;
use std::process::ExitCode;

use tomoshibi::log_writer::{
    CameraInfo, ExposureInfo, GuideLogWriter, LogSetup, PointingInfo, RotatorPosition,
};
use tomoshibi::transform::Point;

/// The local time for the log, from the frames' clock: the session starts
/// at 21:00.
fn clock(ms: u64) -> String {
    let s = 21 * 3600 + ms / 1000;
    format!(
        "2026-12-18 {:02}:{:02}:{:02}",
        (s / 3600) % 24,
        (s / 60) % 60,
        s % 60
    )
}

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: synthetic_guide_log <output file>");
        return ExitCode::FAILURE;
    };
    let file = match File::create(&path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    match run(file) {
        Ok(()) => {
            println!("wrote {path}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{path}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(file: File) -> std::io::Result<()> {
    let params = MountParams {
        camera_angle: 25.0,
        declination: 30.0,
        ra_drift: 0.02,
        dec_drift: 0.01,
        pe_amplitude: 3.0,
        pe_period: 240.0,
        seeing: 0.8,
        ..MountParams::default()
    };
    let setup = LogSetup {
        profile: "Synthetic".to_string(),
        pixel_scale: params.image_scale,
        focal_length_mm: 500,
        camera: Some(CameraInfo {
            name: "Synthetic camera".to_string(),
            gain: None,
            width: W,
            height: H,
            dark_exposure_ms: None,
            defect_map: false,
            pixel_size_um: Some(3.75),
        }),
        exposure: ExposureInfo {
            duration_ms: EXPOSURE_MS,
            auto: None,
            variable_delay: None,
        },
        mount_name: "Synthetic mount".to_string(),
        guide_speeds: Some((7.5, 7.5)),
        pointing: Some(PointingInfo {
            ra_hours: 6.0,
            dec_degrees: params.declination,
            lst_hours: 5.0,
            pier_side: PierSide::West,
            rotator: RotatorPosition::None,
            latitude: Some(37.0),
        }),
        ..LogSetup::default()
    };
    let program = format!(
        "tomoshibi version {} [{}]",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS
    );

    let mut rig = Rig::new(
        params,
        GuiderSettings::default(),
        GuideMountSettings::default(),
        1,
    );
    let mut log = GuideLogWriter::new(file, setup, &program, &clock(0))?;
    let frame = |rig: &mut Rig, log: &mut GuideLogWriter<File>| -> std::io::Result<()> {
        let r = rig.step();
        let now = rig.mount.time_ms();
        log.frame(&r, &rig.guider, &mut rig.guide_mount, now, &clock(now))
    };

    rig.select();
    rig.guider
        .start_guiding(CalibrationSettings::default(), &rig.guide_mount)
        .expect("a star is selected");
    while !rig.guider.is_guiding() {
        frame(&mut rig, &mut log)?;
        if rig.guider.state() == GuiderState::Selecting {
            eprintln!("calibration failed");
            return log.close(&clock(rig.mount.time_ms())).map(|_| ());
        }
    }

    // ten minutes of guiding at 2 s frames
    for i in 0..300 {
        if i == 100 {
            let delta = Point::new(3.0, -2.0);
            if rig
                .guider
                .move_lock_position(delta, &mut rig.guide_mount)
                .is_ok()
            {
                log.dithered(delta.x, delta.y, &rig.guider)?;
            }
        }
        if i == 115 {
            log.settling_state_change("Settling complete")?;
        }
        // a cloud passes
        rig.transparency = if (200..204).contains(&i) { 0.0 } else { 1.0 };
        frame(&mut rig, &mut log)?;
    }

    let now = rig.mount.time_ms();
    rig.guider.stop_guiding(&mut rig.guide_mount);
    log.guiding_stopped(now, &clock(now))?;
    log.close(&clock(now))?;
    Ok(())
}
