//! Manual update from a local `.imfw` file — the Linux counterpart of macOS
//! FirmwareUpdateService.uploadLocalPackage.
//!
//! The package header carries no firmware version (the body is encrypted), so
//! there is no version check against a target: the push runs, then we wait
//! for the device to drop and come back and report whatever version it now
//! runs. Signature / anti-rollback checks stay on the device.

use std::path::Path;
use std::time::{Duration, Instant};

use immurok_common::fwupdate::imfw;
use immurok_common::fwupdate::version::normalize_semver;

use super::error::FwUpdateError;
use super::{push, query_device_status, DeviceStatus, ProgressEvent, BATTERY_MIN_PERCENT, RECONNECT_TIMEOUT_SECS};
use crate::DaemonClient;

/// A validated local package, ready for confirmation and push.
#[derive(Debug, Clone)]
pub struct LocalPackage {
    pub data: Vec<u8>,
    pub file_name: String,
    /// Target version guessed from the file name (e.g. `fw-1.9.6.e9c2-r.imfw`
    /// → `1.9.6`); `None` when the name has no x.y.z in it.
    pub version_hint: Option<String>,
}

impl LocalPackage {
    pub fn size(&self) -> usize {
        self.data.len()
    }
}

/// Read and validate a `.imfw` file. Fails with `PackageInvalid` when the
/// bytes are not a well-formed package, so callers never ask the user to
/// confirm pushing garbage.
pub fn load_local(path: &Path) -> Result<LocalPackage, FwUpdateError> {
    let data = std::fs::read(path)
        .map_err(|e| FwUpdateError::PackageInvalid(format!("cannot read {}: {e}", path.display())))?;
    imfw::parse(&data).map_err(|e| FwUpdateError::PackageInvalid(e.to_string()))?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let version_hint = version_from_file_name(&file_name);
    Ok(LocalPackage { data, file_name, version_hint })
}

