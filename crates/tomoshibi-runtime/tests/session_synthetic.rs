//! Whole guiding sessions on the synthetic rig: connecting, calibrating,
//! guiding, dithering, saving and restoring the calibration, and the
//! faults PHD2 handles.

use std::io::Write;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tomoshibi::Direction;
use tomoshibi::control::{ControlFailure, SettleParams};
use tomoshibi::log_writer::{GuideLogWriter, LogSetup};
use tomoshibi::profile::RigProfile;
use tomoshibi::transform::{GuidePulse, PierSide};
use tomoshibi_runtime::device::DeviceError;
use tomoshibi_runtime::event::AlertKind;
use tomoshibi_runtime::sim::SimRig;
use tomoshibi_runtime::{
    AppState, Command, CommandError, Event, EventRecord, ExposureSetting, Reply, Runner, Session,
    SessionConfig,
};
use tomoshibi_synth::mount::MountParams;

fn mount() -> MountParams {
    MountParams {
        camera_angle: 37.0,
        declination: 25.0,
        ra_drift: 0.08,
        dec_drift: -0.05,
        pe_amplitude: 3.0,
        pe_period: 300.0,
        seeing: 0.3,
        ..MountParams::default()
    }
}

fn profile() -> RigProfile {
    RigProfile {
        name: "synthetic".into(),
        exposure_ms: 2000,
        pixel_size_um: 3.75,
        ..RigProfile::default()
    }
}

fn settle() -> SettleParams {
    SettleParams::new(1.5, 6, 60)
}

struct Bench {
    rig: SimRig,
    session: Session,
    events: Receiver<EventRecord>,
    seen: Vec<Event>,
}

impl Bench {
    fn new(config: SessionConfig, seed: u64) -> Self {
        let rig = SimRig::new(mount(), seed);
        let mut session = Session::new(
            config,
            Box::new(rig.camera()),
            Box::new(rig.output()),
            Arc::new(rig.clock()),
        );
        let events = session.subscribe();
        Self {
            rig,
            session,
            events,
            seen: Vec::new(),
        }
    }

    fn with_profile(profile: RigProfile, seed: u64) -> Self {
        Self::new(SessionConfig::new(profile), seed)
    }

    fn cmd(&mut self, c: Command) -> Result<Reply, CommandError> {
        let r = self.session.command(c);
        self.drain();
        r
    }

    fn drain(&mut self) -> Vec<Event> {
        let new: Vec<Event> = self.events.try_iter().map(|r| r.event).collect();
        self.seen.extend(new.iter().cloned());
        new
    }

    /// One frame and the pause after it. False when the session is idle.
    fn tick(&mut self) -> bool {
        let next = self.session.step();
        self.drain();
        match next {
            Some(ms) => {
                self.rig.sky().mount.wait(ms);
                true
            }
            None => false,
        }
    }

    /// Frames until an event matches, at most `max`.
    fn until(&mut self, max: usize, what: impl Fn(&Event) -> bool) -> Event {
        for _ in 0..max {
            let more = self.session.step();
            for e in self.drain() {
                if what(&e) {
                    if let Some(ms) = more {
                        self.rig.sky().mount.wait(ms);
                    }
                    return e;
                }
            }
            match more {
                Some(ms) => self.rig.sky().mount.wait(ms),
                None => panic!("the session went idle; events: {:?}", self.tail()),
            }
        }
        panic!(
            "no matching event in {max} frames; events: {:?}",
            self.tail()
        );
    }

    fn tail(&self) -> Vec<&Event> {
        let n = self.seen.len().saturating_sub(12);
        self.seen[n..].iter().collect()
    }

    fn saw(&self, what: impl Fn(&Event) -> bool) -> bool {
        self.seen.iter().any(what)
    }

    fn count(&self, what: impl Fn(&Event) -> bool) -> usize {
        self.seen.iter().filter(|e| what(e)).count()
    }

    fn state(&mut self) -> AppState {
        match self.cmd(Command::Status).unwrap() {
            Reply::Status(s) => s.app_state,
            r => panic!("{r:?}"),
        }
    }

    /// Connects, calibrates and guides until settled.
    fn guide(&mut self) {
        self.cmd(Command::Connect).unwrap();
        self.cmd(Command::Guide {
            settle: settle(),
            recalibrate: false,
            roi: None,
        })
        .unwrap();
        let done = self.until(400, |e| matches!(e, Event::SettleDone(_)));
        let Event::SettleDone(done) = done else {
            unreachable!()
        };
        assert!(
            done.succeeded(),
            "settle failed: {done:?}; {:?}",
            self.tail()
        );
        assert_eq!(self.state(), AppState::Guiding);
    }

