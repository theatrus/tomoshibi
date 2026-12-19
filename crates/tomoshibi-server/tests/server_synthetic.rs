//! The PHD2-compatible server over TCP, driving a synthetic session as a
//! PHD2 client would.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tomoshibi::profile::RigProfile;
use tomoshibi_runtime::sim::SimRig;
use tomoshibi_runtime::{Runner, Session, SessionConfig};
use tomoshibi_server::{Server, ServerConfig};
use tomoshibi_synth::mount::MountParams;

fn start(seed: u64) -> (SimRig, Runner, Server) {
    let rig = SimRig::new(
        MountParams {
            camera_angle: 20.0,
            declination: 10.0,
            ra_drift: 0.05,
            ..MountParams::default()
        },
        seed,
    );
    let profile = RigProfile {
        name: "synthetic".into(),
        exposure_ms: 2000,
        pixel_size_um: 3.75,
        focal_length_mm: 400,
        ..RigProfile::default()
    };
    let session = Session::new(
        SessionConfig::new(profile),
        Box::new(rig.camera()),
        Box::new(rig.output()),
        Arc::new(rig.clock()),
    );
    let runner = Runner::spawn(session, Arc::new(rig.clock()));
    let server = Server::start(
        runner.handle(),
        ServerConfig {
            bind: Some("127.0.0.1:0".parse().unwrap()),
            host_name: "testhost".into(),
            ..ServerConfig::default()
        },
    )
    .unwrap();
    (rig, runner, server)
}

struct Client {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    next_id: i64,
    /// Every line received, in order.
    lines: Vec<Value>,
    raw: Vec<String>,
}

