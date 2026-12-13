//! 登记角度引导：步骤文案 + 方向箭头。CLI、TUI、GUI 共享单一真相。
//! `step` 为用户下一步应按压的帧序号（从 1 数），即 daemon `current + 1`；
//! `total` 是设备在进度通知里报的总次数，用来选哪一套引导。
//!
//! 每帧必须按压**不同**区域（模组 mode 1），连续按同一位置会被传感器以
//! 0x28 拒绝。步骤与 macOS `enrollTitleKeyForStep` / `enrollOffsetForStep`
//! 保持一致：
//!   - 固件 1.9.6 起 9 次：正中 → 左 → 右 → 指尖 → 手腕 → 左上 → 右下 →
//!     右上 → 左下。围着平时落指位置的一圈，不采指腹边缘。
//!   - 旧固件 6 次：正中 → 左 → 右 → 指尖 → 手腕 → 回正中。

/// 9 次流程的总次数（固件 FP_ENROLL_STEPS）。
const NINE: u8 = 9;

/// 引导文案。左右两步是平移 2–5 mm，不是倾斜手指。
pub fn step_hint(step: u8, total: u8) -> &'static str {
    match (step, total >= NINE) {
        (1, _) => "Press finger pad on center",
        (2, _) => "Shift slightly left 2–5 mm",
        (3, _) => "Shift slightly right 2–5 mm",
        (4, _) => "Shift slightly toward fingertip",
        (5, _) => "Shift slightly toward wrist",
        (6, false) => "Back to center, press once more",
        (6, true) => "Shift slightly toward fingertip and left",
        (7, true) => "Shift slightly toward wrist and right",
        (8, true) => "Shift slightly toward fingertip and right",
        (9, true) => "Shift slightly toward wrist and left",
        _ => "Hold steady",
    }
}

/// 与 step_hint 对应的方向符号。正中的步骤是 "·"。
pub fn step_arrow(step: u8, total: u8) -> &'static str {
    match (step, total >= NINE) {
        (2, _) => "←",
        (3, _) => "→",
        (4, _) => "↑",
        (5, _) => "↓",
        (6, true) => "↖",
        (7, true) => "↘",
        (8, true) => "↗",
        (9, true) => "↙",
        _ => "·",
    }
}

/// 这一步要不要显示方向符号。
pub fn step_has_arrow(step: u8, total: u8) -> bool {
    step_arrow(step, total) != "·"
}

/// 示意图里手指圆角矩形相对传感器中心的偏移（逻辑像素，y 向下），
/// 与 macOS `enrollOffsetForStep` 相同：上下左右 16，斜向 (±12, ±12)。
/// 正中的步骤是 (0, 0)。
pub fn step_finger_offset(step: u8, total: u8) -> (f64, f64) {
    match step_arrow(step, total) {
        "←" => (-16.0, 0.0),
        "→" => (16.0, 0.0),
        "↑" => (0.0, -16.0),
        "↓" => (0.0, 16.0),
        "↖" => (-12.0, -12.0),
        "↘" => (12.0, 12.0),
        "↗" => (12.0, -12.0),
        "↙" => (-12.0, 12.0),
        _ => (0.0, 0.0),
    }
}

/// 方向箭头在示意图里的位置（相对中心，画在手指外侧）和单位方向向量，
/// 位置与 macOS `enrollArrowOffsetForStep` 相同。正中的步骤没有箭头。
pub fn step_arrow_anchor(step: u8, total: u8) -> Option<((f64, f64), (f64, f64))> {
    const D: f64 = std::f64::consts::FRAC_1_SQRT_2;
    let (pos, dir) = match step_arrow(step, total) {
        "←" => ((-55.0, 0.0), (-1.0, 0.0)),
        "→" => ((55.0, 0.0), (1.0, 0.0)),
        "↑" => ((0.0, -55.0), (0.0, -1.0)),
        "↓" => ((0.0, 55.0), (0.0, 1.0)),
        "↖" => ((-44.0, -48.0), (-D, -D)),
        "↘" => ((44.0, 48.0), (D, D)),
        "↗" => ((44.0, -48.0), (D, -D)),
        "↙" => ((-44.0, 48.0), (-D, D)),
        _ => return None,
    };
    Some((pos, dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_match_phases() {
        assert_eq!(step_arrow(1, 6), "·");
        assert_eq!(step_arrow(2, 6), "←");
        assert_eq!(step_arrow(3, 6), "→");
        assert_eq!(step_arrow(4, 6), "↑");
        assert_eq!(step_arrow(5, 6), "↓");
        assert_eq!(step_arrow(6, 6), "·");
        assert_eq!(step_arrow(99, 6), "·");
    }

    #[test]
    fn hints_cover_boundaries() {
        assert_eq!(step_hint(1, 6), "Press finger pad on center");
        assert_eq!(step_hint(2, 6), "Shift slightly left 2–5 mm");
        assert_eq!(step_hint(6, 6), "Back to center, press once more");
        assert_eq!(step_hint(0, 6), "Hold steady");
        assert_eq!(step_hint(7, 6), "Hold steady");
    }

    #[test]
    fn nine_step_flow_ends_with_four_diagonals() {
        for step in 1..=5 {
            assert_eq!(step_hint(step, 9), step_hint(step, 6));
            assert_eq!(step_arrow(step, 9), step_arrow(step, 6));
        }
        assert_eq!(step_arrow(6, 9), "↖");
        assert_eq!(step_arrow(7, 9), "↘");
        assert_eq!(step_arrow(8, 9), "↗");
        assert_eq!(step_arrow(9, 9), "↙");
        // 每一步都换位置，没有「回正中」。
        for step in 2..=9 {
            assert!(step_has_arrow(step, 9), "step {step}");
        }
        assert!(!step_has_arrow(1, 9));
        assert_eq!(step_hint(10, 9), "Hold steady");
    }

    #[test]
    fn illustration_geometry_follows_arrows() {
        assert_eq!(step_finger_offset(1, 9), (0.0, 0.0));
        assert_eq!(step_finger_offset(2, 9), (-16.0, 0.0));
        assert_eq!(step_finger_offset(4, 6), (0.0, -16.0));
        assert_eq!(step_finger_offset(6, 6), (0.0, 0.0));
        assert_eq!(step_finger_offset(6, 9), (-12.0, -12.0));
        assert_eq!(step_finger_offset(9, 9), (-12.0, 12.0));
        assert!(step_arrow_anchor(1, 9).is_none());
        assert!(step_arrow_anchor(6, 6).is_none());
        // 箭头总在手指偏移的同一侧，方向与偏移同号。
        for step in 2..=9 {
            let (fx, fy) = step_finger_offset(step, 9);
            let ((px, py), (dx, dy)) = step_arrow_anchor(step, 9).unwrap();
            assert!(px * fx >= 0.0 && py * fy >= 0.0, "step {step}");
            assert!(fx * dx >= 0.0 && fy * dy >= 0.0, "step {step}");
            assert!(((dx * dx + dy * dy) - 1.0).abs() < 1e-9);
        }
    }
}