    /// RMS of the mount's true pointing about its mean, in pixels.
    fn guide_rms(&mut self, frames: usize) -> f64 {
        let mut pts = Vec::new();
        for _ in 0..frames {
            assert!(self.tick());
            pts.push(self.rig.sky().mount.true_offset());
        }
        let n = pts.len() as f64;
        let mx = pts.iter().map(|p| p.0).sum::<f64>() / n;
        let my = pts.iter().map(|p| p.1).sum::<f64>() / n;
        (pts.iter()
            .map(|p| (p.0 - mx).powi(2) + (p.1 - my).powi(2))
            .sum::<f64>()
            / n)
            .sqrt()
    }
}

#[test]
fn a_session_calibrates_guides_dithers_and_saves_the_calibration() {
    let mut b = Bench::with_profile(profile(), 1);
    b.guide();
    for want in [
        "EquipmentChanged",
        "StartCalibration",
        "Calibrating",
        "CalibrationComplete",
        "CalibrationSaved",
        "StartGuiding",
        "GuideStep",
        "SettleBegin",
        "Settling",
    ] {
        assert!(
            b.seen.iter().any(|e| format!("{e:?}").starts_with(want)),
            "no {want} event"
        );
    }
    let profile = b.session.profile();
    let saved = profile.calibration.as_ref().expect("saved calibration");
    assert_eq!(saved.calibration.pier_side, PierSide::East);
    assert_eq!(
        profile.auto_restore_calibration,
        Some(true),
        "the mount reports its pointing, so restoring is chosen"
    );

    let rms = b.guide_rms(120);
    assert!(rms < 0.6, "guiding RMS {rms:.2} px");

    let Reply::Point(delta) = b
        .cmd(Command::Dither {
            pixels: 3.0,
            ra_only: false,
            settle: settle(),
        })
        .unwrap()
    else {
        panic!()
    };
    assert!(delta.x.hypot(delta.y) > 0.5);
    assert!(b.saw(|e| matches!(e, Event::GuidingDithered { .. })));
    let Event::SettleDone(done) = b.until(100, |e| matches!(e, Event::SettleDone(_))) else {
        unreachable!()
    };
    assert!(done.succeeded(), "{done:?}");
}

#[test]
fn a_restored_calibration_skips_calibrating() {
    let mut first = Bench::with_profile(profile(), 2);
    first.guide();
    let saved_profile = first.session.profile().clone();

    let mut b = Bench::with_profile(saved_profile, 3);
    b.cmd(Command::Connect).unwrap();
    let restored = b.seen.iter().find_map(|e| match e {
        Event::CalibrationRestored(a) => Some(a.clone()),
        _ => None,
    });
    assert_eq!(restored, Some(Vec::new()), "restored with no advisories");
    b.cmd(Command::Guide {
        settle: settle(),
        recalibrate: false,
        roi: None,
    })
    .unwrap();
    b.until(30, |e| matches!(e, Event::StartGuiding));
    assert!(!b.saw(|e| matches!(e, Event::StartCalibration)));
    let Event::SettleDone(done) = b.until(100, |e| matches!(e, Event::SettleDone(_))) else {
        unreachable!()
    };
    assert!(done.succeeded());
    let rms = b.guide_rms(80);
    assert!(rms < 0.6, "guiding RMS {rms:.2} px");
}

#[test]
fn a_restored_calibration_follows_a_meridian_flip() {
    let mut first = Bench::with_profile(profile(), 4);
    first.guide();
    let saved_profile = first.session.profile().clone();

    let mut b = Bench::with_profile(saved_profile, 5);
    b.rig.sky().mount.flip();
    b.guide();
    assert!(!b.saw(|e| matches!(e, Event::StartCalibration)));
    let flipped = b.seen.iter().rev().find_map(|e| match e {
        Event::CalibrationSaved(s) => Some(s.clone()),
        _ => None,
    });
    let flipped = flipped.expect("the flipped calibration is saved");
    assert_eq!(flipped.calibration.pier_side, PierSide::West);
    assert_eq!(flipped.original_pier_side, PierSide::East);
    let rms = b.guide_rms(80);
    assert!(rms < 0.6, "guiding RMS after the flip {rms:.2} px");
}

