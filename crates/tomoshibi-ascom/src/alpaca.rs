// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! Alpaca devices over HTTP, and Alpaca discovery.
//!
//! Images are asked for as ImageBytes, Alpaca's binary image format, and
//! read as JSON from servers that do not offer it.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value as Json;
use tomoshibi_runtime::device::DeviceError;

use crate::member::{Arg, Backend, Image, Value};

/// The largest image response read, 512 MiB.
const IMAGE_LIMIT: u64 = 512 << 20;
const DISCOVERY_PORT: u16 = 32227;

/// One Alpaca device: `http://ADDRESS/api/v1/TYPE/NUMBER/`.
pub struct AlpacaBackend {
    agent: ureq::Agent,
    base: String,
    label: String,
    client_id: u32,
    transaction: AtomicU32,
    private_disconnect: bool,
}

fn failed(what: impl std::fmt::Display) -> DeviceError {
    DeviceError::Failed(what.to_string())
}

fn http(e: ureq::Error) -> DeviceError {
    match e {
        ureq::Error::Timeout(_) => DeviceError::Timeout,
        e => failed(format!("Alpaca request failed: {e}")),
    }
}

impl AlpacaBackend {
    /// `address` is `HOST:PORT`; `device_type` is ASCOM's, such as
    /// `camera` or `telescope`.
    pub fn new(address: &str, device_type: &str, number: u32) -> Result<Self, DeviceError> {
        let address = address
            .trim()
            .trim_start_matches("http://")
            .trim_end_matches('/');
        if address.is_empty() || address.contains(['/', '?', '#', ' ']) {
            return Err(failed(format!("invalid Alpaca address {address:?}")));
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .http_status_as_error(false)
            .build()
            .into();
        let device_type = device_type.to_ascii_lowercase();
        Ok(Self {
            agent,
            base: format!("http://{address}/api/v1/{device_type}/{number}/"),
            label: format!("Alpaca {device_type} {number} at {address}"),
            // Distinct per process, so a server can tell its clients apart.
            client_id: 1 + std::process::id() % 60000,
            transaction: AtomicU32::new(0),
            private_disconnect: device_type != "telescope",
        })
    }

    fn next(&self) -> String {
        (self.transaction.fetch_add(1, Ordering::Relaxed) + 1).to_string()
    }

    fn envelope(&self, body: &[u8], member: &str) -> Result<Json, DeviceError> {
        let v: Json = serde_json::from_slice(body)
            .map_err(|e| failed(format!("{member}: the server's reply is not JSON ({e})")))?;
        let code = v["ErrorNumber"].as_i64().unwrap_or(0);
        if code != 0 {
            let message = v["ErrorMessage"].as_str().unwrap_or("");
            return Err(failed(format!(
                "{member}: ASCOM error 0x{code:X}: {message}"
            )));
        }
        Ok(v)
    }

    fn read(
        &self,
        member: &str,
        mut response: ureq::http::Response<ureq::Body>,
    ) -> Result<(String, Vec<u8>), DeviceError> {
        let status = response.status();
        let kind = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let body = response
            .body_mut()
            .with_config()
            .limit(IMAGE_LIMIT)
            .read_to_vec()
            .map_err(http)?;
        if !status.is_success() {
            let text = String::from_utf8_lossy(&body);
            return Err(failed(format!(
                "{member}: HTTP {status}: {}",
                text.trim().chars().take(200).collect::<String>()
            )));
        }
        Ok((kind, body))
    }

    fn get_json(&self, member: &str) -> Result<Json, DeviceError> {
        let response = self
            .agent
            .get(format!("{}{}", self.base, member.to_ascii_lowercase()))
            .query("ClientID", self.client_id.to_string())
            .query("ClientTransactionID", self.next())
            .call()
            .map_err(http)?;
        let (_, body) = self.read(member, response)?;
        self.envelope(&body, member)
    }

    fn put_form(&self, member: &str, args: &[(&str, Arg)]) -> Result<Json, DeviceError> {
        let mut form: Vec<(String, String)> = args
            .iter()
            .map(|(name, arg)| ((*name).to_string(), arg.form()))
            .collect();
        form.push(("ClientID".into(), self.client_id.to_string()));
        form.push(("ClientTransactionID".into(), self.next()));
        let response = self
            .agent
            .put(format!("{}{}", self.base, member.to_ascii_lowercase()))
            .send_form(form)
            .map_err(http)?;
        let (_, body) = self.read(member, response)?;
        self.envelope(&body, member)
    }
}

fn value(v: &Json) -> Value {
    match v {
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => n
            .as_i64()
            .map(Value::Int)
            .unwrap_or_else(|| Value::Float(n.as_f64().unwrap_or(f64::NAN))),
        Json::String(s) => Value::Str(s.clone()),
        _ => Value::Empty,
    }
}

impl Backend for AlpacaBackend {
    fn describe(&self) -> String {
        self.label.clone()
    }

