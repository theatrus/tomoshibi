// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! ASCOM COM drivers by ProgID, on Windows.
//!
//! Each driver lives on its own thread, in a single-threaded apartment
//! that pumps window messages, because many ASCOM drivers are apartment
//! threaded and some show windows. Calls reach it by channel and give up
//! after a deadline, so a hung driver cannot hang the guider.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use tomoshibi_runtime::device::DeviceError;
use windows::Win32::Foundation::{VARIANT_BOOL, VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CLSIDFromProgID, COINIT_APARTMENTTHREADED,
    CoCreateInstance, CoInitializeEx, CoUninitialize, DISPATCH_FLAGS, DISPATCH_METHOD,
    DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT, DISPPARAMS, EXCEPINFO, IDispatch, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    DISPID_PROPERTYPUT, SafeArrayAccessData, SafeArrayGetDim, SafeArrayGetLBound,
    SafeArrayGetUBound, SafeArrayGetVartype, SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::{
    VAR_CHANGE_FLAGS, VARENUM, VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_BYREF, VT_EMPTY, VT_I1,
    VT_I2, VT_I4, VT_I8, VT_INT, VT_NULL, VT_R4, VT_R8, VT_UI1, VT_UI2, VT_UI4, VT_UI8, VT_UINT,
    VT_VARIANT, VariantChangeType, VariantClear,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};
use windows::core::{BSTR, GUID, HSTRING, PCWSTR};

use crate::member::{Arg, Backend, Image, Value, clamp};

const LOCALE_USER_DEFAULT: u32 = 0x0400;
/// How long one call may take before the driver is given up for hung.
const CALL_DEADLINE: Duration = Duration::from_secs(60);

type Job = Box<dyn FnOnce(&mut Dispatch) + Send>;

/// A COM driver on its own apartment thread.
pub struct ComBackend {
    prog_id: String,
    jobs: Option<Sender<Job>>,
    thread: Option<JoinHandle<()>>,
    hung: bool,
}

fn failed(what: impl std::fmt::Display) -> DeviceError {
    DeviceError::Failed(what.to_string())
}

impl ComBackend {
    /// Creates the driver named by `prog_id`, such as
    /// `ASCOM.Simulator.Camera`.
    pub fn new(prog_id: &str) -> Result<Self, DeviceError> {
        if prog_id.is_empty() || prog_id.len() > 200 || prog_id.chars().any(char::is_control) {
            return Err(failed(format!("invalid ProgID {prog_id:?}")));
        }
        let (jobs, rx) = mpsc::channel::<Job>();
        let (ready_tx, ready) = mpsc::channel();
        let id = prog_id.to_string();
        let thread = std::thread::Builder::new()
            .name(format!("ascom {prog_id}"))
            .spawn(move || apartment(&id, rx, ready_tx))
            .map_err(failed)?;
        match ready.recv_timeout(CALL_DEADLINE) {
            Ok(Ok(())) => Ok(Self {
                prog_id: prog_id.to_string(),
                jobs: Some(jobs),
                thread: Some(thread),
                hung: false,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(failed(format!("{prog_id} did not start in time"))),
        }
    }

    /// Runs `f` on the driver's thread.
    fn run<R: Send + 'static>(
        &mut self,
        f: impl FnOnce(&mut Dispatch) -> Result<R, DeviceError> + Send + 'static,
    ) -> Result<R, DeviceError> {
        if self.hung {
            return Err(failed(format!("{} stopped answering", self.prog_id)));
        }
        let jobs = self.jobs.as_ref().ok_or(DeviceError::NotConnected)?;
        let (tx, rx) = mpsc::channel();
        jobs.send(Box::new(move |d| {
            let _ = tx.send(f(d));
        }))
        .map_err(|_| failed(format!("{} has closed", self.prog_id)))?;
        match rx.recv_timeout(CALL_DEADLINE) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                self.hung = true;
                Err(DeviceError::Timeout)
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err(failed(format!("{} has closed", self.prog_id)))
            }
        }
    }
}

impl Drop for ComBackend {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(t) = self.thread.take()
            && !self.hung
        {
            let _ = t.join();
        }
    }
}

impl Backend for ComBackend {
    fn describe(&self) -> String {
        format!("ASCOM {}", self.prog_id)
    }

