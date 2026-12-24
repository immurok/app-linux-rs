//! BLE GATT client — scan -> connect -> serve commands -> reconnect on disconnect.
//!
//! Ported from app-linux/immurok/ble.py.
//! Uses `bluer` for device discovery, `zbus` ObjectManager for one-time GATT path
//! discovery, and a Python dbus-fast helper subprocess (`ble-notify-helper.py`) for
//! ALL runtime GATT I/O (CMD write, OTA read/write, RSP notifications).
//!
//! This avoids the notification delivery bug caused by zbus — it cannot reliably
//! receive asynchronous BLE PropertiesChanged signals (like FP match notifications
//! that arrive seconds after a command). The Python dbus-fast helper works correctly.
//!
//! Key design: the helper subprocess owns a single D-Bus connection. A spawned reader
//! task reads its stdout and routes lines to either `notify_tx` (NOTIFY: lines) or
//! `response_rx` (WRITE_OK, READ_OK, etc.). Command functions drain notifications
//! via `notify_rx` while awaiting their response.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, error, info, warn};
use zbus::zvariant::OwnedValue;

use immurok_common::dual_host::{classify_pair_button, parse_slot_status, PairButtonEvent};
use immurok_common::fp_diag::{DiagMsg, FpDiagEvent};
use immurok_common::protocol::*;
use immurok_common::security;
use immurok_common::types::{EnrollEvent, PairProgress, PairingData};

use crate::coordinator::{BleCommand, BleResult, CommandFailure, Coordinator, KeyCacheUpdate};
use crate::keystore;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Environment variable that pins the daemon to one Bluetooth adapter.
/// Accepts an adapter name (`hci1`) or its MAC address (`A8:29:DC:30:78:7A`).
/// The MAC form is preferred: `hciN` numbering follows USB enumeration order
/// and can swap between boots on machines with more than one adapter.
const ADAPTER_ENV: &str = "IMMUROK_ADAPTER";

/// The adapter the daemon talks to. Without `IMMUROK_ADAPTER` this is bluer's
/// default (hci0 if present), so behaviour is unchanged for single-adapter
/// machines. When it is set but matches nothing, fail instead of silently
/// falling back: a fallback to the wrong adapter is exactly the "device
/// connected in Bluetooth settings but invisible to immurok" symptom.
async fn select_adapter(session: &bluer::Session) -> bluer::Result<bluer::Adapter> {
    let wanted = match std::env::var(ADAPTER_ENV) {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => return session.default_adapter().await,
    };
    for name in session.adapter_names().await? {
        let adapter = session.adapter(&name)?;
        if name.eq_ignore_ascii_case(&wanted) {
            return Ok(adapter);
        }
        if let Ok(addr) = adapter.address().await {
            if addr.to_string().eq_ignore_ascii_case(&wanted) {
                return Ok(adapter);
            }
        }
    }
    Err(bluer::Error {
        kind: bluer::ErrorKind::NotFound,
        message: format!("{}={} matches no Bluetooth adapter", ADAPTER_ENV, wanted),
    })
}

// ── Main run loop ───────────────────────────────────────────────────────────

pub async fn run(coordinator: Arc<Coordinator>, mut cmd_rx: mpsc::Receiver<BleCommand>) {
    let mut backoff_secs = BLE_RECONNECT_INTERVAL_SECS;
    let mut ghost_streak: u32 = 0;
    loop {
        let session_start = tokio::time::Instant::now();
        let verdict = match connect_and_serve(&coordinator, &mut cmd_rx).await {
            Ok(()) => {
                info!("BLE session ended normally");
                classify_session_end(None)
            }
            Err(e) => {
                let msg = e.to_string();
                warn!("BLE session error: {}", msg);
                classify_session_end(Some(&msg))
            }
        };
        coordinator.is_connected.store(false, Ordering::Relaxed);
        coordinator.is_device_verified.store(false, Ordering::Relaxed);
        coordinator.challenge_verified.store(false, Ordering::Relaxed);
        *coordinator.device_status.write().await = None;

        // The session died with every GATT op saying "Not connected". If
        // BlueZ *still* claims the device is connected, its properties are a
        // ghost (see drop_ghost_link) and believing them is what used to wedge
        // the daemon here forever. Clear them so the retry below can build a
        // real link.
        if verdict == LinkVerdict::Ghost && check_immurok_connected().await {
            ghost_streak += 1;
            warn!("BlueZ still reports the device connected but GATT does not — ghost link, dropping it");
            drop_ghost_link().await;
            if ghost_streak == BLE_GHOST_LINK_CONTROLLER_HINT_AFTER {
                warn!(
                    "{} ghost links in a row — the Bluetooth controller itself looks wedged. \
                     Check `journalctl -k | grep -i 'mac access'`; reloading the controller \
                     driver (e.g. `modprobe -r btintel_pcie && modprobe btintel_pcie`) or a \
                     suspend/resume cycle is what recovers it.",
                    ghost_streak
                );
            }
        } else {
            ghost_streak = 0;
        }

        // The BlueZ link usually survives a failed session start (helper not
        // READY in time → retry below), so keep reporting it as up instead
        // of flashing "not connected" at the UI for the backoff second. After
        // a dropped ghost link this now reads back false, which is the truth.
        coordinator.link_up.store(check_immurok_connected().await, Ordering::Relaxed);

        // Backoff before retrying. A GATT discovery failure (transient BlueZ
        // state where Connected=true but the GATT tree hasn't repopulated yet)
        // makes connect_and_serve fail almost instantly, which without backoff
        // would re-spawn the helper hundreds of times per second, flood the log
        // file, and keep BlueZ saturated long enough that it never recovers.
        //
        // A session that survived BLE_SESSION_STABLE_SECS was real work (normal
        // connect → later disconnect) → reset to the fast base so a normal drop
        // reconnects promptly. A session that died almost immediately is the
        // degenerate state above → grow the backoff 1→2→4…→ceiling so the
        // stuck case idles quietly instead of spinning.
        if session_start.elapsed() >= Duration::from_secs(BLE_SESSION_STABLE_SECS) {
            backoff_secs = BLE_RECONNECT_INTERVAL_SECS;
        } else {
            warn!("BLE session failed fast (<{}s) — backoff {}s", BLE_SESSION_STABLE_SECS, backoff_secs);
        }
        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
        // Arm the next level AFTER sleeping, so the first fast failure still
        // only waits the base interval; a stable session already reset it.
        backoff_secs = (backoff_secs * 2).min(BLE_RECONNECT_BACKOFF_MAX_SECS);

        info!("Waiting for device reconnection...");
        wait_for_device_connected(&coordinator).await;
    }
}

/// What the run loop should believe about the BlueZ link once a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkVerdict {
    /// Re-read BlueZ's properties and take them at face value: the session
    /// ended for a reason that says nothing about the link being fake (normal
    /// disconnect, helper start timeout, no device, an ATT error).
    Trust,
    /// Every GATT operation said the link was gone. If BlueZ still reports the
    /// device as connected, that report cannot be true.
    Ghost,
}

/// Classify a finished session from how it ended. `None` = ended cleanly.
fn classify_session_end(err: Option<&str>) -> LinkVerdict {
    match err {
        Some(msg) if is_link_lost_error(msg) => LinkVerdict::Ghost,
        _ => LinkVerdict::Trust,
    }
}

/// Force BlueZ's properties back to reality after a ghost link.
///
/// A ghost link is BlueZ reporting `Connected` + `ServicesResolved` for a
/// device that rejects every GATT operation with "Not connected". It appears
/// when the controller loses a connection without the kernel delivering a
/// Disconnection Complete — e.g. Intel `btintel_pcie` going through
/// `Failed to get mac access -62` → `ACL packet for unknown connection
/// handle`. Nothing can be written over such a link, and because BlueZ keeps
/// calling it connected, neither BlueZ's own reconnect nor our
/// `wait_for_device_connected` (which reads those same properties) will ever
/// rebuild it: the daemon retried the session every 30 s forever while every
/// UI kept saying "Bluetooth connected, device starting up".
///
/// `Disconnect()` clears the stale properties so the next active connect can
/// make a real link. Matched by name only, not `Paired` — a ghost link has
/// nothing to do with pairing state, and a device whose pairing was cleared
/// still needs its dead link torn down.
async fn drop_ghost_link() {
    let Ok(session) = bluer::Session::new().await else { return };
    let Ok(adapter) = select_adapter(&session).await else { return };
    let Ok(addrs) = adapter.device_addresses().await else { return };
    for addr in addrs {
        let Ok(device) = adapter.device(addr) else { continue };
        let name_match = device
            .name()
            .await
            .ok()
            .flatten()
            .map(|n| n.to_lowercase().starts_with(DEVICE_NAME_PREFIX))
            .unwrap_or(false);
        if !name_match {
            continue;
        }
        match tokio::time::timeout(Duration::from_secs(2), device.disconnect()).await {
            Ok(Ok(())) => info!("Dropped ghost link on {}", addr),
            Ok(Err(e)) => warn!("Ghost-link disconnect failed: {}", e),
            Err(_) => warn!("Ghost-link disconnect timed out"),
        }
        return;
    }
}

// ── Per-connection mutable state ────────────────────────────────────────────

struct BleState {
    /// Oneshot for the next command response (non-special notifications resolve this).
    pending_response: Option<oneshot::Sender<Vec<u8>>>,
    /// FP-gate wait state.
    gate_pending: bool,
    gate_tx: Option<oneshot::Sender<GateResult>>,
    /// AUTH_REQUEST wait state.
    auth_pending: bool,
    auth_tx: Option<oneshot::Sender<bool>>,
    /// Failure counter (shared across gate/auth).
    auth_failures: u8,
    /// Pairing FP-gate mode: ACK 0x21 without HMAC verification.
    pair_fp_gate: bool,
    /// Pairing button-wait state: route [0x34, status] notifications.
    pair_button_pending: bool,
    /// Sent on PAIR_BUTTON_TIMEOUT (0x00) / PAIR_BUTTON_CANCELLED (0x02).
    /// PAIR_BUTTON_CONFIRMED (0x01) is informational only — the actual
    /// PAIR_INIT completion still arrives via pending_response as
    /// [0x30][pubkey:33B] once the device finishes ECDH.
    pair_button_tx: Option<oneshot::Sender<u8>>,
    /// Set when the device reports `[0x34][0x03]` — second-host enrollment
    /// passed the fingerprint half and moved on to the button. Read by
    /// wait_pair_button to extend its window.
    pair_button_fp_ok: bool,
    /// [0x34, 0x01] seen: the user pressed the button, the device is in the
    /// parameter-wait + ECDH phase. `wait_pair_button` re-arms its deadline.
    pair_button_confirmed: bool,
}

impl BleState {
    fn new() -> Self {
        Self {
            pending_response: None,
            gate_pending: false,
            gate_tx: None,
            auth_pending: false,
            auth_tx: None,
            auth_failures: 0,
            pair_fp_gate: false,
            pair_button_pending: false,
            pair_button_tx: None,
            pair_button_fp_ok: false,
            pair_button_confirmed: false,
        }
    }
}

type GateResult = (bool, Option<u8>);

// ── Helper subprocess I/O ───────────────────────────────────────────────────

/// Communication handle for the Python dbus-fast helper subprocess.
/// All runtime GATT I/O goes through this.
struct HelperIO {
    stdin: tokio::process::ChildStdin,
    /// Channel for command responses (WRITE_OK, WRITE_ERR, READ_OK, READ_ERR).
    response_rx: mpsc::Receiver<String>,
    /// Set (with the error text) the first time a GATT write fails in a way
    /// that means the link itself is gone, not just this command. The
    /// session loop ends the session on it. Without this a device that
    /// vanished without a Connected=false signal left the daemon "connected"
    /// forever, every write failing, no reconnect ever attempted.
    link_lost: Option<String>,
    reset_required: bool,
    disconnected: Arc<AtomicBool>,
}

/// BlueZ error texts that mean the device is no longer reachable on this
/// D-Bus path: the link dropped (`Not connected`), or the device object was
/// removed altogether so the characteristic no longer exists. An ATT-level
/// error on a live link is NOT one of these.
fn is_link_lost_error(msg: &str) -> bool {
    msg.contains("Not connected")
        || msg.contains("doesn't exist")
        || msg.contains("UnknownObject")
        || msg.contains("UnknownMethod")
        || msg.contains("Object does not exist")
}

impl HelperIO {
    async fn cancel_legacy_gate(&mut self) {
        // Legacy cancellation and gate completion use indistinguishable replies.
        // Retire the link before the worker can install another response waiter.
        self.reset_required = true;
        let _ = self.cmd_write(&[CMD_GATE_CANCEL, 0]).await;
    }

