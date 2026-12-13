//! Key cache sync — syncs SSH/OTP/API keys between device and local cache.
//!
//! After BLE connection and verification, reads key entries via KEY_COUNT + KEY_READ.
//! Caches SSH public keys (for the SSH agent) and OTP/API names (for the CLI).
//!
//! SSH public key wire format (104 bytes):
//!   `\x00\x00\x00\x13ecdsa-sha2-nistp256\x00\x00\x00\x08nistp256\x00\x00\x00\x41\x04<x:32B><y:32B>`
//!
//! Fingerprint: `SHA256:<base64 of SHA256 of wire-format blob>` (no trailing `=`)

use std::path::Path;

use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use immurok_common::protocol;

// ── Cache types ─────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshKeyCacheEntry {
    pub index: u8,
    pub name: String,
    /// SSH public key blob (104 bytes for ecdsa-sha2-nistp256), base64-encoded in JSON
    #[serde(with = "base64_bytes")]
    pub public_key_blob: Vec<u8>,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyNameEntry {
    pub index: u8,
    pub category: String, // "otp" or "api"
    pub name: String,
    /// Issuer / service (OTP only; empty for API and pre-upgrade caches).
    #[serde(default)]
    pub service: String,
}

/// Per-category cache digest. Mirrors macOS 1.2.7+ (commit 542c8cb): firmware
/// returns `[OK][count:1B][checksum:4B LE]` from KEY_COUNT; if (count,
/// checksum) match the saved digest the daemon skips the full per-entry
/// KEY_READ chain on connect / re-sync (~5–7s saved at 100+ entries).
///
/// Safety net: if the firmware reports `checksum == 0` (either old firmware
/// without the field, or genuinely empty category), the digest comparison
/// is treated as a miss — better to re-read a couple of entries than risk
/// serving stale data on an upgrade boundary.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct DigestEntry {
    pub count: u8,
    pub checksum: u32,
}

/// Serde helper for base64-encoded byte vectors.
mod base64_bytes {
    use base64::Engine;
    use serde::{self, Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(data: &Vec<u8>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let b64 = base64::engine::general_purpose::STANDARD.encode(data);
        serializer.serialize_str(&b64)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        base64::engine::general_purpose::STANDARD
            .decode(&s)
            .map_err(serde::de::Error::custom)
    }
}

// ── Public API ──────────────────────────────────────────────

/// Save SSH keys cache to a specific path (used by ble.rs sync).
pub fn save_ssh_keys_to(path: &Path, keys: &[SshKeyCacheEntry]) -> Result<(), String> {
    save_json(path, keys)
}

/// Save key names cache to a specific path (used by ble.rs sync).
pub fn save_key_names_to(path: &Path, names: &[KeyNameEntry]) -> Result<(), String> {
    save_json(path, names)
}

/// Load SSH keys from disk cache (used by ssh_agent).
pub fn load_ssh_keys(state_dir: &Path) -> Vec<SshKeyCacheEntry> {
    let path = state_dir.join(protocol::SSH_KEYS_FILE);
    load_json(&path).unwrap_or_default()
}

/// Load key names from disk cache.
pub fn load_key_names(state_dir: &Path) -> Vec<KeyNameEntry> {
    let path = state_dir.join(protocol::KEY_NAMES_FILE);
    load_json(&path).unwrap_or_default()
}

/// Load all per-category digests. Missing/unparseable → empty map (every
/// category misses → full re-read, the safe default).
pub fn load_digests(path: &Path) -> std::collections::HashMap<String, DigestEntry> {
    load_json(path).unwrap_or_default()
}

/// Atomically persist the digest map.
pub fn save_digests(
    path: &Path,
    digests: &std::collections::HashMap<String, DigestEntry>,
) -> Result<(), String> {
    save_json(path, digests)
}

/// Every on-disk artefact of the key cache, in one place so purging cannot
/// miss one as the set grows.
const CACHE_FILES: [&str; 3] = [
    protocol::SSH_KEYS_FILE,
    protocol::KEY_NAMES_FILE,
    protocol::KEYSTORE_DIGESTS_FILE,
];

/// Drop the whole key cache. Idempotent — a missing file is a success.
///
/// Called whenever this host stops being paired (unpair / slot clear /
/// factory reset). The cache is *per-device* state living in a
/// device-agnostic directory, and nothing downstream checks which device it
/// came from: `LIST`/`KEY:CACHE` (GUI keys page), `GET:ssh`, `imk LIST` and
/// the SSH agent all read these files unconditionally, so a cache left
/// behind by the old device is served as if it belonged to the new one.
/// `keystore_digests.json` matters just as much — a surviving (count,
/// checksum) pair can make a fresh device's KEY_COUNT look like a digest
/// *hit*, which skips the full KEY_READ chain and leaves the stale entries
/// in place for good.
pub fn clear_caches(state_dir: &Path) -> Result<(), String> {
    let mut failed = Vec::new();
    for name in CACHE_FILES {
        let path = state_dir.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => failed.push(format!("{}: {}", path.display(), e)),
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("; "))
    }
}