    fn get(&mut self, name: &str) -> Result<Value, DeviceError> {
        let name = name.to_string();
        self.run(move |d| {
            let v = d.invoke(&name, DISPATCH_PROPERTYGET, Vec::new())?;
            Ok(to_value(v))
        })
    }

    fn put(&mut self, name: &str, value: Arg) -> Result<(), DeviceError> {
        let name = name.to_string();
        self.run(move |d| {
            d.invoke(&name, DISPATCH_PROPERTYPUT, vec![value])
                .map(|_| ())
        })
    }

    fn call(&mut self, name: &str, args: &[(&str, Arg)]) -> Result<Value, DeviceError> {
        let name = name.to_string();
        let args: Vec<Arg> = args.iter().map(|(_, a)| a.clone()).collect();
        self.run(move |d| Ok(to_value(d.invoke(&name, DISPATCH_METHOD, args)?)))
    }

    fn image(&mut self) -> Result<Image, DeviceError> {
        self.run(|d| {
            let v = d.invoke("ImageArray", DISPATCH_PROPERTYGET, Vec::new())?;
            to_image(v)
        })
    }
}

/// The apartment thread: create the driver, then answer jobs and pump
/// messages until the backend is dropped.
fn apartment(prog_id: &str, rx: Receiver<Job>, ready: Sender<Result<(), DeviceError>>) {
    // SAFETY: COM is initialised once on this thread and uninitialised as
    // it ends, after the driver is released.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr.is_err() {
        let _ = ready.send(Err(failed(format!("COM did not start: {hr:?}"))));
        return;
    }
    {
        let dispatch = create(prog_id);
        match dispatch {
            Ok(obj) => {
                let mut d = Dispatch {
                    obj,
                    ids: HashMap::new(),
                };
                let _ = ready.send(Ok(()));
                loop {
                    match rx.recv_timeout(Duration::from_millis(15)) {
                        Ok(job) => job(&mut d),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    pump();
                }
            }
            Err(e) => {
                let _ = ready.send(Err(e));
            }
        }
    }
    // SAFETY: matches the CoInitializeEx above; the driver was dropped.
    unsafe { CoUninitialize() };
}

fn create(prog_id: &str) -> Result<IDispatch, DeviceError> {
    let name = HSTRING::from(prog_id);
    // SAFETY: plain COM calls with valid arguments on an initialised
    // apartment.
    unsafe {
        let clsid: GUID = CLSIDFromProgID(&name)
            .map_err(|e| failed(format!("{prog_id} is not registered: {e}")))?;
        CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER)
            .map_err(|e| failed(format!("could not create {prog_id}: {e}")))
    }
}

fn pump() {
    let mut msg = MSG::default();
    // SAFETY: the standard message loop on this thread's queue.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// A driver object with its members' dispatch ids.
pub struct Dispatch {
    obj: IDispatch,
    ids: HashMap<String, i32>,
}

fn vt(v: &VARIANT) -> VARENUM {
    // SAFETY: vt is valid in every VARIANT.
    unsafe { v.Anonymous.Anonymous.vt }
}

/// An owned VARIANT, cleared when dropped. Transparent, so a slice of
/// them is a VARIANT array.
#[repr(transparent)]
struct Owned(VARIANT);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the VARIANT is initialised and owned here.
        let _ = unsafe { VariantClear(&mut self.0) };
    }
}

fn to_variant(arg: Arg) -> Owned {
    let mut v = VARIANT::default();
    // SAFETY: the union field written matches the vt set with it.
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        match arg {
            Arg::Bool(b) => {
                inner.vt = VT_BOOL;
                inner.Anonymous.boolVal = if b { VARIANT_TRUE } else { VARIANT_FALSE };
            }
            Arg::Short(i) => {
                inner.vt = VT_I2;
                inner.Anonymous.iVal = i;
            }
            Arg::Int(i) => {
                inner.vt = VT_I4;
                inner.Anonymous.lVal = i;
            }
            Arg::Float(f) => {
                inner.vt = VT_R8;
                inner.Anonymous.dblVal = f;
            }
            Arg::Str(s) => {
                inner.vt = VT_BSTR;
                inner.Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(s));
            }
        }
    }
    Owned(v)
}

