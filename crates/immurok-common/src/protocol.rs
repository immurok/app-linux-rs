//! Protocol constants — mirrors firmware + docs/protocol.md

// GATT UUIDs (string form for bluer). Updated to firmware 1.2.28+ random
// v4 UUIDs (commit 556e137 — production BLE asset compliance). The old
// 12340010-…-00805f9b34fb pattern piggybacked on the SIG Bluetooth Base
// UUID, and 0xFEE0/FEE1 collided with another SIG member range.
pub const SERVICE_UUID_STR: &str = "45529919-7668-48f9-b9fe-e4eabe6595d9";
pub const CMD_CHAR_UUID_STR: &str = "8a537e1f-3992-4b2c-8b77-8d4e778186e1";
pub const RSP_CHAR_UUID_STR: &str = "76a1660d-8cf6-44d1-b3fc-70486028e289";
pub const OTA_SERVICE_UUID_STR: &str = "d29005de-1391-4a54-8168-bf4e3c080430";
pub const OTA_CHAR_UUID_STR: &str = "c75f4c30-9a2d-4445-92e0-0e034c53d092";
pub const FW_REVISION_UUID: u16 = 0x2A26;

pub const DEVICE_NAME_PREFIX: &str = "immurok";

// Command codes (App → Device)
pub const CMD_GET_STATUS: u8 = 0x01;
/// Live link-layer connection parameters as the device sees them:
/// `[0x03][0x00][interval:2 BE][latency:2 BE][timeout:2 BE]`. Read-only,
/// allowed before pairing (the peer can observe these anyway).
pub const CMD_GET_CONN_PARAMS: u8 = 0x03;
pub const CMD_ENROLL_START: u8 = 0x10;
pub const CMD_ENROLL_CANCEL: u8 = 0x11;
pub const CMD_DELETE_FP: u8 = 0x12;
pub const CMD_FP_LIST: u8 = 0x13;
/// Fingerprint diagnostic mode on/off, payload `[on:1]` (firmware 1.9.5+).
/// Re-sending `[1]` renews it; the device drops it after 60 s on its own.
pub const CMD_FP_DIAG: u8 = 0x14;
pub const CMD_FP_MATCH_ACK: u8 = 0x22;
pub const CMD_PAIR_INIT: u8 = 0x30;
pub const CMD_PAIR_CONFIRM: u8 = 0x31;
pub const CMD_PAIR_STATUS: u8 = 0x32;
pub const CMD_AUTH_REQUEST: u8 = 0x33;
pub const CMD_PAIR_BUTTON: u8 = 0x34;
pub const CMD_FACTORY_RESET: u8 = 0x36;
pub const CMD_GATE_CANCEL: u8 = 0x37;
pub const CMD_CHALLENGE: u8 = 0x38;
// Dual-host slot commands (firmware 1.6.12+). See
// app-linux-rs/docs/dual-host-port.md §2.
pub const CMD_SLOT_STATUS: u8 = 0x39;
pub const CMD_SLOT_CLEAR: u8 = 0x3C;
pub const CMD_KEY_COUNT: u8 = 0x60;
pub const CMD_KEY_READ: u8 = 0x61;
pub const CMD_KEY_WRITE: u8 = 0x62;
pub const CMD_KEY_DELETE: u8 = 0x63;
pub const CMD_KEY_COMMIT: u8 = 0x64;
pub const CMD_KEY_SIGN: u8 = 0x65;
pub const CMD_KEY_GETPUB: u8 = 0x66;
pub const CMD_KEY_GENERATE: u8 = 0x67;
pub const CMD_KEY_RESULT: u8 = 0x68;
pub const CMD_KEY_OTP_GET: u8 = 0x69;

// Response codes
pub const RSP_OK: u8 = 0x00;
pub const RSP_ERR_TIMEOUT: u8 = 0x06;
pub const RSP_ERR_FP_NOT_MATCH: u8 = 0x07;
pub const RSP_FP_GATE_APPROVED: u8 = 0x10;
pub const RSP_WAIT_FP: u8 = 0x11;
pub const RSP_BUSY: u8 = 0xFD;
pub const RSP_INVALID_PARAM: u8 = 0xFE;
pub const RSP_ERROR: u8 = 0xFF;

// PAIR_INIT-specific status codes (second byte of [0x30, status])
pub const RSP_PAIR_WAIT_BUTTON: u8 = 0xF0;
pub const RSP_PAIR_NEEDS_RESET: u8 = 0xF1;

