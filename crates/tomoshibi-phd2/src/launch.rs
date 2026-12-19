// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! Being started by NINA.
//!
//! NINA starts PHD2 with `Process.Start` and then `WaitForInputIdle`,
//! which fails at once for a console program and, for a windowed one,
//! waits until a thread of it waits for window messages. So on Windows the
//! guider is a windowed program with no window: a thread of its own waits
//! for messages that never come, which marks it idle, and the program
//! attaches to the console of whatever started it, so that it can still
//! print when run from a terminal. Elsewhere nothing is needed.

#[cfg(windows)]
#[allow(unsafe_code)]
pub fn prepare() {
    // MSG, as the system lays it out
    #[repr(C)]
    struct Msg {
        hwnd: isize,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        x: i32,
        y: i32,
        private: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process: u32) -> i32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    // SAFETY: takes a plain value; failure (no parent console) is harmless.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
    std::thread::Builder::new()
        .name("input-idle".into())
        .spawn(|| {
            let mut msg = Msg {
                hwnd: 0,
                message: 0,
                wparam: 0,
                lparam: 0,
                time: 0,
                x: 0,
                y: 0,
                private: 0,
            };
            // SAFETY: the MSG lives across each call. GetMessageW returns
            // 0 on WM_QUIT and -1 on error; either ends the loop.
            while unsafe { GetMessageW(&mut msg, 0, 0, 0) } > 0 {}
        })
        .expect("could not start the input-idle thread");
}

#[cfg(not(windows))]
pub fn prepare() {}