    /// Write a byte slice to the CMD characteristic via the helper.
    async fn cmd_write(&mut self, data: &[u8]) -> Result<(), String> {
        let line = format!("CMD_WRITE:{}\n", hex::encode(data));
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("helper stdin write failed: {}", e))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| format!("helper stdin flush failed: {}", e))?;
        self.wait_write_ok().await
    }

    /// Write a byte slice to the OTA characteristic via the helper.
    async fn ota_write(&mut self, data: &[u8]) -> Result<(), String> {
        let line = format!("OTA_WRITE:{}\n", hex::encode(data));
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("helper stdin write failed: {}", e))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| format!("helper stdin flush failed: {}", e))?;
        self.wait_write_ok().await
    }

    /// Read the OTA characteristic via the helper.
    async fn ota_read(&mut self) -> Result<Vec<u8>, String> {
        self.stdin
            .write_all(b"OTA_READ\n")
            .await
            .map_err(|e| format!("helper stdin write failed: {}", e))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| format!("helper stdin flush failed: {}", e))?;
        self.wait_read_response().await
    }

    /// Wait for WRITE_OK or WRITE_ERR from the response channel (with timeout).
    async fn wait_write_ok(&mut self) -> Result<(), String> {
        match tokio::time::timeout(Duration::from_secs(5), self.response_rx.recv()).await {
            Ok(Some(line)) => {
                if line == "WRITE_OK" {
                    Ok(())
                } else if let Some(err) = line.strip_prefix("WRITE_ERR:") {
                    if is_link_lost_error(err) && self.link_lost.is_none() {
                        warn!("GATT write says the link is gone: {}", err);
                        self.link_lost = Some(err.to_string());
                    }
                    Err(format!("write failed: {}", err))
                } else {
                    Err(format!("unexpected response: {}", line))
                }
            }
            Ok(None) => Err("helper response channel closed".to_string()),
            Err(_) => Err("write response timeout".to_string()),
        }
    }

    /// Wait for READ_OK or READ_ERR from the response channel (with timeout).
    async fn wait_read_response(&mut self) -> Result<Vec<u8>, String> {
        match tokio::time::timeout(Duration::from_secs(5), self.response_rx.recv()).await {
            Ok(Some(line)) => {
                if let Some(hex_data) = line.strip_prefix("READ_OK:") {
                    hex::decode(hex_data).map_err(|e| format!("hex decode error: {}", e))
                } else if let Some(err) = line.strip_prefix("READ_ERR:") {
                    Err(format!("read failed: {}", err))
                } else {
                    Err(format!("unexpected response: {}", line))
                }
            }
            Ok(None) => Err("helper response channel closed".to_string()),
            Err(_) => Err("read response timeout".to_string()),
        }
    }

    /// Send QUIT to the helper.
    async fn quit(&mut self) {
        let _ = self.stdin.write_all(b"QUIT\n").await;
        let _ = self.stdin.flush().await;
    }
}

// ── Device discovery & connection ────────────────────────────────────────────

/// Read BlueZ's view of the link and publish it as `link_up`, returning it.
///
/// Every wait-loop iteration goes through here. `link_up` used to be written
/// only in the run loop, at the instant a session ended — so once the wait
/// loop below settled into its active-connect backoff (8→16→…→max seconds,
/// potentially for hours) the last value froze. A link that had since gone
/// away still read as up, and `immurok-cli status` / the GUI sidebar kept
/// saying "Bluetooth connected, device starting up" with no device data
/// behind it.
async fn refresh_link_up(coordinator: &Arc<Coordinator>) -> bool {
    let up = check_immurok_connected().await;
    coordinator.link_up.store(up, Ordering::Relaxed);
    up
}

/// Wait for an immurok device to become connected.
///
/// Three-way race:
/// 1. BlueZ PropertiesChanged event for Connected/ServicesResolved (fastest
///    when BlueZ itself decides to rebind — e.g. user-initiated reconnect)
/// 2. Polling fallback every 2s in case events get dropped (D-Bus stream
///    can stall after suspend, after polkit policy reload, etc.)
/// 3. Resume kick from logind PrepareForSleep monitor → active
///    Device.Connect(). BlueZ does NOT auto-reconnect BLE LE devices the
///    way it does classic BR/EDR HID, so after suspend the only way the
///    device comes back without manual action is for SOMEONE to call
///    Device.Connect(). Without (3) the resume reconnect can take 20–60s
///    while waiting for the device's advertise to be scanned.
async fn wait_for_device_connected(coordinator: &Arc<Coordinator>) {
    // Quick check: device might already be connected with services resolved
    if refresh_link_up(coordinator).await {
        return;
    }

    info!("Waiting for device to connect as HID keyboard...");
    let event_wait = async {
        let Ok(dbus) = zbus::Connection::system().await else { return };
        // Match PropertiesChanged on org.bluez.Device1 interface
        let rule = "type='signal',sender='org.bluez',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',arg0='org.bluez.Device1'";
        if dbus.call_method(
            Some("org.freedesktop.DBus"), "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"), "AddMatch", &rule,
        ).await.is_err() {
            return;
        }

        let mut stream = zbus::MessageStream::from(&dbus);
        use futures_lite::StreamExt;
        while let Some(Ok(msg)) = stream.next().await {
            let Ok((_, changed, _)): Result<(String, HashMap<String, OwnedValue>, Vec<String>), _> =
                msg.body().deserialize() else { continue };
            // Trigger on Connected or ServicesResolved changes
            let dominated = changed.contains_key("Connected") || changed.contains_key("ServicesResolved");
            if dominated && refresh_link_up(coordinator).await {
                info!("Device connected as HID keyboard (via BlueZ event)");
                return;
            }
        }
    };

    // Active-connect driver. Merges the periodic poll and the logind resume
    // kick into one loop so they share cadence state:
    //  - suspend window (coordinator.is_suspending set): no connects at all —
    //    a pending LE create-connection carried across the sleep boundary
    //    races the kernel's hci resume re-init and can wedge the controller
    //    firmware (seen as opcode 0x202d EBUSY → permanent D2-entry timeout);
    //  - just resumed: the device is expected back imminently, so burst every
    //    BLE_RESUME_BURST_INTERVAL_SECS for BLE_RESUME_BURST_ATTEMPTS tries;
    //  - device absent: decay 8→16→…→BLE_ACTIVE_RECONNECT_MAX_SECS instead of
    //    hammering BlueZ forever; any resume kick resets to the fast base.
    // check_immurok_connected() first is the cheap fast path when the link is
    // already up (e.g. BlueZ HID auto-reconnect did fire).
    let connect_driver = async {
        let mut idle_secs = BLE_ACTIVE_RECONNECT_INTERVAL_SECS;
        let mut burst_left: u32 = 0;
        loop {
            while coordinator.is_suspending.load(Ordering::Relaxed) {
                coordinator.resume_notify.notified().await;
                info!("Resume kick — switching to reconnect burst");
                burst_left = BLE_RESUME_BURST_ATTEMPTS;
                idle_secs = BLE_ACTIVE_RECONNECT_INTERVAL_SECS;
            }
            if refresh_link_up(coordinator).await {
                return;
            }
            if try_active_connect().await {
                info!("Device connected (active connect)");
                return;
            }
            let wait_secs = if burst_left > 0 {
                burst_left -= 1;
                BLE_RESUME_BURST_INTERVAL_SECS
            } else {
                let w = idle_secs;
                idle_secs = (idle_secs * 2).min(BLE_ACTIVE_RECONNECT_MAX_SECS);
                w
            };
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                _ = coordinator.resume_notify.notified() => {
                    info!("Resume kick — switching to reconnect burst");
                    burst_left = BLE_RESUME_BURST_ATTEMPTS;
                    idle_secs = BLE_ACTIVE_RECONNECT_INTERVAL_SECS;
                }
            }
        }
    };

    tokio::select! {
        _ = event_wait => {},
        _ = connect_driver => {},
    }
}