impl Client {
    fn connect(server: &Server) -> Self {
        let stream = TcpStream::connect(server.local_addr()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        Self {
            reader: BufReader::new(stream.try_clone().unwrap()),
            writer: stream,
            next_id: 1,
            lines: Vec::new(),
            raw: Vec::new(),
        }
    }

    fn send(&mut self, text: &str) {
        self.writer.write_all(text.as_bytes()).unwrap();
        self.writer.write_all(b"\r\n").unwrap();
    }

    fn line(&mut self) -> Value {
        let mut s = String::new();
        if let Err(e) = self.reader.read_line(&mut s) {
            let n = self.raw.len().saturating_sub(6);
            panic!("no line in time ({e}); last lines: {:#?}", &self.raw[n..]);
        }
        assert!(s.ends_with("\r\n"), "lines end in CRLF: {s:?}");
        let v: Value = serde_json::from_str(s.trim_end()).unwrap();
        self.raw.push(s.trim_end().to_owned());
        self.lines.push(v.clone());
        v
    }

    /// Sends a request and reads until its response; returns the events
    /// that came before it and the response.
    fn call(&mut self, method: &str, params: Value) -> (Vec<Value>, Value) {
        let id = self.next_id;
        self.next_id += 1;
        let mut req = json!({"method": method, "id": id});
        if !params.is_null() {
            req["params"] = params;
        }
        self.send(&req.to_string());
        let mut events = Vec::new();
        loop {
            let v = self.line();
            if v.get("id") == Some(&json!(id)) {
                return (events, v);
            }
            events.push(v);
        }
    }

    fn result(&mut self, method: &str, params: Value) -> Value {
        let (_, r) = self.call(method, params);
        assert!(r.get("error").is_none(), "{method}: {r}");
        r["result"].clone()
    }

    fn error(&mut self, method: &str, params: Value) -> (i64, String) {
        let (_, r) = self.call(method, params);
        let e = &r["error"];
        (
            e["code"].as_i64().unwrap(),
            e["message"].as_str().unwrap().to_owned(),
        )
    }

    fn until_event(&mut self, name: &str) -> Value {
        for _ in 0..20_000 {
            let v = self.line();
            if v["Event"] == name {
                return v;
            }
        }
        panic!("no {name} event");
    }

    fn guide(&mut self) {
        assert_eq!(self.result("set_connected", json!([true])), json!(0));
        let settle = json!({"pixels": 1.5, "time": 6, "timeout": 60});
        assert_eq!(
            self.result("guide", json!({"settle": settle, "recalibrate": false})),
            json!(0)
        );
        let done = self.until_event("SettleDone");
        assert_eq!(done["Status"], 0, "{done}");
    }
}

#[test]
fn a_client_is_caught_up_on_connect() {
    let (_rig, runner, server) = start(1);
    let mut c = Client::connect(&server);
    let version = c.line();
    assert_eq!(version["Event"], "Version");
    assert_eq!(version["PHDVersion"], "2.6.14");
    assert_eq!(version["MsgVersion"], 1);
    assert_eq!(version["Host"], "testhost");
    assert_eq!(version["Inst"], 1);
    // the timestamp has three decimals
    let raw = &c.raw[0];
    let ts = raw.split("\"Timestamp\":").nth(1).unwrap();
    let ts = ts.split(',').next().unwrap();
    assert_eq!(ts.split('.').nth(1).unwrap().len(), 3, "{raw}");
    let state = c.line();
    assert_eq!(state["Event"], "AppState");
    assert_eq!(state["State"], "Stopped");
    assert_eq!(c.result("get_app_state", Value::Null), json!("Stopped"));
    assert_eq!(c.result("get_connected", Value::Null), json!(false));
    server.stop();
    runner.shutdown();
}

#[test]
fn a_client_guides_dithers_and_stops() {
    let (_rig, runner, server) = start(2);
    let mut c = Client::connect(&server);
    c.guide();
    for name in [
        "StartCalibration",
        "Calibrating",
        "CalibrationComplete",
        "StartGuiding",
        "GuideStep",
        "SettleBegin",
        "Settling",
        "ConfigurationChange",
    ] {
        assert!(
            c.lines.iter().any(|v| v["Event"] == name),
            "no {name} event"
        );
    }
    let step = c.lines.iter().find(|v| v["Event"] == "GuideStep").unwrap();
    for field in [
        "Frame",
        "Time",
        "Mount",
        "dx",
        "dy",
        "RADistanceRaw",
        "DECDistanceGuide",
        "StarMass",
        "SNR",
        "HFD",
        "AvgDist",
    ] {
        assert!(step.get(field).is_some(), "GuideStep lacks {field}: {step}");
    }
    assert_eq!(step["Mount"], "Synthetic mount");
    assert_eq!(c.result("get_app_state", Value::Null), json!("Guiding"));
    assert_eq!(c.result("get_calibrated", Value::Null), json!(true));
    assert_eq!(c.result("get_settling", Value::Null), json!(false));
    let cal = c.result("get_calibration_data", json!(["mount"]));
    assert_eq!(cal["calibrated"], true);
    assert!(cal["xRate"].as_f64().unwrap() > 1.0, "{cal}");
    assert_eq!(cal["xParity"], "+");
    let lock = c.result("get_lock_position", Value::Null);
    assert_eq!(lock.as_array().unwrap().len(), 2);

    // the dither's events come before its response
    let settle = json!({"pixels": 1.5, "time": 6, "timeout": 60});
    let (before, r) = c.call(
        "dither",
        json!({"amount": 3, "raOnly": false, "settle": settle}),
    );
    assert_eq!(r["result"], 0);
    let names: Vec<&str> = before.iter().filter_map(|v| v["Event"].as_str()).collect();
    let pos = |n: &str| {
        names
            .iter()
            .position(|x| *x == n)
            .unwrap_or_else(|| panic!("no {n} in {names:?}"))
    };
    assert!(pos("GuidingDithered") < pos("SettleBegin"), "{names:?}");
    let done = c.until_event("SettleDone");
    assert_eq!(done["Status"], 0);

    let (before, r) = c.call("stop_capture", Value::Null);
    assert_eq!(r["result"], 0);
    let names: Vec<&str> = before.iter().filter_map(|v| v["Event"].as_str()).collect();
    let pos = |n: &str| {
        names
            .iter()
            .position(|x| *x == n)
            .unwrap_or_else(|| panic!("no {n} in {names:?}"))
    };
    assert!(
        pos("GuidingStopped") < pos("LoopingExposuresStopped"),
        "{names:?}"
    );
    assert_eq!(c.result("get_app_state", Value::Null), json!("Stopped"));
    server.stop();
    runner.shutdown();
}

#[test]
fn a_second_client_is_caught_up_while_guiding() {
    let (_rig, runner, server) = start(3);
    let mut a = Client::connect(&server);
    a.guide();
    let mut b = Client::connect(&server);
    let mut names = Vec::new();
    loop {
        let v = b.line();
        let name = v["Event"].as_str().unwrap().to_owned();
        let last = name == "AppState";
        if last {
            assert_eq!(v["State"], "Guiding");
        }
        names.push(name);
        if last {
            break;
        }
    }
    assert_eq!(
        names,
        [
            "Version",
            "LockPositionSet",
            "StarSelected",
            "CalibrationComplete",
            "StartGuiding",
            "AppState"
        ]
    );
    server.stop();
    runner.shutdown();
}

#[test]
fn errors_are_answered_as_phd2_answers_them() {
    let (_rig, runner, server) = start(4);
    let mut c = Client::connect(&server);
    c.line();
    c.line();
    let settle = json!({"pixels": 1.5, "time": 6, "timeout": 60});
    assert_eq!(
        c.error("guide", json!([settle])),
        (1, "all equipment must be connected first".into())
    );
    assert_eq!(
        c.error("no_such_method", Value::Null),
        (-32601, "method not found".into())
    );
    assert_eq!(
        c.error("guide", json!({"settle": 5})),
        (-32602, "expected settle object param".into())
    );
    assert_eq!(
        c.error("guide", json!({"settle": {"pixels": 1}})),
        (-32602, "invalid settle params".into())
    );
    assert_eq!(
        c.error("set_connected", json!([1])),
        (-32602, "expected connected boolean param".into())
    );
    assert_eq!(
        c.error("set_exposure", json!([1234])),
        (1, "could not set exposure duration".into())
    );
    assert_eq!(
        c.error("clear_calibration", json!(["sideways"])),
        (
            -32602,
            "expected param \"mount\", \"ao\", or \"both\"".into()
        )
    );
    assert_eq!(
        c.error("set_lock_position", json!([10.0, 10.0])),
        (-32600, "could not set lock position".into())
    );
    assert_eq!(
        c.error("get_star_image", Value::Null),
        (2, "no star selected".into())
    );
    assert_eq!(
        c.error("set_algo_param", json!(["ra", "x", 1])),
        (1, "set_algo_param is not supported".into())
    );

    // a parse error is answered with id null
    c.send("{\"method\": \"get_app_state\", \"id\": 9");
    let r = c.line();
    assert_eq!(r["error"]["code"], -32700);
    assert_eq!(r["id"], Value::Null);
    // so is a blank line
    c.send("");
    assert_eq!(c.line()["error"]["code"], -32700);
    // a request without a method
    c.send("{\"id\": 3}");
    let r = c.line();
    assert_eq!(r["error"]["code"], -32600);
    assert_eq!(r["error"]["message"], "invalid request - missing method");
    // a notification is carried out without an answer
    c.send("{\"method\":\"set_exposure\",\"params\":[1000]}");
    assert_eq!(c.result("get_exposure", Value::Null), json!(1000));
    // a batch is answered as one array, without its notifications
    c.send("[{\"method\":\"get_exposure\",\"id\":\"a\"},{\"method\":\"set_exposure\",\"params\":[2000]},{\"method\":\"get_exposure\",\"id\":\"b\"}]");
    let r = c.line();
    let r = r.as_array().unwrap();
    assert_eq!(r.len(), 2);
    assert_eq!(r[0]["id"], "a");
    assert_eq!(r[0]["result"], 1000);
    assert_eq!(r[1]["result"], 2000);
    // an overlong line is refused
    c.send(&format!(
        "{{\"method\":\"get_exposure\",\"id\":1,\"pad\":\"{}\"}}",
        "x".repeat(2000)
    ));
    let r = c.line();
    assert_eq!(r["error"]["code"], -32603);
    assert_eq!(r["error"]["message"], "too big");
    // and the connection still works
    assert_eq!(c.result("get_exposure", Value::Null), json!(2000));
    server.stop();
    runner.shutdown();
}

#[test]
fn settings_and_images_can_be_read_and_changed() {
    let (_rig, runner, server) = start(5);
    let mut c = Client::connect(&server);
    let durations = c.result("get_exposure_durations", Value::Null);
    assert_eq!(durations.as_array().unwrap().len(), 22);
    assert_eq!(
        c.result("get_profile", Value::Null),
        json!({"id": 1, "name": "synthetic"})
    );
    assert_eq!(c.result("set_dec_guide_mode", json!(["north"])), json!(0));
    assert_eq!(c.result("get_dec_guide_mode", Value::Null), json!("North"));
    assert_eq!(c.result("set_dec_guide_mode", json!(["Auto"])), json!(0));
    assert_eq!(
        c.result("set_guide_output_enabled", json!([false])),
        json!(0)
    );
    assert_eq!(
        c.result("get_guide_output_enabled", Value::Null),
        json!(false)
    );
    assert_eq!(
        c.result("set_guide_output_enabled", json!([true])),
        json!(0)
    );
    assert_eq!(
        c.result(
            "set_variable_delay_settings",
            json!({"Enabled": true, "ShortDelaySeconds": 2.9, "LongDelaySeconds": 15})
        ),
        json!(0)
    );
    assert_eq!(
        c.result("get_variable_delay_settings", Value::Null),
        json!({"Enabled": true, "ShortDelaySeconds": 2, "LongDelaySeconds": 15})
    );
    assert_eq!(
        c.result("set_variable_delay_settings", json!([false, 1, 10])),
        json!(0)
    );
    let scale = c.result("get_pixel_scale", Value::Null).as_f64().unwrap();
    assert!((scale - 1.93).abs() < 0.01, "{scale}");

    assert_eq!(c.result("set_connected", json!([true])), json!(0));
    assert_eq!(
        c.result("get_camera_frame_size", Value::Null),
        json!([240, 240])
    );
    let equipment = c.result("get_current_equipment", Value::Null);
    assert_eq!(equipment["camera"]["connected"], true);
    assert_eq!(equipment["mount"]["name"], "Synthetic mount");
    assert_eq!(c.result("guide_pulse", json!([300, "w"])), json!(0));
    assert_eq!(
        c.result("guide_pulse", json!({"amount": -300, "direction": "West"})),
        json!(0)
    );

    assert_eq!(
        c.result("capture_single_frame", json!({"exposure": 1000})),
        json!(0)
    );
    let done = c.until_event("SingleFrameComplete");
    assert_eq!(done["Success"], true);

    assert_eq!(c.result("loop", Value::Null), json!(0));
    c.until_event("LoopingExposures");
    let star = c.result("find_star", Value::Null);
    let star = star.as_array().unwrap();
    assert!((star[0].as_f64().unwrap() - 120.0).abs() < 3.0);
    c.until_event("LoopingExposures");
    let image = c.result("get_star_image", json!([31]));
    assert_eq!(image["width"], 31);
    assert_eq!(image["height"], 31);
    let pixels = image["pixels"].as_str().unwrap();
    assert_eq!(pixels.len(), (31 * 31 * 2usize).div_ceil(3) * 4);
    let pos = image["star_pos"].as_array().unwrap();
    assert!((pos[0].as_f64().unwrap() - 15.0).abs() < 1.5, "{image}");

    assert_eq!(c.result("set_paused", json!([true, "full"])), json!(0));
    assert_eq!(c.result("get_paused", Value::Null), json!(true));
    assert_eq!(c.result("get_app_state", Value::Null), json!("Paused"));
    assert_eq!(c.result("set_paused", json!([false])), json!(0));
    assert_eq!(c.result("stop_capture", Value::Null), json!(0));
    server.stop();
    runner.shutdown();
}

#[test]
fn lock_shift_is_set_as_nina_sets_it() {
    let (rig, runner, server) = start(6);
    let mut c = Client::connect(&server);
    assert_eq!(
        c.result("get_lock_shift_params", Value::Null),
        json!({"enabled": false})
    );
    // NINA's SetShiftRate: the rate as an object, then enable
    let rate = json!({"axes": "RA/Dec", "units": "arcsec/hr", "rate": [36.0, -18.5]});
    assert_eq!(c.result("set_lock_shift_params", rate), json!(0));
    assert_eq!(
        c.result("get_lock_shift_enabled", Value::Null),
        json!(false)
    );
    assert_eq!(c.result("set_lock_shift_enabled", json!([true])), json!(0));
    assert_eq!(
        c.result("get_lock_shift_params", Value::Null),
        json!({"enabled": true, "rate": [36.0, -18.5], "units": "arcsec/hr", "axes": "RA/Dec"})
    );
    // the camera rate is known only once guiding has worked it out
    assert_eq!(
        c.result("get_lock_shift_params", json!(["camera"])),
        json!({"enabled": true})
    );
    c.guide();
    let camera = c.result("get_lock_shift_params", json!({"axes": "x/y"}));
    assert_eq!(camera["units"], "pixels/hr", "{camera}");
    assert_eq!(camera["axes"], "X/Y", "{camera}");
    // the RA rate is in seconds of RA, so it shrinks by cos(Dec) on the sky;
    // at 1.93"/px the speed on the camera follows, on whichever axes
    let dec = rig.sky().mount.params().declination.to_radians();
    let expected = (36.0 * dec.cos()).hypot(18.5) / 1.93;
    let r = camera["rate"].as_array().unwrap();
    let speed = r[0].as_f64().unwrap().hypot(r[1].as_f64().unwrap());
    assert!(
        (speed - expected).abs() < 0.05,
        "{camera}, expected {expected:.2}"
    );

    // the array form takes its first element
    let pixels = json!([{"rate": [3, 4], "units": "Pixels/hr", "axes": "x/y"}]);
    assert_eq!(c.result("set_lock_shift_params", pixels), json!(0));
    assert_eq!(
        c.result("get_lock_shift_params", Value::Null)["rate"],
        json!([3.0, 4.0])
    );
    for (params, message) in [
        (
            json!({"rate": [1], "units": "pixels/hr", "axes": "X/Y"}),
            "expected rate value array",
        ),
        (
            json!({"rate": [1, 2], "units": "deg/hr", "axes": "X/Y"}),
            "expected units 'arcsec/hr' or 'pixels/hr'",
        ),
        (
            json!({"rate": [1, 2], "units": "pixels/hr"}),
            "expected axes 'RA/Dec' or 'X/Y'",
        ),
    ] {
        assert_eq!(
            c.error("set_lock_shift_params", params),
            (-32602, message.to_owned())
        );
    }
    assert_eq!(
        c.error("set_lock_shift_enabled", json!(["yes"])),
        (-32602, "expected enabled boolean param".to_owned())
    );
    assert_eq!(c.result("set_lock_shift_enabled", json!([false])), json!(0));
    drop(c);
    server.stop();
    runner.shutdown();
}