#[test]
fn a_changed_pixel_size_drops_the_restored_calibration() {
    let mut first = Bench::with_profile(profile(), 6);
    first.guide();
    let saved_profile = first.session.profile().clone();

    let mut b = Bench::with_profile(saved_profile, 7);
    b.rig.sky().pixel_size_um = Some(5.2);
    b.cmd(Command::Connect).unwrap();
    assert!(b.saw(|e| matches!(e, Event::CalibrationRestored(a) if !a.is_empty())));
    b.cmd(Command::Guide {
        settle: settle(),
        recalibrate: false,
        roi: None,
    })
    .unwrap();
    b.until(100, |e| matches!(e, Event::StartCalibration));
}

#[test]
fn a_stalled_camera_is_reconnected_and_guiding_goes_on() {
    let mut b = Bench::with_profile(profile(), 8);
    b.guide();
    b.rig.sky().faults.camera_stalls = 1;
    let t0 = b.rig.sky().mount.time_ms();
    b.until(3, |e| {
        matches!(
            e,
            Event::Alert {
                kind: AlertKind::Error,
                ..
            }
        )
    });
    assert!(
        b.rig.sky().mount.time_ms() - t0 >= 17_000,
        "the stall took the timeout"
    );
    assert!(b.saw(|e| matches!(e, Event::EquipmentChanged { camera: false, .. })));
    assert!(b.saw(|e| matches!(e, Event::EquipmentChanged { camera: true, .. })));
    assert!(!b.saw(|e| matches!(e, Event::GuidingStopped)));
    b.until(5, |e| matches!(e, Event::GuideStep(_)));
    assert_eq!(b.state(), AppState::Guiding);
}

#[test]
fn a_camera_that_keeps_stalling_stops_capture_after_three_tries_a_minute() {
    let mut b = Bench::with_profile(profile(), 9);
    b.guide();
    b.rig.sky().faults.camera_stalls = 10;
    for _ in 0..10 {
        if !b.tick() {
            break;
        }
    }
    assert_eq!(
        b.count(|e| matches!(e, Event::EquipmentChanged { camera: true, .. })),
        1 + 3,
        "connect, then three reconnects"
    );
    assert!(b.saw(|e| matches!(e, Event::GuidingStopped)));
    assert!(b.saw(|e| matches!(e, Event::LoopingExposuresStopped)));
    assert_eq!(b.state(), AppState::Stopped);
}

#[test]
fn a_camera_that_will_not_reconnect_stops_guiding() {
    let mut b = Bench::with_profile(profile(), 10);
    b.guide();
    {
        let mut sky = b.rig.sky();
        sky.faults.camera_stalls = 1;
        sky.faults.camera_connect_failures = 1;
    }
    assert!(!b.tick());
    assert!(b.saw(|e| matches!(e, Event::GuidingStopped)));
    assert_eq!(b.state(), AppState::Stopped);
    // the star is kept, so looping can start again
    b.cmd(Command::Connect).unwrap();
    b.cmd(Command::Loop).unwrap();
    assert!(b.tick());
    assert_eq!(b.state(), AppState::Selected);
}

#[test]
fn a_capture_error_stops_capture() {
    let mut b = Bench::with_profile(profile(), 11);
    b.guide();
    b.rig.sky().faults.camera_errors = 1;
    assert!(!b.tick());
    assert!(b.saw(|e| matches!(e, Event::GuidingStopped)));
    assert_eq!(b.state(), AppState::Stopped);
}

#[test]
fn dropped_pulses_are_reported_and_guiding_goes_on() {
    let mut b = Bench::with_profile(profile(), 12);
    b.guide();
    b.rig.sky().faults.pulse_errors = 6;
    for _ in 0..30 {
        assert!(b.tick());
    }
    assert_eq!(b.count(|e| matches!(e, Event::PulseFailed { .. })), 6);
    assert_eq!(b.state(), AppState::Guiding);
    let rms = b.guide_rms(60);
    assert!(rms < 0.6, "guiding RMS {rms:.2} px");
}

