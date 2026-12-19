// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! Devices on threads of their own, so that a driver that hangs cannot
//! stall the frame loop.
//!
//! PHD2 counts on each driver to give up in time. A wrapped driver is
//! given up on by the wrapper instead: a capture that has not returned
//! `timeout_ms` after its exposure, or a pulse two seconds after its
//! length, fails with [`DeviceError::Timeout`], and the stuck call is left
//! to finish on its thread. Later calls queue behind it, so a reconnect
//! to a camera that stays stuck times out too, after the connect timeout.
//!
//! The wrappers use the computer's clock: they are for real equipment.

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use tomoshibi::GuideFrame;
use tomoshibi::transform::GuidePulse;

use crate::device::{CameraProperties, DeviceError, GuideCamera, GuideOutput, MountReport};

type Job<D> = Box<dyn FnOnce(&mut D) + Send>;

/// A device on its own thread.
struct Worker<D> {
    tx: Sender<Job<D>>,
}

impl<D: Send + 'static> Worker<D> {
    fn new(mut device: D, name: &str) -> Self {
        let (tx, rx) = mpsc::channel::<Job<D>>();
        thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                for job in rx {
                    job(&mut device);
                }
            })
            .expect("could not start a device thread");
        Self { tx }
    }

    /// Runs `f` on the device, waiting at most `timeout`.
    fn call<T: Send + 'static>(
        &self,
        timeout: Duration,
        f: impl FnOnce(&mut D) -> T + Send + 'static,
    ) -> Result<T, DeviceError> {
        let (tx, rx): (Sender<T>, Receiver<T>) = mpsc::channel();
        self.tx
            .send(Box::new(move |d| {
                let _ = tx.send(f(d));
            }))
            .map_err(|_| DeviceError::Failed("the device thread stopped".into()))?;
        rx.recv_timeout(timeout).map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => DeviceError::Timeout,
            mpsc::RecvTimeoutError::Disconnected => {
                DeviceError::Failed("the device thread stopped".into())
            }
        })
    }
}

/// A camera whose calls are given up on when they take too long.
pub struct WatchedCamera<C> {
    worker: Worker<C>,
    properties: CameraProperties,
    connected: bool,
    connect_timeout: Duration,
}

impl<C: GuideCamera + 'static> WatchedCamera<C> {
    pub fn new(camera: C, connect_timeout: Duration) -> Self {
        let properties = camera.properties();
        let connected = camera.is_connected();
        Self {
            worker: Worker::new(camera, "tomoshibi-camera"),
            properties,
            connected,
            connect_timeout,
        }
    }
}

impl<C: GuideCamera + 'static> GuideCamera for WatchedCamera<C> {
    fn connect(&mut self) -> Result<(), DeviceError> {
        let (result, properties) = self
            .worker
            .call(self.connect_timeout, |c| (c.connect(), c.properties()))?;
        self.properties = properties;
        self.connected = result.is_ok();
        result
    }

    fn disconnect(&mut self) {
        self.connected = false;
        let _ = self.worker.tx.send(Box::new(|c: &mut C| c.disconnect()));
    }

    fn is_connected(&self) -> bool {
        self.connected
    }

    fn properties(&self) -> CameraProperties {
        self.properties.clone()
    }

    fn capture(&mut self, exposure_ms: u32, timeout_ms: u32) -> Result<GuideFrame, DeviceError> {
        let wait = Duration::from_millis(u64::from(exposure_ms) + u64::from(timeout_ms));
        self.worker
            .call(wait, move |c| c.capture(exposure_ms, timeout_ms))?
    }

    fn set_shutter_closed(&mut self, closed: bool) {
        let _ = self
            .worker
            .tx
            .send(Box::new(move |c: &mut C| c.set_shutter_closed(closed)));
    }
}

/// A guide output whose calls are given up on when they take too long.
pub struct WatchedOutput<O> {
    worker: Worker<O>,
    name: String,
    connected: bool,
    connect_timeout: Duration,
}

impl<O: GuideOutput + 'static> WatchedOutput<O> {
    pub fn new(output: O, connect_timeout: Duration) -> Self {
        let name = output.name();
        let connected = output.is_connected();
        Self {
            worker: Worker::new(output, "tomoshibi-output"),
            name,
            connected,
            connect_timeout,
        }
    }
}

impl<O: GuideOutput + 'static> GuideOutput for WatchedOutput<O> {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn connect(&mut self) -> Result<(), DeviceError> {
        let result = self.worker.call(self.connect_timeout, |o| o.connect())?;
        self.connected = result.is_ok();
        result
    }

    fn disconnect(&mut self) {
        self.connected = false;
        let _ = self.worker.tx.send(Box::new(|o: &mut O| o.disconnect()));
    }

    fn is_connected(&self) -> bool {
        self.connected
    }

    fn pulse(&mut self, pulse: GuidePulse, timeout_ms: u32) -> Result<(), DeviceError> {
        let wait = Duration::from_millis(u64::from(timeout_ms));
        self.worker
            .call(wait, move |o| o.pulse(pulse, timeout_ms))?
    }

    fn report(&mut self) -> Option<MountReport> {
        // asked every frame, so it may not hold the loop up for long
        let wait = self.connect_timeout.min(Duration::from_secs(2));
        self.worker.call(wait, |o| o.report()).ok().flatten()
    }
}
