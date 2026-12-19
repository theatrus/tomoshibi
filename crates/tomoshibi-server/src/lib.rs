// Ported in part from PHD2 (https://github.com/OpenPHDGuiding/phd2),
// src/event_server.cpp (the transport, the catch-up events on connect,
// and the JSON-RPC handling), at commit 9174a18.
//
// event_server.cpp:
// Created by Andy Galasso.
// Copyright (c) 2013 Andy Galasso.
// All rights reserved.
//
// Distributed under the BSD 3-Clause licence. The conditions and the
// disclaimer are in LICENSES/PHD2.txt.
//
// Rust port copyright (c) 2026 the tomoshibi contributors.

//! A PHD2-compatible event server for a tomoshibi session, so that
//! programs written for PHD2 can drive it: JSON-RPC requests and events,
//! one JSON text per line, over TCP on port 4400 (for instance 1).
//!
//! As in PHD2:
//!
//! - A client is sent `Version`, the lock position, the star, the
//!   calibration and the state on connect, then every event.
//! - Events a request causes go out before its response.
//! - A request without an id is carried out, but not answered.
//! - Lines longer than 1023 bytes are refused with "too big".
//!
//! Differences from PHD2:
//!
//! - Requests are parsed as strict JSON, and a parse error's message
//!   gives the parser's own description. PHD2's parser accepts some
//!   malformed JSON.
//! - A repeated key in named parameters takes its last value; PHD2 takes
//!   the first.
//! - An overlong line is discarded up to its end; PHD2 discards whatever
//!   has been received.
//! - Each client has a thread of its own, and events may reach a client
//!   while its request is being answered. PHD2 does everything on its GUI
//!   thread.
//! - Methods for equipment and settings tomoshibi does not have yet
//!   (guide algorithm parameters, lock shift, coolers, saving images) are
//!   answered with error 1; see [`methods::UNSUPPORTED`].
//! - `PHDSubver` names tomoshibi and its version.

pub mod events;
pub mod format;
pub mod methods;

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tomoshibi_runtime::{Command, EventRecord, Handle, Reply};

use crate::events::{Origin, catch_up, event_json};
use crate::methods::{
    Context, INTERNAL_ERROR, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, error_line, response,
};

/// PHD2's per-client read buffer: a line can hold at most this many
/// bytes, less one for the newline.
pub const MAX_LINE: usize = 1024;

/// How long a write to a client may block before the client is dropped.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a response waits for the events before it to go out.
const ORDER_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// PHD2's instance number: the port is 4400 + instance - 1.
    pub instance: u32,
    /// Where to listen instead of all interfaces on the instance's port.
    pub bind: Option<SocketAddr>,
    /// The host name events carry.
    pub host_name: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        let host_name = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "localhost".into());
        Self {
            instance: 1,
            bind: None,
            host_name,
        }
    }
}

impl ServerConfig {
    pub fn port(&self) -> u16 {
        (4400 + self.instance.max(1) - 1) as u16
    }
}

type Writer = Arc<Mutex<TcpStream>>;

struct Shared {
    handle: Handle,
    config: ServerConfig,
    mount_name: Mutex<String>,
    clients: Mutex<Vec<(u64, Writer)>>,
    /// The last event sent to clients.
    sent: Mutex<u64>,
    sent_cv: Condvar,
    next_client: AtomicU64,
    stop: AtomicBool,
}

impl Shared {
    fn origin<'a>(&'a self, mount: &'a str) -> Origin<'a> {
        Origin {
            host: &self.config.host_name,
            instance: self.config.instance,
            mount,
        }
    }

    /// Waits until the events up to `seq` have gone out.
    fn wait_sent(&self, seq: u64) {
        let sent = self.sent.lock().expect("sent");
        let _ = self
            .sent_cv
            .wait_timeout_while(sent, ORDER_WAIT, |s| *s < seq)
            .expect("sent");
    }

    fn broadcast(&self, line: &str) {
        let mut clients = self.clients.lock().expect("clients");
        clients.retain(|(_, w)| write_line(w, line).is_ok());
    }
}

