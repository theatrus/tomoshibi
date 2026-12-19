// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! A PHD2-compatible guider for NINA and other PHD2 clients.
//!
//! It runs tomoshibi behind PHD2's event server, on PHD2's port for its
//! instance, with a camera through PulsarFab regain (or a synthetic one)
//! and, until mount drivers come, a stub mount that moves nothing. NINA
//! can start it as it starts PHD2: point NINA's PHD2 path at this program.
//! The profile, with its saved calibration, is kept between runs.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod config;
mod launch;
mod log;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use tomoshibi::log_writer::{GuideLogWriter, LogSetup};
use tomoshibi::profile::RigProfile;
use tomoshibi_regain::{RegainCamera, RegainSettings, list_cameras};
use tomoshibi_runtime::clock::{Clock, SystemClock};
use tomoshibi_runtime::command::Request;
use tomoshibi_runtime::device::{GuideCamera, GuideOutput};
use tomoshibi_runtime::sim::SimRig;
use tomoshibi_runtime::{
    Command, Event, EventRecord, Handle, Reply, Runner, Session, SessionConfig, StubOutput,
};
use tomoshibi_server::{Server, ServerConfig};
use tomoshibi_synth::mount::MountParams;

use crate::config::{CameraConfig, Config, MountConfig, ProfileConfig};
use crate::log::Log;

const USAGE: &str = "\
tomoshibi-phd2: a PHD2-compatible guider

Usage: tomoshibi-phd2 [-i=N] [--config PATH] [--list-cameras]
       tomoshibi-phd2 --discover | --choose camera|telescope

  -i=N, -i N, --instanceNumber=N   PHD2 instance; serves port 4400 + N - 1
  --config PATH                    the configuration file
  --list-cameras                   lists the cameras regain can see, and exits
  --discover                       lists Alpaca devices on the network, and exits
  --choose camera|telescope        opens the ASCOM Chooser (Windows) and prints
                                   the configuration line for the driver picked
  --version, --help

Without --config the file is tomoshibi-phd2.toml beside the program, or
tomoshibi/phd2.toml in the user's configuration folder. With no file the
guider runs a synthetic camera and mount.";

#[derive(Debug, Default, PartialEq)]
struct Args {
    instance: u32,
    config: Option<PathBuf>,
    list_cameras: bool,
    discover: bool,
    choose: Option<String>,
    help: bool,
    version: bool,
    ignored: Vec<String>,
}

impl Args {
    /// PHD2's own forms of the instance flag are taken, and anything
    /// unknown is ignored rather than refused, so that a client's extra
    /// flags do not stop the guider.
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut out = Args {
            instance: 1,
            ..Args::default()
        };
        let mut args = args.into_iter();
        let number = |v: &str| {
            v.parse::<u32>()
                .ok()
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(|| format!("bad instance number {v:?}"))
        };
        while let Some(a) = args.next() {
            if let Some(v) = a
                .strip_prefix("--instanceNumber=")
                .or_else(|| a.strip_prefix("-i="))
            {
                out.instance = number(v)?;
            } else if a == "-i" || a == "--instance" || a == "--instanceNumber" {
                out.instance = number(&args.next().unwrap_or_default())?;
            } else if let Some(v) = a.strip_prefix("-i").filter(|v| !v.is_empty()) {
                out.instance = number(v)?;
            } else if let Some(v) = a.strip_prefix("--config=") {
                out.config = Some(v.into());
            } else if a == "--config" {
                out.config = Some(args.next().ok_or("--config needs a path")?.into());
            } else if a == "--list-cameras" {
                out.list_cameras = true;
            } else if a == "--discover" {
                out.discover = true;
            } else if a == "--choose" {
                let kind = args.next().unwrap_or_default().to_ascii_lowercase();
                if !matches!(kind.as_str(), "camera" | "telescope") {
                    return Err("--choose needs camera or telescope".into());
                }
                out.choose = Some(kind);
            } else if a == "--help" || a == "-h" {
                out.help = true;
            } else if a == "--version" {
                out.version = true;
            } else {
                out.ignored.push(a);
            }
        }
        Ok(out)
    }
}