    fn get(&mut self, name: &str) -> Result<Value, DeviceError> {
        Ok(value(&self.get_json(name)?["Value"]))
    }

    fn put(&mut self, name: &str, value: Arg) -> Result<(), DeviceError> {
        self.put_form(name, &[(name, value)]).map(|_| ())
    }

    fn call(&mut self, name: &str, args: &[(&str, Arg)]) -> Result<Value, DeviceError> {
        Ok(value(&self.put_form(name, args)?["Value"]))
    }

    fn image(&mut self) -> Result<Image, DeviceError> {
        let response = self
            .agent
            .get(format!("{}imagearray", self.base))
            .header("Accept", "application/imagebytes")
            .query("ClientID", self.client_id.to_string())
            .query("ClientTransactionID", self.next())
            .call()
            .map_err(http)?;
        let (kind, body) = self.read("ImageArray", response)?;
        if kind.starts_with("application/imagebytes") {
            image_bytes(&body)
        } else {
            let v = self.envelope(&body, "ImageArray")?;
            json_image(&v)
        }
    }

    fn disconnect_is_private(&self) -> bool {
        self.private_disconnect
    }
}

/// An ImageBytes response: a 44-byte header, then the pixels in Alpaca's
/// order, `x` major.
pub fn image_bytes(bytes: &[u8]) -> Result<Image, DeviceError> {
    let word = |i: usize| -> Result<i32, DeviceError> {
        bytes
            .get(i * 4..i * 4 + 4)
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(|| failed("ImageBytes header is short"))
    };
    if word(0)? != 1 {
        return Err(failed(format!(
            "ImageBytes version {} is unknown",
            word(0)?
        )));
    }
    let error = word(1)?;
    let start = word(4)? as usize;
    if error != 0 {
        let text = bytes
            .get(start..)
            .map(String::from_utf8_lossy)
            .unwrap_or_default();
        return Err(failed(format!(
            "ImageArray: ASCOM error 0x{error:X}: {text}"
        )));
    }
    let transmission = word(6)?;
    let rank = word(7)?;
    let (w, h) = (word(8)?, word(9)?);
    if rank != 2 || w <= 0 || h <= 0 || start < 44 {
        return Err(failed(format!(
            "only monochrome images are supported (rank {rank}, {w}x{h})"
        )));
    }
    let n = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| failed("image too large"))?;
    let data = bytes.get(start..).unwrap_or_default();
    let size = match transmission {
        1 | 8 => 2,     // Int16, UInt16
        2 | 4 | 9 => 4, // Int32, Single, UInt32
        3 | 5 | 7 => 8, // Double, UInt64, Int64
        6 => 1,         // Byte
        t => return Err(failed(format!("ImageBytes element type {t} is unknown"))),
    };
    if data.len() != n * size {
        return Err(failed(format!(
            "ImageBytes carries {} bytes for {n} pixels of {size} bytes",
            data.len()
        )));
    }
    let columns: Vec<i64> = data
        .chunks_exact(size)
        .map(|c| match transmission {
            1 => i16::from_le_bytes([c[0], c[1]]) as i64,
            8 => u16::from_le_bytes([c[0], c[1]]) as i64,
            2 => i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as i64,
            9 => u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as i64,
            4 => f32::from_le_bytes([c[0], c[1], c[2], c[3]]) as i64,
            3 => f64::from_le_bytes(c.try_into().unwrap()) as i64,
            5 => u64::from_le_bytes(c.try_into().unwrap()).min(i64::MAX as u64) as i64,
            7 => i64::from_le_bytes(c.try_into().unwrap()),
            _ => c[0] as i64,
        })
        .collect();
    Image::from_columns(w as usize, h as usize, &columns)
}

/// A JSON `ImageArray`: `Value` is `[x][y]`.
fn json_image(v: &Json) -> Result<Image, DeviceError> {
    if v["Rank"].as_i64().is_some_and(|r| r != 2) {
        return Err(failed("only monochrome images are supported"));
    }
    let columns = v["Value"]
        .as_array()
        .ok_or_else(|| failed("ImageArray has no array"))?;
    let w = columns.len();
    let h = columns.first().and_then(Json::as_array).map_or(0, Vec::len);
    let mut flat = Vec::with_capacity(w * h);
    for c in columns {
        let c = c
            .as_array()
            .filter(|c| c.len() == h)
            .ok_or_else(|| failed("ImageArray columns differ in length"))?;
        flat.extend(c.iter().map(|p| p.as_f64().unwrap_or(0.0) as i64));
    }
    Image::from_columns(w, h, &flat)
}