#[test]
fn failed_pulses_stop_guiding_when_configured() {
    let mut config = SessionConfig::new(profile());
    config.stop_after_pulse_failures = Some(3);
    let mut b = Bench::new(config, 13);
    b.guide();
    b.rig.sky().faults.pulse_errors = 100;
    b.until(30, |e| matches!(e, Event::GuidingStopped));
    assert!(b.saw(|e| matches!(
        e,
        Event::Alert {
            kind: AlertKind::Error,
            ..
        }
    )));
    // looping goes on
    assert!(b.tick());
    assert_eq!(b.state(), AppState::Selected);
}

#[test]
fn a_hung_guide_output_fails_each_pulse_after_its_grace() {
    let mut b = Bench::with_profile(profile(), 14);
    b.guide();
    b.rig.sky().faults.pulse_hangs = 2;
    for _ in 0..20 {
        assert!(b.tick());
    }
    let timeouts = b.count(|e| {
        matches!(
            e,
            Event::PulseFailed {
                error: DeviceError::Timeout,
                ..
            }
        )
    });
    assert_eq!(timeouts, 2);
    assert_eq!(b.state(), AppState::Guiding);
}

#[test]
fn a_slewing_mount_stops_guiding() {
    let mut b = Bench::with_profile(profile(), 15);
    b.guide();
    b.rig.sky().faults.slewing = true;
    b.until(10, |e| matches!(e, Event::GuidingStopped));
    assert!(b.saw(|e| matches!(
        e,
        Event::PulseFailed {
            error: DeviceError::Slewing,
            ..
        }
    )));
}

#[test]
fn stopping_during_a_dither_ends_the_settle_and_capture() {
    let mut b = Bench::with_profile(profile(), 16);
    b.guide();
    b.cmd(Command::Dither {
        pixels: 4.0,
        ra_only: false,
        settle: settle(),
    })
    .unwrap();
    assert!(b.tick());
    b.cmd(Command::StopCapture).unwrap();
    let done = b.seen.iter().rev().find_map(|e| match e {
        Event::SettleDone(d) => Some(*d),
        _ => None,
    });
    let done = done.expect("the settle ended");
    assert!(!done.succeeded());
    assert_eq!(done.error, Some(ControlFailure::Aborted));
    assert!(b.saw(|e| matches!(e, Event::GuidingStopped)));
    assert!(b.saw(|e| matches!(e, Event::LoopingExposuresStopped)));
    assert!(!b.tick(), "nothing more to do");
    assert_eq!(b.state(), AppState::Stopped);
}

#[test]
fn a_full_pause_stops_exposures_until_resumed() {
    let mut b = Bench::with_profile(profile(), 17);
    b.guide();
    b.cmd(Command::SetPaused {
        paused: true,
        full: true,
    })
    .unwrap();
    assert_eq!(b.state(), AppState::Paused);
    let frames = b.rig.sky().frames;
    assert!(!b.tick());
    assert_eq!(b.rig.sky().frames, frames);
    b.cmd(Command::SetPaused {
        paused: false,
        full: false,
    })
    .unwrap();
    assert!(b.tick());
    assert_eq!(b.state(), AppState::Guiding);
    assert!(b.saw(|e| matches!(e, Event::Paused)));
    assert!(b.saw(|e| matches!(e, Event::Resumed)));
}

#[test]
fn commands_that_cannot_apply_are_refused() {
    let mut b = Bench::with_profile(profile(), 18);
    let guide = Command::Guide {
        settle: settle(),
        recalibrate: false,
        roi: None,
    };
    assert_eq!(b.cmd(guide.clone()), Err(CommandError::CameraNotConnected));
    assert_eq!(b.cmd(Command::Loop), Err(CommandError::CameraNotConnected));
    b.cmd(Command::Connect).unwrap();
    assert_eq!(
        b.cmd(Command::FindStar { roi: None }),
        Err(CommandError::NoFrame)
    );
    assert_eq!(
        b.cmd(Command::Dither {
            pixels: 1.0,
            ra_only: false,
            settle: settle()
        }),
        Err(CommandError::Control(ControlFailure::NotGuiding))
    );
    assert_eq!(
        b.cmd(Command::FlipCalibration),
        Err(CommandError::NotCalibrated)
    );
    b.guide();
    let pulse = GuidePulse {
        direction: Direction::West,
        duration_ms: 200,
    };
    assert_eq!(b.cmd(Command::GuidePulse(pulse)), Err(CommandError::Busy));
    assert_eq!(b.cmd(Command::ClearCalibration), Err(CommandError::Busy));
    assert_eq!(
        b.cmd(Command::TakeDarks {
            exposures_ms: vec![1000],
            frames: 2
        }),
        Err(CommandError::Busy)
    );
    // guiding already, guide only settles again, as in PHD2; a second
    // request while that settle runs is refused
    assert_eq!(b.cmd(guide.clone()), Ok(Reply::Ok));
    assert_eq!(
        b.cmd(guide),
        Err(CommandError::Control(ControlFailure::Busy))
    );
    let Event::SettleDone(done) = b.until(30, |e| matches!(e, Event::SettleDone(_))) else {
        unreachable!()
    };
    assert!(done.succeeded());
}