/// The system clock, with PHD2's local time in the logs.
#[derive(Clone, Copy, Default)]
struct LocalClock(SystemClock);

impl Clock for LocalClock {
    fn now_ms(&self) -> u64 {
        self.0.now_ms()
    }

    fn unix_time(&self) -> f64 {
        self.0.unix_time()
    }

    fn timestamp(&self) -> String {
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
    }

    fn wait_for(
        &self,
        ms: u64,
        rx: &Receiver<Request>,
    ) -> Result<Request, std::sync::mpsc::RecvTimeoutError> {
        self.0.wait_for(ms, rx)
    }
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// The configuration, and where it came from.
fn load_config(path: Option<&Path>) -> Result<(Config, Option<PathBuf>), String> {
    let candidates = match path {
        Some(p) => vec![p.to_path_buf()],
        None => config::search_paths(exe_dir().as_deref()),
    };
    for p in candidates {
        match std::fs::read_to_string(&p) {
            Ok(text) => {
                let mut c = Config::parse(&text).map_err(|e| format!("{}: {e}", p.display()))?;
                // relative folders are taken from the file's folder
                let base = p.parent().map(Path::to_path_buf).unwrap_or_default();
                for d in [&mut c.state_dir, &mut c.log_dir].into_iter().flatten() {
                    if d.is_relative() {
                        *d = base.join(&*d);
                    }
                }
                return Ok((c, Some(p)));
            }
            Err(e) if path.is_some() => return Err(format!("{}: {e}", p.display())),
            Err(_) => {}
        }
    }
    Ok((Config::default(), None))
}

fn regain_settings(camera: &CameraConfig) -> RegainSettings {
    let default_dir = || exe_dir().unwrap_or_default();
    match camera {
        CameraConfig::Regain {
            model,
            serial,
            direct,
            sdk_fallback,
            gain,
            offset,
            worker_dir,
            sdk,
            simulate,
        } => {
            let mut s = RegainSettings::new(worker_dir.clone().unwrap_or_else(default_dir));
            if let Some(sdk) = sdk {
                s.sdk = sdk.clone();
            }
            s.model = model.clone();
            s.serial = serial.clone();
            s.direct = *direct;
            s.sdk_fallback = *sdk_fallback;
            s.gain = *gain;
            s.offset = *offset;
            s.simulate = *simulate;
            s
        }
        _ => RegainSettings::new(default_dir()),
    }
}

fn ascom_camera(camera: &CameraConfig) -> Result<Option<Box<dyn GuideCamera>>, String> {
    use tomoshibi_ascom::{AscomCamera, CameraOptions, alpaca::AlpacaBackend};
    Ok(match camera {
        CameraConfig::Alpaca {
            address,
            device,
            gain,
        } => {
            let backend = AlpacaBackend::new(address, "camera", *device)
                .map_err(|e| format!("Alpaca camera: {e}"))?;
            Some(Box::new(AscomCamera::new(
                backend,
                CameraOptions { gain: *gain },
            )))
        }
        #[cfg(windows)]
        CameraConfig::Ascom { prog_id, gain } => {
            let backend = tomoshibi_ascom::com::ComBackend::new(prog_id)
                .map_err(|e| format!("ASCOM camera: {e}"))?;
            Some(Box::new(AscomCamera::new(
                backend,
                CameraOptions { gain: *gain },
            )))
        }
        #[cfg(not(windows))]
        CameraConfig::Ascom { .. } => return Err("ASCOM drivers need Windows".into()),
        _ => None,
    })
}

fn ascom_mount(mount: &MountConfig) -> Result<Option<Box<dyn GuideOutput>>, String> {
    use tomoshibi_ascom::{AscomMount, alpaca::AlpacaBackend};
    Ok(match mount {
        MountConfig::Alpaca { address, device } => {
            let backend = AlpacaBackend::new(address, "telescope", *device)
                .map_err(|e| format!("Alpaca mount: {e}"))?;
            Some(Box::new(AscomMount::new(backend)))
        }
        #[cfg(windows)]
        MountConfig::Ascom { prog_id } => {
            let backend = tomoshibi_ascom::com::ComBackend::new(prog_id)
                .map_err(|e| format!("ASCOM mount: {e}"))?;
            Some(Box::new(AscomMount::new(backend)))
        }
        #[cfg(not(windows))]
        MountConfig::Ascom { .. } => return Err("ASCOM drivers need Windows".into()),
        _ => None,
    })
}

/// A synthetic sky: a mount with drift, periodic error and seeing, in real
/// time.
fn synthetic_rig() -> SimRig {
    let params = MountParams {
        ra_drift: 0.4,
        dec_drift: 0.3,
        pe_amplitude: 1.5,
        pe_period: 480.0,
        seeing: 0.3,
        declination: 20.0,
        ..MountParams::default()
    };
    let rig = SimRig::new(params, 1).realtime();
    rig.sky().guide_speeds = Some((7.5, 7.5));
    rig
}

/// A camera and a guide output.
type Devices = (Box<dyn GuideCamera>, Box<dyn GuideOutput>);

fn devices(p: &ProfileConfig, log: &Arc<Log>) -> Result<Devices, String> {
    let rig = (p.camera == CameraConfig::Synthetic).then(synthetic_rig);
    let camera: Box<dyn GuideCamera> = match (&p.camera, &rig) {
        (CameraConfig::Synthetic, Some(rig)) => Box::new(rig.camera()),
        (camera @ (CameraConfig::Ascom { .. } | CameraConfig::Alpaca { .. }), _) => {
            ascom_camera(camera)?.expect("an ASCOM or Alpaca camera")
        }
        (camera, _) => {
            let log = Arc::clone(log);
            let diagnostics = Arc::new(move |level: &str, event: &str, message: &str| {
                if !matches!(level, "debug" | "trace") {
                    log.line(level, &format!("regain {event}: {message}"));
                }
            });
            Box::new(
                RegainCamera::new(regain_settings(camera), diagnostics)
                    .map_err(|e| format!("could not set up the regain camera: {e:?}"))?,
            )
        }
    };
    let output: Box<dyn GuideOutput> = match (&p.mount, &rig) {
        (MountConfig::Synthetic, Some(rig)) => Box::new(rig.output()),
        (mount, _) => match ascom_mount(mount)? {
            Some(m) => m,
            None => Box::new(StubOutput::new()),
        },
    };
    Ok((camera, output))
}

/// A profile's file name: its name with anything awkward replaced.
fn profile_file(state_dir: &Path, name: &str) -> PathBuf {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    state_dir.join("profiles").join(format!("{safe}.json"))
}

fn load_profile(path: &Path, log: &Log) -> Option<RigProfile> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str(&text) {
        Ok(p) => Some(p),
        Err(e) => {
            log.warn(&format!(
                "{} could not be read ({e}); starting from defaults",
                path.display()
            ));
            None
        }
    }
}

