//! 登记角度引导：步骤文案 + 方向箭头。CLI、TUI 与 GUI 共享单一真相。
//! `step` 为用户下一步应按压的帧序号（1..=total），即 daemon `current + 1`；
//! `total` 取自固件状态帧 byte[3]（daemon `FP:STATUS` 的第 3 段）。
//!
//! 固件 mode-1 广覆盖：每帧必须按压**不同**区域，连续按同一位置会被传感器
//! 以 0x28 拒绝；最后一帧固件切回模式 0，固定是「回正中」。
//!
//! - total = 6（固件默认，旧固件只会给 6）：与 macOS
//!   `enrollTitleKeyForStep` / `enrollOffsetForStep` 一致：
//!   正中 → 左 → 右 → 指尖 → 手腕 → 回正中。
//! - total = 9（daemon 请求的 `ENROLL_CAPTURES_EXTENDED`，firmware issue #2）：
//!   前 5 步相同，再加左侧边 → 右侧边 → 只用指尖，最后回正中。
//!   与固件 `fingerprint.h` 里建议的 9 步顺序一致。

/// 引导文案，mirrors the macOS `enroll.step.*` English strings for the
/// 6-step sequence.
pub fn step_hint(step: u8, total: u8) -> &'static str {
    if step == 0 || step > total {
        return "Hold steady";
    }
    if step == total && step > 1 {
        return "Back to center, press once more";
    }
    match step {
        1 => "Press finger pad on center",
        2 => "Tilt slightly left 5–10°",
        3 => "Tilt slightly right 5–10°",
        4 => "Shift slightly toward fingertip",
        5 => "Shift slightly toward wrist",
        6 => "Roll onto the left edge of your finger",
        7 => "Roll onto the right edge of your finger",
        8 => "Press with just the fingertip",
        _ => "Press a part of the finger not covered yet",
    }
}

/// 与 step_hint 对应的方向符号（"·" = 不显示箭头）。
pub fn step_arrow(step: u8, total: u8) -> &'static str {
    if step == 0 || step >= total {
        return "·";
    }
    match step {
        2 => "←",
        3 => "→",
        4 => "↑",
        5 => "↓",
        6 => "↶",
        7 => "↷",
        8 => "↑",
        _ => "·",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_six_step_sequence_unchanged() {
        assert_eq!(step_hint(1, 6), "Press finger pad on center");
        assert_eq!(step_hint(2, 6), "Tilt slightly left 5–10°");
        assert_eq!(step_hint(5, 6), "Shift slightly toward wrist");
        assert_eq!(step_hint(6, 6), "Back to center, press once more");
        assert_eq!(step_arrow(1, 6), "·");
        assert_eq!(step_arrow(2, 6), "←");
        assert_eq!(step_arrow(3, 6), "→");
        assert_eq!(step_arrow(4, 6), "↑");
        assert_eq!(step_arrow(5, 6), "↓");
        assert_eq!(step_arrow(6, 6), "·");
    }

    #[test]
    fn extended_nine_step_sequence() {
        for s in 1..=5 {
            assert_eq!(step_hint(s, 9), step_hint(s, 6), "step {s} same as default");
            assert_eq!(step_arrow(s, 9), step_arrow(s, 6), "arrow {s} same as default");
        }
        assert_eq!(step_hint(6, 9), "Roll onto the left edge of your finger");
        assert_eq!(step_hint(7, 9), "Roll onto the right edge of your finger");
        assert_eq!(step_hint(8, 9), "Press with just the fingertip");
        assert_eq!(step_hint(9, 9), "Back to center, press once more");
        assert_eq!(step_arrow(6, 9), "↶");
        assert_eq!(step_arrow(7, 9), "↷");
        assert_eq!(step_arrow(8, 9), "↑");
        assert_eq!(step_arrow(9, 9), "·");
    }

    #[test]
    fn last_step_is_always_back_to_center() {
        for total in 6..=12 {
            assert_eq!(step_hint(total, total), "Back to center, press once more");
            assert_eq!(step_arrow(total, total), "·");
        }
        // Counts beyond the suggested 9 fall back to a generic prompt.
        assert_eq!(step_hint(10, 12), "Press a part of the finger not covered yet");
    }

    #[test]
    fn hints_cover_boundaries() {
        assert_eq!(step_hint(0, 6), "Hold steady");
        assert_eq!(step_hint(7, 6), "Hold steady");
        assert_eq!(step_arrow(0, 6), "·");
        assert_eq!(step_arrow(99, 6), "·");
    }
}
