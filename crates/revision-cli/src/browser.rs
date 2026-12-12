//! Best-effort browser launch.
//!
//! Opening the browser must never decide whether the server runs: failures are
//! ignored, the child gets a 5-second budget, and the server keeps serving.

use std::process::{Command, Stdio};
use std::time::Duration;

/// Open `url` with the platform handler. Returns immediately.
pub fn open(url: &str) {
    let mut command = match std::env::consts::OS {
        "macos" => {
            let mut command = Command::new("open");
            command.arg(url);
            command
        }
        "windows" => {
            let mut command = Command::new("cmd");
            command.args(["/c", "start", "", url]);
            command
        }
        _ => {
            let mut command = Command::new("xdg-open");
            command.arg(url);
            command
        }
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    match command.spawn() {
        Ok(mut child) => {
            // Reap the short-lived launcher without blocking the server, and
            // give up after the reference's five-second budget.
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(5));
                if matches!(child.try_wait(), Ok(None)) {
                    let _ = child.kill();
                }
                let _ = child.wait();
            });
        }
        Err(_) => {
            // The browser is a convenience; no error is reported.
        }
    }
}
