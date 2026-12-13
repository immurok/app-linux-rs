//! Fingerprint Test model: the touch log, its statistics, the advice line
//! and the plain-text report. Mirrors the macOS app's
//! `FingerprintDiagViewModel` so both apps reach the same conclusion from
//! the same touches. No I/O here; the GUI feeds it `DiagMsg`s.

use std::collections::VecDeque;

use immurok_common::fp_diag::{FpDiagEvent, Outcome};

/// The firmware's second-stage score floor (`FP_MIN_MATCH_SCORE`). Display
/// only: the device has already applied it.
pub const SCORE_FLOOR: u16 = 150;
/// Full scale of the score bar. R559S scores run roughly 0–400.
pub const SCORE_SCALE: u16 = 400;
/// First firmware with diagnostic mode.
pub const MIN_FIRMWARE: &str = "1.9.5";
/// Most records kept; older ones fall off the end.
pub const RECORD_CAP: usize = 500;
const MIN_TOUCHES_FOR_ADVICE: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Match,
    BelowFloor,
    NoMatch,
    ImageMessy,
    ImageSmall,
    NoImage,
    NoFinger,
    LongPress,
}

/// How a kind is coloured in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Bad,
    Warn,
    Dim,
}

impl Kind {
    pub fn from_event(e: &FpDiagEvent) -> Self {
        match e.outcome {
            Outcome::Match => Self::Match,
            Outcome::BelowFloor => Self::BelowFloor,
            Outcome::NoMatch => Self::NoMatch,
            // `ack` is the module's last feature-extraction failure code.
            Outcome::NoImage => match e.ack {
                0x06 => Self::ImageMessy,
                0x07 => Self::ImageSmall,
                _ => Self::NoImage,
            },
            Outcome::NoFinger => Self::NoFinger,
        }
    }

    pub fn is_touch(self) -> bool {
        self != Self::LongPress
    }