/// First `digits.digits.digits` run in the file name (same rule as macOS:
/// `\d+\.\d+\.\d+`, leftmost match).
pub fn version_from_file_name(name: &str) -> Option<String> {
    let b = name.as_bytes();
    let digits_at = |i: usize| b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    let mut i = 0;
    while i < b.len() {
        // Only start at the beginning of a digit run, otherwise "11.2.3"
        // would also be tried from "1.2.3".
        if b[i].is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_digit()) {
            let mut j = i;
            let mut ok = true;
            for part in 0..3 {
                let n = digits_at(j);
                if n == 0 {
                    ok = false;
                    break;
                }
                j += n;
                if part < 2 {
                    if j < b.len() && b[j] == b'.' {
                        j += 1;
                    } else {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                return Some(name[i..j].to_string());
            }
        }
        i += 1;
    }
    None
}

/// Push a local package and wait for the device to come back.
/// Returns the (normalized) version the device reports after the reboot.
/// Progress is reported as a single hop (`hop: 0, hops: 1`).
pub fn execute_local(data: &[u8], progress: &mut dyn FnMut(ProgressEvent)) -> Result<String, FwUpdateError> {
    let pkg = imfw::parse(data).map_err(|e| FwUpdateError::PackageInvalid(e.to_string()))?;

    let st = query_device_status()?;
    if !st.connected {
        return Err(FwUpdateError::Preflight("device not connected".into()));
    }
    if st.battery < BATTERY_MIN_PERCENT {
        return Err(FwUpdateError::LowBattery);
    }

    let mut cb = |ev: push::PushEvent| match ev {
        push::PushEvent::Stage(name) => progress(ProgressEvent::Stage { hop: 0, hops: 1, name }),
        push::PushEvent::Chunk { done, total } => {
            progress(ProgressEvent::Transfer { hop: 0, hops: 1, fraction: done as f64 / total as f64 })
        }
        push::PushEvent::DeviceInfo(_) => {}
    };
    push::push_with_retry(
        || DaemonClient::connect().map_err(|e| FwUpdateError::Transfer { stage: "connect", detail: e }),
        &pkg,
        &mut cb,
    )?;

    progress(ProgressEvent::Reconnect { hop: 0, hops: 1 });
    let raw = wait_for_reboot(
        || query_device_status().ok(),
        RebootTiming {
            drop_timeout: Duration::from_secs(15),
            timeout: Duration::from_secs(RECONNECT_TIMEOUT_SECS),
            poll: Duration::from_millis(500),
            settle: Duration::from_secs(3),
        },
    )?;
    Ok(normalize_semver(&raw))
}

pub struct RebootTiming {
    /// How long to wait for the link to drop after OTA:END. The reboot can
    /// be fast enough that we never observe the drop; that is fine.
    pub drop_timeout: Duration,
    /// How long to wait for the device to reconnect after the drop window.
    pub timeout: Duration,
    pub poll: Duration,
    /// Grace period after reconnect so the daemon has read the new version.
    pub settle: Duration,
}

/// Wait for drop → reconnect, then return the version reported by a final
/// status probe. `probe` returns `None` when the daemon is unreachable.
pub fn wait_for_reboot(
    mut probe: impl FnMut() -> Option<DeviceStatus>,
    t: RebootTiming,
) -> Result<String, FwUpdateError> {
    let connected = |s: &Option<DeviceStatus>| s.as_ref().is_some_and(|s| s.connected);

    let drop_deadline = Instant::now() + t.drop_timeout;
    while Instant::now() < drop_deadline && connected(&probe()) {
        std::thread::sleep(t.poll);
    }

    let deadline = Instant::now() + t.timeout;
    loop {
        if connected(&probe()) {
            std::thread::sleep(t.settle);
            // Re-probe after settling: the reconnect report may still carry
            // the cached pre-reboot version for a moment.
            return match probe() {
                Some(s) if s.connected => Ok(s.version),
                _ => Err(FwUpdateError::RebootTimeout),
            };
        }
        if Instant::now() >= deadline {
            return Err(FwUpdateError::RebootTimeout);
        }
        std::thread::sleep(t.poll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_from_release_file_names() {
        assert_eq!(version_from_file_name("fw-1.9.6.e9c2-r.imfw").as_deref(), Some("1.9.6"));
        assert_eq!(version_from_file_name("immurok-ik1-v1.6.2.imfw").as_deref(), Some("1.6.2"));
        assert_eq!(version_from_file_name("immurok_CH592F.imfw"), None);
        assert_eq!(version_from_file_name("build-12.imfw"), None);
        assert_eq!(version_from_file_name("v1.2.imfw"), None);
        // Leftmost complete match, and never starting mid-run.
        assert_eq!(version_from_file_name("11.2.3-1.9.6.imfw").as_deref(), Some("11.2.3"));
        assert_eq!(version_from_file_name("a1.2-3.4.5").as_deref(), Some("3.4.5"));
    }

    fn st(connected: bool, version: &str) -> Option<DeviceStatus> {
        Some(DeviceStatus { connected, battery: 80, version: version.into() })
    }

    fn fast() -> RebootTiming {
        RebootTiming {
            drop_timeout: Duration::from_millis(200),
            timeout: Duration::from_millis(200),
            poll: Duration::from_millis(1),
            settle: Duration::ZERO,
        }
    }

    /// Scripted probe: walks the list, then repeats the last entry.
    fn script(seq: Vec<Option<DeviceStatus>>) -> impl FnMut() -> Option<DeviceStatus> {
        let mut i = 0;
        move || {
            let r = seq[i.min(seq.len() - 1)].as_ref().map(|s| DeviceStatus {
                connected: s.connected,
                battery: s.battery,
                version: s.version.clone(),
            });
            i += 1;
            r
        }
    }

    #[test]
    fn reboot_drop_then_reconnect_reports_new_version() {
        let probe = script(vec![
            st(true, "1.9.5"),
            st(false, ""),
            None, // daemon briefly unreachable
            st(true, "1.9.6.e9c2"),
        ]);
        assert_eq!(wait_for_reboot(probe, fast()).unwrap(), "1.9.6.e9c2");
    }

    #[test]
    fn reboot_never_comes_back_times_out() {
        let probe = script(vec![st(true, "1.9.5"), st(false, "")]);
        assert!(matches!(wait_for_reboot(probe, fast()).unwrap_err(), FwUpdateError::RebootTimeout));
    }

    #[test]
    fn reboot_drop_missed_still_returns_after_drop_window() {
        // Reboot was faster than our first poll: link always looks up.
        let probe = script(vec![st(true, "1.9.6")]);
        assert_eq!(wait_for_reboot(probe, fast()).unwrap(), "1.9.6");
    }

    #[test]
    fn load_local_rejects_non_imfw() {
        let dir = std::env::temp_dir().join(format!("imk-fwlocal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("fw-1.9.6.imfw");
        std::fs::write(&bad, b"not a package").unwrap();
        assert!(matches!(load_local(&bad).unwrap_err(), FwUpdateError::PackageInvalid(_)));

        let mut d = vec![0u8; imfw::HEADER_SIZE_V2 + 500];
        d[0..4].copy_from_slice(&imfw::IMFW_MAGIC.to_le_bytes());
        d[4] = 2;
        d[8..12].copy_from_slice(&500u32.to_le_bytes());
        let good = dir.join("fw-1.9.6.e9c2-r.imfw");
        std::fs::write(&good, &d).unwrap();
        let p = load_local(&good).unwrap();
        assert_eq!(p.file_name, "fw-1.9.6.e9c2-r.imfw");
        assert_eq!(p.version_hint.as_deref(), Some("1.9.6"));
        assert_eq!(p.size(), d.len());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