// SEC_ERR_NOT_PAIRED (firmware immurok_security.h:31). Emitted by the
// pre-pair whitelist in hidkbd.c:4920 for every command that is not one of
// the six allowed while the ACTIVE SLOT is unpaired. It means "the slot I am
// presenting right now is empty, so I will not talk to you" — NOT "your
// command failed". Under dual-host the device can be sitting on the other
// slot while this host holds a perfectly valid key for its own slot, so this
// status must never be read as a command-specific failure.
pub const RSP_ERR_NOT_PAIRED: u8 = 0xF2;

// Firmware 1.3.1+ refuses long-write commands (KEY_WRITE / KEY_COMMIT /
// KEY_DELETE / KEY_GENERATE / OTA) when battery < 5% — half-erased EEPROM
// from a brown-out would corrupt the keystore or leave OTA Image B in a
// state that JumpIAP can't reason about. KEY_SIGN / AUTH_REQUEST /
// KEY_OTP_GET / GET_STATUS are NOT gated; auth still works on a dying
// battery. Mirrors firmware commit fe984db.
pub const RSP_ERR_LOW_BATTERY: u8 = 0xF4;

// CMD_PAIR_BUTTON notification statuses (second byte of [0x34, status])
pub const PAIR_BUTTON_TIMEOUT: u8 = 0x00;
pub const PAIR_BUTTON_CONFIRMED: u8 = 0x01;
pub const PAIR_BUTTON_CANCELLED: u8 = 0x02;
// Second-host enrollment only: the fingerprint half of the gate passed,
// the device is now waiting for the button press. Pure progress signal.
pub const PAIR_BUTTON_FP_OK: u8 = 0x03;

// Notification types (Device → App)
pub const NOTIFY_FP_MATCH_SIGNED: u8 = 0x21;
pub const NOTIFY_LOCK_REQUEST: u8 = 0x23;
/// One touch outcome in diagnostic mode, 8 bytes. See `fp_diag`.
pub const NOTIFY_FP_DIAG: u8 = 0x24;
pub const NOTIFY_ENROLL_PROGRESS: u8 = 0x11;
// Firmware 1.2.31+ emits this every ~3s during enroll step 1 polling to
// keep the BLE link active (commit 25a2f19). 4-byte payload
// `[0x12, 0x01, fp_powered, capture]`. App should silently ignore.
pub const NOTIFY_ENROLL_KEEPALIVE: u8 = 0x12;
pub const NOTIFY_CONN_PARAM_UPDATE: u8 = 0xF0;

// Key categories
pub const KEY_CAT_SSH: u8 = 0;
pub const KEY_CAT_OTP: u8 = 1;
pub const KEY_CAT_API: u8 = 2;

// Per-category capacity (must mirror firmware/APP/immurok_keystore.h —
// KEYSTORE_SSH_MAX / OTP_MAX / API_MAX). Used by the CLI to refuse import
// before round-tripping to the device.
pub const KEY_MAX_SSH: u8 = 32;
pub const KEY_MAX_OTP: u8 = 128;
pub const KEY_MAX_API: u8 = 50;

// Per-category entry name field length (firmware structs):
//   ssh_entry_t.name[16]
//   otp_entry_t.name[30]   ← Rust used to read 16 here, truncating long names
//   api_entry_t.name[32]   ← same bug
pub const NAME_LEN_SSH: usize = 16;
pub const NAME_LEN_OTP: usize = 30;
pub const NAME_LEN_API: usize = 32;

// Remaining otp_entry_t / api_entry_t fields (firmware structs):
//   otp_entry_t = name[30] + service[30] + secret[32]  (92B)
//   api_entry_t = name[32] + key[128]                  (160B)
// TOTP reads the secret at offset 60 — an import payload that omits the
// service field lands the secret in the wrong slot and yields no codes.
pub const SERVICE_LEN_OTP: usize = 30;
pub const SECRET_LEN_OTP: usize = 32;
pub const VALUE_LEN_API: usize = 128;