    /// The failure happened while capturing the image (finger or sensor
    /// condition), not while matching.
    pub fn is_image_problem(self) -> bool {
        matches!(self, Self::ImageMessy | Self::ImageSmall | Self::NoImage | Self::NoFinger)
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Match => "Matched",
            Self::BelowFloor => "Score too low",
            Self::NoMatch => "No match",
            Self::ImageMessy => "Image unclear",
            Self::ImageSmall => "Contact area too small",
            Self::NoImage => "No image captured",
            Self::NoFinger => "Touch too short",
            Self::LongPress => "Long press (lift finger when LED turns blue)",
        }
    }

    /// Stable identifier used in the report; the same words the macOS app
    /// writes, so support reads one format.
    pub fn report_key(self) -> &'static str {
        match self {
            Self::Match => "match",
            Self::BelowFloor => "belowFloor",
            Self::NoMatch => "noMatch",
            Self::ImageMessy => "imageMessy",
            Self::ImageSmall => "imageSmall",
            Self::NoImage => "noImage",
            Self::NoFinger => "noFinger",
            Self::LongPress => "longPress",
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            Self::Match => Tone::Good,
            Self::LongPress => Tone::Dim,
            Self::BelowFloor | Self::NoMatch => Tone::Bad,
            _ => Tone::Warn,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Wall-clock time, already formatted `HH:MM:SS`.
    pub time: String,
    pub kind: Kind,
    pub slot: Option<u8>,
    pub score: Option<u16>,
    pub elapsed_ms: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotStat {
    pub slot: u8,
    pub hits: usize,
    pub min: u16,
    pub avg: u16,
    pub max: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advice {
    More,
    Good,
    Image,
    Template,
}

impl Advice {
    pub fn text(self) -> &'static str {
        match self {
            Self::More => "Touch at least 10 times to get a conclusion.",
            Self::Good => "Recognition looks normal.",
            Self::Image => "Most failures happen while capturing the image. Wipe the sensor and your finger, breathe on a very dry fingertip, cover the whole sensor, and hold still before lifting.",
            Self::Template => "The image is fine, but it does not match the enrolled fingerprint well. Re-enroll this finger the way you normally press, or enroll the same finger again in another slot (firmware 1.9.4 or later).",
        }
    }
}

/// Newest record first.
#[derive(Debug, Default)]
pub struct DiagLog {
    records: VecDeque<Record>,
}

impl DiagLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn records(&self) -> &VecDeque<Record> {
        &self.records
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn clear(&mut self) {
        self.records.clear();
    }

    /// Record a touch. Returns the record as stored.
    pub fn push_touch(&mut self, time: &str, e: &FpDiagEvent) -> &Record {
        let kind = Kind::from_event(e);
        // Slot and score only mean something when the module found a slot.
        let scored = matches!(kind, Kind::Match | Kind::BelowFloor);
        self.push(Record {
            time: time.to_string(),
            kind,
            slot: scored.then_some(e.slot),
            score: scored.then_some(e.score),
            elapsed_ms: Some(e.elapsed_ms),
        })
    }

    pub fn push_long_press(&mut self, time: &str) -> &Record {
        self.push(Record { time: time.to_string(), kind: Kind::LongPress, slot: None, score: None, elapsed_ms: None })
    }

    fn push(&mut self, r: Record) -> &Record {
        self.records.push_front(r);
        self.records.truncate(RECORD_CAP);
        &self.records[0]
    }

    pub fn touches(&self) -> usize {
        self.records.iter().filter(|r| r.kind.is_touch()).count()
    }

    pub fn matches(&self) -> usize {
        self.records.iter().filter(|r| r.kind == Kind::Match).count()
    }

    /// Whole percent, rounded; `None` before the first touch.
    pub fn success_rate(&self) -> Option<u32> {
        let total = self.touches();
        (total > 0).then(|| ((self.matches() as f64 / total as f64) * 100.0).round() as u32)
    }

    pub fn average_score(&self) -> Option<u32> {
        average(self.records.iter().filter(|r| r.kind == Kind::Match).filter_map(|r| r.score))
    }

    pub fn average_match_ms(&self) -> Option<u32> {
        average(self.records.iter().filter(|r| r.kind == Kind::Match).filter_map(|r| r.elapsed_ms))
    }

    /// Score spread for every slot the module recognised, including the
    /// touches whose score fell under the floor. Ordered by slot.
    pub fn slot_stats(&self) -> Vec<SlotStat> {
        let mut by_slot: std::collections::BTreeMap<u8, Vec<u16>> = Default::default();
        for r in &self.records {
            if let (Some(slot), Some(score)) = (r.slot, r.score) {
                by_slot.entry(slot).or_default().push(score);
            }
        }
        by_slot
            .into_iter()
            .map(|(slot, scores)| SlotStat {
                slot,
                hits: scores.len(),
                min: *scores.iter().min().unwrap_or(&0),
                avg: average(scores.iter().copied()).unwrap_or(0) as u16,
                max: *scores.iter().max().unwrap_or(&0),
            })
            .collect()
    }

    /// Failed touches per reason, most frequent first.
    pub fn failure_counts(&self) -> Vec<(Kind, usize)> {
        let mut counts: std::collections::BTreeMap<Kind, usize> = Default::default();
        for r in &self.records {
            if r.kind.is_touch() && r.kind != Kind::Match {
                *counts.entry(r.kind).or_default() += 1;
            }
        }
        let mut v: Vec<_> = counts.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1)); // stable: ties keep enum order
        v
    }

    pub fn advice(&self) -> Advice {
        let total = self.touches();
        let Some(rate) = self.success_rate().filter(|_| total >= MIN_TOUCHES_FOR_ADVICE) else {
            return Advice::More;
        };
        if rate >= 90 {
            return Advice::Good;
        }
        let failed: Vec<_> =
            self.records.iter().filter(|r| r.kind.is_touch() && r.kind != Kind::Match).collect();
        let image = failed.iter().filter(|r| r.kind.is_image_problem()).count();
        if image * 2 >= failed.len() {
            Advice::Image
        } else {
            Advice::Template
        }
    }

    /// Plain-text report for support. Slot numbers only: the names people
    /// give their fingers stay on their machine. `header` is the
    /// `app … / firmware … / <os>` line.
    pub fn report(&self, header: &str) -> String {
        let dash = || "-".to_string();
        let mut lines = vec![
            "immurok fingerprint test".to_string(),
            header.to_string(),
            format!(
                "touches {}, matched {}{}",
                self.touches(),
                self.matches(),
                self.success_rate().map(|r| format!(" ({r}%)")).unwrap_or_default()
            ),
            format!(
                "avg score {}, avg match time {}, score floor {}",
                self.average_score().map(|s| s.to_string()).unwrap_or_else(dash),
                self.average_match_ms().map(|m| format!("{m} ms")).unwrap_or_else(dash),
                SCORE_FLOOR
            ),
        ];
        for s in self.slot_stats() {
            lines.push(format!("slot {}: hits {}, score min/avg/max {}/{}/{}", s.slot, s.hits, s.min, s.avg, s.max));
        }
        for (kind, count) in self.failure_counts() {
            lines.push(format!("{}: {}", kind.report_key(), count));
        }
        lines.push("--".to_string());
        for r in self.records.iter().rev() {
            let mut line = format!("{} {}", r.time, r.kind.report_key());
            if let Some(slot) = r.slot {
                line += &format!(" slot={slot}");
            }
            if let Some(score) = r.score {
                line += &format!(" score={score}");
            }
            if let Some(ms) = r.elapsed_ms {
                line += &format!(" {ms}ms");
            }
            lines.push(line);
        }
        lines.join("\n")
    }
}

