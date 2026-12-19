// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! The program driven as NINA drives PHD2 (NINA's `PHD2Guider`): started
//! with `-i=N`, connected over TCP, then guided, dithered, paused, stopped
//! and shut down, in real time on the synthetic rig. A second run finds
//! the calibration the first one saved.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const INSTANCE: u32 = 7;
const PORT: u16 = 4400 + INSTANCE as u16 - 1;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tomoshibi-phd2-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The guider process, killed if the test fails.
struct Guider(Child);

impl Guider {
    fn start(config: &Path) -> Self {
        Self(
            Command::new(env!("CARGO_BIN_EXE_tomoshibi-phd2"))
                .arg(format!("-i={INSTANCE}"))
                .arg("--config")
                .arg(config)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    /// Waits for the guider to exit after `shutdown`.
    fn exited(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(s) = self.0.try_wait().unwrap() {
                return s;
            }
            assert!(Instant::now() < deadline, "the guider did not exit");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Guider {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Client {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    next_id: u64,
    events: Vec<Value>,
}

impl Client {
    fn connect() -> Self {
        let deadline = Instant::now() + Duration::from_secs(20);
        let stream = loop {
            match TcpStream::connect(("127.0.0.1", PORT)) {
                Ok(s) => break s,
                Err(e) if Instant::now() > deadline => panic!("no server: {e}"),
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        Self {
            reader: BufReader::new(stream.try_clone().unwrap()),
            writer: stream,
            next_id: 1,
            events: Vec::new(),
        }
    }

    fn line(&mut self) -> Value {
        let mut text = String::new();
        let n = self.reader.read_line(&mut text).unwrap();
        assert!(n > 0, "the server closed the connection");
        serde_json::from_str(&text).unwrap()
    }

    /// NINA's ids are GUID strings.
    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = format!("nina-{}", self.next_id);
        self.next_id += 1;
        let mut req = json!({"id": id, "method": method});
        if !params.is_null() {
            req["params"] = params;
        }
        writeln!(self.writer, "{req}").unwrap();
        loop {
            let v = self.line();
            if v.get("id") == Some(&json!(id)) {
                return v;
            }
            self.events.push(v);
        }
    }

    fn result(&mut self, method: &str, params: Value) -> Value {
        let r = self.call(method, params);
        assert!(r.get("error").is_none(), "{method}: {r}");
        r["result"].clone()
    }

    /// Waits for an event, looking first at those already read.
    fn event(&mut self, name: &str) -> Value {
        if let Some(i) = self.events.iter().position(|e| e["Event"] == name) {
            return self.events.drain(..=i).next_back().unwrap();
        }
        loop {
            let v = self.line();
            if v["Event"] == name {
                self.events.clear();
                return v;
            }
        }
    }

    fn wait_state(&mut self, state: &str) {
        let deadline = Instant::now() + Duration::from_secs(120);
        while self.result("get_app_state", Value::Null) != state {
            assert!(Instant::now() < deadline, "never {state}");
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// NINA's connect: profiles, equipment, lock shift, pixel scale.
    fn nina_connect(&mut self) {
        let version = self.event("Version");
        assert_eq!(version["PHDVersion"], "2.6.14", "{version}");
        let profile = self.result("get_profile", Value::Null);
        assert_eq!(profile["name"], "NINA test rig");
        let profiles = self.result("get_profiles", Value::Null);
        assert_eq!(profiles[0]["id"], profile["id"]);
        if self.result("get_connected", Value::Null) == false {
            assert_eq!(self.result("set_connected", json!([true])), json!(0));
        }
        assert_eq!(self.result("get_connected", Value::Null), true);
        let shift = self.result("get_lock_shift_params", Value::Null);
        assert_eq!(shift["enabled"], false);
        let scale = self
            .result("get_pixel_scale", Value::Null)
            .as_f64()
            .unwrap();
        assert!(scale > 0.0);
    }

    /// NINA's StartGuiding: state, calibrated, guide, star, guiding, settle.
    fn nina_start_guiding(&mut self, settle: &Value) -> bool {
        assert_eq!(self.result("get_app_state", Value::Null), "Stopped");
        let calibrated = self.result("get_calibrated", Value::Null) == true;
        let guide = json!({"settle": settle, "recalibrate": false});
        assert_eq!(self.result("guide", guide), json!(0));
        self.result("get_lock_shift_params", Value::Null);
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.result("get_lock_position", Value::Null).is_null() {
            assert!(Instant::now() < deadline, "no star selected");
            std::thread::sleep(Duration::from_millis(500));
        }
        self.wait_state("Guiding");
        let done = self.event("SettleDone");
        assert_eq!(done["Status"], 0, "{done}");
        calibrated
    }
}

#[test]
fn nina_starts_guides_dithers_and_stops_the_guider() {
    let dir = scratch("nina");
    let config = dir.join("tomoshibi-phd2.toml");
    std::fs::write(
        &config,
        r#"
state_dir = "state"
log_dir = "logs"
bind = "127.0.0.1:4406"

[[profile]]
name = "NINA test rig"
focal_length_mm = 200
exposure_ms = 300
camera = { driver = "synthetic" }
mount = { driver = "synthetic" }
"#,
    )
    .unwrap();
    let settle = json!({"pixels": 1.5, "time": 2, "timeout": 60});

    let mut guider = Guider::start(&config);
    let mut c = Client::connect();
    c.nina_connect();
    assert!(
        !c.nina_start_guiding(&settle),
        "calibrated before calibrating"
    );

    // NINA's Dither: while guiding, then wait for the settle
    assert_eq!(c.result("get_app_state", Value::Null), "Guiding");
    let dither = json!({"amount": 3.0, "raOnly": false, "settle": settle});
    assert_eq!(c.result("dither", dither), json!(0));
    let done = c.event("SettleDone");
    assert_eq!(done["Status"], 0, "{done}");

    // NINA's Pause and resume
    assert_eq!(c.result("set_paused", json!([true])), json!(0));
    c.event("Paused");
    assert_eq!(c.result("set_paused", json!([false])), json!(0));
    c.event("Resumed");
    c.event("GuideStep");

    // NINA's StopGuiding
    assert_eq!(c.result("stop_capture", Value::Null), json!(0));
    c.wait_state("Stopped");

    assert_eq!(c.result("shutdown", Value::Null), json!(0));
    let status = guider.exited();
    assert!(status.success(), "{status}");
    drop(c);

    let saved = std::fs::read_to_string(dir.join("state/profiles/NINA_test_rig.json")).unwrap();
    let saved: Value = serde_json::from_str(&saved).unwrap();
    assert!(!saved["calibration"].is_null(), "no calibration saved");
    let logs: Vec<_> = std::fs::read_dir(dir.join("logs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(
        logs.iter().any(|n| n.starts_with("PHD2_GuideLog_")),
        "{logs:?}"
    );

    // the next night: the calibration is restored when NINA connects
    let mut guider = Guider::start(&config);
    let mut c = Client::connect();
    c.nina_connect();
    assert_eq!(c.result("get_calibrated", Value::Null), true);
    assert!(
        c.nina_start_guiding(&settle),
        "the calibration was not restored"
    );
    assert_eq!(c.result("stop_capture", Value::Null), json!(0));
    c.wait_state("Stopped");
    assert_eq!(c.result("shutdown", Value::Null), json!(0));
    assert!(guider.exited().success());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_second_guider_on_the_same_port_exits_with_an_error() {
    let dir = scratch("second");
    let config = dir.join("c.toml");
    std::fs::write(
        &config,
        "state_dir = \"s\"\nlog_dir = \"l\"\nbind = \"127.0.0.1:4410\"\n",
    )
    .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:4410").unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_tomoshibi-phd2"))
        .args(["-i=11", "--config"])
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    drop(listener);
}