/// Writes the profile beside its old copy, then puts it in place.
fn save_profile(path: &Path, profile: &RigProfile, log: &Log) {
    let write = || -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(profile)?)?;
        std::fs::rename(&tmp, path)
    };
    match write() {
        Ok(()) => log.info(&format!("saved the profile to {}", path.display())),
        Err(e) => log.error(&format!("could not save {}: {e}", path.display())),
    }
}

/// Logs what matters, and saves the profile when its calibration changes.
fn watch(events: Receiver<EventRecord>, handle: Handle, path: PathBuf, log: Arc<Log>) {
    for rec in events {
        match &rec.event {
            Event::AppState(s) => log.info(&format!("state: {}", s.name())),
            Event::Alert { message, kind } => log.warn(&format!("alert ({kind:?}): {message}")),
            Event::EquipmentChanged { camera, output } => log.info(&format!(
                "equipment: camera {}, mount {}",
                if *camera { "connected" } else { "disconnected" },
                if *output { "connected" } else { "disconnected" },
            )),
            Event::CalibrationComplete => log.info("calibration complete"),
            Event::CalibrationFailed(why) => log.warn(&format!("calibration failed: {why}")),
            Event::CalibrationRestored(advisories) => {
                log.info(&format!("calibration restored {advisories:?}"))
            }
            Event::StarLost { .. } => log.warn("star lost"),
            Event::PulseFailed { pulse, error } => {
                log.warn(&format!("pulse {pulse:?} failed: {error:?}"))
            }
            Event::SettleDone(done) => log.info(&format!("settle done: {done:?}")),
            Event::JobFailed(why) => log.warn(&format!("run failed: {why}")),
            _ => {}
        }
        if matches!(
            rec.event,
            Event::CalibrationSaved(_) | Event::CalibrationDataFlipped
        ) && let Ok(Reply::Profile(p)) = handle.call(Command::Profile)
        {
            save_profile(&path, &p, &log);
        }
    }
}