fn write_line(w: &Writer, line: &str) -> io::Result<()> {
    let mut stream = w.lock().expect("stream");
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\r\n")
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// A running event server.
pub struct Server {
    shared: Arc<Shared>,
    local_addr: SocketAddr,
    accept: Option<JoinHandle<()>>,
}

impl Server {
    /// Listens and serves the session behind `handle`.
    pub fn start(handle: Handle, config: ServerConfig) -> io::Result<Self> {
        let addr = config.bind.unwrap_or(SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::UNSPECIFIED,
            config.port(),
        )));
        let listener = TcpListener::bind(addr)?;
        let local_addr = listener.local_addr()?;
        let events = handle
            .subscribe()
            .map_err(|e| io::Error::other(e.to_string()))?;
        let answer = handle.call_ordered(Command::Status);
        let mount_name = match &answer.result {
            Ok(Reply::Status(s)) => s.output_name.clone(),
            _ => String::new(),
        };
        let shared = Arc::new(Shared {
            handle,
            config,
            mount_name: Mutex::new(mount_name),
            clients: Mutex::new(Vec::new()),
            sent: Mutex::new(answer.events_sent),
            sent_cv: Condvar::new(),
            next_client: AtomicU64::new(1),
            stop: AtomicBool::new(false),
        });
        {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("tomoshibi-server-events".into())
                .spawn(move || pump(&shared, &events))?;
        }
        let accept = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("tomoshibi-server-accept".into())
                .spawn(move || {
                    for stream in listener.incoming() {
                        if shared.stop.load(Ordering::SeqCst) {
                            break;
                        }
                        let Ok(stream) = stream else { continue };
                        let shared = Arc::clone(&shared);
                        let _ = thread::Builder::new()
                            .name("tomoshibi-server-client".into())
                            .spawn(move || serve(&shared, stream));
                    }
                })?
        };
        Ok(Self {
            shared,
            local_addr,
            accept: Some(accept),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Stops listening and drops every client.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        // wake the accept loop
        let mut wake = self.local_addr;
        if wake.ip().is_unspecified() {
            wake.set_ip(Ipv4Addr::LOCALHOST.into());
        }
        let _ = TcpStream::connect_timeout(&wake, Duration::from_secs(1));
        if let Some(t) = self.accept.take() {
            let _ = t.join();
        }
        for (_, w) in self.shared.clients.lock().expect("clients").drain(..) {
            let _ = w.lock().expect("stream").shutdown(std::net::Shutdown::Both);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if self.accept.is_some() {
            self.shutdown();
        }
    }
}

/// Sends the session's events to every client.
fn pump(shared: &Shared, events: &Receiver<EventRecord>) {
    for rec in events {
        let mount = shared.mount_name.lock().expect("mount").clone();
        if let Some(line) = event_json(&rec, &shared.origin(&mount)) {
            shared.broadcast(&line);
        }
        let mut sent = shared.sent.lock().expect("sent");
        *sent = (*sent).max(rec.seq);
        shared.sent_cv.notify_all();
    }
    // the session stopped: release anyone waiting
    *shared.sent.lock().expect("sent") = u64::MAX;
    shared.sent_cv.notify_all();
}

fn serve(shared: &Shared, stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    // a client that stops reading is dropped rather than stalling the rest
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let writer: Writer = Arc::new(Mutex::new(stream));
    let id = shared.next_client.fetch_add(1, Ordering::SeqCst);
    {
        // catch up, then join the broadcast, with no event between
        let mut clients = shared.clients.lock().expect("clients");
        if let Ok(Reply::Status(status)) = shared.handle.call(Command::Status) {
            *shared.mount_name.lock().expect("mount") = status.output_name.clone();
            let origin = shared.origin(&status.output_name);
            for line in catch_up(&status, unix_now(), &origin) {
                if write_line(&writer, &line).is_err() {
                    return;
                }
            }
        }
        clients.push((id, Arc::clone(&writer)));
    }

    let mut reader = BufReader::new(read_half);
    let mut line = Vec::new();
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        line.clear();
        let n = match (&mut reader)
            .take(MAX_LINE as u64)
            .read_until(b'\n', &mut line)
        {
            Ok(n) => n,
            Err(_) => break,
        };
        if n == 0 {
            break;
        }
        let reply = if line.last() != Some(&b'\n') && line.len() >= MAX_LINE {
            // discard the rest of the line
            let mut rest = Vec::new();
            loop {
                rest.clear();
                match (&mut reader).take(64 * 1024).read_until(b'\n', &mut rest) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if rest.last() == Some(&b'\n') => break,
                    Ok(_) => {}
                }
            }
            Some(error_line(INTERNAL_ERROR, "too big", "null"))
        } else {
            handle_line(shared, &line)
        };
        if let Some(reply) = reply
            && write_line(&writer, &reply).is_err()
        {
            break;
        }
    }
    shared
        .clients
        .lock()
        .expect("clients")
        .retain(|(c, _)| *c != id);
}

/// Answers one line, if it needs an answer.
fn handle_line(shared: &Shared, raw: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    let text = text.trim_end_matches(['\n', '\r']);
    let value: Value = if text.trim().is_empty() {
        return Some(parse_error("empty string", text));
    } else {
        match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => return Some(parse_error(&e.to_string(), text)),
        }
    };
    let mut ctx = Context {
        handle: &shared.handle,
        events_sent: 0,
    };
    let out = match &value {
        Value::Object(_) => request(&mut ctx, &value),
        Value::Array(items) => {
            let replies: Vec<String> = items.iter().filter_map(|r| request(&mut ctx, r)).collect();
            (!replies.is_empty()).then(|| format!("[{}]", replies.join(",")))
        }
        _ => Some(parse_error("Unexpected character", text)),
    };
    // the events the requests caused go first
    if out.is_some() {
        shared.wait_sent(ctx.events_sent);
    }
    out
}

fn parse_error(desc: &str, text: &str) -> String {
    let near: String = text.chars().take(12).collect();
    error_line(
        PARSE_ERROR,
        &format!("invalid JSON request: {desc} on line 1 at \"{near}...\""),
        "null",
    )
}

/// Answers one request of a line or a batch.
fn request(ctx: &mut Context, req: &Value) -> Option<String> {
    let Value::Object(o) = req else {
        return Some(error_line(
            INVALID_REQUEST,
            "invalid request - missing method",
            "null",
        ));
    };
    let Some(method) = o.get("method").and_then(Value::as_str) else {
        return Some(error_line(
            INVALID_REQUEST,
            "invalid request - missing method",
            "null",
        ));
    };
    let params = o.get("params");
    if let Some(p) = params
        && !(p.is_array() || p.is_object())
    {
        return Some(error_line(
            INVALID_REQUEST,
            "invalid request - params must be an array or object",
            "null",
        ));
    }
    let id = o.get("id");
    match ctx.run(method, params) {
        Some(result) => id.map(|id| response(id, result)),
        None => id.map(|id| response(id, Err((METHOD_NOT_FOUND, "method not found".to_owned())))),
    }
}
