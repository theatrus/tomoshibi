// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! The Alpaca camera and mount against a small Alpaca server in the test.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tomoshibi::Direction;
use tomoshibi::transform::{GuidePulse, PierSide};
use tomoshibi_ascom::alpaca::AlpacaBackend;
use tomoshibi_ascom::{AscomCamera, AscomMount, CameraOptions};
use tomoshibi_runtime::device::{DeviceError, GuideCamera, GuideOutput};

const W: usize = 8;
const H: usize = 6;

#[derive(Default)]
struct Fake {
    connected: HashMap<String, bool>,
    exposure_end: Option<Instant>,
    light: Option<bool>,
    pulse_end: Option<Instant>,
    pulses: Vec<(i64, i64)>,
    slewing: bool,
    puts: Vec<String>,
    imagebytes: bool,
}

fn pixel(x: usize, y: usize) -> u16 {
    (y * 100 + x) as u16
}

fn respond(stream: &mut TcpStream, kind: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn handle(mut stream: TcpStream, fake: &Mutex<Fake>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let mut length = 0;
    let mut accept = String::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).unwrap();
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        let (k, v) = h.split_once(':').unwrap();
        match k.to_ascii_lowercase().as_str() {
            "content-length" => length = v.trim().parse().unwrap(),
            "accept" => accept = v.trim().to_string(),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let form: HashMap<String, String> = String::from_utf8(body)
        .unwrap()
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), v.replace("%2C", ",")))
        .collect();
    let path = target.split('?').next().unwrap();
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    // api / v1 / type / number / member
    let (device, member) = (segments[2], segments[4]);
    let mut f = fake.lock().unwrap();
    let now = Instant::now();
    let value: Value = match (method.as_str(), device, member) {
        ("PUT", _, "connected") => {
            f.connected
                .insert(device.into(), form["Connected"] == "True");
            Value::Null
        }
        ("GET", _, "connected") => json!(f.connected.get(device).copied().unwrap_or(false)),
        ("GET", "camera", "name") => json!("Fake camera"),
        ("GET", "camera", "cameraxsize") => json!(W),
        ("GET", "camera", "cameraysize") => json!(H),
        ("GET", "camera", "pixelsizex") => json!(3.76),
        ("GET", "camera", "hasshutter") => json!(true),
        ("GET", "camera", "gain") => json!(120),
        ("PUT", "camera", "startexposure") => {
            assert!(f.connected["camera"], "exposure before connecting");
            let seconds: f64 = form["Duration"].parse().unwrap();
            f.light = Some(form["Light"] == "True");
            f.exposure_end = Some(now + Duration::from_secs_f64(seconds));
            Value::Null
        }
        ("GET", "camera", "imageready") => json!(f.exposure_end.is_some_and(|e| now >= e)),
        ("GET", "camera", "imagearray") => {
            if accept.contains("imagebytes") && f.imagebytes {
                let words = [1i32, 0, 0, 0, 44, 2, 8, 2, W as i32, H as i32, 0];
                let mut b: Vec<u8> = words.iter().flat_map(|v| v.to_le_bytes()).collect();
                for x in 0..W {
                    for y in 0..H {
                        b.extend(pixel(x, y).to_le_bytes());
                    }
                }
                respond(&mut stream, "application/imagebytes", &b);
                return;
            }
            let columns: Vec<Vec<u16>> = (0..W)
                .map(|x| (0..H).map(|y| pixel(x, y)).collect())
                .collect();
            let body = json!({"Type": 2, "Rank": 2, "Value": columns,
                "ErrorNumber": 0, "ErrorMessage": ""});
            respond(&mut stream, "application/json", body.to_string().as_bytes());
            return;
        }
        ("PUT", "camera", m) => {
            let v = form
                .iter()
                .find(|(k, _)| k.to_ascii_lowercase() == m)
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            f.puts.push(format!("{m}={v}"));
            Value::Null
        }
        ("GET", "telescope", "name") => json!("Fake mount"),
        ("GET", "telescope", "canpulseguide") => json!(true),
        ("GET", "telescope", "slewing") => json!(f.slewing),
        ("GET", "telescope", "ispulseguiding") => json!(f.pulse_end.is_some_and(|e| now < e)),
        ("PUT", "telescope", "pulseguide") => {
            let d: i64 = form["Direction"].parse().unwrap();
            let ms: i64 = form["Duration"].parse().unwrap();
            f.pulses.push((d, ms));
            f.pulse_end = Some(now + Duration::from_millis(ms as u64));
            Value::Null
        }
        ("GET", "telescope", "declination") => json!(30.0),
        ("GET", "telescope", "rightascension") => json!(6.0),
        ("GET", "telescope", "sideofpier") => json!(1),
        ("GET", "telescope", "guideraterightascension") => json!(0.5 * 15.041 / 3600.0),
        ("GET", "telescope", "guideratedeclination") => json!(0.5 * 15.041 / 3600.0),
        _ => {
            let body = json!({"Value": null, "ErrorNumber": 0x400,
                "ErrorMessage": format!("{member} is not implemented")});
            respond(&mut stream, "application/json", body.to_string().as_bytes());
            return;
        }
    };
    let body = json!({"Value": value, "ErrorNumber": 0, "ErrorMessage": "",
        "ClientTransactionID": 0, "ServerTransactionID": 0});
    respond(&mut stream, "application/json", body.to_string().as_bytes());
}