// ── SSH public key wire format ──────────────────────────────

/// Build the SSH public key blob for ecdsa-sha2-nistp256.
///
/// Input: 64 bytes raw public key (x || y, big-endian).
/// Output: 104-byte SSH key blob.
pub fn build_ssh_public_key_blob(pubkey_be: &[u8]) -> Option<Vec<u8>> {
    if pubkey_be.len() != 64 {
        return None;
    }

    let mut blob = Vec::with_capacity(104);

    // string "ecdsa-sha2-nistp256" (4 + 19 = 23 bytes)
    let key_type = b"ecdsa-sha2-nistp256";
    blob.extend_from_slice(&(key_type.len() as u32).to_be_bytes());
    blob.extend_from_slice(key_type);

    // string "nistp256" (4 + 8 = 12 bytes)
    let curve_name = b"nistp256";
    blob.extend_from_slice(&(curve_name.len() as u32).to_be_bytes());
    blob.extend_from_slice(curve_name);

    // string 0x04 || x || y (4 + 65 = 69 bytes)
    let point_len: u32 = 65; // 1 + 32 + 32
    blob.extend_from_slice(&point_len.to_be_bytes());
    blob.push(0x04); // uncompressed point
    blob.extend_from_slice(pubkey_be);

    Some(blob)
}

/// Compute SSH fingerprint: `SHA256:<base64-no-padding>`.
pub fn compute_fingerprint(blob: &[u8]) -> String {
    let hash = Sha256::digest(blob);
    let b64 = base64::engine::general_purpose::STANDARD.encode(hash);
    let trimmed = b64.trim_end_matches('=');
    format!("SHA256:{}", trimmed)
}

/// Convert a 64-byte key from little-endian (device format) to big-endian (SSH format).
/// The key is two 32-byte integers (x, y). Each needs byte-reversal.
pub fn convert_endianness_64(le_data: &[u8]) -> Vec<u8> {
    if le_data.len() != 64 {
        return le_data.to_vec();
    }
    let mut be = vec![0u8; 64];
    // Reverse x (bytes 0..32)
    for i in 0..32 {
        be[i] = le_data[31 - i];
    }
    // Reverse y (bytes 32..64)
    for i in 0..32 {
        be[32 + i] = le_data[63 - i];
    }
    be
}


// ── Entry parsing (shared by the full read and the incremental update) ──

fn cstr(field: &[u8]) -> String {
    let bytes: Vec<u8> = field.iter().copied().take_while(|&b| b != 0).collect();
    String::from_utf8_lossy(&bytes).to_string()
}

/// SSH entry from either a KEY_READ result or a KEY:IMPORT payload — both
/// start with name[16] + pubkey_LE[64]. `None` if too short.
pub fn parse_ssh_entry(index: u8, data: &[u8]) -> Option<SshKeyCacheEntry> {
    if data.len() < 80 {
        return None;
    }
    let pubkey_be = convert_endianness_64(&data[16..80]);
    let blob = build_ssh_public_key_blob(&pubkey_be)?;
    let fingerprint = compute_fingerprint(&blob);
    Some(SshKeyCacheEntry { index, name: cstr(&data[0..16]), public_key_blob: blob, fingerprint })
}

