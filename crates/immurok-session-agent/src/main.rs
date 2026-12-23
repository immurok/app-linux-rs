//! immurok-session-agent — the daemon's hands inside the user's session.
//!
//! The daemon runs as a dedicated system user with `ProtectHome=yes`: no
//! display, no session bus, no home directory. Everything that has to happen
//! *in the session* is therefore proxied through this small user-level
//! process, which holds one long-lived connection to the daemon socket:
//!
//!   daemon → agent   UI:DIALOG:AUTH                 show the touch prompt
//!                    UI:REVIEW:<id>:<cmd>          show the agent approval
//!                    UI:DISMISS                     take it down
//!                    NOTIFY:<text>                  desktop notification
//!                    TTY_HINT:<pid>:<code>          FP-gate hint on that
//!                                                   client's terminal
//!                    SSH_TAKEOVER:ON|OFF            reconcile ~/.ssh/config
//!   agent  → daemon  UI:CANCEL                      user cancelled/closed it
//!
//! Independently of that connection it also mirrors Cinnamon's screensaver
//! state into logind's `LockedHint` (see `lock_hint.rs`), which is how the
//! daemon learns the screen is locked on a desktop that does not say so.
//!
//! It holds no secrets and makes no authorization decisions — a same-uid
//! attacker can kill it or fake it, and all that buys them is *no* dialog or a
//! spurious cancel. Approval still requires a fingerprint on the device.

mod lock_hint;
mod tty;

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

const RECONNECT_MIN: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// Ceiling while the daemon keeps refusing us. A user manager that exists
/// only through `loginctl enable-linger` never gets an active session, so
/// it is refused for good (app-linux-rs#25); the slow ceiling keeps that
/// from becoming a reconnect per second, while a real login that raced the
/// session start (refused once, then fine) still recovers in a few seconds.
const RECONNECT_DENIED_MAX: Duration = Duration::from_secs(300);

/// How a connection to the daemon ended.
enum End {
    /// We subscribed and the daemon later closed the connection.
    Closed,
    /// The daemon answered the subscribe with a DENY (no active session).
    Denied(String),
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // Its own task, with its own retry loop: a missing bus must never take
    // the dialogs and tty hints down with it.
    tokio::spawn(lock_hint::monitor());

    let mut backoff = RECONNECT_MIN;
    let mut denials: u32 = 0;
    loop {
        let ceiling = match run().await {
            Ok(End::Closed) => {
                eprintln!("immurok-session-agent: daemon closed the connection");
                backoff = RECONNECT_MIN;
                denials = 0;
                RECONNECT_MAX
            }
            Ok(End::Denied(why)) => {
                // Say it once, not on every retry: the reason does not change.
                if denials == 0 {
                    eprintln!(
                        "immurok-session-agent: daemon refused the subscription ({why}); \
                         retrying with backoff up to {}s",
                        RECONNECT_DENIED_MAX.as_secs()
                    );
                }
                denials = denials.saturating_add(1);
                RECONNECT_DENIED_MAX
            }
            Err(e) => {
                eprintln!("immurok-session-agent: {e}");
                RECONNECT_MAX
            }
        };
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(ceiling);
    }
}

async fn run() -> Result<End, String> {
    let sock = immurok_common::paths::pam_socket();
    let stream = UnixStream::connect(&sock)
        .await
        .map_err(|e| format!("cannot connect to {}: {e}", sock.display()))?;
    let (rx, mut tx) = stream.into_split();

    tx.write_all(b"SUBSCRIBE:SESSION\n")
        .await
        .map_err(|e| format!("subscribe failed: {e}"))?;
    eprintln!("immurok-session-agent: subscribed via {}", sock.display());

    let mut lines = BufReader::new(rx).lines();
    let mut dialog: Option<Child> = None;
    let mut reviewing = false;
    let mut first = true;
    // Dropped when the connection does, which erases any half-drawn hint: if
    // the daemon dies mid-gate, the user's terminal must not keep spinning.
    let mut hints = tty::HintRenderer::default();

    loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    let line = line.trim();
                    // The daemon answers a refused SUBSCRIBE with one DENY
                    // line and closes; a granted one never sends DENY.
                    if first {
                        if let Some(why) = line.strip_prefix("DENY:") {
                            return Ok(End::Denied(why.to_string()));
                        }
                    }
                    first = false;
                    if line.starts_with("UI:DIALOG:AGENT:") {
                        // Legacy daemon: no verifiable full-command review.
                        tx.write_all(b"UI:CANCEL\n").await.map_err(|e| e.to_string())?;
                    } else if let Some(review) = line.strip_prefix("UI:REVIEW:") {
                        take_down(dialog.take());
                        let (id, cmd) = review.split_once(':').ok_or("invalid review")?;
                        dialog = open_review(cmd).await;
                        reviewing = dialog.is_some();
                        let reply = if reviewing {
                            format!("UI:READY:{id}\n")
                        } else {
                            "UI:CANCEL\n".to_owned()
                        };
                        tx.write_all(reply.as_bytes()).await.map_err(|e| e.to_string())?;
                    } else {
                        if line == "UI:DISMISS" || line == "UI:DIALOG:AUTH" {
                            reviewing = false;
                        }
                        handle(line, &mut dialog, &mut hints).await;
                    }
                }
                Ok(None) => return Ok(End::Closed),
                Err(e) => return Err(format!("read failed: {e}")),
            },
            // The dialog exiting on its own is the user dismissing it —
            // Cancel and the window's close button both exit non-zero. A
            // zero exit only happens when we SIGTERM it ourselves, which is
            // the daemon telling us the request is already resolved.
            Some(code) = dialog_exit(&mut dialog) => {
                dialog = None;
                // 0: we closed it. DIALOG_NO_DISPLAY: it could not open a
                // window at all — nobody cancelled anything.
                if reviewing || (code != Some(0) && code != Some(DIALOG_NO_DISPLAY)) {
                    reviewing = false;
                    if tx.write_all(b"UI:CANCEL\n").await.is_err() {
                        return Err("cancel write failed".into());
                    }
                }
            }
        }
    }
}