/// Find the paired immurok device and call Device.Connect() on it. Returns
/// true once Connected + ServicesResolved settle (so the outer wait can
/// proceed straight into connect_and_serve), false on any failure.
///
/// Wraps the bluer call in a 12s timeout — BlueZ will internally try for
/// roughly that long before giving up if the peer never responds, and we
/// don't want to wedge the wait loop behind a stuck D-Bus call.
async fn try_active_connect() -> bool {
    let Ok(session) = bluer::Session::new().await else { return false };
    let Ok(adapter) = select_adapter(&session).await else { return false };
    let Ok(addrs) = adapter.device_addresses().await else { return false };

    for addr in addrs {
        let Ok(device) = adapter.device(addr) else { continue };
        if !device.is_paired().await.unwrap_or(false) { continue; }
        let name_match = device.name().await.ok().flatten()
            .map(|n| n.to_lowercase().starts_with(DEVICE_NAME_PREFIX))
            .unwrap_or(false);
        if !name_match { continue; }

        if device.is_connected().await.unwrap_or(false)
            && device.is_services_resolved().await.unwrap_or(false)
        {
            return true;
        }

        info!("Active connect → {} ({})",
              device.name().await.ok().flatten().unwrap_or_default(), addr);
        let connect_result = tokio::time::timeout(
            Duration::from_secs(12),
            device.connect(),
        ).await;
        match connect_result {
            Ok(Ok(())) => {
                // wait up to 5s for services to resolve
                for _ in 0..50 {
                    if device.is_services_resolved().await.unwrap_or(false) {
                        return true;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                return device.is_connected().await.unwrap_or(false);
            }
            Ok(Err(e)) => {
                warn!("Device.Connect failed: {}", e);
                // "In Progress" means BlueZ still holds an LE create-connection
                // from an earlier attempt whose future we dropped. Disconnect()
                // is the documented way to cancel a pending Connect — without
                // it the controller sits in the connect/scan state forever.
                cancel_connect_on(&device).await;
                return false;
            }
            Err(_) => {
                warn!("Device.Connect timed out (12s) — device likely not advertising yet");
                // Our client-side timeout dropped the D-Bus call, but BlueZ
                // keeps trying internally; cancel so nothing lingers.
                cancel_connect_on(&device).await;
                return false;
            }
        }
    }
    false
}

/// Cancel a pending/stuck LE create-connection on one device. Per BlueZ
/// Device1 semantics, Disconnect() also aborts a Connect() that has not
/// completed yet. Bounded so a wedged bluetoothd can't hang the caller.
async fn cancel_connect_on(device: &bluer::Device) {
    if device.is_connected().await.unwrap_or(false) {
        return; // real link came up meanwhile — don't tear it down
    }
    match tokio::time::timeout(Duration::from_secs(2), device.disconnect()).await {
        Ok(Ok(())) => debug!("Cancelled pending connect on {}", device.address()),
        Ok(Err(e)) => debug!("Pending-connect cancel: {}", e),
        Err(_) => warn!("Pending-connect cancel timed out"),
    }
}

/// Cancel any pending Device.Connect() on the paired immurok device without
/// touching an established link. Called from the sleep monitor right before
/// suspend so no LE create-connection is carried across the sleep boundary.
pub async fn cancel_pending_connect() {
    let Ok(session) = bluer::Session::new().await else { return };
    let Ok(adapter) = select_adapter(&session).await else { return };
    let Ok(addrs) = adapter.device_addresses().await else { return };
    for addr in addrs {
        let Ok(device) = adapter.device(addr) else { continue };
        if !device.is_paired().await.unwrap_or(false) { continue; }
        let name_match = device.name().await.ok().flatten()
            .map(|n| n.to_lowercase().starts_with(DEVICE_NAME_PREFIX))
            .unwrap_or(false);
        if !name_match { continue; }
        cancel_connect_on(&device).await;
    }
}

/// Remove a BlueZ device (and its bond) by address. Used after the device
/// confirmed clearing OUR slot: the firmware erases its side of the bond,
/// drops the link and reboots under a new address, so this entry can never
/// connect again — yet `try_active_connect` would keep dialling it, BlueZ
/// would report Connected=true for a link the device rejects at ATT level,
/// and the user would have to find and forget it by hand.
pub async fn forget_bond(addr: &str) -> Result<(), String> {
    let parsed: bluer::Address = addr.parse().map_err(|e| format!("bad address {}: {}", addr, e))?;
    let session = bluer::Session::new().await.map_err(|e| e.to_string())?;
    let adapter = select_adapter(&session).await.map_err(|e| e.to_string())?;
    match tokio::time::timeout(Duration::from_secs(5), adapter.remove_device(parsed)).await {
        Ok(Ok(())) => {
            info!("Removed stale BlueZ bond {}", addr);
            Ok(())
        }
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("RemoveDevice timed out".into()),
    }
}

/// Check if any immurok device is connected with services resolved (HID keyboard ready).
async fn check_immurok_connected() -> bool {
    let Ok(session) = bluer::Session::new().await else { return false };
    let Ok(adapter) = select_adapter(&session).await else { return false };
    let Ok(addrs) = adapter.device_addresses().await else { return false };
    for addr in addrs {
        let Ok(device) = adapter.device(addr) else { continue };
        if !device.is_connected().await.unwrap_or(false) { continue; }
        if !device.is_services_resolved().await.unwrap_or(false) { continue; }
        if let Ok(Some(name)) = device.name().await {
            if name.to_lowercase().starts_with(DEVICE_NAME_PREFIX) {
                return true;
            }
        }
    }
    false
}

/// Find a connected immurok device and return its D-Bus device path.
/// Also waits for GATT services to be resolved (instead of fixed sleep).
async fn find_immurok_device_path() -> Result<Option<(String, String)>, BoxError> {
    let session = bluer::Session::new().await?;
    let adapter = select_adapter(&session).await?;
    let adapter_name = adapter.name().to_string();

    for addr in adapter.device_addresses().await? {
        let device = adapter.device(addr)?;
        if !device.is_connected().await.unwrap_or(false) { continue; }
        let name_match = device.name().await.ok().flatten()
            .map(|n| n.to_lowercase().starts_with(DEVICE_NAME_PREFIX))
            .unwrap_or(false);
        if !name_match { continue; }

        // Wait for GATT services to be resolved (up to 5s)
        let mut resolved = false;
        for _ in 0..50 {
            if device.is_services_resolved().await.unwrap_or(false) {
                resolved = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let dev_addr = addr.to_string().replace(':', "_");
        let device_path = format!("/org/bluez/{}/dev_{}", adapter_name, dev_addr);
        let name = device.name().await.ok().flatten().unwrap_or_default();
        // Not resolved after the wait: BlueZ has Connected=true but its own
        // GATT reads are failing (seen as ATT 0x0e on a bond the device had
        // just erased). The characteristic paths we would use come from the
        // cache, the first write fails, and the session is dead on arrival.
        // Refuse and let the reconnect loop try again.
        if !resolved {
            return Err(format!(
                "{} ({}) is connected but its GATT services did not resolve within 5s",
                name, addr
            )
            .into());
        }
        info!("Found immurok device: {} ({}) path={} services_resolved=true", name, addr, device_path);
        return Ok(Some((device_path, addr.to_string())));
    }
    Ok(None)
}

// ── GATT discovery via zbus ObjectManager ────────────────────────────────────

struct GattPaths {
    cmd_path: String,
    rsp_path: String,
    ota_path: Option<String>,
    /// All characteristic paths with their flags (for StartNotify on HID etc.)
    all_chars: Vec<(String, Option<Vec<String>>)>,
}

/// Discover GATT characteristic D-Bus paths using org.freedesktop.DBus.ObjectManager.
async fn discover_gatt_paths(
    dbus: &zbus::Connection,
    device_path: &str,
) -> Result<GattPaths, BoxError> {
    let manager_proxy = zbus::Proxy::new(
        dbus,
        "org.bluez",
        "/",
        "org.freedesktop.DBus.ObjectManager",
    ).await?;

    let reply = manager_proxy.call_method("GetManagedObjects", &()).await?;
    let objects: HashMap<
        zbus::zvariant::OwnedObjectPath,
        HashMap<String, HashMap<String, OwnedValue>>,
    > = reply.body().deserialize()?;

    let mut cmd_path = None;
    let mut rsp_path = None;
    let mut ota_path = None;
    let mut all_chars = Vec::new();

    for (path, interfaces) in &objects {
        let path_str = path.as_str();
        if !path_str.starts_with(device_path) {
            continue;
        }
        if let Some(char_props) = interfaces.get("org.bluez.GattCharacteristic1") {
            // Collect flags
            let flags: Option<Vec<String>> = char_props.get("Flags").and_then(|f| {
                <Vec<String>>::try_from(f.clone()).ok()
            });
            all_chars.push((path_str.to_string(), flags));

            if let Some(uuid_val) = char_props.get("UUID") {
                let uuid: String = match String::try_from(uuid_val.clone()) {
                    Ok(s) => s,
                    Err(_) => continue,
                };
                let uuid_lower = uuid.to_lowercase();
                if uuid_lower == CMD_CHAR_UUID_STR {
                    cmd_path = Some(path_str.to_string());
                } else if uuid_lower == RSP_CHAR_UUID_STR {
                    rsp_path = Some(path_str.to_string());
                } else if uuid_lower == OTA_CHAR_UUID_STR {
                    ota_path = Some(path_str.to_string());
                }
            }
        }
    }

    let cmd = cmd_path.ok_or("CMD characteristic not found")?;
    let rsp = rsp_path.ok_or("RSP characteristic not found")?;
    info!(
        "GATT discovered: CMD={} RSP={}{}",
        cmd,
        rsp,
        if ota_path.is_some() { " + OTA" } else { "" }
    );
    Ok(GattPaths {
        cmd_path: cmd,
        rsp_path: rsp,
        ota_path,
        all_chars,
    })
}

// ── connect_and_serve ───────────────────────────────────────────────────────

async fn connect_and_serve(
    coordinator: &Arc<Coordinator>,
    cmd_rx: &mut mpsc::Receiver<BleCommand>,
) -> Result<(), BoxError> {
    let (device_path, device_addr) = match find_immurok_device_path().await? {
        Some(p) => p,
        None => {
            coordinator.link_up.store(false, Ordering::Relaxed);
            return Err("no device".into());
        }
    };
    coordinator.link_up.store(true, Ordering::Relaxed);
    *coordinator.session_device_addr.write().await = Some(device_addr);

    // One-time D-Bus connection for GATT path discovery via ObjectManager
    let dbus_discovery = zbus::Connection::system().await?;

    // Discover GATT characteristic paths via ObjectManager
    let gatt_paths = discover_gatt_paths(&dbus_discovery, &device_path).await?;

    // Drop the discovery connection — all runtime I/O goes through the helper
    drop(dbus_discovery);

    // Collect extra notify paths (HID etc.)
    let extra_notify: Vec<String> = gatt_paths.all_chars.iter()
        .filter(|(p, f)| {
            p != &gatt_paths.rsp_path
                && f.as_ref().is_some_and(|flags| flags.iter().any(|f| f == "notify"))
        })
        .map(|(p, _)| p.clone())
        .collect();

    // Find helper script path
    let helper_path = find_helper_script();
    info!("BLE helper: {}", helper_path);

    // Spawn the Python dbus-fast helper subprocess
    let mut cmd = tokio::process::Command::new("python3");
    cmd.arg(&helper_path)
        .arg(&device_path)
        .arg(&gatt_paths.cmd_path)
        .arg(&gatt_paths.rsp_path);
    // Always pass OTA path as argv[4] (empty string if not available)
    // so helper can use positional args instead of heuristics.
    cmd.arg(gatt_paths.ota_path.as_deref().unwrap_or(""));
    for p in &extra_notify {
        cmd.arg(p);
    }
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit());

    let mut child = cmd.spawn()
        .map_err(|e| format!("Failed to spawn BLE helper: {}", e))?;

    let child_stdin = child.stdin.take()
        .ok_or("Failed to get helper stdin")?;
    let child_stdout = child.stdout.take()
        .ok_or("Failed to get helper stdout")?;

    // Channels for routing helper stdout lines
    let (notify_tx, notify_rx) = mpsc::channel::<Vec<u8>>(64);
    let (response_tx, response_rx) = mpsc::channel::<String>(16);
    let (disconnect_tx, mut disconnect_rx) = mpsc::channel::<()>(1);

    // helper 的 READY 必须等到才能发第一条命令。以前 READY 只是在读取任务里
    // 打一行日志，会话主流程不等它 —— 实测第一条 GET_STATUS 比 READY 早 49ms
    // 发出，写直接失败 "Not connected"，而调用处是 `if let Ok(rsp)`，于是静默
    // 跳过；紧接着的挑战同样失败，却走进 Err 分支「assuming verified」。
    // 结果就是：一个字节都没成功交换过的会话，对外报告已验证。
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
    let disconnected = Arc::new(AtomicBool::new(false));

    // Spawn reader task that reads ALL lines from helper stdout and routes them
    {
        let notify_tx = notify_tx;
        let response_tx = response_tx;
        let disconnect_tx = disconnect_tx;
        let mut ready_tx = Some(ready_tx);
        let disconnected = Arc::clone(&disconnected);

        tokio::spawn(async move {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let reader = BufReader::new(child_stdout);
            let mut lines = reader.lines();

            // Wait for READY
            if let Ok(Some(line)) = lines.next_line().await {
                if line.trim() == "READY" {
                    info!("BLE helper ready (dbus-fast)");
                    if let Some(tx) = ready_tx.take() {
                        let _ = tx.send(());
                    }
                }
            }

            // Route lines
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() { continue; }

                if let Some(hex_data) = trimmed.strip_prefix("NOTIFY:") {
                    // Async RSP notification → notify channel
                    if let Ok(data) = hex::decode(hex_data) {
                        if !data.is_empty() && notify_tx.send(data).await.is_err() {
                            break;
                        }
                    }
                } else if trimmed == "DISCONNECT" {
                    // Device disconnected
                    info!("BLE helper: device disconnected");
                    disconnected.store(true, Ordering::Release);
                    let _ = disconnect_tx.send(()).await;
                    break;
                } else {
                    // Command response (WRITE_OK, WRITE_ERR, READ_OK, READ_ERR)
                    if response_tx.send(trimmed.to_string()).await.is_err() { break; }
                }
            }

            info!("BLE helper reader exited");
        });
    }

    let mut helper = HelperIO {
        stdin: child_stdin,
        response_rx,
        link_lost: None,
        reset_required: false,
        disconnected,
    };

    // 等 helper 就绪再往下走。等不到就结束会话，让外层重连 —— 总比对着一个
    // 还没接上 D-Bus 的 helper 空写一通、然后自称已验证要好。
    match tokio::time::timeout(Duration::from_secs(BLE_HELPER_READY_TIMEOUT_SECS), ready_rx).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => return Err("BLE helper exited before READY".into()),
        Err(_) => {
            // Kill it: left alone it keeps queuing CCCD writes on the link and
            // competes with the helper the retry is about to spawn (two READY
            // lines at the same instant in the log were exactly that).
            let _ = child.start_kill();
            return Err(format!("BLE helper did not report READY within {}s", BLE_HELPER_READY_TIMEOUT_SECS).into());
        }
    }

    coordinator.ble_generation.fetch_add(1, Ordering::Release);
    coordinator.is_connected.store(true, Ordering::Relaxed);
    coordinator.is_device_verified.store(false, Ordering::Relaxed);
    coordinator.challenge_verified.store(false, Ordering::Relaxed);

    let mut state = BleState::new();
    let mut notify_rx = notify_rx;

    info!("BLE session active");

    // GET_STATUS on connect
    //
    // 这条响应里的 paired 字节是设备对「我们俩配没配对」的直接回答。设备被
    // 工厂复位、或本机对应的槽在别处被清掉之后，主机的 pairing.json 还在，
    // 于是所有界面继续显示 Paired: Yes 而认证全部静默失败 —— 这个字节是唯一
    // 能戳破那个假象的信息，以前解析出来就扔了。
    let mut device_reported_paired: Option<bool> = None;
    if let Ok(rsp) = send_command_inner(&mut helper, &mut state, coordinator, &mut notify_rx, CMD_GET_STATUS, &[], BLE_COMMAND_TIMEOUT_SECS).await {
        if rsp.len() >= 4 && rsp[0] == RSP_OK {
            let bitmap = rsp[1];
            let paired = rsp[2] != 0;
            let battery = if rsp.len() >= 4 { rsp[3] } else { 0 };
            let fw = if rsp.len() >= 8 {
                let build = ((rsp[7] as u16) << 8) | rsp.get(8).copied().unwrap_or(0) as u16;
                format!("{}.{}.{}.{:x}", rsp[4], rsp[5], rsp[6], build)
            } else if rsp.len() >= 7 {
                format!("{}.{}.{}", rsp[4], rsp[5], rsp[6])
            } else {
                String::new()
            };
            let mut ds = coordinator.device_status.write().await;
            *ds = Some(immurok_common::types::DeviceStatus {
                fp_bitmap: bitmap,
                paired,
                battery,
                fw_version: fw,
                pending_match: None,
            });
            device_reported_paired = Some(paired);
            info!("Device status: bitmap=0x{:02x} paired={} battery={}", bitmap, paired, battery);
        }
    }

    // 设备说它不认识我们 —— 那就没有任何认证应该通过。
    //
    // 不做挑战、不置 verified，并把这句话记下来给 UI 用。以前这里会一路走到
    // 挑战的「未知响应 → 假定已验证」兼容分支，把设备的拒绝咽掉，结果是
    // 认证全废而每个界面都说一切正常。
    let has_local_pairing = coordinator.pairing.read().await.is_some();
    let device_disowns_us = has_local_pairing && device_reported_paired == Some(false);
    if device_disowns_us {
        note_device_disowns_us(coordinator, "GET_STATUS").await;
    } else {
        coordinator
            .device_reports_unpaired
            .store(false, Ordering::Relaxed);
    }

    // Challenge-Response verification
    //
    // 设备不认我们时跳过它、也不置 verified —— 但**会话要继续跑下去**：重新
    // 配对本身需要一条活着的 BLE 会话（PAIR:* 在固件的 pre-pair 白名单里），
    // 在这里断开会让用户永远修不好。
    if !device_disowns_us {
        let pairing = coordinator.pairing.read().await;
        if let Some(ref p) = *pairing {
            let shared_key = p.shared_key;
            drop(pairing);

            // Generate 8-byte random nonce
            let mut nonce = [0u8; 8];
            use rand::RngCore;
            rand::thread_rng().fill_bytes(&mut nonce);

            info!("Challenge-Response: sending nonce");
            match send_command_inner(&mut helper, &mut state, coordinator, &mut notify_rx, CMD_CHALLENGE, &nonce, BLE_COMMAND_TIMEOUT_SECS).await {
                Ok(rsp) if rsp.len() >= 9 && rsp[0] == CMD_CHALLENGE => {
                    let mut device_hmac = [0u8; 8];
                    device_hmac.copy_from_slice(&rsp[1..9]);
                    if security::verify_challenge_response(&shared_key, &nonce, &device_hmac) {
                        info!("Challenge-Response: verified");
                        coordinator.is_device_verified.store(true, Ordering::Relaxed);
                        // Real proof, unlike the optimistic fallbacks below:
                        // the shared key is per-slot, so a genuine verify
                        // means the slot the device is presenting is ours.
                        coordinator.challenge_verified.store(true, Ordering::Relaxed);
                    } else {
                        warn!("Challenge-Response: HMAC mismatch — degraded mode");
                    }
                }
                Ok(rsp) if is_challenge_not_paired(&rsp) => {
                    // GET_STATUS 没应答时走不到上面的 device_disowns_us，设备在
                    // 这里第二次说「没配对」。以前这被当成「答非所问」，最终要么
                    // 放行、要么结束会话进重连循环 —— 而重新配对恰恰需要一条
                    // 活着的会话。不置 verified，会话留着。
                    note_device_disowns_us(coordinator, "CHALLENGE").await;
                }
                Ok(rsp) => {
                    // 收到的不是 [0x38][hmac:8B]。以前这里直接「假定已验证」，
                    // 理由是兼容旧固件 —— 但那等于在最该警惕的时候放行：一次
                    // 事故里，设备的拒绝就是被这条分支咽掉的。
                    //
                    // 先重试一次：真正的旧固件会稳定地答不上来，而响应错位是
                    // 一次性的，重试就能拿到正确的帧。
                    warn!(
                        "Challenge-Response: unexpected response: [{}] — retrying once",
                        hex::encode(&rsp)
                    );
                    let mut nonce2 = [0u8; 8];
                    rand::thread_rng().fill_bytes(&mut nonce2);
                    match send_command_inner(&mut helper, &mut state, coordinator, &mut notify_rx, CMD_CHALLENGE, &nonce2, BLE_COMMAND_TIMEOUT_SECS).await {
                        Ok(rsp2) if rsp2.len() >= 9 && rsp2[0] == CMD_CHALLENGE => {
                            let mut device_hmac = [0u8; 8];
                            device_hmac.copy_from_slice(&rsp2[1..9]);
                            if security::verify_challenge_response(&shared_key, &nonce2, &device_hmac) {
                                info!("Challenge-Response: verified on retry");
                                coordinator.is_device_verified.store(true, Ordering::Relaxed);
                                coordinator.challenge_verified.store(true, Ordering::Relaxed);
                            } else {
                                warn!("Challenge-Response: HMAC mismatch on retry — degraded mode");
                            }
                        }
                        Ok(rsp2) if is_challenge_not_paired(&rsp2) => {
                            note_device_disowns_us(coordinator, "CHALLENGE").await;
                        }
                        other => {
                            // 两次都答不上 [0x38][hmac]。以前这里「假定是旧固件」
                            // 放行 —— 但 CHALLENGE 早在 1.2.x 之前就进了固件，出货
                            // 设备全都支持，这条兼容分支只剩一个作用：让不持有共享
                            // 密钥的对端靠「不好好回答」绕过验证（app-linux-rs#38）。
                            // 现在一律不置 verified，结束会话交给外层重连重试。
                            error!(
                                "Challenge-Response: still unexpected on retry ({:?}) — \
                                 device not verified, ending session",
                                other.map(hex::encode)
                            );
                            return Err("challenge-response: no valid answer".into());
                        }
                    }
                }
                Err(e) => {
                    // 超时/出错同理：拿不到有效 HMAC 就不能算验证通过（以前在
                    // GET_STATUS 应答过时会「假定旧固件」放行，见 #38）。结束会话，
                    // 外层带退避重连后重新挑战。
                    error!(
                        "Challenge-Response failed: {} — device not verified, ending session",
                        e
                    );
                    return Err(format!("challenge-response failed: {}", e).into());
                }
            }
        } else {
            drop(pairing);
            info!("No pairing data — skipping challenge");
            // Without pairing, mark verified to allow pairing operation
            coordinator.is_device_verified.store(true, Ordering::Relaxed);
        }
    }

    if let Some(why) = helper.link_lost.take() {
        helper.quit().await;
        return Err(format!("BLE link lost during session start: {}", why).into());
    }

    // Sync key cache after verification
    if coordinator.is_device_verified.load(Ordering::Relaxed) {
        if let Err(e) = sync_ssh_keys(&mut helper, &mut state, coordinator, &mut notify_rx).await {
            warn!("Key sync failed: {}", e);
        }
    }

    // Main serve loop
    loop {
        if helper.reset_required {
            coordinator.is_connected.store(false, Ordering::Relaxed);
            coordinator.challenge_verified.store(false, Ordering::Relaxed);
            abort_pending(&mut state);
            helper.quit().await;
            let bus = zbus::Connection::system().await?;
            let device = zbus::Proxy::new(&bus, "org.bluez", device_path.as_str(), "org.bluez.Device1").await?;
            loop {
                let result = tokio::time::timeout(
                    Duration::from_secs(2), device.call::<_, _, ()>("Disconnect", &()),
                ).await;
                if matches!(result, Ok(Ok(()))) ||
                    matches!(device.get_property::<bool>("Connected").await, Ok(false)) {
                    break;
                }
                if matches!(&result, Ok(Err(e)) if is_link_lost_error(&e.to_string())) {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            return Err("BLE transaction cancelled; link reset".into());
        }
        // A write inside the previous iteration found the link gone. End
        // the session here rather than waiting for a DISCONNECT that may
        // never come (the device object can disappear without one).
        if let Some(why) = helper.link_lost.take() {
            info!("Ending session: {}", why);
            abort_pending(&mut state);
            helper.quit().await;
            return Err(format!("BLE link lost: {}", why).into());
        }
        tokio::select! {
            Some(data) = notify_rx.recv() => {
                route_notification(&data, &mut state, coordinator, &mut helper).await;
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(ble_cmd) => {
                        handle_ble_command(ble_cmd, &mut helper, &mut state, coordinator, &mut notify_rx).await;
                    }
                    None => {
                        helper.quit().await;
                        return Ok(());
                    }
                }
            }
            _ = disconnect_rx.recv() => {
                info!("Device disconnected");
                abort_pending(&mut state);
                helper.quit().await;
                return Err("device disconnected".into());
            }
        }
    }
}

fn abort_pending(state: &mut BleState) {
    if let Some(tx) = state.gate_tx.take() { let _ = tx.send((false, Some(RSP_ERROR))); }
    state.gate_pending = false;
    if let Some(tx) = state.auth_tx.take() { let _ = tx.send(false); }
    state.auth_pending = false;
    if let Some(tx) = state.pair_button_tx.take() { let _ = tx.send(PAIR_BUTTON_CANCELLED); }
    state.pair_button_pending = false;
    state.pair_button_fp_ok = false;
    state.pending_response.take();
}

// ── Notification routing ────────────────────────────────────────────────────

/// Route a single notification. Called both from the main loop and from
/// inner loops inside send_command / send_fp_gated / do_pair.
async fn route_notification(
    data: &[u8],
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    helper: &mut HelperIO,
) {
    let len = data.len();
    if len == 0 { return; }
    let first = data[0];
    if matches!(data, [immurok_common::fp_routing::MANAGEMENT_CANCEL, _]) {
        return;
    }

    // debug, not info: frames carry secrets (KEY_READ replies, OTP codes).
    // Only `--debug` turns this on.
    debug!("BLE RX: [{}] gate={} auth={} pending_rsp={}",
          hex::encode(data), state.gate_pending, state.auth_pending,
          state.pending_response.is_some());

    // 1. Signed FP match: [0x21][page_id:2B LE][hmac:8B] = 11 bytes
    if matches!(first, NOTIFY_FP_MATCH_SIGNED | NOTIFY_SCREEN_UNLOCK) && len == 11 {
        handle_fp_match_signed(data, state, coordinator, helper).await;
        return;
    }

    // 1a. Diagnostic mode (the GUI's Fingerprint Test window is open): touch
    //     reports go to the viewer, and a long press is shown there instead
    //     of locking the screen. Only read while the mode is on, so an 8-byte
    //     0x24 frame can never be mistaken for anything else.
    if coordinator.fp_diag_on.load(Ordering::Relaxed) {
        if let Some(ev) = FpDiagEvent::from_notification(data) {
            info!("FP diag: outcome={} ack=0x{:02x} slot={} score={} ms={}",
                  ev.outcome as u8, ev.ack, ev.slot, ev.score, ev.elapsed_ms);
            let _ = coordinator.fp_diag_tx.send(DiagMsg::Touch(ev));
            return;
        }
        if first == NOTIFY_LOCK_REQUEST && len == 1 {
            info!("FP diag: long press (lock suppressed)");
            let _ = coordinator.fp_diag_tx.send(DiagMsg::LongPress);
            return;
        }
    }

    // 1b. Long-press lock request: [0x23] = 1 byte. Independent of any
    //     preceding 0x21 — coordinator decides whether to act based on
    //     settings + screen state + recent auth flow window.
    if first == NOTIFY_LOCK_REQUEST && len == 1 {
        info!("Lock request (long-press) received");
        coordinator.handle_lock_request().await;
        return;
    }

    // 1c. Enroll step-1 keep-alive: [0x12, 0x01, fp_powered, capture] = 4 bytes
    //     Firmware 1.2.31 emits this every ~3s during the lift-finger polling
    //     loop to keep the BLE link from hitting supervision timeout when the
    //     user pauses between captures (commit 25a2f19). Swallow silently —
    //     the legitimate enroll status is on opcode 0x11.
    if first == NOTIFY_ENROLL_KEEPALIVE && len == 4 {
        debug!("Enroll keep-alive: fp_powered={} capture={}", data[2], data[3]);
        return;
    }

    // 2. Enroll progress: [0x11][status][current][total] = 4 bytes
    if first == NOTIFY_ENROLL_PROGRESS && len == 4 {
        let ev = EnrollEvent::from_notification(data[1], data[2], data[3]);
        info!("Enroll: status={} {}/{}", data[1], data[2], data[3]);
        if matches!(ev, EnrollEvent::Complete) {
            coordinator.fp_bitmap_stale.store(true, Ordering::Relaxed);
        }
        *coordinator.last_enroll_event.write().await = Some((data[1], data[2], data[3]));
        let _ = coordinator.enroll_tx.send(ev);
        return;
    }

    // 3. Conn param update: [0xF0][interval:2B BE][latency][timeout:2B BE] = 6 bytes
    if first == NOTIFY_CONN_PARAM_UPDATE && len == 6 {
        let interval = ((data[1] as u16) << 8) | data[2] as u16;
        let latency = data[3];
        let tout = ((data[4] as u16) << 8) | data[5] as u16;
        info!("Conn params: interval={} ({:.1}ms) latency={} timeout={} ({}ms)",
              interval, interval as f64 * 1.25, latency, tout, tout as u32 * 10);
        *coordinator.last_conn_params.write().await = Some((interval, latency, tout));
        return;
    }

    // 3b. Pair button event: [0x34, status]
    //
    // Every status is handled here and the block always returns. Falling
    // through on an unknown code is what broke second-host pairing: the
    // 0x03 "fingerprint accepted" progress notification landed in the
    // generic command-response path below and resolved the oneshot that
    // pairing had armed for [0x30][pubkey:33], so do_pair rejected it as a
    // malformed PAIR_INIT answer and the second host could never bind.
    // The length check is part of the guard, not part of the match: a
    // malformed [0x34] or [0x34, x, y] frame must not fall through to the
    // generic command-response path either. That path is what resolves the
    // oneshot armed for [0x30][pubkey:33], so ANY 0x34 frame reaching it can
    // break pairing — the exact shape of the bug above, just via a bad
    // length instead of a bad status code.
    if first == CMD_PAIR_BUTTON {
        if len != 2 {
            warn!("Pair button notification with unexpected length {} ({:?}) — ignored", len, data);
            return;
        }
        let status = data[1];
        info!("Pair button event: 0x{:02x}", status);
        match classify_pair_button(status) {
            PairButtonEvent::Confirmed => {
                // The device is running ECDH now; completion still arrives
                // separately as [0x30][pubkey:33] via pending_response.
                if state.pair_button_pending {
                    state.pair_button_confirmed = true;
                    coordinator.set_pair_progress(PairProgress::Ecdh).await;
                } else {
                    info!("Pair button confirm with no pairing in flight — ignored");
                }
            }
            PairButtonEvent::FingerprintOk => {
                if state.pair_button_pending {
                    info!("Second-host enrollment: fingerprint accepted, waiting for button");
                    state.pair_button_fp_ok = true;
                    coordinator.set_pair_progress(PairProgress::WaitButton).await;
                } else {
                    info!("Fingerprint-ok pair event with no pairing in flight — ignored");
                }
            }
            PairButtonEvent::Terminal(s) => {
                if state.pair_button_pending {
                    if let Some(tx) = state.pair_button_tx.take() {
                        let _ = tx.send(s);
                    }
                }
            }
            PairButtonEvent::Ignore => {
                warn!("Unknown pair button status 0x{:02x} — ignored", status);
            }
        }
        return;
    }

    // 4. FP-gate approved (0x10) — swallow
    if first == RSP_FP_GATE_APPROVED && (state.gate_pending || state.pair_fp_gate) {
        debug!("FP-gate approved, waiting for result");
        if state.gate_pending {
            // Touch matched; signing (~2s) starts now. Let the SSH agent flip
            // the terminal hint to "verified — signing…" at this instant
            // rather than when the signature finally returns.
            coordinator.emit_fp_gate_event(crate::coordinator::FpGateEvent::Approved);
        }
        return;
    }

    // 5. FP not match (0x07) — gate/auth failure counting
    if first == RSP_ERR_FP_NOT_MATCH {
        if state.gate_pending {
            state.auth_failures += 1;
            let rem = FP_GATE_MAX_FAILURES.saturating_sub(state.auth_failures);
            warn!("FP-gate: mismatch ({} left)", rem);
            if rem == 0 {
                if let Some(tx) = state.gate_tx.take() { let _ = tx.send((false, Some(RSP_ERR_FP_NOT_MATCH))); }
                state.gate_pending = false;
            } else {
                // Still retryable — let the SSH agent echo the count on the
                // client terminal (the final rem==0 deny rides the result).
                coordinator.emit_fp_gate_event(
                    crate::coordinator::FpGateEvent::Mismatch { remaining: rem },
                );
            }
            return;
        }
        if state.auth_pending {
            state.auth_failures += 1;
            let rem = FP_GATE_MAX_FAILURES.saturating_sub(state.auth_failures);
            warn!("AUTH: mismatch ({} left)", rem);
            if rem == 0 {
                if let Some(tx) = state.auth_tx.take() { let _ = tx.send(false); }
                state.auth_pending = false;
            }
            return;
        }
        // fall through to command response
    }

    // 6. OK (0x00) — gate/auth success (any length starting with 0x00)
    if first == RSP_OK && (state.gate_pending || state.auth_pending) {
        debug!("Gate/auth OK received (len={})", len);
        if state.gate_pending {
            if let Some(tx) = state.gate_tx.take() { let _ = tx.send((true, None)); }
            state.gate_pending = false;
            return;
        }
        if state.auth_pending {
            if let Some(tx) = state.auth_tx.take() { let _ = tx.send(true); }
            state.auth_pending = false;
            return;
        }
    }

    // 7. Error while gate pending
    if state.gate_pending && matches!(first, RSP_ERR_TIMEOUT | RSP_INVALID_PARAM | RSP_ERROR) {
        warn!("FP-gate error: 0x{:02x}", first);
        if let Some(tx) = state.gate_tx.take() { let _ = tx.send((false, Some(first))); }
        state.gate_pending = false;
        return;
    }

    // 7b. Error while auth pending (device sends 0x06 after max FP retries)
    if state.auth_pending && matches!(first, RSP_ERR_TIMEOUT | RSP_INVALID_PARAM | RSP_ERROR) {
        warn!("AUTH error: 0x{:02x}", first);
        if let Some(tx) = state.auth_tx.take() { let _ = tx.send(false); }
        state.auth_pending = false;
        return;
    }

    // 8. Command response
    debug!("Cmd response: 0x{:02x} len={} data={}", first, len, hex::encode(data));
    if let Some(tx) = state.pending_response.take() {
        let _ = tx.send(data.to_vec());
    }
}

/// `[0x38][0xFF]`: the firmware's answer to CHALLENGE when the active slot
/// is not paired (`APP/hidkbd.c`, `IMMUROK_CMD_CHALLENGE`).
fn is_challenge_not_paired(rsp: &[u8]) -> bool {
    rsp.len() >= 2 && rsp.len() < 9 && rsp[0] == CMD_CHALLENGE && rsp[1] == 0xFF
}

/// The device says it is not paired with us although we hold a pairing.
///
/// Nothing may authenticate, so the device stays unverified; the session is
/// kept alive because re-pairing (PAIR:* is on the firmware's pre-pair
/// whitelist) needs one. The flag tells the UI why everything fails.
async fn note_device_disowns_us(coordinator: &Arc<Coordinator>, via: &str) {
    error!(
        "Device reports it is NOT paired with this host ({}; factory reset, or this \
         host's slot was cleared elsewhere). Refusing to mark the device verified.",
        via
    );
    coordinator
        .device_reports_unpaired
        .store(true, Ordering::Relaxed);
    coordinator
        .push_ui("NOTIFY:Device is no longer paired with this computer — run 'immurok-cli pair' to pair again")
        .await;
}

// ── FP match handling ───────────────────────────────────────────────────────

async fn handle_fp_match_signed(
    data: &[u8],
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    helper: &mut HelperIO,
) {
    let page_id = u16::from_le_bytes([data[1], data[2]]);
    let mut hmac_val = [0u8; 8];
    hmac_val.copy_from_slice(&data[3..11]);

    let screen_only = data[0] == NOTIFY_SCREEN_UNLOCK;

    // The pairing exception only applies to the stock match notification.
    if state.pair_fp_gate && !screen_only {
        info!("Pair FP-gate: page_id={} (skip HMAC)", page_id);
        send_ack(helper).await;
        return;
    }

    let pairing = coordinator.pairing.read().await;
    let key = match pairing.as_ref() {
        Some(p) => p.shared_key,
        None => { warn!("FP match but no pairing data"); return; }
    };
    drop(pairing);

    let valid = if screen_only {
        page_id < u16::from(immurok_common::fp_routing::FINGERS)
            && coordinator.challenge_verified.load(Ordering::Relaxed)
            && security::verify_screen_unlock_signed(&key, page_id, &hmac_val)
    } else {
        security::verify_fp_match_signed(&key, page_id, &hmac_val)
    };
    if !valid {
        warn!("FP match HMAC failed (page_id={})", page_id);
        return;
    }

    info!("Fingerprint match: page_id={}", page_id);
    if screen_only {
        if let Err(e) = helper.cmd_write(&[CMD_FP_MATCH_ACK, 1, 1]).await {
            warn!("Screen unlock ACK failed: {}", e);
        }
    } else {
        send_ack(helper).await;
    }

    // During FP-gate, the match is just for verification — don't route to coordinator
    if screen_only {
        coordinator.on_screen_unlock_match().await;
    } else if !state.gate_pending && !state.auth_pending {
        coordinator.on_fp_match(page_id).await;
    }
}

async fn send_ack(helper: &mut HelperIO) {
    if let Err(e) = helper.cmd_write(&[CMD_FP_MATCH_ACK, 0x00]).await {
        warn!("ACK failed: {}", e);
    }
}

// ── Key cache sync (called directly after verification) ─────────────────────

/// Sync SSH/OTP/API key cache from device using send_command_inner directly.
/// This runs inside connect_and_serve, so we cannot use coord.ble_send().
///
/// Per-category digest cache (mirrors macOS 1.2.7+, commit 542c8cb): firmware
/// returns (count, checksum) from KEY_COUNT; if matches saved digest the
/// per-entry KEY_READ chain is skipped. With 100+ entries this trims a 5–7s
/// reconnect to ~150ms (just three KEY_COUNT round-trips).
async fn sync_ssh_keys(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
) -> Result<(), String> {
    info!("Starting key cache sync...");

    let digests_path = coordinator.state_dir.join(KEYSTORE_DIGESTS_FILE);
    let saved = keystore::load_digests(&digests_path);
    let mut fresh = saved.clone();

    // ── SSH ─────────────────────────────────────────────────────────────
    let (ssh_count, ssh_checksum) =
        get_key_count_inner(helper, state, coordinator, notify_rx, KEY_CAT_SSH).await?;
    if digest_hit(saved.get("ssh"), ssh_count, ssh_checksum) {
        info!(
            "SSH digest hit (count={} checksum=0x{:08x}) — skipping full read",
            ssh_count, ssh_checksum
        );
    } else {
        let entries =
            read_ssh_entries(helper, state, coordinator, notify_rx, KEY_CAT_SSH, ssh_count).await?;
        let ssh_path = coordinator.state_dir.join(SSH_KEYS_FILE);
        keystore::save_ssh_keys_to(&ssh_path, &entries)?;
        info!(
            "SSH digest miss → cached {} entries (count={} checksum=0x{:08x})",
            entries.len(),
            ssh_count,
            ssh_checksum
        );
        fresh.insert(
            "ssh".into(),
            keystore::DigestEntry { count: ssh_count, checksum: ssh_checksum },
        );
    }

    // ── OTP + API names share the same key_names.json — must coordinate ─
    let (otp_count, otp_checksum) =
        get_key_count_inner(helper, state, coordinator, notify_rx, KEY_CAT_OTP).await?;
    let (api_count, api_checksum) =
        get_key_count_inner(helper, state, coordinator, notify_rx, KEY_CAT_API).await?;
    let otp_hit = digest_hit(saved.get("otp"), otp_count, otp_checksum);
    let api_hit = digest_hit(saved.get("api"), api_count, api_checksum);

    if otp_hit && api_hit {
        info!("OTP+API digest hit — skipping full read");
    } else {
        // Mixed-hit: load disk entries for the hit side, BLE-read the miss side
        let cached = keystore::load_key_names(&coordinator.state_dir);
        let otp_entries = if otp_hit {
            cached.iter().filter(|e| e.category == "otp").cloned().collect()
        } else {
            read_name_entries(helper, state, coordinator, notify_rx, KEY_CAT_OTP, otp_count, "otp")
                .await?
        };
        let api_entries = if api_hit {
            cached.iter().filter(|e| e.category == "api").cloned().collect()
        } else {
            read_name_entries(helper, state, coordinator, notify_rx, KEY_CAT_API, api_count, "api")
                .await?
        };
        let mut combined = otp_entries;
        combined.extend(api_entries);
        let names_path = coordinator.state_dir.join(KEY_NAMES_FILE);
        keystore::save_key_names_to(&names_path, &combined)?;
        info!(
            "OTP+API digest miss(otp={}, api={}) → cached {} names",
            !otp_hit,
            !api_hit,
            combined.len()
        );
        fresh.insert(
            "otp".into(),
            keystore::DigestEntry { count: otp_count, checksum: otp_checksum },
        );
        fresh.insert(
            "api".into(),
            keystore::DigestEntry { count: api_count, checksum: api_checksum },
        );
    }

    // Persist updated digest map (also covers the hit-only case where saved
    // digest is unchanged — write is cheap and keeps the file canonical).
    if let Err(e) = keystore::save_digests(&digests_path, &fresh) {
        warn!("Failed to save digests: {}", e);
    }

    Ok(())
}

/// Patch the key cache after one local add / delete (see
/// `BleCommand::ApplyKeyChange`). One KEY_COUNT round trip (plus one entry
/// read for KEY_GENERATE) instead of re-reading the whole category; any
/// mismatch falls back to `sync_ssh_keys`.
async fn apply_key_change(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
    category: u8,
    update: KeyCacheUpdate,
) -> Result<(), String> {
    let Some(key) = keystore::category_key(category) else {
        return sync_ssh_keys(helper, state, coordinator, notify_rx).await;
    };
    let digests_path = coordinator.state_dir.join(KEYSTORE_DIGESTS_FILE);
    let mut digests = keystore::load_digests(&digests_path);
    let (count, checksum) = get_key_count_inner(helper, state, coordinator, notify_rx, category).await?;
    let change = match &update {
        KeyCacheUpdate::Imported { .. } | KeyCacheUpdate::Generated => keystore::CacheChange::Added,
        KeyCacheUpdate::Deleted { index } => keystore::CacheChange::Deleted { index: *index },
    };

    let ssh_path = coordinator.state_dir.join(SSH_KEYS_FILE);
    let names_path = coordinator.state_dir.join(KEY_NAMES_FILE);
    let mut ssh = Vec::new();
    let mut names = Vec::new();
    let cached_indices: Vec<u8> = if category == KEY_CAT_SSH {
        ssh = keystore::load_ssh_keys(&coordinator.state_dir);
        ssh.iter().map(|e| e.index).collect()
    } else {
        names = keystore::load_key_names(&coordinator.state_dir);
        names.iter().filter(|e| e.category == key).map(|e| e.index).collect()
    };
    if !keystore::incremental_ok(digests.get(key), &cached_indices, count, &change) {
        info!("{} cache not patchable (count={}) — full re-sync", key, count);
        return sync_ssh_keys(helper, state, coordinator, notify_rx).await;
    }

    match update {
        KeyCacheUpdate::Imported { .. } | KeyCacheUpdate::Generated => {
            let idx = count - 1;
            let data = match update {
                KeyCacheUpdate::Imported { payload } => payload,
                _ => match read_key_entry_inner(helper, state, coordinator, notify_rx, category, idx).await {
                    Ok(d) => d,
                    Err(e) => {
                        warn!("Reading new {} entry {} failed: {} — full re-sync", key, idx, e);
                        return sync_ssh_keys(helper, state, coordinator, notify_rx).await;
                    }
                },
            };
            if category == KEY_CAT_SSH {
                let Some(entry) = keystore::parse_ssh_entry(idx, &data) else {
                    return sync_ssh_keys(helper, state, coordinator, notify_rx).await;
                };
                ssh.push(entry);
            } else {
                let Some(entry) = keystore::parse_name_entry(idx, category, &data) else {
                    return sync_ssh_keys(helper, state, coordinator, notify_rx).await;
                };
                names.push(entry);
            }
        }
        KeyCacheUpdate::Deleted { index } => {
            let old_count = count + 1;
            if category == KEY_CAT_SSH {
                keystore::apply_ssh_delete(&mut ssh, index, old_count);
            } else {
                keystore::apply_name_delete(&mut names, key, index, old_count);
            }
        }
    }

    if category == KEY_CAT_SSH {
        keystore::save_ssh_keys_to(&ssh_path, &ssh)?;
    } else {
        keystore::save_key_names_to(&names_path, &names)?;
    }
    digests.insert(key.into(), keystore::DigestEntry { count, checksum });
    if let Err(e) = keystore::save_digests(&digests_path, &digests) {
        warn!("Failed to save digests: {}", e);
    }
    info!("{} cache patched (count={} checksum=0x{:08x})", key, count, checksum);
    Ok(())
}

/// Digest hit predicate. checksum == 0 always misses (old firmware sentinel
/// or genuinely empty category — full re-read on either is cheap and safe).
fn digest_hit(saved: Option<&keystore::DigestEntry>, count: u8, checksum: u32) -> bool {
    if checksum == 0 {
        return false;
    }
    match saved {
        Some(s) => s.count == count && s.checksum == checksum,
        None => false,
    }
}

/// Get key count + content checksum for a category.
///
/// Firmware 1.2.7+ response: `[OK][count:1B][checksum:4B LE]` (6 bytes).
/// Older firmware: `[OK][count:1B]` (2 bytes) → checksum reported as 0,
/// which the digest cache treats as an automatic miss.
async fn get_key_count_inner(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
    category: u8,
) -> Result<(u8, u32), String> {
    let rsp = send_command_inner(helper, state, coordinator, notify_rx, CMD_KEY_COUNT, &[category], BLE_COMMAND_TIMEOUT_SECS).await?;
    if rsp.len() < 2 || rsp[0] != RSP_OK {
        return Err(format!("KEY_COUNT failed: [{}]", hex::encode(&rsp)));
    }
    let count = rsp[1];
    let checksum = if rsp.len() >= 6 {
        u32::from_le_bytes([rsp[2], rsp[3], rsp[4], rsp[5]])
    } else {
        0
    };
    Ok((count, checksum))
}

/// Read a single key entry via send_command_inner. Returns raw data after status byte.
async fn read_key_entry_inner(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
    category: u8,
    index: u8,
) -> Result<Vec<u8>, String> {
    // KEY_READ payload: [cat:1B][idx:1B][off:1B]
    // Response: [status:1B][total_lo:1B][off:1B][data:<=59B]
    // We need to read multiple chunks if the data is larger than 59 bytes.
    let mut full_data = Vec::new();
    let mut offset: u8 = 0;

    loop {
        let rsp = send_command_inner(helper, state, coordinator, notify_rx, CMD_KEY_READ, &[category, index, offset], BLE_COMMAND_TIMEOUT_SECS).await?;
        if rsp.len() < 3 || rsp[0] != RSP_OK {
            return Err(format!("KEY_READ failed: [{}]", hex::encode(&rsp)));
        }
        let total = rsp[1] as usize;
        let _chunk_off = rsp[2] as usize;
        let chunk = &rsp[3..];
        full_data.extend_from_slice(chunk);

        if full_data.len() >= total {
            full_data.truncate(total);
            break;
        }
        offset = full_data.len() as u8;
    }

    Ok(full_data)
}

/// Read SSH entries for indices 0..count via per-entry KEY_READ.
/// Caller fetches `count` from `get_key_count_inner` separately.
async fn read_ssh_entries(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
    category: u8,
    count: u8,
) -> Result<Vec<keystore::SshKeyCacheEntry>, String> {
    if count == 0 {
        return Ok(vec![]);
    }

    let mut entries = Vec::new();
    for idx in 0..count {
        match read_key_entry_inner(helper, state, coordinator, notify_rx, category, idx).await {
            // SSH entry layout: name[16] + pubkey_LE[64] = 80 bytes minimum
            Ok(data) => match keystore::parse_ssh_entry(idx, &data) {
                Some(e) => entries.push(e),
                None => debug!("Key slot {} too short ({}B), skipping", idx, data.len()),
            },
            Err(e) => warn!("Failed to read key {}: {}", idx, e),
        }
    }

    Ok(entries)
}

/// Read OTP/API name entries for indices 0..count via per-entry KEY_READ.
/// Caller fetches `count` from `get_key_count_inner` separately.
async fn read_name_entries(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
    category: u8,
    count: u8,
    cat_str: &str,
) -> Result<Vec<keystore::KeyNameEntry>, String> {
    if count == 0 {
        return Ok(vec![]);
    }

    let mut entries = Vec::new();
    for idx in 0..count {
        match read_key_entry_inner(helper, state, coordinator, notify_rx, category, idx).await {
            // Name field widths (OTP 30, API 32) and the OTP service field
            // live in keystore::parse_name_entry.
            Ok(data) => {
                if let Some(e) = keystore::parse_name_entry(idx, category, &data) {
                    entries.push(e);
                }
            }
            Err(e) => warn!("Failed to read {} key name {}: {}", cat_str, idx, e),
        }
    }

    Ok(entries)
}

// ── Command sending (processes notifications while waiting) ─────────────────

/// Send [cmd:1B][len:1B][payload] and wait for response, processing
/// notifications in the meantime via the notify channel.
async fn send_command_inner(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
    cmd: u8,
    payload: &[u8],
    timeout_secs: u64,
) -> Result<Vec<u8>, String> {
    send_command_with_cancel(
        helper, state, coordinator, notify_rx, cmd, payload, timeout_secs, std::future::pending(),
    ).await.map_err(|error| error.message)
}

async fn send_command_with_cancel(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
    cmd: u8,
    payload: &[u8],
    timeout_secs: u64,
    cancelled: impl std::future::Future<Output = ()>,
) -> Result<Vec<u8>, CommandFailure> {
    let mut packet = Vec::with_capacity(2 + payload.len());
    packet.push(cmd);
    packet.push(payload.len() as u8);
    packet.extend_from_slice(payload);

    // debug, not info: KEY_WRITE chunks are plaintext key material (SSH
    // private keys, OTP seeds, API secrets). Only `--debug` turns this on.
    debug!("BLE TX: cmd=0x{:02x} payload=[{}]", cmd, hex::encode(payload));

    // Set up response oneshot
    let (tx, mut rx) = oneshot::channel();
    state.pending_response.take(); // drop stale
    state.pending_response = Some(tx);

    if let Err(error) = helper.cmd_write(&packet).await {
        state.pending_response.take();
        return Err(CommandFailure::before_write(error));
    }

    // Inner loop: process notifications while waiting for our response
    // Finish the helper's write exchange before observing cancellation so its
    // write acknowledgement cannot be mistaken for the cancel write's result.
    tokio::pin!(cancelled);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        tokio::select! {
            biased;
            result = &mut rx => {
                return result.map_err(|_| CommandFailure::after_write(
                    format!("response dropped: 0x{cmd:02x}"), helper.disconnected.load(Ordering::Acquire),
                ));
            }
            _ = &mut cancelled => {
                state.pending_response.take();
                return Err(CommandFailure::after_write(format!("cancelled: 0x{cmd:02x}"), false));
            }
            notification = notify_rx.recv() => {
                match notification {
                    Some(data) => route_notification(&data, state, coordinator, helper).await,
                    None => {
                        state.pending_response.take();
                        return Err(CommandFailure::after_write(
                            format!("notification stream closed: 0x{cmd:02x}"),
                            helper.disconnected.load(Ordering::Acquire),
                        ));
                    }
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                state.pending_response.take();
                return Err(CommandFailure::after_write(
                    format!("timeout: 0x{cmd:02x}"), helper.disconnected.load(Ordering::Acquire),
                ));
            }
        }
    }
}

struct GateActiveGuard<'a>(&'a Coordinator);

impl GateActiveGuard<'_> {
    fn arm(coordinator: &Coordinator, cmd: u8) -> (GateActiveGuard<'_>, oneshot::Receiver<()>) {
        let (cancel, cancelled) = oneshot::channel();
        *coordinator.active_gate_cancel.lock().unwrap() = Some((cmd, cancel));
        (GateActiveGuard(coordinator), cancelled)
    }
}