fn run(args: Args) -> Result<(), String> {
    let (config, source) = load_config(args.config.as_deref())?;
    let profile_config = config.profile_for(args.instance);

    if args.discover {
        let found = tomoshibi_ascom::alpaca::discover(std::time::Duration::from_secs(2))
            .map_err(|e| format!("Alpaca discovery failed: {e}"))?;
        if found.is_empty() {
            println!("no Alpaca server answered");
        }
        for d in found {
            let kind = d.device_type.to_ascii_lowercase();
            if matches!(kind.as_str(), "camera" | "telescope") {
                let table = if kind == "camera" { "camera" } else { "mount" };
                println!(
                    "{}: {table} = {{ driver = \"alpaca\", address = \"{}\", device = {} }}",
                    d.name, d.address, d.number
                );
            } else {
                println!(
                    "{} ({} {} at {})",
                    d.name, d.device_type, d.number, d.address
                );
            }
        }
        return Ok(());
    }
    if let Some(kind) = &args.choose {
        return choose(kind);
    }

    if args.list_cameras {
        let found = list_cameras(&regain_settings(&profile_config.camera))
            .map_err(|e| format!("regain could not list cameras: {e:?}"))?;
        if found.is_empty() {
            println!("regain found no camera");
        }
        for c in found {
            println!("{}\t{}", c.model, c.serial.unwrap_or_default());
        }
        return Ok(());
    }

    let state_dir = config
        .state_dir
        .clone()
        .or_else(|| config::config_home().map(|h| h.join("tomoshibi")))
        .unwrap_or_else(|| PathBuf::from("."));
    let log_dir = config
        .log_dir
        .clone()
        .unwrap_or_else(|| state_dir.join("logs"));
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H%M%S").to_string();
    let log = Arc::new(
        Log::open(&log_dir, &stamp, args.instance).unwrap_or_else(|e| {
            let l = Log::stderr();
            l.error(&format!(
                "could not open the log in {}: {e}",
                log_dir.display()
            ));
            l
        }),
    );
    log.info(&format!(
        "tomoshibi-phd2 {} instance {}",
        env!("CARGO_PKG_VERSION"),
        args.instance
    ));
    match &source {
        Some(p) => log.info(&format!("configuration: {}", p.display())),
        None => log.info("no configuration file: a synthetic camera and mount"),
    }
    if !args.ignored.is_empty() {
        log.warn(&format!("ignored arguments: {:?}", args.ignored));
    }

    let path = profile_file(&state_dir, &profile_config.name);
    let profile = profile_config.apply(load_profile(&path, &log));
    log.info(&format!(
        "profile {:?} ({}); saved calibration: {}",
        profile.name,
        path.display(),
        if profile.calibration.is_some() {
            "yes"
        } else {
            "no"
        }
    ));
    let (camera, output) = devices(&profile_config, &log)?;
    log.info(&format!(
        "camera: {:?}; mount: {}",
        profile_config.camera,
        output.name()
    ));

    let clock: Arc<dyn Clock> = Arc::new(LocalClock::default());
    let mut session = Session::new(
        SessionConfig::new(profile.clone()),
        camera,
        output,
        Arc::clone(&clock),
    );
    let guide_log = log_dir.join(format!(
        "PHD2_GuideLog_{stamp}{}.txt",
        if args.instance > 1 {
            format!("_{}", args.instance)
        } else {
            String::new()
        }
    ));
    match std::fs::File::create(&guide_log).and_then(|f| {
        let setup = LogSetup {
            profile: profile.name.clone(),
            server_enabled: true,
            pixel_scale: profile.pixel_scale().unwrap_or(1.0),
            focal_length_mm: profile.focal_length_mm,
            ..LogSetup::default()
        };
        GuideLogWriter::new(
            Box::new(f) as Box<dyn std::io::Write + Send>,
            setup,
            &format!("tomoshibi-phd2 {}", env!("CARGO_PKG_VERSION")),
            &clock.timestamp(),
        )
    }) {
        Ok(w) => {
            session.set_log(Some(w));
            log.info(&format!("guide log: {}", guide_log.display()));
        }
        Err(e) => log.warn(&format!("no guide log: {e}")),
    }

    let runner = Runner::spawn(session, Arc::clone(&clock));
    let handle = runner.handle();
    let events = handle
        .subscribe()
        .map_err(|e| format!("could not watch the session: {e}"))?;
    let watcher = {
        let (handle, path, log) = (handle.clone(), path.clone(), Arc::clone(&log));
        std::thread::spawn(move || watch(events, handle, path, log))
    };

    let mut server_config = ServerConfig {
        instance: args.instance,
        ..ServerConfig::default()
    };
    if let Some(b) = &config.bind {
        server_config.bind = Some(
            b.parse()
                .map_err(|e| format!("bad bind address {b:?}: {e}"))?,
        );
    }
    let server = match Server::start(handle, server_config) {
        Ok(s) => s,
        Err(e) => {
            let session = runner.shutdown();
            drop(session);
            return Err(format!(
                "could not listen on PHD2's port for instance {} ({e}); is another guider running?",
                args.instance
            ));
        }
    };
    log.info(&format!("listening on {}", server.local_addr()));

    while !runner.is_finished() {
        std::thread::sleep(Duration::from_millis(250));
    }
    log.info("shutting down");
    server.stop();
    let mut session = runner.wait();
    save_profile(&path, session.profile(), &log);
    if let Some(w) = session.take_log() {
        let _ = w.close(&clock.timestamp());
    }
    drop(session);
    let _ = watcher.join();
    log.info("stopped");
    Ok(())
}