fn serve() -> (String, Arc<Mutex<Fake>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let fake = Arc::new(Mutex::new(Fake::default()));
    let shared = Arc::clone(&fake);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let f = Arc::clone(&shared);
            std::thread::spawn(move || handle(stream, &f));
        }
    });
    (address, fake)
}

#[test]
fn an_alpaca_camera_takes_frames_both_ways() {
    let (address, fake) = serve();
    let backend = AlpacaBackend::new(&address, "camera", 0).unwrap();
    let mut camera = AscomCamera::new(backend, CameraOptions { gain: Some(150) });
    assert_eq!(
        camera.capture(100, 1000).unwrap_err(),
        DeviceError::NotConnected
    );
    camera.connect().unwrap();
    let p = camera.properties();
    assert_eq!((p.name.as_str(), p.width, p.height), ("Fake camera", W, H));
    assert_eq!(p.pixel_size_um, Some(3.76));
    assert!(p.has_shutter);
    {
        let f = fake.lock().unwrap();
        assert!(f.puts.contains(&"gain=150".to_string()), "{:?}", f.puts);
        assert!(f.puts.contains(&format!("numx={W}")), "{:?}", f.puts);
    }
    for imagebytes in [false, true] {
        fake.lock().unwrap().imagebytes = imagebytes;
        let started = Instant::now();
        let frame = camera.capture(200, 2000).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(200));
        assert_eq!((frame.width(), frame.height()), (W, H));
        for (x, y) in [(0, 0), (7, 0), (3, 5), (7, 5)] {
            assert_eq!(
                frame.data()[y * W + x],
                pixel(x, y),
                "imagebytes {imagebytes} at {x},{y}"
            );
        }
        assert_eq!(fake.lock().unwrap().light, Some(true));
    }
    camera.set_shutter_closed(true);
    camera.capture(10, 2000).unwrap();
    assert_eq!(
        fake.lock().unwrap().light,
        Some(false),
        "a dark keeps the shutter shut"
    );
    camera.disconnect();
    assert!(!fake.lock().unwrap().connected["camera"]);
}

#[test]
fn an_alpaca_mount_guides_and_reports() {
    let (address, fake) = serve();
    let backend = AlpacaBackend::new(&address, "telescope", 0).unwrap();
    let mut mount = AscomMount::new(backend);
    mount.connect().unwrap();
    assert_eq!(mount.name(), "Fake mount");
    let started = Instant::now();
    mount
        .pulse(
            GuidePulse {
                direction: Direction::West,
                duration_ms: 300,
            },
            2300,
        )
        .unwrap();
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "a pulse returns when it has finished"
    );
    mount
        .pulse(
            GuidePulse {
                direction: Direction::North,
                duration_ms: 50,
            },
            2050,
        )
        .unwrap();
    assert_eq!(fake.lock().unwrap().pulses, vec![(3, 300), (0, 50)]);

    let r = mount.report().unwrap();
    assert!((r.pointing.declination.unwrap() - 30f64.to_radians()).abs() < 1e-12);
    assert!((r.pointing.right_ascension.unwrap() - 90f64.to_radians()).abs() < 1e-12);
    assert_eq!(r.pointing.pier_side, PierSide::West);
    let (ra, dec) = r.guide_speeds.unwrap();
    assert!((ra - 7.5205).abs() < 1e-3 && (ra - dec).abs() < 1e-12);

    fake.lock().unwrap().slewing = true;
    let refused = mount.pulse(
        GuidePulse {
            direction: Direction::East,
            duration_ms: 100,
        },
        2100,
    );
    assert_eq!(refused, Err(DeviceError::Slewing));

    // The imaging program shares this mount: disconnecting the guider
    // must not disconnect it.
    mount.disconnect();
    assert!(fake.lock().unwrap().connected["telescope"]);
}

#[test]
fn ascom_errors_come_back_as_messages() {
    let (address, _fake) = serve();
    let backend = AlpacaBackend::new(&address, "camera", 0).unwrap();
    let mut camera = AscomCamera::new(backend, CameraOptions::default());
    camera.connect().unwrap();
    let e = camera.backend_mut();
    let err = tomoshibi_ascom::Backend::get(e, "CCDTemperature").unwrap_err();
    assert!(
        matches!(&err, DeviceError::Failed(m) if m.contains("0x400") && m.contains("not implemented")),
        "{err:?}"
    );
    // Nothing listens here.
    let backend = AlpacaBackend::new("127.0.0.1:1", "camera", 0).unwrap();
    let mut camera = AscomCamera::new(backend, CameraOptions::default());
    assert!(camera.connect().is_err());
}
