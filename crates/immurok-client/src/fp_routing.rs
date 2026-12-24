//! Synchronous calls for the concurrent firmware's shared settings.
use std::time::Duration;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

pub use immurok_common::fp_routing::{FingerRoute, RoutingStatus};
use immurok_common::fp_routing::{valid_write, CAPS, FINGERS};

use crate::DaemonClient;

fn read(finger: u8) -> Result<Option<Vec<u8>>, String> {
    let reply = DaemonClient::connect()?.send(&format!("FP_ROUTE:READ:{finger}"))?;
    if reply == "OK:UNSUPPORTED" || reply == "ERROR:PARSE_ERROR:unknown command: FP_ROUTE" {
        return Ok(None);
    }
    let raw = reply.strip_prefix("OK:").ok_or(reply.clone())?;
    hex::decode(raw).map(Some).map_err(|_| "Malformed routing response".into())
}

pub fn status() -> Result<Option<RoutingStatus>, String> {
    read(CAPS)?.map(|body| RoutingStatus::parse(&body)
        .ok_or_else(|| "Malformed routing status".into())).transpose()
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub status: RoutingStatus,
    pub fingers: [Option<FingerRoute>; FINGERS as usize],
}

pub fn snapshot() -> Result<Option<Snapshot>, String> {
    // Retry from the revision root if a host changed the map during the read.
    for _ in 0..2 {
        let Some(status) = status()? else { return Ok(None); };
        let mut fingers = std::array::from_fn(|_| None);
        let mut coherent = true;
        for finger in 0..FINGERS {
            if status.enrolled & (1 << finger) == 0 { continue; }
            let route = read(finger)?.and_then(|body| FingerRoute::parse(&body))
                .ok_or("Malformed finger route")?;
            if route.revision != status.revision {
                coherent = false;
                break;
            }
            fingers[finger as usize] = Some(route);
        }
        if coherent && self::status()? == Some(status) {
            return Ok(Some(Snapshot { status, fingers }));
        }
    }
    Err("Assignments changed while loading. Refresh and try again.".into())
}

#[derive(Clone, Copy, Debug)]
pub enum Change<'a> {
    Route(u8, u8),
    Rename(u8, &'a str),
    Restore(u8),
    Add(u8),
    Unlink(u8),
    DeleteFingerprint(u8),
}

pub fn save(revision: u16, change: Change<'_>) -> Result<(), String> {
    save_cancellable(revision, change, &SaveCancellation::default())
}

#[derive(Clone, Default)]
pub struct SaveCancellation(Arc<Mutex<SaveRequest>>);

#[derive(Default)]
struct SaveRequest {
    cancelled: bool,
    stream: Option<UnixStream>,
}

impl SaveCancellation {
    pub fn cancel(&self) {
        let mut request = self.0.lock().unwrap();
        request.cancelled = true;
        if let Some(stream) = request.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub(crate) fn send(&self, text: &str, timeout: Duration) -> Result<String, String> {
        let mut client = DaemonClient::connect()?;
        {
            let mut request = self.0.lock().unwrap();
            if request.cancelled {
                return Err("Cancelled".into());
            }
            request.stream = Some(client.clone_stream()?);
        }
        let reply = client.send_with_timeout(text, timeout);
        self.0.lock().unwrap().stream = None;
        reply
    }
}

pub fn save_cancellable(
    revision: u16, change: Change<'_>, cancellation: &SaveCancellation,
) -> Result<(), String> {
    let mut data = revision.to_le_bytes().to_vec();
    match change {
        Change::Route(finger, host) => data.extend_from_slice(&[0, finger, host]),
        Change::Rename(finger, name) => {
            data.extend_from_slice(&[1, finger]);
            data.extend_from_slice(name.as_bytes());
        }
        Change::Restore(host) => data.extend_from_slice(&[2, host]),
        Change::Add(host) => data.extend_from_slice(&[3, host]),
        Change::Unlink(host) => data.extend_from_slice(&[4, host]),
        Change::DeleteFingerprint(finger) => data.extend_from_slice(&[immurok_common::fp_routing::DELETE_FINGER, finger]),
    }
    if !valid_write(&data) { return Err("Invalid assignment or name (maximum 24 UTF-8 bytes)".into()); }
    let reply = cancellation.send(
        &format!("FP_ROUTE:WRITE:{}", hex::encode(data)), Duration::from_secs(60))?;
    match reply.as_str() {
        "OK:SAVED" => Ok(()),
        "ERROR:STALE_REVISION" => Err("Assignments changed on another PC. Review them and try again.".into()),
        _ => Err(reply),
    }
}