impl Dispatch {
    fn id(&mut self, name: &str) -> Result<i32, DeviceError> {
        if let Some(id) = self.ids.get(name) {
            return Ok(*id);
        }
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let names = [PCWSTR(wide.as_ptr())];
        let mut id = 0i32;
        // SAFETY: one valid, NUL-terminated name and room for one id.
        unsafe {
            self.obj.GetIDsOfNames(
                &GUID::zeroed(),
                names.as_ptr(),
                1,
                LOCALE_USER_DEFAULT,
                &mut id,
            )
        }
        .map_err(|_| DeviceError::Failed(format!("the driver has no member {name}")))?;
        self.ids.insert(name.to_string(), id);
        Ok(id)
    }

    fn invoke(
        &mut self,
        name: &str,
        flags: DISPATCH_FLAGS,
        args: Vec<Arg>,
    ) -> Result<Owned, DeviceError> {
        let id = self.id(name)?;
        // DISPPARAMS takes arguments last first.
        let mut owned: Vec<Owned> = args.into_iter().rev().map(to_variant).collect();
        let mut put_id = DISPID_PROPERTYPUT;
        let params = DISPPARAMS {
            rgvarg: if owned.is_empty() {
                std::ptr::null_mut()
            } else {
                owned.as_mut_ptr().cast::<VARIANT>()
            },
            rgdispidNamedArgs: if flags == DISPATCH_PROPERTYPUT {
                &mut put_id
            } else {
                std::ptr::null_mut()
            },
            cArgs: owned.len() as u32,
            cNamedArgs: u32::from(flags == DISPATCH_PROPERTYPUT),
        };
        let mut result = Owned(VARIANT::default());
        let mut excep = EXCEPINFO::default();
        // SAFETY: every pointer is valid for the call's duration.
        let r = unsafe {
            self.obj.Invoke(
                id,
                &GUID::zeroed(),
                LOCALE_USER_DEFAULT,
                flags,
                &params,
                Some(&mut result.0),
                Some(&mut excep),
                None,
            )
        };
        drop(owned);
        // SAFETY: the BSTRs in EXCEPINFO are owned by the caller.
        let description = unsafe {
            let d = ManuallyDrop::take(&mut excep.bstrDescription).to_string();
            drop(ManuallyDrop::take(&mut excep.bstrSource));
            drop(ManuallyDrop::take(&mut excep.bstrHelpFile));
            d
        };
        match r {
            Ok(()) => Ok(result),
            Err(e) => Err(DeviceError::Failed(if description.is_empty() {
                format!("{name}: {e}")
            } else {
                format!("{name}: {description}")
            })),
        }
    }
}

fn change(v: &VARIANT, to: VARENUM) -> Option<Owned> {
    let mut out = Owned(VARIANT::default());
    // SAFETY: both VARIANTs are valid; the output is owned.
    unsafe { VariantChangeType(&mut out.0, v, VAR_CHANGE_FLAGS(0), to) }
        .ok()
        .map(|_| out)
}

fn to_value(v: Owned) -> Value {
    let t = vt(&v.0);
    // SAFETY: each union field is read only under its own vt.
    unsafe {
        let a = &v.0.Anonymous.Anonymous.Anonymous;
        match t {
            VT_EMPTY | VT_NULL => Value::Empty,
            VT_BOOL => Value::Bool(a.boolVal != VARIANT_BOOL(0)),
            VT_I1 | VT_UI1 => Value::Int(i64::from(a.bVal)),
            VT_I2 => Value::Int(i64::from(a.iVal)),
            VT_UI2 => Value::Int(i64::from(a.uiVal)),
            VT_I4 | VT_INT => Value::Int(i64::from(a.lVal)),
            VT_UI4 | VT_UINT => Value::Int(i64::from(a.ulVal)),
            VT_I8 => Value::Int(a.llVal),
            VT_UI8 => Value::Int(a.ullVal.min(i64::MAX as u64) as i64),
            VT_R4 => Value::Float(f64::from(a.fltVal)),
            VT_R8 => Value::Float(a.dblVal),
            VT_BSTR => Value::Str(a.bstrVal.to_string()),
            _ => change(&v.0, VT_BSTR)
                .map(|s| Value::Str(s.0.Anonymous.Anonymous.Anonymous.bstrVal.to_string()))
                .unwrap_or(Value::Empty),
        }
    }
}