impl Drop for GateActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.active_gate_cancel.lock().unwrap().take();
    }
}

/// FP-gated command: send -> WAIT_FP -> wait for gate resolution via notifications.
async fn send_fp_gated_inner(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
    cmd: u8,
    payload: &[u8],
    reply: &mut oneshot::Sender<BleResult>,
) -> BleResult {
    let (_gate, mut cancelled) = GateActiveGuard::arm(coordinator, cmd);
    let rsp = match send_command_with_cancel(
        helper, state, coordinator, notify_rx, cmd, payload, BLE_COMMAND_TIMEOUT_SECS, async {
            tokio::select! {
                _ = reply.closed() => {},
                _ = &mut cancelled => {},
            }
        },
    ).await {
        Ok(rsp) => rsp,
        Err(error) => {
            helper.cancel_legacy_gate().await;
            return Err(error.message);
        }
    };
    if rsp.is_empty() { return Err("empty response".into()); }

    let status = rsp[0];
    // Cooldown fast path: the command ran immediately. Strip the status
    // byte like the plain SendCommand path does — callers that consume the
    // payload (KEY_OTP_GET's 6-digit code) must not see the frame header.
    if status == RSP_OK { return Ok((RSP_OK, rsp[1..].to_vec())); }

    // Two paths into the gate:
    //   - 0x11 RSP_WAIT_FP: cold path, firmware needs the user to touch
    //   - 0x10 RSP_FP_GATE_APPROVED: cooldown-approved fast path (firmware
    //     1.2.25+, e72bb04). Cooldown means a fingerprint was matched
    //     within the last 10 s for AUTH/KEYSTORE class — KEY_SIGN /
    //     KEY_OTP_GET ride that without re-touching. Firmware sends 0x10
    //     immediately, then runs ECDSA in TMOS (~2 s) and emits the
    //     real result. Treat 0x10 here the same as 0x11 entering gate-
    //     pending state — we still need to wait for the actual data.
    if status != RSP_WAIT_FP && status != RSP_FP_GATE_APPROVED {
        return Err(format!("0x{:02x} failed: 0x{:02x}", cmd, status));
    }

    // Enter FP-gate
    let (gate_tx, mut gate_rx) = oneshot::channel();
    state.gate_pending = true;
    state.gate_tx = Some(gate_tx);
    state.auth_failures = 0;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(BLE_FP_GATE_TIMEOUT_SECS);
    let gate_result = loop {
        tokio::select! {
            result = &mut gate_rx => {
                break result.unwrap_or((false, Some(RSP_ERROR)));
            }
            Some(data) = notify_rx.recv() => {
                route_notification(&data, state, coordinator, helper).await;
            }
            // Caller-driven cancel (CLI socket close / FP:ENROLL_CANCEL).
            // Mirrors mac cancelGateAndRelease (cdd6b07): the BLE worker is
            // parked here, so a GATE_CANCEL submitted via BleCommand would
            // queue behind us. Fire it on the wire directly through the
            // helper and treat the gate as a failure.
            _ = async { tokio::select! {
                _ = reply.closed() => {},
                _ = &mut cancelled => {},
            } } => {
                info!("FP-gate cancelled by caller");
                state.gate_tx.take();
                state.gate_pending = false;
                helper.cancel_legacy_gate().await;
                return Err("FP-gate cancelled".into());
            }
            _ = tokio::time::sleep_until(deadline) => {
                state.gate_tx.take();
                state.gate_pending = false;
                helper.cancel_legacy_gate().await;
                return Err("FP-gate timeout".into());
            }
        }
    };
    state.gate_pending = false;

    match gate_result {
        (true, _) => Ok((RSP_OK, vec![RSP_OK])),
        (false, Some(e)) => Err(format!("FP-gate failed: 0x{:02x}", e)),
        (false, None) => Err("FP-gate failed".into()),
    }
}