// Enroll status values
pub const ENROLL_WAITING: u8 = 0x00;
pub const ENROLL_CAPTURED: u8 = 0x01;
pub const ENROLL_PROCESSING: u8 = 0x02;
pub const ENROLL_LIFT_FINGER: u8 = 0x03;
pub const ENROLL_COMPLETE: u8 = 0x04;
/// Mode-1 enrollment: the new frame overlaps the previous one too much.
/// Not a failure — the user shifts the finger and presses again.
pub const ENROLL_OVERLAP: u8 = 0x06;
/// Firmware 1.9.6+: too little of the finger was on the sensor. The press
/// does not count; press again.
pub const ENROLL_IMAGE_SMALL: u8 = 0x07;
/// Firmware 1.9.6+: the image was too messy to use. The press does not
/// count; press again.
pub const ENROLL_IMAGE_MESSY: u8 = 0x08;
pub const ENROLL_FAILED: u8 = 0xFF;

// Packet format
pub const MAX_PACKET_SIZE: usize = 64;
pub const MAX_PAYLOAD_SIZE: usize = 62;

// Timing
pub const BLE_COMMAND_TIMEOUT_SECS: u64 = 5;
// How long the daemon waits for the notify helper's READY after spawning it.
// READY needs one CCCD write on the fresh link; right after connect that write
// can sit behind BlueZ's own HID setup / encryption for a long time (19 s seen
// on a 2026-10 Fedora box). Too short and the daemon respawns a helper that
// then competes with the orphaned one for the same link.
pub const BLE_HELPER_READY_TIMEOUT_SECS: u64 = 20;
pub const BLE_RECONNECT_INTERVAL_SECS: u64 = 1;
pub const BLE_CONNECTING_TIMEOUT_SECS: u64 = 10;
// Reconnect backoff ceiling. The 1s base above is the FAST path for a normal
// disconnect (device left, session was stable). A session that dies almost
// immediately (Connected=true but GATT never resolves — a BlueZ degenerate
// state) would otherwise re-spawn the helper ~once/second forever, so the
// backoff grows 1→2→4…→ceiling until a session survives BLE_SESSION_STABLE_SECS.
pub const BLE_RECONNECT_BACKOFF_MAX_SECS: u64 = 30;
// A BLE session that lasted at least this long is treated as "real work"
// (normal connect → later disconnect) and resets the reconnect backoff.
pub const BLE_SESSION_STABLE_SECS: u64 = 10;
// A ghost link — BlueZ reporting Connected + ServicesResolved while every
// GATT operation comes back "Not connected" — is normally cleared by the one
// Disconnect() the daemon issues after such a session. This many in a row
// means the Bluetooth controller itself is wedged, which no amount of
// reconnecting fixes, so the daemon says so once instead of retrying silently.
pub const BLE_GHOST_LINK_CONTROLLER_HINT_AFTER: u32 = 3;
// How often the wait-for-device loop fires an ACTIVE Device.Connect() when the
// device is absent. BlueZ does not reliably auto-reconnect BLE LE devices, and
// the logind resume kick only covers the suspend case — so a plain
// out-of-range → back-in-range drop (no suspend) needs this periodic active
// nudge, otherwise the daemon can wait forever for a passive event that never
// comes. try_active_connect() itself blocks up to BLE_CONNECTING_TIMEOUT_SECS,
// so the effective cadence when the peer is gone is this interval + that timeout.
pub const BLE_ACTIVE_RECONNECT_INTERVAL_SECS: u64 = 8;
// When the device stays absent, the active-connect cadence decays
// 8→16→32→ceiling instead of hammering BlueZ every 8s forever. A perpetual
// pending LE create-connection keeps the controller in the connect/scan
// state, which has been observed to race the kernel's own hci resume path
// (LL-privacy re-enable, opcode 0x202d → EBUSY) and wedge Intel BT firmware
// across a suspend-then-hibernate transition. Any resume kick or BlueZ
// device event resets the cadence to the fast base.
pub const BLE_ACTIVE_RECONNECT_MAX_SECS: u64 = 60;
// Right after resume the device is expected back imminently (user just
// opened the lid, key is likely in range), so burst at this interval for
// BLE_RESUME_BURST_ATTEMPTS tries before falling back to the normal cadence.
pub const BLE_RESUME_BURST_INTERVAL_SECS: u64 = 2;
pub const BLE_RESUME_BURST_ATTEMPTS: u32 = 15;
pub const BLE_FP_GATE_TIMEOUT_SECS: u64 = 30;
pub const BLE_AUTH_TIMEOUT_SECS: u64 = 30;
// Cap on an AUTH that waits for a touch with the sensor idle (screen lockers).
// Just above pam_immurok's 40s default, so the module normally gives up first.
pub const IDLE_AUTH_TIMEOUT_SECS: u64 = 45;
// 30s 等按钮 + 2×2s ECC + 余量
pub const BLE_PAIR_BUTTON_TIMEOUT_SECS: u64 = 35;
// After the button press the device first waits for the host to grant a longer
// supervision timeout (it asks for 6 s), then runs ~2 s of ECC. On Linux the
// kernel applies accepted parameter updates one at a time on its cmd_sync
// worker, each blocking until the controller confirms, so a grant can land
// many seconds after the request. Give the ECDH phase its own window instead
// of letting whatever is left of the button window decide.
pub const BLE_PAIR_ECDH_WAIT_SECS: u64 = 30;
// Pre-auth window (after FP match → screen unlock or PAM approve) for
// follow-up PAM requests like polkit prompts. Bound to a service set; an
// out-of-set request still requires a fresh fingerprint. Tightened from
// the original 10s to align with macOS 1.2.6 hardening (commit 2f26dbf):
// PAM follow-ups typically arrive within ~1s of the unlock.
pub const PRE_AUTH_DURATION_SECS: u64 = 3;
// Suppress 0x23 long-press lock if it arrives in the tail of an actual auth
// flow (PAM approve or screen unlock). Firmware sends 0x21 (FP match) and
// then 0x23 1.6s later regardless of match outcome, so a successful auth
// where the user lingers on the pad would otherwise immediately re-lock.
pub const LOCK_SUPPRESS_WINDOW_SECS: u64 = 3;
pub const FP_GATE_MAX_FAILURES: u8 = 3;
pub const MAX_FINGERPRINT_SLOTS: u8 = 5;