#[test]
fn manual_control_works_when_not_guiding() {
    let mut b = Bench::with_profile(profile(), 19);
    b.cmd(Command::Connect).unwrap();
    b.cmd(Command::GuidePulse(GuidePulse {
        direction: Direction::North,
        duration_ms: 500,
    }))
    .unwrap();
    assert_eq!(b.rig.sky().pulses.len(), 1);

    b.cmd(Command::CaptureSingleFrame {
        exposure_ms: Some(1000),
    })
    .unwrap();
    assert!(!b.tick());
    assert!(b.saw(|e| matches!(e, Event::SingleFrameComplete { error: None })));
    let Reply::Frame(Some(frame)) = b.cmd(Command::StarImage).unwrap() else {
        panic!()
    };
    assert_eq!(frame.frame.width(), 240);

    b.cmd(Command::SetExposure(ExposureSetting::Fixed(1500)))
        .unwrap();
    b.cmd(Command::Loop).unwrap();
    assert!(b.tick());
    let Reply::Point(p) = b.cmd(Command::FindStar { roi: None }).unwrap() else {
        panic!()
    };
    assert!(
        (p.x - 120.0).abs() < 3.0 && (p.y - 120.0).abs() < 3.0,
        "{p:?}"
    );
    let Reply::Point(lock) = b
        .cmd(Command::SetLockPosition {
            x: 100.0,
            y: 100.0,
            exact: true,
        })
        .unwrap()
    else {
        panic!()
    };
    assert_eq!((lock.x, lock.y), (100.0, 100.0));
    let Reply::Status(s) = b.cmd(Command::Status).unwrap() else {
        panic!()
    };
    assert_eq!(s.exposure_ms, 1500);
    assert_eq!(s.app_state, AppState::Selected);
    assert_eq!(s.frame_size, Some((240, 240)));
}

fn hot_pattern() -> (Vec<i32>, usize) {
    let mut pattern = vec![0; 240 * 240];
    let mut n = 0;
    for i in 0..40 {
        let x = 20 + (i * 37) % 200;
        let y = 15 + (i * 53) % 210;
        pattern[y * 240 + x] = 6000;
        n += 1;
    }
    (pattern, n)
}

#[test]
fn a_dark_run_builds_a_library_with_the_shutter_closed() {
    let mut b = Bench::with_profile(profile(), 20);
    let (pattern, _) = hot_pattern();
    b.rig.sky().sensor_pattern = Some(pattern);
    b.cmd(Command::Connect).unwrap();
    b.cmd(Command::Loop).unwrap();
    assert!(b.tick());
    b.cmd(Command::TakeDarks {
        exposures_ms: vec![1000, 2000],
        frames: 3,
    })
    .unwrap();
    assert!(b.saw(|e| matches!(e, Event::LoopingExposuresStopped)));
    assert!(
        b.saw(|e| matches!(
            e,
            Event::Alert {
                kind: AlertKind::Info,
                ..
            }
        )),
        "cover the scope"
    );
    b.until(10, |e| matches!(e, Event::DarksComplete { .. }));
    assert_eq!(b.count(|e| matches!(e, Event::JobProgress { .. })), 6);
    let darks = &b.session.pipeline().darks;
    assert_eq!(darks.len(), 2);
    assert_eq!(darks.exposure_range(), Some((1000, 2000)));
    // the darks saw no star: the shutter was closed
    let dark = darks.select(2000).unwrap();
    assert!(dark.frame().data()[120 * 240 + 120] < 1500);

    b.guide();
    let rms = b.guide_rms(60);
    assert!(rms < 0.6, "guiding RMS with darks {rms:.2} px");
}

