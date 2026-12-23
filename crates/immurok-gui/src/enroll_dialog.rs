//! Guided enrollment dialog (spec §10).
//!
//! Page "gate": the device may first ask for an already-enrolled finger —
//! same ring as `gate_dialog`. Page "guide": 6- or 9-step capture with the
//! step titles, the macOS illustration (sensor ring over a rounded-rect
//! finger that moves per step, plus a pulsing direction arrow), a progress
//! bar, and an orange flash + shake when
//! the device rejects a frame as too similar (Overlap) — progress does not
//! advance on that. The enrollment itself runs on a worker thread
//! (`run_enrollment`); events arrive over an async channel.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::glib;
use gtk4 as gtk;
use libadwaita as adw;

use immurok_client::enroll_hint::{step_arrow_anchor, step_finger_offset, step_has_arrow, step_hint};
use immurok_client::enroll_session::{run_enrollment_cancellable, Continue, EnrollProgress};
use immurok_client::fp_routing::SaveCancellation;
use immurok_client::fingerprint::{enroll_cancel, SWITCH_SLOT};

use crate::errors::friendly;
use crate::gate_dialog::{CountdownRing, ParentCloseGuard};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnrollOutcome {
    Enrolled,
    Failed,
    Cancelled,
}

const SHAKE_CSS: &str = r#"
@keyframes immurok-shake {
  0%   { transform: translateX(0); }
  25%  { transform: translateX(-8px); }
  50%  { transform: translateX(8px); }
  75%  { transform: translateX(-8px); }
  100% { transform: translateX(0); }
}
.enroll-card { border-radius: 12px; padding: 18px; }
.enroll-card.overlap {
  animation: immurok-shake 300ms ease-in-out;
  background-color: alpha(@warning_color, 0.25);
}
"#;