async fn send_routing_write(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
    payload: &[u8],
    mut cancelled: oneshot::Receiver<()>,
) -> BleResult {
    use immurok_common::fp_routing::{DELETE_COMMITTED, DELETE_FAILED, DELETE_FINGER, MANAGEMENT_CANCEL, UNLINK_COMMITTED, WRITE};
    let delete = payload[2] == DELETE_FINGER;
    if !matches!(cancelled.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return Err("Routing request cancelled".into());
    }
    let mut cancellation_received = false;
    let initial = send_command_with_cancel(
        helper, state, coordinator, notify_rx, WRITE, payload, BLE_COMMAND_TIMEOUT_SECS, async {
            let _ = (&mut cancelled).await;
            cancellation_received = true;
        },
    ).await;
    if let Ok(frame) = &initial {
        if let [status] = frame.as_slice() {
            if *status != RSP_WAIT_FP && !(delete && *status == RSP_OK) {
                return Ok((*status, vec![]));
            }
            let deadline = tokio::time::Instant::now() + Duration::from_secs(BLE_FP_GATE_TIMEOUT_SECS);
            loop {
                tokio::select! {
                    biased;
                    _ = &mut cancelled, if !cancellation_received => break,
                    _ = tokio::time::sleep_until(deadline) => break,
                    frame = notify_rx.recv() => match frame.as_deref() {
                        Some([WRITE, status]) if delete => return Ok((*status, vec![])),
                        Some([status @ (0 | 0x06 | 0xf6 | 0xfd | 0xfe | 0xff)])
                            if !delete || *status != RSP_OK => {
                            return Ok((*status, vec![]));
                        }
                        Some(frame) => route_notification(frame, state, coordinator, helper).await,
                        None => break,
                    },
                }
            }
        }
    }

    // A terminal reply can race cancellation. Only the tagged acknowledgement
    // closes the command boundary. Legacy firmware requires a link reset.
    helper.reset_required = true;
    let mut unlink_committed = false;
    let mut deleted_status = None;
    if helper.cmd_write(&[MANAGEMENT_CANCEL, 0]).await.is_ok() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(BLE_COMMAND_TIMEOUT_SECS);
        while let Ok(Some(frame)) = tokio::time::timeout_at(deadline, notify_rx.recv()).await {
            if matches!(frame.as_slice(), [MANAGEMENT_CANCEL, RSP_OK | RSP_BUSY | UNLINK_COMMITTED]) {
                unlink_committed |= frame[1] == UNLINK_COMMITTED && payload[2] == 4;
                helper.reset_required = false;
                break;
            }
            if let [MANAGEMENT_CANCEL, status @ (DELETE_COMMITTED | DELETE_FAILED)] = frame.as_slice() {
                if delete {
                    deleted_status = Some(if *status == DELETE_COMMITTED { RSP_OK } else { RSP_ERROR });
                    helper.reset_required = false;
                    break;
                }
            }
            if let [WRITE, status] = frame.as_slice() {
                if delete { deleted_status = Some(*status); }
            }
            if frame == [RSP_OK] && payload[2] == 4 {
                unlink_committed = true;
            }
            route_notification(&frame, state, coordinator, helper).await;
        }
    }
    if let Some(status) = deleted_status {
        return Ok((status, vec![]));
    }
    if payload[2] == 4 {
        // A link drop can take the cancel write with it after the terminal
        // response has already reached the helper.
        while let Ok(frame) = notify_rx.try_recv() {
            if frame == [RSP_OK] {
                unlink_committed = true;
            } else {
                route_notification(&frame, state, coordinator, helper).await;
            }
        }
    }
    if unlink_committed {
        return Ok((RSP_OK, vec![]));
    }
    Err("Routing request cancelled or timed out".into())
}