#[test]
fn a_defect_map_run_finds_the_hot_pixels() {
    let mut b = Bench::with_profile(profile(), 21);
    let (pattern, n) = hot_pattern();
    b.rig.sky().sensor_pattern = Some(pattern);
    b.cmd(Command::Connect).unwrap();
    b.cmd(Command::BuildDefectMap {
        exposure_ms: 2000,
        frames: 5,
        cold_aggressiveness: 75,
        hot_aggressiveness: 75,
    })
    .unwrap();
    let Event::DefectMapComplete { defects } =
        b.until(10, |e| matches!(e, Event::DefectMapComplete { .. }))
    else {
        unreachable!()
    };
    assert!(defects >= n, "{defects} defects for {n} hot pixels");
    let map = b.session.pipeline().defect_map.as_ref().unwrap();
    assert!(map.contains(20, 15));
}

#[test]
fn a_run_can_be_abandoned() {
    let mut b = Bench::with_profile(profile(), 22);
    b.cmd(Command::Connect).unwrap();
    b.cmd(Command::TakeDarks {
        exposures_ms: vec![1000],
        frames: 10,
    })
    .unwrap();
    assert!(b.tick());
    b.cmd(Command::AbortJob).unwrap();
    assert!(b.saw(|e| matches!(e, Event::JobFailed(_))));
    assert!(!b.tick());
    assert!(b.session.pipeline().darks.is_empty());
}

#[test]
fn auto_exposure_is_used_while_guiding() {
    let mut b = Bench::with_profile(profile(), 23);
    b.cmd(Command::Connect).unwrap();
    b.cmd(Command::SetExposure(ExposureSetting::Auto)).unwrap();
    b.guide();
    for _ in 0..30 {
        assert!(b.tick());
    }
    let Reply::Status(s) = b.cmd(Command::Status).unwrap() else {
        panic!()
    };
    assert!(s.auto_exposure);
    assert!((1000..=5000).contains(&s.exposure_ms));
    assert_eq!(s.app_state, AppState::Guiding);
}

#[derive(Clone, Default)]
struct SharedLog(Arc<Mutex<Vec<u8>>>);

impl Write for SharedLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_session_writes_a_guide_log() {
    let mut b = Bench::with_profile(profile(), 24);
    let sink = SharedLog::default();
    let writer = GuideLogWriter::new(
        Box::new(sink.clone()) as Box<dyn Write + Send>,
        LogSetup::default(),
        "tomoshibi test",
        "2026-12-19 00:00:00",
    )
    .unwrap();
    b.session.set_log(Some(writer));
    b.guide();
    for _ in 0..10 {
        b.tick();
    }
    let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("Calibration Begins at "), "{text}");
    assert!(text.contains("Guiding Begins at "));
    assert!(text.contains("SettleDone"));
}

#[test]
fn a_runner_drives_a_session_from_other_threads() {
    let rig = SimRig::new(mount(), 25);
    let session = Session::new(
        SessionConfig::new(profile()),
        Box::new(rig.camera()),
        Box::new(rig.output()),
        Arc::new(rig.clock()),
    );
    let runner = Runner::spawn(session, Arc::new(rig.clock()));
    let handle = runner.handle();
    let events = handle.subscribe().unwrap();
    let wait_for = |what: &dyn Fn(&Event) -> bool| {
        loop {
            let r = events
                .recv_timeout(Duration::from_secs(60))
                .expect("no event in time");
            if what(&r.event) {
                return r.event;
            }
        }
    };

    handle.call(Command::Connect).unwrap();
    let h2 = handle.clone();
    std::thread::spawn(move || {
        h2.call(Command::Guide {
            settle: settle(),
            recalibrate: false,
            roi: None,
        })
        .unwrap();
    })
    .join()
    .unwrap();
    let Event::SettleDone(done) = wait_for(&|e| matches!(e, Event::SettleDone(_))) else {
        unreachable!()
    };
    assert!(done.succeeded(), "{done:?}");
    let Reply::Status(s) = handle.call(Command::Status).unwrap() else {
        panic!()
    };
    assert_eq!(s.app_state, AppState::Guiding);

    handle
        .call(Command::Dither {
            pixels: 2.0,
            ra_only: true,
            settle: settle(),
        })
        .unwrap();
    let Event::SettleDone(done) = wait_for(&|e| matches!(e, Event::SettleDone(_))) else {
        unreachable!()
    };
    assert!(done.succeeded(), "{done:?}");

    let session = runner.shutdown();
    assert!(session.profile().calibration.is_some());
    assert_eq!(handle.call(Command::Status), Err(CommandError::Stopped));
}