/// OTP / API name entry from either a KEY_READ result or an import payload
/// (otp_entry_t = name[30] + service[30] + …, api_entry_t = name[32] + …).
pub fn parse_name_entry(index: u8, category: u8, data: &[u8]) -> Option<KeyNameEntry> {
    let (cat_str, name_len) = match category {
        protocol::KEY_CAT_OTP => ("otp", protocol::NAME_LEN_OTP),
        protocol::KEY_CAT_API => ("api", protocol::NAME_LEN_API),
        _ => return None,
    };
    if data.len() < name_len {
        return None;
    }
    let service = if category == protocol::KEY_CAT_OTP && data.len() >= name_len + protocol::SERVICE_LEN_OTP {
        cstr(&data[name_len..name_len + protocol::SERVICE_LEN_OTP])
    } else {
        String::new()
    };
    Some(KeyNameEntry { index, category: cat_str.into(), name: cstr(&data[0..name_len]), service })
}

// ── Incremental cache update after a local add / delete ─────────────────
//
// After KEY_COMMIT / KEY_GENERATE / KEY_DELETE the daemon used to re-read
// the whole category over BLE, so the n-th import paid for n entry reads
// (30 SSH keys ≈ 8 s per import, past the firmware's 10 s keystore
// cooldown). Like the macOS app, we now patch the cache with the one entry
// we already know and store the firmware's new (count, checksum). Anything
// that does not line up falls back to the full sync.

pub fn category_key(category: u8) -> Option<&'static str> {
    match category {
        protocol::KEY_CAT_SSH => Some("ssh"),
        protocol::KEY_CAT_OTP => Some("otp"),
        protocol::KEY_CAT_API => Some("api"),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CacheChange {
    /// One entry appended at index `count - 1`.
    Added,
    /// Entry at `index` removed; the firmware moved its last entry there
    /// (swap-delete, immurok_keystore_delete).
    Deleted { index: u8 },
}

/// Whether the cache can be patched instead of re-read. Requires the cache
/// to have been in sync before the change (saved digest count == cached
/// entries, indices 0..n) and the device count to have moved by exactly one.
pub fn incremental_ok(saved: Option<&DigestEntry>, cached_indices: &[u8], new_count: u8, change: &CacheChange) -> bool {
    let Some(saved) = saved else { return false };
    let n = cached_indices.len();
    if saved.count as usize != n {
        return false;
    }
    let mut sorted = cached_indices.to_vec();
    sorted.sort_unstable();
    if sorted.iter().enumerate().any(|(i, &idx)| idx as usize != i) {
        return false;
    }
    match change {
        CacheChange::Added => new_count as usize == n + 1,
        CacheChange::Deleted { index } => n > 0 && (*index as usize) < n && new_count as usize == n - 1,
    }
}

/// Swap-delete on any cache vector, mirroring the firmware: drop `index`,
/// and the entry that was last (index `old_count - 1`) takes its place.
fn swap_delete<T>(entries: &mut Vec<T>, index: u8, old_count: u8, idx_of: impl Fn(&T) -> u8, set_idx: impl Fn(&mut T, u8)) {
    entries.retain(|e| idx_of(e) != index);
    let last = old_count.saturating_sub(1);
    if index != last {
        if let Some(e) = entries.iter_mut().find(|e| idx_of(e) == last) {
            set_idx(e, index);
        }
    }
    entries.sort_by_key(|e| idx_of(e));
}

pub fn apply_ssh_delete(entries: &mut Vec<SshKeyCacheEntry>, index: u8, old_count: u8) {
    swap_delete(entries, index, old_count, |e| e.index, |e, i| e.index = i);
}

/// Swap-delete within one category of the shared OTP+API name list.
pub fn apply_name_delete(entries: &mut Vec<KeyNameEntry>, category: &str, index: u8, old_count: u8) {
    let (mut mine, others): (Vec<_>, Vec<_>) = entries.drain(..).partition(|e| e.category == category);
    swap_delete(&mut mine, index, old_count, |e| e.index, |e, i| e.index = i);
    entries.extend(others);
    entries.extend(mine);
}

// ── JSON persistence helpers ────────────────────────────────

fn save_json<T: Serialize + ?Sized>(path: &Path, data: &T) -> Result<(), String> {
    let json =
        serde_json::to_string_pretty(data).map_err(|e| format!("JSON serialize: {}", e))?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &json).map_err(|e| format!("Write {}: {}", tmp.display(), e))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| format!("Rename {} -> {}: {}", tmp.display(), path.display(), e))?;
    Ok(())
}

fn load_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let contents = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&contents).ok()
}

