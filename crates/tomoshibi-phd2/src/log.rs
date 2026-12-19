// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! The debug log: a file in the log folder, and standard error.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

pub struct Log {
    file: Mutex<Option<File>>,
}

impl Log {
    /// Logs to standard error only.
    pub fn stderr() -> Self {
        Self {
            file: Mutex::new(None),
        }
    }

    /// Opens `tomoshibi-phd2_debug_<date>_<time>[_N].txt` in `dir`.
    pub fn open(dir: &Path, stamp: &str, instance: u32) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let suffix = if instance > 1 {
            format!("_{instance}")
        } else {
            String::new()
        };
        let file = File::create(dir.join(format!("tomoshibi-phd2_debug_{stamp}{suffix}.txt")))?;
        Ok(Self {
            file: Mutex::new(Some(file)),
        })
    }

    pub fn line(&self, level: &str, message: &str) {
        let now = chrono::Local::now().format("%H:%M:%S%.3f");
        let text = format!("{now} {level:<5} {message}");
        eprintln!("{text}");
        if let Some(f) = self.file.lock().expect("log").as_mut() {
            let _ = writeln!(f, "{text}");
            let _ = f.flush();
        }
    }

    pub fn info(&self, message: &str) {
        self.line("info", message);
    }

    pub fn warn(&self, message: &str) {
        self.line("warn", message);
    }

    pub fn error(&self, message: &str) {
        self.line("error", message);
    }
}