// Host slot numbering on the wire (1-based, matches firmware
// IMMUROK_SLOT_1 / IMMUROK_SLOT_2).
pub const SLOT_1: u8 = 1;
pub const SLOT_2: u8 = 2;

// Firmware FP_USER_MAX is 6: slots 0-4 authenticate, slot 5 is the
// dedicated host-switch finger that never participates in authentication
// (touching it while unlocking must not swap hosts). MAX_FINGERPRINT_SLOTS
// above stays 5 — it means "authentication slots" and is what PAM and the
// auth paths key off.
pub const SWITCH_FINGER_SLOT: u8 = 5;
pub const TOTAL_FINGERPRINT_SLOTS: u8 = 6;

// Security
pub const COMPRESSED_PUBKEY_LEN: usize = 33;
pub const SHARED_KEY_LEN: usize = 32;
pub const HMAC_TRUNCATED_LEN: usize = 8;
pub const HKDF_SALT: &[u8] = b"immurok-pairing-salt";
pub const HKDF_INFO: &[u8] = b"immurok-shared-key";

// OTA
pub const OTA_IMAGE_B_BLOCKS: u32 = 54;
pub const OTA_READ_POLL_INTERVAL_MS: u64 = 200;
pub const OTA_ERASE_TIMEOUT_SECS: u64 = 15;

// Paths
pub const IMMUROK_DIR: &str = ".immurok";
pub const PAIRING_FILE: &str = "pairing.json";
pub const SETTINGS_FILE: &str = "settings.json";
/// Daemon log file (tracing output — the journal only has systemd start/stop lines).
pub const LOG_FILE: &str = "logs.txt";
pub const SSH_KEYS_FILE: &str = "ssh_keys.json";
pub const KEY_NAMES_FILE: &str = "key_names.json";
// Per-category (count, checksum) digests for sync_ssh_keys to short-circuit
// full BLE re-reads. Internal to daemon — CLI/SSH-agent never read this.
// Format: { "ssh": {"count":N,"checksum":U32}, "otp": {...}, "api": {...} }
pub const KEYSTORE_DIGESTS_FILE: &str = "keystore_digests.json";
pub const PAM_SOCKET_NAME: &str = "pam.sock";
pub const DAEMON_LOG_FILE: &str = "daemon.log";

// System paths — the daemon runs as the `immurok` system user and derives
// nothing from $HOME. Resolution (including systemd/dev overrides) lives in
// `paths.rs`; these are the compiled-in fallbacks.
pub const SYSTEM_RUNTIME_DIR: &str = "/run/immurok";
pub const SYSTEM_STATE_DIR: &str = "/var/lib/immurok";
pub const SYSTEM_LOG_DIR: &str = "/var/log/immurok";
pub const AGENT_SOCKET_NAME: &str = "agent.sock";
