//! Fingerprint management protocol shared by the daemon and desktop client.

pub const READ: u8 = 0x50;
pub const WRITE: u8 = 0x51;
pub const MANAGEMENT_CANCEL: u8 = 0x53;
pub const UNLINK_COMMITTED: u8 = 1;
pub const DELETE_COMMITTED: u8 = 2;
pub const DELETE_FAILED: u8 = 3;
pub const DELETE_FINGER: u8 = 5;
pub const CAPS: u8 = 0xff;
pub const FINGERS: u8 = 5;
pub const MAX_NAME_BYTES: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoutingStatus {
    pub revision: u16,
    pub paired: u8,
    pub dormant: u8,
    pub enrolled: u8,
}

impl RoutingStatus {
    pub fn parse(data: &[u8]) -> Option<Self> {
        let [lo, hi, paired, dormant, enrolled] = *data else { return None };
        (paired & !3 == 0 && dormant & !3 == 0 && enrolled & !0x3f == 0).then_some(Self {
            revision: u16::from_le_bytes([lo, hi]), paired, dormant, enrolled,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FingerRoute {
    pub revision: u16,
    pub host: u8,
    pub name: String,
}

impl FingerRoute {
    pub fn parse(data: &[u8]) -> Option<Self> {
        let [lo, hi, host, len, name @ ..] = data else { return None };
        if *host > 2 || usize::from(*len) != name.len() || name.len() > MAX_NAME_BYTES {
            return None;
        }
        let name = std::str::from_utf8(name).ok()?;
        Some(Self { revision: u16::from_le_bytes([*lo, *hi]), host: *host,
            name: name.chars().filter(|character| !character.is_control()).collect() })
    }
}

fn valid_name(bytes: &[u8]) -> bool {
    bytes.len() <= MAX_NAME_BYTES && std::str::from_utf8(bytes)
        .is_ok_and(|name| !name.chars().any(char::is_control))
}

pub fn valid_write(data: &[u8]) -> bool {
    let [_, _, operation, index, value @ ..] = data else { return false };
    match *operation {
        0 => *index < FINGERS && matches!(value, [0..=2]),
        1 => *index < FINGERS && valid_name(value),
        2..=4 => (1..=2).contains(index) && value.is_empty(),
        DELETE_FINGER => *index < FINGERS && value.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_rejects_invalid_destinations_and_names() {
        assert!(valid_write(&[7, 0, 0, 4, 2]));
        assert!(!valid_write(&[7, 0, 0, 4, 3]));
        assert!(!valid_write(&[7, 0, 0, 5, 1]));
        assert!(valid_write(&[7, 0, DELETE_FINGER, 4]));
        assert!(!valid_write(&[7, 0, DELETE_FINGER, 5]));
        assert!(!valid_write(&[7, 0, DELETE_FINGER, 4, 0]));
        assert!(valid_write(&[7, 0, 1, 4]));
        assert!(!valid_write(&[7, 0, 1, 4, b'\n']));
        assert!(!valid_write(&[7, 0, 1, 4, 0xc2, 0x85]));
        assert!(valid_name("é".repeat(12).as_bytes()));
        assert!(!valid_name("é".repeat(13).as_bytes()));
        assert!(valid_write(&[7, 0, 2, 2]));
        assert!(!valid_write(&[7, 0, 2, 0]));
        assert_eq!(FingerRoute::parse(&[7, 0, 2, 1, b'A']).unwrap().name, "A");
        assert!(FingerRoute::parse(&[7, 0, 2, 2, b'A']).is_none());
        assert_eq!(FingerRoute::parse(&[7, 0, 2, 3, b'A', 0xc2, 0x85]).unwrap().name, "A");
        assert_eq!(RoutingStatus::parse(&[7, 0, 3, 2, 1]).unwrap().dormant, 2);
    }
}