/// A two-dimensional SAFEARRAY of numbers. Its first dimension is `x` and
/// varies fastest in memory, so the elements are already rows.
fn to_image(v: Owned) -> Result<Image, DeviceError> {
    let t = vt(&v.0);
    if t.0 & VT_ARRAY.0 == 0 || t.0 & VT_BYREF.0 != 0 {
        return Err(failed(format!(
            "ImageArray is not an array (type {:#x})",
            t.0
        )));
    }
    // SAFETY: vt says the VARIANT holds a SAFEARRAY; it is only read while
    // its data is locked, and `v` owns it throughout.
    unsafe {
        let array: *const SAFEARRAY = v.0.Anonymous.Anonymous.Anonymous.parray;
        if array.is_null() || SafeArrayGetDim(array) != 2 {
            return Err(failed("only monochrome images are supported"));
        }
        let bound = |d| -> Result<usize, DeviceError> {
            let lo = SafeArrayGetLBound(array, d).map_err(failed)?;
            let hi = SafeArrayGetUBound(array, d).map_err(failed)?;
            usize::try_from(i64::from(hi) - i64::from(lo) + 1)
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| failed("ImageArray is empty"))
        };
        let (width, height) = (bound(1)?, bound(2)?);
        let n = width
            .checked_mul(height)
            .ok_or_else(|| failed("image too large"))?;
        let element = SafeArrayGetVartype(array).map_err(failed)?;
        let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
        SafeArrayAccessData(array, &mut data).map_err(failed)?;
        let pixels: Result<Vec<u16>, DeviceError> = match element {
            VT_I4 | VT_INT => Ok(std::slice::from_raw_parts(data as *const i32, n)
                .iter()
                .map(|p| clamp(i64::from(*p)))
                .collect()),
            VT_UI4 | VT_UINT => Ok(std::slice::from_raw_parts(data as *const u32, n)
                .iter()
                .map(|p| clamp(i64::from(*p)))
                .collect()),
            VT_I2 => Ok(std::slice::from_raw_parts(data as *const i16, n)
                .iter()
                .map(|p| clamp(i64::from(*p)))
                .collect()),
            VT_UI2 => Ok(std::slice::from_raw_parts(data as *const u16, n).to_vec()),
            VT_UI1 => Ok(std::slice::from_raw_parts(data as *const u8, n)
                .iter()
                .map(|p| u16::from(*p))
                .collect()),
            VT_R8 => Ok(std::slice::from_raw_parts(data as *const f64, n)
                .iter()
                .map(|p| clamp(*p as i64))
                .collect()),
            VT_R4 => Ok(std::slice::from_raw_parts(data as *const f32, n)
                .iter()
                .map(|p| clamp(*p as i64))
                .collect()),
            VT_VARIANT => Ok(std::slice::from_raw_parts(data as *const VARIANT, n)
                .iter()
                .map(|p| match change(p, VT_I4) {
                    Some(c) => clamp(i64::from(c.0.Anonymous.Anonymous.Anonymous.lVal)),
                    None => 0,
                })
                .collect()),
            other => Err(failed(format!(
                "ImageArray elements of type {:#x}",
                other.0
            ))),
        };
        let _ = SafeArrayUnaccessData(array);
        Ok(Image {
            width,
            height,
            pixels: pixels?,
        })
    }
}

/// Shows the ASCOM Chooser for a device type (`Camera`, `Telescope`) and
/// returns the ProgID picked, if any.
pub fn choose(device_type: &str, current: &str) -> Result<Option<String>, DeviceError> {
    let mut chooser = ComBackend::new("ASCOM.Utilities.Chooser")
        .map_err(|e| failed(format!("the ASCOM Platform is not installed? {e:?}")))?;
    chooser.put("DeviceType", Arg::Str(device_type.into()))?;
    let picked = chooser.call("Choose", &[("ProgID", Arg::Str(current.into()))])?;
    Ok(match picked {
        Value::Str(s) if !s.is_empty() => Some(s),
        _ => None,
    })
}

/// Whether a ProgID is registered on this computer.
pub fn registered(prog_id: &str) -> bool {
    let name = HSTRING::from(prog_id);
    // SAFETY: a registry lookup; needs no apartment.
    unsafe { CLSIDFromProgID(&name) }.is_ok()
}