async fn handle(line: &str, dialog: &mut Option<Child>, hints: &mut tty::HintRenderer) {
    if line == "UI:DIALOG:AUTH" {
        replace_dialog(dialog, spawn_dialog(&[]));
    } else if line == "UI:DISMISS" {
        take_down(dialog.take());
    } else if let Some(text) = line.strip_prefix("NOTIFY:") {
        notify(text);
    } else if let Some((pid, hint)) = immurok_common::tty_hint::TtyHint::parse(line) {
        hints.apply(pid, hint);
    } else if let Some(state) = line.strip_prefix("SSH_TAKEOVER:") {
        let on = state == "ON";
        if let Err(e) = immurok_common::ssh_config::apply(on) {
            eprintln!("immurok-session-agent: ssh_takeover reconcile failed: {e}");
        }
    } else if !line.is_empty() {
        eprintln!(
            "immurok-session-agent: unknown line: {}",
            immurok_common::redact::unknown_line(line)
        );
    }
}

/// Wait for the current dialog, if there is one. Never resolves when there is
/// none, so it can sit in a `select!` arm without spinning.
async fn dialog_exit(dialog: &mut Option<Child>) -> Option<Option<i32>> {
    match dialog {
        Some(child) => Some(child.wait().await.ok().and_then(|s| s.code())),
        None => std::future::pending().await,
    }
}

fn replace_dialog(slot: &mut Option<Child>, next: Option<Child>) {
    // A second request while one is open shouldn't leave an orphan window.
    take_down(slot.take());
    *slot = next;
}

/// SIGTERM rather than SIGKILL: the dialog's handler quits Adw cleanly and
/// exits 0, which is how we tell "we closed it" from "the user did".
fn take_down(child: Option<Child>) {
    if let Some(mut child) = child {
        match child.id() {
            Some(pid) => unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            },
            None => {
                let _ = child.start_kill();
            }
        }
    }
}

fn dialog_path() -> PathBuf {
    // Next to our own binary first (both are installed together), then PATH.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("immurok-auth-dialog");
            if candidate.exists() {
                return candidate;
            }
        }
    }
    PathBuf::from("immurok-auth-dialog")
}

/// Exit code of `immurok-auth-dialog` when GTK cannot open a display.
const DIALOG_NO_DISPLAY: i32 = 3;

/// Variables a GUI child needs to reach the display.
const DISPLAY_VARS: [&str; 3] = ["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY"];

/// Display variables as the user manager knows them *now*.
///
/// The agent starts with `default.target`, which on X11 sessions is before
/// the display manager has imported DISPLAY/XAUTHORITY into the user manager
/// (app-linux-rs#11), so our own environment never has them. They are
/// imported later, so ask for them each time a window is about to be opened.
fn display_env() -> Vec<(String, String)> {
    let mut vars: Vec<(String, String)> = DISPLAY_VARS
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    if let Ok(out) = std::process::Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            for (k, v) in parse_display_env(&String::from_utf8_lossy(&out.stdout)) {
                if !vars.iter().any(|(have, _)| *have == k) {
                    vars.push((k, v));
                }
            }
        }
    }
    vars
}

fn parse_display_env(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, v)| DISPLAY_VARS.contains(k) && !v.is_empty())
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

async fn open_review(cmd: &str) -> Option<Child> {
    let mut child = Command::new(dialog_path())
        .arg("--agent")
        .arg("--review-stdin")
        .stdin(Stdio::piped())
        .envs(display_env())
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Keep the command out of the dialog's process listing. Bound both
    // the write (a large command may fill a pipe) and the acknowledgement.
    tokio::time::timeout(Duration::from_secs(4), async {
        let mut input = child.stdin.take()?;
        input.write_all(cmd.as_bytes()).await.ok()?;
        drop(input);
        let mut ready = [0; 6];
        child.stdout.as_mut()?.read_exact(&mut ready).await.ok()?;
        (ready == *b"READY\n").then_some(child)
    })
    .await
    .ok()?
}

fn spawn_dialog(args: &[&str]) -> Option<Child> {
    match Command::new(dialog_path())
        .args(args)
        .envs(display_env())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => Some(child),
        Err(e) => {
            eprintln!("immurok-session-agent: cannot spawn dialog: {e}");
            None
        }
    }
}

fn notify(text: &str) {
    let _ = Command::new("notify-send")
        .envs(display_env())
        .arg("immurok")
        .arg(text)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_env_keeps_only_display_vars() {
        let text = "HOME=/home/a\nDISPLAY=:0\nXAUTHORITY=/run/user/1000/gdm/Xauthority\nWAYLAND_DISPLAY=\nPATH=/usr/bin\n";
        assert_eq!(
            parse_display_env(text),
            vec![
                ("DISPLAY".to_string(), ":0".to_string()),
                ("XAUTHORITY".to_string(), "/run/user/1000/gdm/Xauthority".to_string()),
            ]
        );
    }
}
