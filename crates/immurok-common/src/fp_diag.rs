//! Fingerprint diagnostic mode (firmware 1.9.5+).
//!
//! While the mode is on, the device reports how every touch ended instead of
//! unlocking: which stage failed, the matched slot, the score and the time
//! it took. The daemon relays those reports to a viewer over
//! `SUBSCRIBE:FP_DIAG`, one text line per message:
//!
//! | Line                                   | Meaning                         |
//! |----------------------------------------|---------------------------------|
//! | `STATE:RUNNING`                        | device accepted the mode        |
//! | `STATE:UNSUPPORTED`                    | firmware does not know the mode |
//! | `STATE:DISCONNECTED`                   | no usable device link           |
//! | `TOUCH:<code>:<ack>:<slot>:<score>:<ms>` | one touch (all decimal)       |
//! | `LONGPRESS`                            | long press seen, lock suppressed |
//!
//! The device side expires the mode after 60 s without a renewal, so a
//! viewer that crashes cannot leave touch-to-unlock switched off.

use crate::protocol::NOTIFY_FP_DIAG;

/// How a touch ended, as the firmware classifies it (`FP_DIAG_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Matched and the score cleared the firmware floor.
    Match = 0,
    /// The module reported a match, but the score is under the floor.
    BelowFloor = 1,
    /// The module searched and found nothing.
    NoMatch = 2,
    /// Timed out before a search; `ack` is the last feature-extraction
    /// failure code (0x06 too messy, 0x07 too small, 0 = no image at all).
    NoImage = 3,
    /// The sensor powered up and saw no finger (touched and gone).
    NoFinger = 4,
}

impl Outcome {
    pub fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Match,
            1 => Self::BelowFloor,
            2 => Self::NoMatch,
            3 => Self::NoImage,
            4 => Self::NoFinger,
            _ => return None,
        })
    }
}

/// One touch report: `[0x24][code][ack][slot][score:2 LE][ms:2 LE]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FpDiagEvent {
    pub outcome: Outcome,
    pub ack: u8,
    pub slot: u8,
    pub score: u16,
    pub elapsed_ms: u16,
}

impl FpDiagEvent {
    pub fn from_notification(data: &[u8]) -> Option<Self> {
        if data.len() != 8 || data[0] != NOTIFY_FP_DIAG {
            return None;
        }
        Some(Self {
            outcome: Outcome::from_code(data[1])?,
            ack: data[2],
            slot: data[3],
            score: u16::from_le_bytes([data[4], data[5]]),
            elapsed_ms: u16::from_le_bytes([data[6], data[7]]),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagState {
    Running,
    Unsupported,
    Disconnected,
}

/// One message on the `SUBSCRIBE:FP_DIAG` stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagMsg {
    State(DiagState),
    Touch(FpDiagEvent),
    LongPress,
}

impl DiagMsg {
    pub fn to_line(&self) -> String {
        match self {
            Self::State(DiagState::Running) => "STATE:RUNNING".into(),
            Self::State(DiagState::Unsupported) => "STATE:UNSUPPORTED".into(),
            Self::State(DiagState::Disconnected) => "STATE:DISCONNECTED".into(),
            Self::Touch(e) => format!(
                "TOUCH:{}:{}:{}:{}:{}",
                e.outcome as u8, e.ack, e.slot, e.score, e.elapsed_ms
            ),
            Self::LongPress => "LONGPRESS".into(),
        }
    }

    pub fn from_line(line: &str) -> Option<Self> {
        let line = line.trim();
        match line {
            "STATE:RUNNING" => return Some(Self::State(DiagState::Running)),
            "STATE:UNSUPPORTED" => return Some(Self::State(DiagState::Unsupported)),
            "STATE:DISCONNECTED" => return Some(Self::State(DiagState::Disconnected)),
            "LONGPRESS" => return Some(Self::LongPress),
            _ => {}
        }
        let parts: Vec<&str> = line.strip_prefix("TOUCH:")?.split(':').collect();
        if parts.len() != 5 {
            return None;
        }
        Some(Self::Touch(FpDiagEvent {
            outcome: Outcome::from_code(parts[0].parse().ok()?)?,
            ack: parts[1].parse().ok()?,
            slot: parts[2].parse().ok()?,
            score: parts[3].parse().ok()?,
            elapsed_ms: parts[4].parse().ok()?,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_match_notification() {
        // score 238 = 0x00EE, 503 ms = 0x01F7
        let e = FpDiagEvent::from_notification(&[0x24, 0, 0, 1, 0xEE, 0x00, 0xF7, 0x01]).unwrap();
        assert_eq!(e.outcome, Outcome::Match);
        assert_eq!((e.slot, e.score, e.elapsed_ms), (1, 238, 503));
    }

    #[test]
    fn rejects_other_frames() {
        assert!(FpDiagEvent::from_notification(&[0x24, 0, 0, 1, 0, 0, 0]).is_none());
        assert!(FpDiagEvent::from_notification(&[0x21, 0, 0, 1, 0, 0, 0, 0]).is_none());
        assert!(FpDiagEvent::from_notification(&[0x24, 9, 0, 1, 0, 0, 0, 0]).is_none());
    }

    #[test]
    fn lines_round_trip() {
        let touch = DiagMsg::Touch(FpDiagEvent {
            outcome: Outcome::NoImage,
            ack: 0x07,
            slot: 0,
            score: 0,
            elapsed_ms: 1840,
        });
        for msg in [
            DiagMsg::State(DiagState::Running),
            DiagMsg::State(DiagState::Unsupported),
            DiagMsg::State(DiagState::Disconnected),
            DiagMsg::LongPress,
            touch,
        ] {
            assert_eq!(DiagMsg::from_line(&msg.to_line()), Some(msg));
        }
        assert_eq!(touch.to_line(), "TOUCH:3:7:0:0:1840");
    }

    #[test]
    fn junk_lines_are_ignored() {
        assert!(DiagMsg::from_line("ERROR:PARSE_ERROR:x").is_none());
        assert!(DiagMsg::from_line("TOUCH:0:0:1").is_none());
        assert!(DiagMsg::from_line("TOUCH:7:0:1:2:3").is_none());
    }
}
