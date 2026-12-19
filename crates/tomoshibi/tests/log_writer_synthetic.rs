//! The guide log writer end to end on synthetic frames: a calibration and
//! a stretch of guiding with a dither and a lost star, written in PHD2's
//! format, read back by the crate's reader and replayed through the guide
//! algorithms.

mod common;
use common::*;

use tomoshibi::guide_log::{Axis, Entry, GuideLog, MountKind, replay};
use tomoshibi::log_writer::{
    CALIBRATION_COLUMNS, CameraInfo, ExposureInfo, GUIDE_COLUMNS, GuideLogWriter, LogSetup,
    PointingInfo, RotatorPosition,
};
use tomoshibi::transform::Point;

const PROGRAM: &str = "tomoshibi version 0.1.0 [test]";

/// The local time the log writes, from the frames' clock.
fn clock(ms: u64) -> String {
    let s = 21 * 3600 + ms / 1000;
    format!(
        "2026-12-18 {:02}:{:02}:{:02}",
        (s / 3600) % 24,
        (s / 60) % 60,
        s % 60
    )
}

fn setup(params: &MountParams) -> LogSetup {
    LogSetup {
        profile: "Synthetic".to_string(),
        pixel_scale: params.image_scale,
        focal_length_mm: 500,
        camera: Some(CameraInfo {
            name: "Synthetic camera".to_string(),
            gain: Some(100),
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
    }
}

struct Logged {
    rig: Rig,
    writer: GuideLogWriter<Vec<u8>>,
    steps: usize,
    drops: usize,
}

impl Logged {
    fn step(&mut self) -> FrameReport {
        let r = self.rig.step();
        let now = self.rig.mount.time_ms();
        self.writer
            .frame(
                &r,
                &self.rig.guider,
                &mut self.rig.guide_mount,
                now,
                &clock(now),
            )
            .unwrap();
        if self.rig.guider.is_guiding() || r.state == GuiderState::Guiding {
            self.steps += usize::from(r.step.is_some());
            self.drops += usize::from(
                r.events
                    .iter()
                    .any(|e| matches!(e, GuiderEvent::StarLost(_))),
            );
        }
        r
    }

    fn finish(mut self) -> (String, Rig, usize, usize) {
        let now = self.rig.mount.time_ms();
        self.rig.guider.stop_guiding(&mut self.rig.guide_mount);
        self.writer.guiding_stopped(now, &clock(now)).unwrap();
        let out = self.writer.close(&clock(now + 1000)).unwrap();
        (
            String::from_utf8(out).unwrap(),
            self.rig,
            self.steps,
            self.drops,
        )
    }
}

fn params() -> MountParams {
    MountParams {
        camera_angle: 25.0,
        declination: 30.0,
        ra_drift: 0.02,
        dec_drift: 0.01,
        pe_amplitude: 3.0,
        pe_period: 240.0,
        seeing: 0.8,
        ..MountParams::default()
    }
}

/// Calibrates and guides with a dither and a lost star, writing a log.
fn session(seed: u64) -> (String, Rig, usize, usize) {
    let params = params();
    let rig = Rig::new(
        params,
        GuiderSettings::default(),
        GuideMountSettings::default(),
        seed,
    );
    let writer = GuideLogWriter::new(Vec::new(), setup(&params), PROGRAM, &clock(0)).unwrap();
    let mut l = Logged {
        rig,
        writer,
        steps: 0,
        drops: 0,
    };
    l.rig.select();
    l.rig
        .guider
        .start_guiding(CalibrationSettings::default(), &l.rig.guide_mount)
        .unwrap();
    for _ in 0..200 {
        l.step();
        if l.rig.guider.is_guiding() {
            break;
        }
    }
    assert!(l.rig.guider.is_guiding(), "{:?}", l.rig.events);

    for _ in 0..40 {
        l.step();
    }
    let delta = Point::new(3.0, -2.0);
    l.rig
        .guider
        .move_lock_position(delta, &mut l.rig.guide_mount)
        .unwrap();
    l.writer.dithered(delta.x, delta.y, &l.rig.guider).unwrap();
    for _ in 0..15 {
        l.step();
    }
    l.writer.settling_state_change("Settling complete").unwrap();

    // clouds: the star is lost for three frames
    l.rig.transparency = 0.0;
    for _ in 0..3 {
        l.step();
    }
    l.rig.transparency = 1.0;
    for _ in 0..30 {
        l.step();
    }
    l.finish()
}

#[test]
fn a_written_log_reads_back_with_its_settings_and_rows() {
    let (text, rig, steps, drops) = session(5);
    let log = GuideLog::parse(&text);

    assert_eq!(
        log.version_line.as_deref(),
        Some("tomoshibi version 0.1.0 [test], Log version 2.5. Log enabled at 2026-12-18 21:00:00")
    );

    // the calibration, step by step
    assert_eq!(log.calibrations.len(), 1);
    let cal = &log.calibrations[0];
    let logged = rig.guider.calibrator().unwrap().log();
    assert_eq!(cal.steps.len(), logged.len());
    for (read, made) in cal.steps.iter().zip(logged) {
        assert_eq!(read.direction, made.direction);
        assert_eq!(read.step, made.step);
        assert!((read.x - made.x).abs() <= 0.0005 && (read.dist - made.dist).abs() <= 0.0005);
    }
    assert!(
        cal.notes
            .iter()
            .any(|n| n.starts_with("West calibration complete. Angle = "))
    );
    assert!(
        cal.notes
            .iter()
            .any(|n| n.starts_with("North calibration complete. Angle = "))
    );
    assert_eq!(
        cal.notes.last().map(String::as_str),
        Some("Calibration complete, mount = Synthetic mount.")
    );

    // the guiding header gives the settings the guider ran with
    assert_eq!(log.sessions.len(), 1);
    let session = &log.sessions[0];
    let s = &session.settings;
    let t = rig.guide_mount.transform().unwrap().calibration();
    assert_eq!(s.pixel_scale, Some(1.5));
    assert_eq!(s.exposure_ms, Some(2000.0));
    assert_eq!(s.search_region, Some(15.0));
    assert!((s.x_angle.unwrap() - t.x_angle.to_degrees()).abs() < 0.05);
    assert!((s.y_angle.unwrap() - t.y_angle.to_degrees()).abs() < 0.05);
    assert!((s.x_rate.unwrap() - t.x_rate * 1000.0).abs() < 0.0005);
    assert!((s.y_rate.unwrap() - t.y_rate * 1000.0).abs() < 0.0005);
    assert_eq!(s.max_ra_duration, Some(2500.0));
    assert_eq!(s.max_dec_duration, Some(2500.0));
    assert!(s.x_algorithm.is_some() && s.y_algorithm.is_some());
    assert!(session.ended.is_some());

    // every step and dropped frame, in order, with rising frame numbers
    let rows: Vec<_> = session
        .entries
        .iter()
        .filter(|e| !matches!(e, Entry::Info(_)))
        .collect();
    let read_steps = rows.iter().filter(|e| matches!(e, Entry::Step(_))).count();
    let read_drops = rows.iter().filter(|e| matches!(e, Entry::Drop(_))).count();
    assert_eq!(read_steps, steps);
    assert_eq!(read_drops, drops);
    assert_eq!(drops, 3);
    assert_eq!(session.skipped_rows, 0);
    let mut last = 0;
    for e in &rows {
        let frame = match e {
            Entry::Step(s) => {
                assert_eq!(s.mount, MountKind::Mount);
                s.frame
            }
            Entry::Drop(d) => {
                assert_eq!(d.error_code, FindResult::LowSnr as i32, "{d:?}");
                assert_eq!(d.status, "Star lost - low SNR");
                d.frame
            }
            Entry::Info(_) => unreachable!(),
        };
        assert!(frame > last, "frame {frame} after {last}");
        last = frame;
    }
    assert!(session.entries.iter().any(
        |e| matches!(e, Entry::Info(i) if i.starts_with("DITHER by 3.000, -2.000, new lock pos = "))
    ));
    assert!(
        session.entries.iter().any(
            |e| matches!(e, Entry::Info(i) if i == "SETTLING STATE CHANGE, Settling complete")
        )
    );

    // the summary carries the counts
    assert!(text.contains("\nLog Summary: calcnt:1 gcnt:1 gdur:"));
    assert!(text.contains("\nLog closed at 2026-12-18 21:"));
}

#[test]
fn a_written_log_replays_through_the_guide_algorithms() {
    for seed in [5, 6, 7] {
        let (text, _, _, _) = session(seed);
        let log = GuideLog::parse(&text);
        let session = &log.sessions[0];
        for axis in [Axis::Ra, Axis::Dec] {
            let points = replay(session, axis).unwrap();
            assert!(points.len() > 80, "{}", points.len());
            // The log rounds the offsets to three places, so an offset
            // within 0.0005 of a threshold can fall either side of it:
            // the minimum move of 0.2, or ResistSwitch's fast switch at
            // three times that. The algorithm's history then differs for
            // the next frame or two.
            let near_threshold =
                |raw: f64| [0.2, 0.6].iter().any(|t| (raw.abs() - t).abs() <= 0.0005);
            for (i, p) in points.iter().enumerate() {
                if p.difference().abs() <= 0.001 {
                    continue;
                }
                let explained = points[i.saturating_sub(2)..=i]
                    .iter()
                    .any(|q| near_threshold(q.raw));
                assert!(explained, "seed {seed} {axis:?}: {p:?}");
            }
        }
    }
}

#[test]
fn the_header_lines_follow_phd2s_format() {
    let (text, _, _, _) = session(5);
    let header: Vec<&str> = text
        .split("\nGuiding Begins at ")
        .nth(1)
        .unwrap()
        .lines()
        .take_while(|l| *l != GUIDE_COLUMNS)
        .collect();
    let expected_start = [
        "Equipment Profile = Synthetic",
        "Dither = both axes, Dither scale = 1.000, Image noise reduction = none, Guide-frame time lapse = 0, Server disabled",
        "Pixel scale = 1.50 arc-sec/px, Binning = 1, Focal length = 500 mm",
        "Search region = 15 px, Star mass tolerance = 50.0%, Single-star mode",
        "Camera = Synthetic camera, gain = 100, full size = 240 x 240, no dark, no defect map, pixel size = 3.8 um",
        "Exposure = 2000 ms",
    ];
    assert_eq!(&header[1..7], &expected_start, "{header:#?}");
    assert!(
        header[7].starts_with("Mount = Synthetic mount, connected, guiding enabled, xAngle = "),
        "{}",
        header[7]
    );
    assert!(header[7].ends_with(", parity = +/+"), "{}", header[7]);
    assert!(header[8].starts_with("Norm rates RA = "), "{}", header[8]);
    assert!(header[8].contains("\"/s @ dec 0, Dec = "));
    assert_eq!(
        header[9],
        "X guide algorithm = Hysteresis, Hysteresis = 0.100, Aggression = 0.700, Minimum move = 0.200"
    );
    assert!(header[10].starts_with("Y guide algorithm = Resist Switch, Minimum move = "));
    assert_eq!(header[11], "Backlash comp = disabled, pulse = 0 ms");
    assert_eq!(
        header[12],
        "Max RA duration = 2500, Max DEC duration = 2500, DEC guide mode = Auto"
    );
    assert!(
        header[13].starts_with(
            "RA Guide Speed = 7.5 a-s/s, Dec Guide Speed = 7.5 a-s/s, Cal Dec = 30.0, Last Cal Issue = None, Timestamp = 2026-12-18 21:"
        ),
        "{}",
        header[13]
    );
    assert!(
        header[14].starts_with(
            "RA = 6.00 hr, Dec = 30.0 deg, Hour angle = -1.00 hr, Pier side = West, Rotator pos = N/A, Alt = "
        ),
        "{}",
        header[14]
    );
    assert!(header[15].starts_with("Lock position = "), "{}", header[15]);
    assert!(header[15].contains(", Star position = "));

    let cal = text.split("\nCalibration Begins at ").nth(1).unwrap();
    assert!(cal.contains(
        "\nMount = Synthetic mount, Calibration Step = 750 ms, Calibration Distance = 25 px, Assume orthogonal axes = no\nRA Guide Speed = 7.5 a-s/s, Dec Guide Speed = 7.5 a-s/s\n"
    ), "{cal}");
    assert!(cal.contains(&format!("\n{CALIBRATION_COLUMNS}\nWest,0,")));
}

#[test]
fn a_failed_calibration_writes_phd2s_message() {
    let params = params();
    let mut rig = Rig::new(
        params,
        GuiderSettings::default(),
        GuideMountSettings::default(),
        9,
    );
    let mut writer = GuideLogWriter::new(Vec::new(), setup(&params), PROGRAM, &clock(0)).unwrap();
    // the mount does not move
    rig.apply_pulses = false;
    rig.select();
    rig.guider
        .start_guiding(CalibrationSettings::default(), &rig.guide_mount)
        .unwrap();
    for _ in 0..200 {
        let r = rig.step();
        let now = rig.mount.time_ms();
        writer
            .frame(&r, &rig.guider, &mut rig.guide_mount, now, &clock(now))
            .unwrap();
        if rig.guider.state() == GuiderState::Selecting {
            break;
        }
    }
    let text = String::from_utf8(writer.close("end").unwrap()).unwrap();
    let log = GuideLog::parse(&text);
    let cal = &log.calibrations[0];
    assert_eq!(
        cal.notes.last().map(String::as_str),
        Some("RA Calibration Failed: star did not move enough")
    );
    assert!(cal.steps.iter().all(|s| s.direction == "West"));
    assert!(log.sessions.is_empty());
    assert!(text.contains("Log Summary: calcnt:0 gcnt:0 gdur:0 gacnt:0"));
}