// ── Tests ───────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;


    // ── incremental update ──────────────────────────────────

    fn ssh_payload(name: &str, seed: u8) -> Vec<u8> {
        let mut p = vec![0u8; 112];
        p[..name.len()].copy_from_slice(name.as_bytes());
        for (i, b) in p[16..80].iter_mut().enumerate() {
            *b = seed.wrapping_add(i as u8);
        }
        p
    }

    fn names(cat: &str, n: u8) -> Vec<KeyNameEntry> {
        (0..n).map(|i| KeyNameEntry { index: i, category: cat.into(), name: format!("{cat}{i}"), service: String::new() }).collect()
    }

    #[test]
    fn parse_entries_from_import_payloads() {
        let e = parse_ssh_entry(4, &ssh_payload("fake-ssh-05", 7)).unwrap();
        assert_eq!((e.index, e.name.as_str()), (4, "fake-ssh-05"));
        assert_eq!(e.public_key_blob.len(), 104);
        assert!(e.fingerprint.starts_with("SHA256:"));
        assert!(parse_ssh_entry(0, &[0u8; 79]).is_none());

        let mut otp = vec![0u8; 30 + 30 + 20];
        otp[..7].copy_from_slice(b"fake-ot");
        otp[30..37].copy_from_slice(b"FakeSvc");
        let n = parse_name_entry(9, protocol::KEY_CAT_OTP, &otp).unwrap();
        assert_eq!((n.index, n.category.as_str(), n.name.as_str(), n.service.as_str()), (9, "otp", "fake-ot", "FakeSvc"));

        let mut api = vec![0u8; 32 + 10];
        api[..5].copy_from_slice(b"api-1");
        let n = parse_name_entry(0, protocol::KEY_CAT_API, &api).unwrap();
        assert_eq!((n.category.as_str(), n.name.as_str(), n.service.as_str()), ("api", "api-1", ""));
        assert!(parse_name_entry(0, protocol::KEY_CAT_SSH, &api).is_none());
    }

    #[test]
    fn incremental_needs_a_cache_in_sync_and_a_count_step_of_one() {
        let d = DigestEntry { count: 3, checksum: 0x1234 };
        assert!(incremental_ok(Some(&d), &[0, 1, 2], 4, &CacheChange::Added));
        assert!(incremental_ok(Some(&d), &[2, 0, 1], 2, &CacheChange::Deleted { index: 1 }));
        // No digest yet, cache drifted from digest, holes, wrong step:
        assert!(!incremental_ok(None, &[0, 1, 2], 4, &CacheChange::Added));
        assert!(!incremental_ok(Some(&d), &[0, 1], 3, &CacheChange::Added));
        assert!(!incremental_ok(Some(&d), &[0, 1, 3], 4, &CacheChange::Added));
        assert!(!incremental_ok(Some(&d), &[0, 1, 2], 5, &CacheChange::Added));
        assert!(!incremental_ok(Some(&d), &[0, 1, 2], 3, &CacheChange::Deleted { index: 1 }));
        assert!(!incremental_ok(Some(&d), &[0, 1, 2], 2, &CacheChange::Deleted { index: 3 }));
    }

    #[test]
    fn delete_mirrors_firmware_swap_delete() {
        // Middle: last entry moves into the hole.
        let mut v = names("otp", 4);
        v.extend(names("api", 2));
        apply_name_delete(&mut v, "otp", 1, 4);
        let otp: Vec<_> = v.iter().filter(|e| e.category == "otp").map(|e| (e.index, e.name.as_str())).collect();
        assert_eq!(otp, vec![(0, "otp0"), (1, "otp3"), (2, "otp2")]);
        // The other category is untouched.
        let api: Vec<_> = v.iter().filter(|e| e.category == "api").map(|e| (e.index, e.name.as_str())).collect();
        assert_eq!(api, vec![(0, "api0"), (1, "api1")]);

        // Last entry: nothing moves.
        let mut s: Vec<SshKeyCacheEntry> = (0..3).map(|i| parse_ssh_entry(i, &ssh_payload(&format!("k{i}"), i)).unwrap()).collect();
        apply_ssh_delete(&mut s, 2, 3);
        assert_eq!(s.iter().map(|e| (e.index, e.name.as_str())).collect::<Vec<_>>(), vec![(0, "k0"), (1, "k1")]);
        apply_ssh_delete(&mut s, 0, 2);
        assert_eq!(s.iter().map(|e| (e.index, e.name.as_str())).collect::<Vec<_>>(), vec![(0, "k1")]);
    }

    // ── clear_caches ────────────────────────────────────────

    #[test]
    fn clear_caches_removes_every_artefact() {
        let dir = std::env::temp_dir().join(format!("immurok_ks_clear_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in [
            protocol::SSH_KEYS_FILE,
            protocol::KEY_NAMES_FILE,
            protocol::KEYSTORE_DIGESTS_FILE,
        ] {
            std::fs::write(dir.join(f), "[]").unwrap();
        }

        clear_caches(&dir).expect("clear should succeed");

        assert!(load_ssh_keys(&dir).is_empty());
        assert!(load_key_names(&dir).is_empty());
        assert!(load_digests(&dir.join(protocol::KEYSTORE_DIGESTS_FILE)).is_empty());
        for f in [
            protocol::SSH_KEYS_FILE,
            protocol::KEY_NAMES_FILE,
            protocol::KEYSTORE_DIGESTS_FILE,
        ] {
            assert!(!dir.join(f).exists(), "{} survived the purge", f);
        }

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Unpair runs on paths that may already have no cache (never connected,
    /// or a second unpair): a missing file is not an error.
    #[test]
    fn clear_caches_is_idempotent_on_empty_dir() {
        let dir = std::env::temp_dir().join(format!("immurok_ks_empty_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        clear_caches(&dir).expect("first clear");
        clear_caches(&dir).expect("second clear");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_build_ssh_public_key_blob_length() {
        let pubkey = [0x42u8; 64];
        let blob = build_ssh_public_key_blob(&pubkey).expect("should build blob");
        // 4+19 + 4+8 + 4+65 = 104
        assert_eq!(blob.len(), 104);
    }

    #[test]
    fn test_build_ssh_public_key_blob_structure() {
        let mut pubkey = [0u8; 64];
        for (i, b) in pubkey.iter_mut().enumerate() {
            *b = i as u8;
        }
        let blob = build_ssh_public_key_blob(&pubkey).unwrap();

        // First 4 bytes: length of "ecdsa-sha2-nistp256" = 19
        assert_eq!(&blob[0..4], &[0, 0, 0, 19]);
        // bytes 4..23: "ecdsa-sha2-nistp256"
        assert_eq!(&blob[4..23], b"ecdsa-sha2-nistp256");
        // bytes 23..27: length of "nistp256" = 8
        assert_eq!(&blob[23..27], &[0, 0, 0, 8]);
        // bytes 27..35: "nistp256"
        assert_eq!(&blob[27..35], b"nistp256");
        // bytes 35..39: length of point = 65
        assert_eq!(&blob[35..39], &[0, 0, 0, 65]);
        // byte 39: 0x04 (uncompressed)
        assert_eq!(blob[39], 0x04);
        // bytes 40..104: x || y
        assert_eq!(&blob[40..104], &pubkey);
    }

    #[test]
    fn test_fingerprint_format() {
        let pubkey = [0x42u8; 64];
        let blob = build_ssh_public_key_blob(&pubkey).unwrap();
        let fp = compute_fingerprint(&blob);
        assert!(fp.starts_with("SHA256:"));
        // No trailing '=' characters
        assert!(!fp.ends_with('='));
    }

    #[test]
    fn test_convert_endianness_64() {
        let mut le = [0u8; 64];
        // x = 0x00010203...1F (little-endian)
        for (i, b) in le[..32].iter_mut().enumerate() {
            *b = i as u8;
        }
        // y = 0x20212223...3F (little-endian)
        for i in 0..32 {
            le[32 + i] = (32 + i) as u8;
        }

        let be = convert_endianness_64(&le);
        assert_eq!(be.len(), 64);

        // x BE: reversed 0..32
        assert_eq!(be[0], 31);
        assert_eq!(be[31], 0);
        // y BE: reversed 32..64
        assert_eq!(be[32], 63);
        assert_eq!(be[63], 32);
    }

    #[test]
    fn test_invalid_pubkey_length() {
        assert!(build_ssh_public_key_blob(&[0u8; 63]).is_none());
        assert!(build_ssh_public_key_blob(&[0u8; 65]).is_none());
    }
}