/// A device an Alpaca server offers.
#[derive(Clone, Debug, PartialEq)]
pub struct FoundDevice {
    /// `HOST:PORT`.
    pub address: String,
    pub device_type: String,
    pub number: u32,
    pub name: String,
    pub unique_id: String,
}

/// Broadcasts Alpaca discovery and lists the devices each server that
/// answers within `wait` offers.
pub fn discover(wait: Duration) -> Result<Vec<FoundDevice>, DeviceError> {
    let socket = UdpSocket::bind("0.0.0.0:0").map_err(failed)?;
    socket.set_broadcast(true).map_err(failed)?;
    socket
        .send_to(b"alpacadiscovery1", ("255.255.255.255", DISCOVERY_PORT))
        .map_err(failed)?;
    // Servers that listen only on the loopback address answer this.
    let _ = socket.send_to(b"alpacadiscovery1", ("127.0.0.1", DISCOVERY_PORT));
    let mut servers: Vec<SocketAddr> = Vec::new();
    let end = Instant::now() + wait;
    let mut buf = [0u8; 1024];
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        socket
            .set_read_timeout(Some(left.max(Duration::from_millis(1))))
            .map_err(failed)?;
        let Ok((n, from)) = socket.recv_from(&mut buf) else {
            break;
        };
        let Ok(reply) = serde_json::from_slice::<Json>(&buf[..n]) else {
            continue;
        };
        if let Some(port) = reply["AlpacaPort"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
        {
            let server = SocketAddr::new(from.ip(), port);
            if !servers.contains(&server) {
                servers.push(server);
            }
        }
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let mut found = Vec::new();
    for server in servers {
        let Ok(mut r) = agent
            .get(format!("http://{server}/management/v1/configureddevices"))
            .call()
        else {
            continue;
        };
        let Ok(body) = r.body_mut().read_to_vec() else {
            continue;
        };
        let Ok(v) = serde_json::from_slice::<Json>(&body) else {
            continue;
        };
        for d in v["Value"].as_array().into_iter().flatten() {
            found.push(FoundDevice {
                address: server.to_string(),
                device_type: d["DeviceType"].as_str().unwrap_or("").to_string(),
                number: d["DeviceNumber"].as_u64().unwrap_or(0) as u32,
                name: d["DeviceName"].as_str().unwrap_or("").to_string(),
                unique_id: d["UniqueID"].as_str().unwrap_or("").to_string(),
            });
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(transmission: i32, w: i32, h: i32) -> Vec<u8> {
        let words = [1, 0, 0, 0, 44, 2, transmission, 2, w, h, 0];
        words.iter().flat_map(|v: &i32| v.to_le_bytes()).collect()
    }

    #[test]
    fn image_bytes_in_each_common_type() {
        // 2 wide, 3 high, x major: column 0 is 0,2,4; column 1 is 1,3,5.
        let columns = [0i64, 2, 4, 1, 3, 5];
        let mut b = header(8, 2, 3);
        b.extend(columns.iter().flat_map(|v| (*v as u16).to_le_bytes()));
        assert_eq!(image_bytes(&b).unwrap().pixels, vec![0, 1, 2, 3, 4, 5]);
        let mut b = header(2, 2, 3);
        b.extend(columns.iter().flat_map(|v| (*v as i32).to_le_bytes()));
        let img = image_bytes(&b).unwrap();
        assert_eq!((img.width, img.height), (2, 3));
        assert_eq!(img.pixels, vec![0, 1, 2, 3, 4, 5]);
        let mut short = header(2, 2, 3);
        short.extend([0u8; 8]);
        assert!(image_bytes(&short).is_err());
        let mut colour = header(2, 2, 3);
        colour[28..32].copy_from_slice(&3i32.to_le_bytes());
        assert!(image_bytes(&colour).is_err());
    }

    #[test]
    fn json_images_are_columns() {
        let v = serde_json::json!({"Rank": 2, "Value": [[0, 2], [1, 3]]});
        assert_eq!(json_image(&v).unwrap().pixels, vec![0, 1, 2, 3]);
        let ragged = serde_json::json!({"Value": [[0, 2], [1]]});
        assert!(json_image(&ragged).is_err());
    }

    #[test]
    fn addresses_are_checked() {
        assert!(AlpacaBackend::new("127.0.0.1:11111", "Camera", 0).is_ok());
        assert!(AlpacaBackend::new("http://127.0.0.1:11111/", "camera", 0).is_ok());
        assert!(AlpacaBackend::new("host/evil", "camera", 0).is_err());
        assert!(AlpacaBackend::new("", "camera", 0).is_err());
    }
}