#[cfg(windows)]
fn choose(kind: &str) -> Result<(), String> {
    let device_type = if kind == "camera" {
        "Camera"
    } else {
        "Telescope"
    };
    match tomoshibi_ascom::com::choose(device_type, "")
        .map_err(|e| format!("the ASCOM Chooser failed: {e}"))?
    {
        Some(id) => {
            let table = if kind == "camera" { "camera" } else { "mount" };
            println!("{table} = {{ driver = \"ascom\", prog_id = \"{id}\" }}");
        }
        None => println!("nothing chosen"),
    }
    Ok(())
}

#[cfg(not(windows))]
fn choose(_kind: &str) -> Result<(), String> {
    Err("the ASCOM Chooser needs Windows; use --discover for Alpaca devices".into())
}

fn main() -> ExitCode {
    launch::prepare();
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if args.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if args.version {
        println!("tomoshibi-phd2 {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            Log::stderr().error(&e);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(a: &[&str]) -> Result<Args, String> {
        Args::parse(a.iter().map(|s| s.to_string()))
    }

    #[test]
    fn instance_flags_are_taken_in_phd2s_forms() {
        assert_eq!(parse(&[]).unwrap().instance, 1);
        for a in [
            &["-i=2"][..],
            &["-i", "2"],
            &["-i2"],
            &["--instanceNumber=2"],
            &["--instance", "2"],
        ] {
            assert_eq!(parse(a).unwrap().instance, 2, "{a:?}");
        }
        assert!(parse(&["-i=0"]).is_err());
        assert!(parse(&["-i=x"]).is_err());
        let a = parse(&["-l=fr", "--config", "x.toml", "--list-cameras"]).unwrap();
        assert_eq!(a.ignored, ["-l=fr"]);
        assert_eq!(a.config, Some(PathBuf::from("x.toml")));
        assert!(a.list_cameras);
    }

    #[test]
    fn profile_names_make_safe_file_names() {
        let p = profile_file(Path::new("s"), "Guide scope / ASI120");
        assert_eq!(
            p,
            Path::new("s")
                .join("profiles")
                .join("Guide_scope___ASI120.json")
        );
    }
}