fn average<T: Into<u32>>(values: impl Iterator<Item = T>) -> Option<u32> {
    let (mut sum, mut n) = (0u32, 0u32);
    for v in values {
        sum += v.into();
        n += 1;
    }
    (n > 0).then(|| sum / n)
}

/// Whether a device firmware version (3- or 4-segment) has diagnostic mode.
pub fn supports_fp_diag(device_version: &str) -> bool {
    use immurok_common::fwupdate::version::{normalize_semver, FirmwareVersion};
    match (FirmwareVersion::parse(&normalize_semver(device_version)), FirmwareVersion::parse(MIN_FIRMWARE)) {
        (Some(dev), Some(min)) => dev >= min,
        _ => false,
    }
}

/// `PRETTY_NAME` out of an os-release file body, for the report header.
pub fn os_pretty_name(os_release: &str) -> Option<String> {
    os_release.lines().find_map(|l| {
        let v = l.strip_prefix("PRETTY_NAME=")?.trim().trim_matches('"');
        (!v.is_empty()).then(|| v.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(outcome: Outcome, ack: u8, slot: u8, score: u16, ms: u16) -> FpDiagEvent {
        FpDiagEvent { outcome, ack, slot, score, elapsed_ms: ms }
    }

    fn log_with(matches: usize, short: usize, low: usize) -> DiagLog {
        let mut log = DiagLog::new();
        for _ in 0..matches {
            log.push_touch("10:00:00", &ev(Outcome::Match, 0, 0, 240, 500));
        }
        for _ in 0..short {
            log.push_touch("10:00:01", &ev(Outcome::NoFinger, 0, 0, 0, 180));
        }
        for _ in 0..low {
            log.push_touch("10:00:02", &ev(Outcome::BelowFloor, 0, 0, 90, 510));
        }
        log
    }

    #[test]
    fn no_image_ack_picks_the_reason() {
        assert_eq!(Kind::from_event(&ev(Outcome::NoImage, 0x06, 0, 0, 0)), Kind::ImageMessy);
        assert_eq!(Kind::from_event(&ev(Outcome::NoImage, 0x07, 0, 0, 0)), Kind::ImageSmall);
        assert_eq!(Kind::from_event(&ev(Outcome::NoImage, 0x00, 0, 0, 0)), Kind::NoImage);
    }

    #[test]
    fn unmatched_touches_carry_no_slot_or_score() {
        let mut log = DiagLog::new();
        let r = log.push_touch("10:00:00", &ev(Outcome::NoMatch, 0x09, 0, 0, 620)).clone();
        assert_eq!((r.slot, r.score, r.elapsed_ms), (None, None, Some(620)));
        assert!(log.slot_stats().is_empty());
    }

    #[test]
    fn stats_match_the_screenshot_shape() {
        // 19 matched + 2 short + 3 low of 24 = 79%
        let log = log_with(19, 2, 3);
        assert_eq!(log.touches(), 24);
        assert_eq!(log.success_rate(), Some(79));
        assert_eq!(log.average_score(), Some(240));
        assert_eq!(log.average_match_ms(), Some(500));
        assert_eq!(log.failure_counts(), vec![(Kind::BelowFloor, 3), (Kind::NoFinger, 2)]);
        let s = log.slot_stats();
        assert_eq!(s, vec![SlotStat { slot: 0, hits: 22, min: 90, avg: 219, max: 240 }]);
        assert_eq!(log.advice(), Advice::Template);
    }

    #[test]
    fn long_press_is_not_a_touch() {
        let mut log = log_with(1, 0, 0);
        log.push_long_press("10:00:05");
        assert_eq!(log.touches(), 1);
        assert_eq!(log.success_rate(), Some(100));
        assert_eq!(log.records()[0].kind, Kind::LongPress);
    }

    #[test]
    fn advice_thresholds() {
        assert_eq!(DiagLog::new().advice(), Advice::More);
        assert_eq!(log_with(9, 0, 0).advice(), Advice::More);
        assert_eq!(log_with(10, 0, 0).advice(), Advice::Good);
        assert_eq!(log_with(9, 1, 0).advice(), Advice::Good);
        assert_eq!(log_with(6, 3, 1).advice(), Advice::Image);
        // Half and half counts as an image problem, as on macOS.
        assert_eq!(log_with(6, 2, 2).advice(), Advice::Image);
        assert_eq!(log_with(6, 1, 3).advice(), Advice::Template);
    }

    #[test]
    fn keeps_only_the_newest_records() {
        let mut log = DiagLog::new();
        for i in 0..(RECORD_CAP + 20) {
            log.push_touch("10:00:00", &ev(Outcome::Match, 0, 0, i as u16, 1));
        }
        assert_eq!(log.records().len(), RECORD_CAP);
        assert_eq!(log.records()[0].score, Some((RECORD_CAP + 19) as u16));
    }

    #[test]
    fn report_is_oldest_first_and_names_no_fingers() {
        let mut log = DiagLog::new();
        log.push_touch("22:31:40", &ev(Outcome::NoFinger, 0, 0, 0, 182));
        log.push_touch("22:31:42", &ev(Outcome::Match, 0, 1, 238, 503));
        log.push_long_press("22:31:44");
        let report = log.report("app 0.9.5 / firmware 1.9.5 / Fedora Linux 42");
        assert_eq!(
            report,
            "immurok fingerprint test\n\
             app 0.9.5 / firmware 1.9.5 / Fedora Linux 42\n\
             touches 2, matched 1 (50%)\n\
             avg score 238, avg match time 503 ms, score floor 150\n\
             slot 1: hits 1, score min/avg/max 238/238/238\n\
             noFinger: 1\n\
             --\n\
             22:31:40 noFinger 182ms\n\
             22:31:42 match slot=1 score=238 503ms\n\
             22:31:44 longPress"
        );
    }

    #[test]
    fn empty_report_uses_dashes() {
        let report = DiagLog::new().report("h");
        assert!(report.contains("touches 0, matched 0\n"));
        assert!(report.contains("avg score -, avg match time -, score floor 150"));
    }

    #[test]
    fn firmware_gate() {
        assert!(supports_fp_diag("1.9.5"));
        assert!(supports_fp_diag("1.9.5.512"));
        assert!(supports_fp_diag("1.10.0"));
        assert!(!supports_fp_diag("1.9.4.77"));
        assert!(!supports_fp_diag(""));
    }

    #[test]
    fn reads_pretty_name() {
        let body = "NAME=\"Fedora Linux\"\nPRETTY_NAME=\"Fedora Linux 42 (Workstation Edition)\"\nID=fedora\n";
        assert_eq!(os_pretty_name(body).as_deref(), Some("Fedora Linux 42 (Workstation Edition)"));
        assert_eq!(os_pretty_name("ID=x\n"), None);
    }
}