// ── Pairing ─────────────────────────────────────────────────────────────────

async fn do_pair(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
) -> BleResult {
    let mut retries = 3u8;

    // Read slot occupancy BEFORE PAIR_INIT. Sending both concurrently would
    // let WAIT_BUTTON arrive first and the progress reporting would pick the
    // wrong branch (dual-host-port.md §3). Here both run on this same BLE
    // worker, so ordering is guaranteed by construction.
    let second_host = {
        let frame = send_command_inner(
            helper, state, coordinator, notify_rx,
            CMD_SLOT_STATUS, &[], BLE_COMMAND_TIMEOUT_SECS,
        )
        .await
        .unwrap_or_default();
        parse_slot_status(&frame).is_second_host()
    };
    if second_host {
        info!("Slot is empty while the other is taken — enrolling as second host");
    }

    loop {
        // PAIR_INIT
        let rsp = send_command_inner(helper, state, coordinator, notify_rx, CMD_PAIR_INIT, &[], 30).await?;

        // 0xE1 = conn params insufficient, retry
        if rsp.len() == 1 && rsp[0] == 0xE1 {
            if retries > 0 {
                retries -= 1;
                warn!("PAIR_INIT rejected (conn params), retry in 5s ({} left)", retries);
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
            return Err("PAIR_INIT: conn param update incomplete".into());
        }

        // NEEDS_RESET: device still has fingerprints, must factory-reset first
        // Response: [0x30, 0xF1]
        if rsp.len() == 2 && rsp[0] == CMD_PAIR_INIT && rsp[1] == RSP_PAIR_NEEDS_RESET {
            return Err("device still has fingerprints; factory reset before re-pair".into());
        }

        // WAIT_BUTTON: device requires a physical button press to confirm.
        // Response: [0x30, 0xF0]. The real [0x30][pubkey:33B] arrives after
        // the user short-presses the button and the device finishes ECDH.
        let rsp = if rsp.len() == 2 && rsp[0] == CMD_PAIR_INIT && rsp[1] == RSP_PAIR_WAIT_BUTTON {
            if second_host {
                info!("PAIR_INIT accepted; touch an enrolled finger, then press the device button");
                coordinator.set_pair_progress(PairProgress::WaitFp).await;
            } else {
                info!("PAIR_INIT accepted; press the device button within 30s to confirm");
                coordinator.set_pair_progress(PairProgress::WaitButton).await;
            }
            wait_pair_button(helper, state, coordinator, notify_rx).await?
        } else if rsp.len() == 1 && rsp[0] == RSP_WAIT_FP {
            // Backwards compat with pre-1.2.3 firmware that uses FP-gate during pair
            info!("Pairing needs FP verification");
            wait_pair_fp_gate(helper, state, coordinator, notify_rx).await?
        } else {
            rsp
        };

        // 0xE1 after FP-gate
        if rsp.len() == 1 && rsp[0] == 0xE1 {
            if retries > 0 {
                retries -= 1;
                warn!("PAIR_INIT rejected (conn params), retry in 5s ({} left)", retries);
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
            return Err("PAIR_INIT: conn param update incomplete".into());
        }

        // [0x30][0xFF]: the device gave up on the ECDH long op. Firmware
        // sends this when, 5 s after the button press, the link's supervision
        // timeout is still too short to survive the ~2 s computation (it
        // deliberately uses this shape instead of a bare 0xE1, which the
        // button-wait stage would drop), and when key generation itself
        // fails. Either way the fix is the same: a fresh connection.
        if rsp.len() == 2 && rsp[0] == CMD_PAIR_INIT && rsp[1] == RSP_ERROR {
            return Err(ecdh_abort_error("PAIR_INIT", coordinator).await);
        }

        // Validate: [0x30][pubkey:33B]
        if rsp.len() < 1 + COMPRESSED_PUBKEY_LEN || rsp[0] != CMD_PAIR_INIT {
            return Err(format!("PAIR_INIT bad response: {}", hex::encode(&rsp)));
        }
        let device_pubkey = &rsp[1..1 + COMPRESSED_PUBKEY_LEN];
        info!("Device pubkey: {}...", &hex::encode(device_pubkey)[..20]);

        // Generate app keypair
        let (app_secret, app_pubkey) = security::generate_p256_keypair();

        // PAIR_CONFIRM
        let crsp = send_command_inner(helper, state, coordinator, notify_rx, CMD_PAIR_CONFIRM, &app_pubkey, 30).await?;
        if crsp.len() == 2 && crsp[0] == CMD_PAIR_CONFIRM && crsp[1] == RSP_ERROR {
            return Err(ecdh_abort_error("PAIR_CONFIRM", coordinator).await);
        }
        if crsp.len() < 2 || crsp[0] != CMD_PAIR_CONFIRM || crsp[1] != RSP_OK {
            return Err(format!("PAIR_CONFIRM failed: {}", hex::encode(&crsp)));
        }

        // ECDH + HKDF
        let shared_secret = security::ecdh_shared_secret(app_secret, device_pubkey)
            .map_err(|e| format!("ECDH: {}", e))?;
        let shared_key = security::derive_shared_key(&shared_secret)
            .map_err(|e| format!("HKDF: {}", e))?;

        let pairing = PairingData {
            device_uuid: hex::encode(device_pubkey),
            shared_key,
            paired_at: format!("{}Z", std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()),
        };

        *coordinator.pairing.write().await = Some(pairing.clone());
        if let Err(e) = security::save_pairing(&pairing) {
            warn!("Failed to save pairing: {}", e);
        }

        // 刚配上，设备当然认我们了。不清这个标志的话，那句「设备已不再与本机
        // 配对」会一直挂到下次重连为止 —— 用户照做了却看不到变化，是最让人
        // 怀疑自己的那种反馈。
        coordinator
            .device_reports_unpaired
            .store(false, Ordering::Relaxed);
        coordinator.is_device_verified.store(true, Ordering::Relaxed);

        info!("ECDH pairing successful");

        // Prove the new key right away. `challenge_verified` is what makes
        // SLOT:STATUS say which slot is ours; it is only ever set by a real
        // challenge, which until now ran at session start only. A freshly
        // linked host therefore sat on "cannot tell which slot is yours" in
        // the Two Hosts card until the next reconnect. One challenge here
        // closes that gap; if the device does not answer (it may still be
        // settling after the ECC step) the next session start verifies as
        // before.
        let mut nonce = [0u8; 8];
        {
            use rand::RngCore;
            rand::thread_rng().fill_bytes(&mut nonce);
        }
        match send_command_inner(helper, state, coordinator, notify_rx, CMD_CHALLENGE, &nonce, BLE_COMMAND_TIMEOUT_SECS).await {
            Ok(rsp) if rsp.len() >= 9 && rsp[0] == CMD_CHALLENGE => {
                let mut device_hmac = [0u8; 8];
                device_hmac.copy_from_slice(&rsp[1..9]);
                if security::verify_challenge_response(&shared_key, &nonce, &device_hmac) {
                    info!("Post-pair challenge verified — this slot is ours");
                    coordinator.challenge_verified.store(true, Ordering::Relaxed);
                } else {
                    warn!("Post-pair challenge: HMAC mismatch; slot ownership stays unknown until reconnect");
                }
            }
            Ok(rsp) => warn!("Post-pair challenge: unexpected reply {}; verifying on next reconnect", hex::encode(&rsp)),
            Err(e) => warn!("Post-pair challenge failed: {}; verifying on next reconnect", e),
        }

        // Same gap as the challenge above, for the key cache: unpairing
        // purged it (socket.rs `clear_local_pairing`), and the connect-time
        // sync already ran for this session before there was a pairing to
        // read keys with. Without a sync here the cache stays empty — or, on
        // an upgrade from a build that did not purge, stays *stale* — until
        // the next reconnect, and every reader (GUI keys page, imk LIST, SSH
        // agent) sees that instead of the device we just linked.
        if let Err(e) = sync_ssh_keys(helper, state, coordinator, notify_rx).await {
            warn!("Post-pair key sync failed: {}; syncing on next reconnect", e);
        }

        return Ok((RSP_OK, vec![RSP_OK]));
    }
}

/// Error text for `[0x30|0x31][0xFF]`. Names the stage and the last link
/// parameters the device reported, so a log line or the GUI dialog shows
/// whether the supervision timeout was the problem (firmware needs it well
/// above 1 s for the ECC step; it asks the central for 6 s).
async fn ecdh_abort_error(stage: &str, coordinator: &Arc<Coordinator>) -> String {
    let link = match *coordinator.last_conn_params.read().await {
        Some((interval, latency, tout)) => format!(
            "last link params: interval {:.1} ms, latency {}, supervision timeout {} ms",
            interval as f64 * 1.25,
            latency,
            tout as u32 * 10
        ),
        None => "link parameters unknown".to_string(),
    };
    format!(
        "{stage}: device aborted the key exchange (0xFF) — this computer had not applied the longer \
         supervision timeout the device asked for in time ({link}); disconnect and reconnect the device \
         in Bluetooth settings, then link again"
    )
}

/// PAIR_INIT was accepted with WAIT_BUTTON. Wait for one of:
///   - [0x34, 0x00 / 0x02] terminal button event → fail (timeout / cancelled)
///   - [0x30][pubkey:33B] arriving via pending_response → success (ECDH done)
///
/// Firmware gives 30s for the button press + ~2s for ECDH, so the wrapping
/// timeout is BLE_PAIR_BUTTON_TIMEOUT_SECS (35s).
async fn wait_pair_button(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let (btn_tx, mut btn_rx) = oneshot::channel::<u8>();
    let (cmd_tx, mut cmd_rx) = oneshot::channel::<Vec<u8>>();

    state.pair_button_pending = true;
    state.pair_button_tx = Some(btn_tx);
    state.pair_button_fp_ok = false;
    state.pair_button_confirmed = false;
    state.pending_response.take();
    state.pending_response = Some(cmd_tx);

    // First-host pairing is one human action (press the button), which the
    // 35 s window covers. Second-host enrollment is two independent ones —
    // a 30 s fingerprint gate followed by a 30 s button window — and never
    // fits. Extend once when the device reports the fingerprint half is
    // done. Once only: otherwise a device that keeps emitting 0x03 could
    // pin the BLE worker here forever.
    let mut deadline =
        tokio::time::Instant::now() + Duration::from_secs(BLE_PAIR_BUTTON_TIMEOUT_SECS);
    let mut extended = false;
    let mut ecdh_window = false;
    let result = loop {
        tokio::select! {
            r = &mut cmd_rx => {
                break match r {
                    Ok(data) => Ok(data),
                    Err(_) => Err("pair: response channel dropped".to_string()),
                };
            }
            r = &mut btn_rx => {
                break match r {
                    Ok(s) if s == PAIR_BUTTON_TIMEOUT => {
                        Err("pair timeout: button not pressed within 30s".to_string())
                    }
                    Ok(s) if s == PAIR_BUTTON_CANCELLED => {
                        Err("pair cancelled (long-press on device)".to_string())
                    }
                    Ok(s) => Err(format!("unknown button status: 0x{:02x}", s)),
                    Err(_) => Err("pair: button channel dropped".to_string()),
                };
            }
            Some(data) = notify_rx.recv() => {
                route_notification(&data, state, coordinator, helper).await;
                if state.pair_button_fp_ok && !extended {
                    extended = true;
                    deadline = tokio::time::Instant::now()
                        + Duration::from_secs(BLE_PAIR_BUTTON_TIMEOUT_SECS);
                    info!("Pair button window extended: fingerprint gate passed");
                }
                // Button pressed: the device may now wait several seconds for
                // the host to apply its connection-parameter request before
                // the ~2 s ECC, so the remaining button window is the wrong
                // budget. Once only, same reasoning as above.
                if state.pair_button_confirmed && !ecdh_window {
                    ecdh_window = true;
                    deadline = tokio::time::Instant::now()
                        + Duration::from_secs(BLE_PAIR_ECDH_WAIT_SECS);
                    info!("Pair window re-armed for ECDH ({}s)", BLE_PAIR_ECDH_WAIT_SECS);
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                break Err("pair timeout: no button event".to_string());
            }
        }
    };

    state.pair_button_pending = false;
    state.pair_button_tx.take();
    state.pair_button_fp_ok = false;
    state.pair_button_confirmed = false;
    result
}

async fn wait_pair_fp_gate(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    state.pair_fp_gate = true;
    state.auth_failures = 0;

    let result = async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let (tx, mut rx) = oneshot::channel();
            state.pending_response.take();
            state.pending_response = Some(tx);

            let rsp = loop {
                tokio::select! {
                    result = &mut rx => {
                        break result.map_err(|_| "pair FP-gate: channel dropped".to_string())?;
                    }
                    Some(data) = notify_rx.recv() => {
                        route_notification(&data, state, coordinator, helper).await;
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        return Err("pair FP-gate timeout".to_string());
                    }
                }
            };

            // FP not match -> retry
            if rsp.len() == 1 && rsp[0] == RSP_ERR_FP_NOT_MATCH {
                state.auth_failures += 1;
                let rem = FP_GATE_MAX_FAILURES.saturating_sub(state.auth_failures);
                warn!("Pair FP mismatch ({} left)", rem);
                if rem == 0 { return Err("too many FP mismatches".to_string()); }
                continue;
            }
            if rsp.len() == 1 && matches!(rsp[0], RSP_ERR_TIMEOUT | RSP_ERROR | RSP_BUSY) {
                return Err(format!("pair FP-gate error: 0x{:02x}", rsp[0]));
            }
            return Ok(rsp);
        }
    }.await;

    state.pair_fp_gate = false;
    result
}

// ── AUTH_REQUEST ─────────────────────────────────────────────────────────────

/// Send AUTH_REQUEST, wait for WAIT_FP, then wait for [00] success or [07] fail.
/// Uses auth_pending flag so route_notification resolves the result.
async fn do_auth_request(
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
) -> Result<bool, String> {
    let rsp = match send_command_inner(
        helper, state, coordinator, notify_rx, CMD_AUTH_REQUEST, &[], BLE_COMMAND_TIMEOUT_SECS,
    ).await {
        Ok(rsp) => rsp,
        Err(error) => {
            helper.cancel_legacy_gate().await;
            return Err(error);
        }
    };
    if rsp != [RSP_WAIT_FP] {
        return Ok(false);
    }

    // Wait for [00] (success) or [07] (not match) via auth_pending
    let (auth_tx, mut auth_rx) = oneshot::channel();
    state.auth_pending = true;
    state.auth_tx = Some(auth_tx);
    state.auth_failures = 0;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(BLE_AUTH_TIMEOUT_SECS);
    let result = loop {
        tokio::select! {
            result = &mut auth_rx => {
                break result.unwrap_or(false);
            }
            Some(data) = notify_rx.recv() => {
                route_notification(&data, state, coordinator, helper).await;
            }
            // Caller-driven abort (dialog Cancel button, imk socket close,
            // outer timeout in handle_agent_approve, etc.). Goes through
            // a Notify channel because these run on different tasks and
            // can't reach BLE wire via the BleCommand queue — that queue
            // is blocked behind THIS in-flight AuthRequest. Fire GATE_CANCEL
            // directly via the helper to stop the device LED immediately.
            _ = coordinator.auth_dialog_cancel.notified() => {
                info!("AUTH cancelled by dialog/caller");
                state.auth_tx.take();
                state.auth_pending = false;
                helper.cancel_legacy_gate().await;
                return Ok(false);
            }
            _ = tokio::time::sleep_until(deadline) => {
                state.auth_tx.take();
                state.auth_pending = false;
                helper.cancel_legacy_gate().await;
                return Ok(false); // timeout
            }
        }
    };
    state.auth_pending = false;
    Ok(result)
}

// ── BLE command handler ─────────────────────────────────────────────────────

fn request_in_current_session<T>(
    requested: usize, current: usize, reply: &oneshot::Sender<T>,
) -> bool {
    requested == current && !reply.is_closed()
}

async fn handle_ble_command(
    cmd: BleCommand,
    helper: &mut HelperIO,
    state: &mut BleState,
    coordinator: &Arc<Coordinator>,
    notify_rx: &mut mpsc::Receiver<Vec<u8>>,
) {
    let current = coordinator.ble_generation.load(Ordering::Acquire);
    match cmd {
        BleCommand::SendCommand { generation, cmd: c, payload, reply } => {
            if !request_in_current_session(generation, current, &reply) {
                let _ = reply.send(Err("BLE connection changed".into()));
                return;
            }
            let result = send_command_inner(helper, state, coordinator, notify_rx, c, &payload, BLE_COMMAND_TIMEOUT_SECS).await;
            if c == CMD_GATE_CANCEL && result.is_err() {
                helper.reset_required = true;
            }
            let _ = reply.send(match result {
                Ok(data) => { let s = data.first().copied().unwrap_or(RSP_ERROR); Ok((s, data[1..].to_vec())) }
                Err(e) => Err(e),
            });
        }
        BleCommand::SendFpGated { generation, cmd: c, payload, mut reply } => {
            if !request_in_current_session(generation, current, &reply) {
                let _ = reply.send(Err("BLE connection changed".into()));
                return;
            }
            let result = send_fp_gated_inner(helper, state, coordinator, notify_rx, c, &payload, &mut reply).await;
            let _ = reply.send(result);
        }
        BleCommand::RoutingWrite { generation, payload, cancelled, reply } => {
            let result = if request_in_current_session(generation, current, &reply) &&
                coordinator.challenge_verified.load(Ordering::Relaxed) {
                send_routing_write(helper, state, coordinator, notify_rx, &payload, cancelled).await
            } else {
                Err("BLE connection changed".into())
            };
            let _ = reply.send(result);
        }
        BleCommand::LegacyOwnUnlink { generation, payload, reply } => {
            let result = if request_in_current_session(generation, current, &reply) {
                send_command_with_cancel(helper, state, coordinator, notify_rx, CMD_SLOT_CLEAR,
                    &payload, BLE_COMMAND_TIMEOUT_SECS, std::future::pending()).await
            } else {
                Err(CommandFailure::before_write("BLE connection changed before write".into()))
            };
            let _ = reply.send(result);
        }
        BleCommand::Pair { reply } => {
            let result = do_pair(helper, state, coordinator, notify_rx).await;
            // Single place that covers every early return inside do_pair.
            coordinator
                .set_pair_progress(if result.is_ok() {
                    PairProgress::Done
                } else {
                    PairProgress::Failed
                })
                .await;
            let _ = reply.send(result);
        }
        BleCommand::AuthRequest { generation, reply } => {
            let result = if request_in_current_session(generation, current, &reply) {
                do_auth_request(helper, state, coordinator, notify_rx).await
            } else {
                Ok(false)
            };
            let _ = reply.send(result);
        }
        BleCommand::OtaWriteRead { data, timeout_ms, reply } => {
            let result = ota_write_and_read(helper, &data, timeout_ms).await;
            let _ = reply.send(result);
        }
        BleCommand::OtaWrite { data, reply } => {
            let result = ota_write_only(helper, &data).await;
            let _ = reply.send(result);
        }
        BleCommand::ApplyKeyChange { category, update, reply } => {
            let result = apply_key_change(helper, state, coordinator, notify_rx, category, update).await;
            let _ = reply.send(result);
        }
        BleCommand::Disconnect => {
            info!("Disconnect requested");
            abort_pending(state);
        }
    }
}

// ── OTA characteristic I/O (via helper subprocess) ───────────────────────

/// Write data to OTA characteristic via helper, then poll-read via helper
/// until response arrives.
async fn ota_write_and_read(
    helper: &mut HelperIO,
    data: &[u8],
    timeout_ms: u64,
) -> Result<Vec<u8>, String> {
    helper.ota_write(data).await?;

    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let poll_interval = Duration::from_millis(OTA_READ_POLL_INTERVAL_MS);

    loop {
        tokio::time::sleep(poll_interval).await;
        if tokio::time::Instant::now() >= deadline {
            return Err("OTA read timeout".to_string());
        }
        match helper.ota_read().await {
            Ok(result) if !result.is_empty() => return Ok(result),
            Ok(_) => {} // empty result, keep polling
            Err(_) => {} // read error, keep polling
        }
    }
}

/// Write data to OTA characteristic via helper.
async fn ota_write_only(
    helper: &mut HelperIO,
    data: &[u8],
) -> Result<(), String> {
    helper.ota_write(data).await
}

/// Find the ble-notify-helper.py script.
///
/// `IMMUROK_HELPER_DIR` is checked first: the source-tree fallback below is
/// unreachable under `ProtectHome=yes`, so a developer running the daemon out
/// of a checkout needs an explicit way to point at `scripts/`.
fn find_helper_script() -> String {
    if let Ok(dir) = std::env::var("IMMUROK_HELPER_DIR") {
        let candidate = std::path::Path::new(&dir).join("ble-notify-helper.py");
        if candidate.exists() {
            return candidate.to_string_lossy().to_string();
        }
    }
    // Check next to the daemon binary
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("ble-notify-helper.py");
            if candidate.exists() {
                return candidate.to_string_lossy().to_string();
            }
            // Check ../scripts/
            let candidate = dir.join("../scripts/ble-notify-helper.py");
            if candidate.exists() {
                return candidate.canonicalize().unwrap_or(candidate).to_string_lossy().to_string();
            }
        }
    }
    // Check in the source tree (development mode)
    let dev_path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/ble-notify-helper.py");
    if std::path::Path::new(dev_path).exists() {
        return dev_path.to_string();
    }
    // Fallback: assume in PATH or current dir
    "ble-notify-helper.py".to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn queue_dispatch_requires_a_live_request_in_the_current_session() {
        let (reply, requester) = tokio::sync::oneshot::channel::<()>();
        assert!(super::request_in_current_session(7, 7, &reply));
        assert!(!super::request_in_current_session(7, 8, &reply));
        drop(requester);
        assert!(!super::request_in_current_session(7, 7, &reply));
    }

    use super::{classify_session_end, is_challenge_not_paired, is_link_lost_error, LinkVerdict};
    use immurok_common::protocol::{CMD_CHALLENGE, RSP_OK};

    #[test]
    fn challenge_not_paired_reply_is_recognised() {
        assert!(is_challenge_not_paired(&[CMD_CHALLENGE, 0xFF]));
        // A real answer, a truncated one and other commands' frames are not.
        assert!(!is_challenge_not_paired(&[CMD_CHALLENGE, 0xFF, 1, 2, 3, 4, 5, 6, 7]));
        assert!(!is_challenge_not_paired(&[CMD_CHALLENGE]));
        assert!(!is_challenge_not_paired(&[RSP_OK, 0xFF]));
        assert!(!is_challenge_not_paired(&[CMD_CHALLENGE, 0x00]));
    }

    #[test]
    fn link_lost_errors_are_recognised() {
        assert!(is_link_lost_error("Not connected"));
        assert!(is_link_lost_error(
            "Method \"WriteValue\" with signature \"aya{sv}\" on interface \"org.bluez.GattCharacteristic1\" doesn't exist"
        ));
        assert!(is_link_lost_error("org.freedesktop.DBus.Error.UnknownObject: ..."));
    }

    #[test]
    fn att_errors_on_a_live_link_are_not_link_lost() {
        assert!(!is_link_lost_error("Operation failed with ATT error: 0x0e"));
        assert!(!is_link_lost_error("In Progress"));
        assert!(!is_link_lost_error("timeout: 0x01"));
    }

    #[test]
    fn a_session_that_died_on_a_dead_gatt_link_is_a_ghost() {
        // The exact texts connect_and_serve returns when every GATT write
        // comes back "Not connected" while BlueZ still says Connected.
        for err in [
            "no usable BLE link: write failed: Not connected",
            "BLE link lost: Not connected",
            "BLE link lost during session start: Not connected",
            "BLE link lost: org.freedesktop.DBus.Error.UnknownObject: ...",
        ] {
            assert_eq!(classify_session_end(Some(err)), LinkVerdict::Ghost, "{err}");
        }
    }

    #[test]
    fn ordinary_session_ends_leave_bluez_trusted() {
        assert_eq!(classify_session_end(None), LinkVerdict::Trust);
        for err in [
            "device disconnected",
            "no device",
            "helper did not report READY in time",
            "write failed: Operation failed with ATT error: 0x0e",
        ] {
            assert_eq!(classify_session_end(Some(err)), LinkVerdict::Trust, "{err}");
        }
    }
}