fn install_css_once() {
    thread_local! { static DONE: Cell<bool> = const { Cell::new(false) }; }
    if DONE.with(|d| d.replace(true)) {
        return;
    }
    let provider = gtk::CssProvider::new();
    provider.load_from_data(SHAKE_CSS);
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

/// Enrollment illustration, same drawing as the macOS EnrollmentSheet:
/// a faint 120 pt disc, the finger as a 60×80 rounded rectangle (radius 30)
/// offset per step, the sensor as a fixed ring drawn over it (diameter =
/// 0.8 × finger width) so you can see which part of the finger lands on
/// it, and a pulsing arrow outside the finger for directional steps.
struct EnrollArt {
    area: gtk::DrawingArea,
    st: Rc<ArtState>,
}

struct ArtState {
    from: Cell<(f64, f64)>,
    to: Cell<(f64, f64)>,
    moved_at: Cell<Instant>,
    arrow: Cell<Option<ArrowAnchor>>,
    flash_until: Cell<Option<Instant>>,
    born: Instant,
}

const ART_SIZE: i32 = 168;
const FINGER_W: f64 = 60.0;
const FINGER_H: f64 = 80.0;
/// Narrower than the finger (like the real sensor under a finger pad), so
/// on the centred step the ring sits fully inside the finger and the
/// rounded finger outline stays readable. (macOS uses height / 1.2, which
/// is wider than the finger and blurs the centred frame.)
const SENSOR_D: f64 = FINGER_W * 0.8;
const MOVE_SECS: f64 = 0.3;
const FLASH: Duration = Duration::from_millis(400);

impl ArtState {
    /// Finger offset right now (ease-in-out between `from` and `to`).
    fn offset(&self) -> (f64, f64) {
        let t = (self.moved_at.get().elapsed().as_secs_f64() / MOVE_SECS).clamp(0.0, 1.0);
        let e = if t < 0.5 { 2.0 * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(2) / 2.0 };
        let (a, b) = (self.from.get(), self.to.get());
        (a.0 + (b.0 - a.0) * e, a.1 + (b.1 - a.1) * e)
    }
}

type Rgb = (f64, f64, f64);
/// Arrow position and unit direction, relative to the centre.
type ArrowAnchor = ((f64, f64), (f64, f64));

struct ArtColors {
    fg: Rgb,
    accent: Rgb,
    warn: Rgb,
}

struct ArtFrame {
    offset: (f64, f64),
    flashing: bool,
    arrow: Option<ArrowAnchor>,
    /// Arrow opacity phase, 0..=1.
    pulse: f64,
}

/// Draw one frame of the illustration centred in `size`. Pure cairo, so a
/// test can render it to PNG without a display.
fn paint_art(cr: &gtk::cairo::Context, size: (f64, f64), col: ArtColors, fr: ArtFrame) {
    let (cx, cy) = (size.0 / 2.0, size.1 / 2.0);
    let tau = std::f64::consts::TAU;
    let f = col.fg;

    // Background disc.
    cr.set_source_rgba(f.0, f.1, f.2, 0.08);
    cr.arc(cx, cy, 60.0, 0.0, tau);
    let _ = cr.fill();

    // Finger.
    let c = if fr.flashing { col.warn } else { col.accent };
    cr.set_source_rgb(c.0, c.1, c.2);
    let (x, y) = (cx + fr.offset.0 - FINGER_W / 2.0, cy + fr.offset.1 - FINGER_H / 2.0);
    let r = FINGER_W / 2.0;
    cr.new_sub_path();
    cr.arc(x + FINGER_W - r, y + r, r, -tau / 4.0, 0.0);
    cr.arc(x + FINGER_W - r, y + FINGER_H - r, r, 0.0, tau / 4.0);
    cr.arc(x + r, y + FINGER_H - r, r, tau / 4.0, tau / 2.0);
    cr.arc(x + r, y + r, r, tau / 2.0, tau * 0.75);
    cr.close_path();
    let _ = cr.fill();

    // Sensor ring, fixed, over the finger.
    cr.set_source_rgba(f.0, f.1, f.2, 0.55);
    cr.set_line_width(2.0);
    cr.arc(cx, cy, SENSOR_D / 2.0, 0.0, tau);
    let _ = cr.stroke();

    // Direction arrow outside the finger.
    if let Some(((px, py), (dx, dy))) = fr.arrow {
        let a = col.accent;
        cr.set_source_rgba(a.0, a.1, a.2, 0.35 + 0.65 * fr.pulse);
        cr.set_line_width(3.5);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.set_line_join(gtk::cairo::LineJoin::Round);
        let (ax, ay) = (cx + px, cy + py);
        let half = 9.0;
        let (tx, ty) = (ax + dx * half, ay + dy * half);
        cr.move_to(ax - dx * half, ay - dy * half);
        cr.line_to(tx, ty);
        // Head: two strokes back from the tip at ±40°.
        let (c40, s40) = (40f64.to_radians().cos(), 40f64.to_radians().sin());
        for sign in [1.0, -1.0] {
            let (hx, hy) = (-dx * c40 - sign * dy * s40, -dy * c40 + sign * dx * s40);
            cr.move_to(tx, ty);
            cr.line_to(tx + hx * 8.0, ty + hy * 8.0);
        }
        let _ = cr.stroke();
    }
}

impl EnrollArt {
    fn new() -> Self {
        let st = Rc::new(ArtState {
            from: Cell::new((0.0, 0.0)),
            to: Cell::new((0.0, 0.0)),
            moved_at: Cell::new(Instant::now()),
            arrow: Cell::new(None),
            flash_until: Cell::new(None),
            born: Instant::now(),
        });
        let area = gtk::DrawingArea::builder()
            .content_width(ART_SIZE)
            .content_height(ART_SIZE)
            .halign(gtk::Align::Center)
            .build();
        let s = st.clone();
        area.set_draw_func(move |area, cr, w, h| {
            #[allow(deprecated)]
            let ctx = area.style_context();
            #[allow(deprecated)]
            let fg = ctx.color();
            #[allow(deprecated)]
            let accent = ctx.lookup_color("accent_color").unwrap_or(gtk::gdk::RGBA::new(0.21, 0.52, 0.89, 1.0));
            #[allow(deprecated)]
            let warn = ctx.lookup_color("warning_color").unwrap_or(gtk::gdk::RGBA::new(0.96, 0.63, 0.14, 1.0));
            let rgb = |c: gtk::gdk::RGBA| (f64::from(c.red()), f64::from(c.green()), f64::from(c.blue()));
            let pulse = (s.born.elapsed().as_secs_f64() / 0.8 * std::f64::consts::PI).sin().abs();
            paint_art(
                cr,
                (w as f64, h as f64),
                ArtColors { fg: rgb(fg), accent: rgb(accent), warn: rgb(warn) },
                ArtFrame {
                    offset: s.offset(),
                    flashing: s.flash_until.get().is_some_and(|t| Instant::now() < t),
                    arrow: s.arrow.get(),
                    pulse,
                },
            );
        });
        // Redraw every frame while mapped: the finger slide, the flash and
        // the arrow pulse are all time-based.
        area.add_tick_callback(|w, _| {
            w.queue_draw();
            glib::ControlFlow::Continue
        });
        Self { area, st }
    }

    fn set_step(&self, step: u8, total: u8) {
        let target = step_finger_offset(step, total);
        if target != self.st.to.get() {
            self.st.from.set(self.st.offset());
            self.st.to.set(target);
            self.st.moved_at.set(Instant::now());
            // A new position: flash so the eye follows the finger (macOS
            // transitionFlash), but not for the very first, centred step.
            if step_has_arrow(step, total) {
                self.flash();
            }
        }
        self.st.arrow.set(step_arrow_anchor(step, total));
    }

    fn flash(&self) {
        self.st.flash_until.set(Some(Instant::now() + FLASH));
    }
}

struct Guide {
    card: gtk::Box,
    step_title: gtk::Label,
    art: EnrollArt,
    progress: gtk::ProgressBar,
    subtext: gtk::Label,
    error: gtk::Label,
}

impl Guide {
    fn build() -> Self {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        card.add_css_class("card");
        card.add_css_class("enroll-card");
        let step_title = gtk::Label::builder().wrap(true).justify(gtk::Justification::Center).build();
        step_title.add_css_class("title-2");
        let art = EnrollArt::new();
        let progress = gtk::ProgressBar::builder().show_text(true).build();
        let subtext = gtk::Label::builder().wrap(true).justify(gtk::Justification::Center).build();
        let error = gtk::Label::builder().wrap(true).visible(false).justify(gtk::Justification::Center).build();
        error.add_css_class("error");
        card.append(&art.area);
        card.append(&step_title);
        card.append(&progress);
        card.append(&subtext);
        card.append(&error);
        Self { card, step_title, art, progress, subtext, error }
    }

    fn set_step(&self, next_step: u8, captured: u8, total: u8) {
        self.step_title.set_text(step_hint(next_step, total));
        self.art.set_step(next_step, total);
        let total = total.max(1);
        self.progress.set_fraction(captured as f64 / total as f64);
        self.progress.set_text(Some(&format!("Captured ({captured}/{total})")));
    }

    /// Orange flash + shake; removing and re-adding the class restarts the
    /// CSS animation.
    fn shake(&self) {
        self.art.flash();
        self.card.remove_css_class("overlap");
        let card = self.card.clone();
        glib::idle_add_local_once(move || {
            card.add_css_class("overlap");
            let card = card.clone();
            glib::timeout_add_local_once(Duration::from_millis(400), move || {
                card.remove_css_class("overlap");
            });
        });
    }
}

/// Run a full enrollment of `slot` in a modal dialog. Resolves when the
/// dialog closes.
pub async fn run(parent: &impl IsA<gtk::Window>, slot: u8) -> EnrollOutcome {
    install_css_once();

    let is_switch = slot == SWITCH_SLOT;
    let window = gtk::Window::builder()
        .transient_for(parent)
        .destroy_with_parent(true)
        .modal(true)
        .resizable(false)
        .title(if is_switch { "Add switch fingerprint" } else { "Add Fingerprint" })
        .default_width(420)
        .build();

    // Not homogeneous: the verify page is much shorter than the guide page
    // and must not be padded to its height.
    let stack = gtk::Stack::builder().vhomogeneous(false).hhomogeneous(true).build();
    stack.set_margin_top(24);
    stack.set_margin_bottom(24);
    stack.set_margin_start(24);
    stack.set_margin_end(24);

    // ── gate page ──
    let gate = gtk::Box::new(gtk::Orientation::Vertical, 12);
    gate.set_valign(gtk::Align::Start);
    let ring = CountdownRing::new();
    // Shown in place of the ring when verification fails on this page.
    let gate_fail_icon = gtk::Image::builder()
        .icon_name("dialog-error-symbolic")
        .pixel_size(56)
        .visible(false)
        .build();
    gate_fail_icon.add_css_class("error");
    let gate_hint = gtk::Label::builder()
        .label("Verify with an enrolled finger")
        .wrap(true)
        .justify(gtk::Justification::Center)
        .build();
    gate.append(&ring.area);
    gate.append(&gate_fail_icon);
    gate.append(&gate_hint);
    stack.add_named(&gate, Some("gate"));

    // ── guide page ──
    let guide = Guide::build();
    let subtitle = gtk::Label::builder()
        .label(if is_switch {
            "This finger will only switch between the two hosts."
        } else {
            "Press the sensor several times, shifting slightly each time."
        })
        .wrap(true)
        .justify(gtk::Justification::Center)
        .build();
    subtitle.add_css_class("dim-label");
    let guide_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    guide_box.append(&subtitle);
    guide_box.append(&guide.card);
    stack.add_named(&guide_box, Some("guide"));

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::Center);
    buttons.set_margin_bottom(18);
    let cancel = gtk::Button::builder().label("Cancel").build();
    let close = gtk::Button::builder().label("Close").visible(false).build();
    close.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&close);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&stack);
    root.append(&buttons);
    window.set_child(Some(&root));
    stack.set_visible_child_name("gate");

    // Closing the main window mid-enrollment must close this dialog and
    // send FP:ENROLL_CANCEL (spec §13); the guard disconnects itself when
    // `run` returns.
    let _parent_close = ParentCloseGuard::new(parent, &window);

    // ── worker ──
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_request = SaveCancellation::default();
    let (tx, rx) = async_channel::unbounded::<EnrollProgress>();
    {
        let flag = cancel_flag.clone();
        let request = cancel_request.clone();
        std::thread::spawn(move || {
            run_enrollment_cancellable(slot, flag.clone(), request, |ev| {
                let _ = tx.send_blocking(ev);
                if flag.load(Ordering::Relaxed) {
                    Continue::Stop
                } else {
                    Continue::Go
                }
            });
        });
    }

    // Cancel = flag for the poll loop + FP:ENROLL_CANCEL right away, which
    // also unblocks a gate wait inside `enroll_start`.
    let user_cancelled = Rc::new(Cell::new(false));
    let finished = Rc::new(Cell::new(false));
    {
        let flag = cancel_flag.clone();
        let request = cancel_request.clone();
        let uc = user_cancelled.clone();
        // A `WeakRef`, not a strong clone: the window strong-owns this
        // button via the widget tree, so a strong `window` clone here would
        // keep the whole dialog alive forever after it closes
        // (`gtk_window_destroy` does not run dispose).
        let w = window.downgrade();
        cancel.connect_clicked(move |_| {
            uc.set(true);
            flag.store(true, Ordering::Relaxed);
            request.cancel();
            std::thread::spawn(enroll_cancel);
            if let Some(w) = w.upgrade() {
                w.close();
            }
        });
    }
    {
        let flag = cancel_flag.clone();
        let request = cancel_request.clone();
        let uc = user_cancelled.clone();
        let fin = finished.clone();
        window.connect_close_request(move |_| {
            if !fin.get() && !uc.get() {
                uc.set(true);
                flag.store(true, Ordering::Relaxed);
                request.cancel();
                std::thread::spawn(enroll_cancel);
            }
            glib::Propagation::Proceed
        });
    }
    {
        // Same weak-ref rationale as the cancel handler above.
        let w = window.downgrade();
        close.connect_clicked(move |_| {
            if let Some(w) = w.upgrade() {
                w.close();
            }
        });
    }

    window.present();

    let mut outcome = EnrollOutcome::Cancelled;
    while let Ok(ev) = rx.recv().await {
        if user_cancelled.get() {
            break;
        }
        match ev {
            EnrollProgress::GateWaiting => {
                stack.set_visible_child_name("gate");
                ring.start();
            }
            EnrollProgress::Started => {
                ring.stop();
                stack.set_visible_child_name("guide");
                guide.set_step(1, 0, 6);
                guide.subtext.set_text("Place your finger on the sensor...");
            }
            EnrollProgress::Step { next_step, captured, total } => {
                guide.set_step(next_step, captured, total);
                if !is_switch {
                    subtitle.set_text(&format!("Press the sensor {total} times, shifting slightly each time."));
                }
                guide.subtext.set_text(if captured == 0 {
                    "Place your finger on the sensor..."
                } else {
                    "Lift your finger, then press again..."
                });
            }
            EnrollProgress::LiftFinger => guide.subtext.set_text("Lift your finger, then press again..."),
            EnrollProgress::Overlap => {
                guide.subtext.set_text("Too similar — shift your finger and press again");
                guide.shake();
            }
            EnrollProgress::ImageSmall => {
                guide.subtext.set_text("Too little contact. Move a bit toward the center and press again");
                guide.shake();
            }
            EnrollProgress::ImageMessy => {
                guide.subtext.set_text("The image is unclear. Dry your finger and press again");
                guide.shake();
            }
            EnrollProgress::Processing => guide.subtext.set_text("Processing..."),
            EnrollProgress::Complete => {
                outcome = EnrollOutcome::Enrolled;
                break;
            }
            EnrollProgress::Failed(reason) => {
                if reason.contains("FP-gate cancelled") {
                    // Our own cancel racing the gate — not a failure.
                    outcome = EnrollOutcome::Cancelled;
                    break;
                }
                outcome = EnrollOutcome::Failed;
                let text = if reason.contains("disconnected") || reason.contains("NOT_CONNECTED") {
                    "Device disconnected before enrollment finished. Reconnect the device and try again.".to_string()
                } else if reason.contains("FP-gate") {
                    friendly(&reason)
                } else {
                    "Enrollment failed. Please try again.".to_string()
                };
                // The session is over: closing the window from here must
                // not send another FP:ENROLL_CANCEL.
                finished.set(true);
                ring.stop();
                if stack.visible_child_name().as_deref() == Some("gate") {
                    // Failed while verifying (e.g. no match after several
                    // touches): say so on the verify page, never reached
                    // the capture steps.
                    ring.area.set_visible(false);
                    gate_fail_icon.set_visible(true);
                    gate_hint.set_text(&text);
                    gate_hint.add_css_class("error");
                } else {
                    guide.error.set_text(&text);
                    guide.error.set_visible(true);
                }
                cancel.set_visible(false);
                close.set_visible(true);
                // Wait for the user to dismiss.
                let (done_tx, done_rx) = async_channel::bounded::<()>(1);
                {
                    let done_tx = done_tx.clone();
                    close.connect_clicked(move |_| {
                        let _ = done_tx.try_send(());
                    });
                }
                window.connect_close_request(move |_| {
                    let _ = done_tx.try_send(());
                    glib::Propagation::Proceed
                });
                let _ = done_rx.recv().await;
                break;
            }
        }
    }
    finished.set(true);
    window.close();
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Renders every step of both flows. Set IMMUROK_ART_PNG_DIR to also
    /// write them out as PNGs for a visual check.
    #[test]
    fn illustration_renders_every_step() {
        let out = std::env::var_os("IMMUROK_ART_PNG_DIR").map(std::path::PathBuf::from);
        for total in [6u8, 9] {
            for step in 1..=total {
                let surf = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, ART_SIZE, ART_SIZE).unwrap();
                {
                    let cr = gtk::cairo::Context::new(&surf).unwrap();
                    cr.set_source_rgb(0.14, 0.14, 0.15);
                    cr.paint().unwrap();
                    paint_art(
                        &cr,
                        (ART_SIZE as f64, ART_SIZE as f64),
                        ArtColors { fg: (1.0, 1.0, 1.0), accent: (0.21, 0.52, 0.89), warn: (0.96, 0.63, 0.14) },
                        ArtFrame {
                            offset: step_finger_offset(step, total),
                            flashing: false,
                            arrow: step_arrow_anchor(step, total),
                            pulse: 1.0,
                        },
                    );
                }
                if let Some(dir) = &out {
                    // PPM (no png feature in our cairo build); convert outside.
                    let stride = surf.stride() as usize;
                    let data = surf.take_data().unwrap();
                    let mut ppm = format!("P6\n{ART_SIZE} {ART_SIZE}\n255\n").into_bytes();
                    for y in 0..ART_SIZE as usize {
                        for x in 0..ART_SIZE as usize {
                            let p = &data[y * stride + x * 4..][..4]; // BGRA, little-endian
                            ppm.extend_from_slice(&[p[2], p[1], p[0]]);
                        }
                    }
                    std::fs::write(dir.join(format!("enroll-{total}-{step}.ppm")), ppm).unwrap();
                }
            }
        }
    }
}
