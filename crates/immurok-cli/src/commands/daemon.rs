//! `immurok-cli daemon` — background service management.
//!
//! The daemon runs as a system service (immurok-daemon.service, user
//! `immurok`) since the 0.6.0 privilege separation. Restart shells out to
//! `systemctl restart` (systemd asks for authorization through polkit when
//! run as a normal user), then polls the daemon socket to confirm it is back.

use std::time::Duration;

use crate::socket_client::DaemonClient;

/// Poll interval / cap for the post-restart socket check.
const POLL_INTERVAL_MS: u64 = 500;
const POLL_MAX: u32 = 20; // 20 × 500ms = 10s

pub fn run_restart() {
    println!("Restarting immurok-daemon...");
    // Inherit stdio: as a normal user systemctl asks polkit for authorization
    // and may need the terminal for that prompt.
    let status = match std::process::Command::new("systemctl")
        .args(["restart", "immurok-daemon"])
        .status()
    {
        Ok(s) => s,
        Err(e) => super::error_exit(&format!(
            "Failed to run systemctl: {} (is this a systemd system?)",
            e
        )),
    };
    if !status.success() {
        super::error_exit(&format!(
            "systemctl restart immurok-daemon failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    // Confirm the daemon socket comes back up before declaring success.
    for attempt in 0..POLL_MAX {
        if DaemonClient::connect()
            .and_then(|mut c| c.send("STATUS"))
            .is_ok()
        {
            println!("\x1b[32mDaemon restarted and back online.\x1b[0m");
            return;
        }
        if attempt + 1 < POLL_MAX {
            std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
        }
    }
    super::error_exit(
        "Daemon restarted but socket not up after 10s — check logs (immurok-cli logs).",
    );
}
