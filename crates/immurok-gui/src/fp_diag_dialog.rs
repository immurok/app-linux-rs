//! Fingerprint Test window (firmware 1.9.5+), the Linux twin of the macOS
//! app's `FingerprintDiagSheet`.
//!
//! While it is open the device sits in diagnostic mode: every touch is
//! reported with its outcome, matched slot, score and time instead of
//! unlocking anything, and a long press is shown here instead of locking
//! the screen. The window counts the success rate and breaks failures down
//! by reason, which tells a poor capture apart from a poor template.
//!
//! The mode lives exactly as long as the `SUBSCRIBE:FP_DIAG` socket: closing
//! the window closes the socket and the daemon switches the mode off.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;
use gtk4 as gtk;
use libadwaita as adw;

use immurok_client::fp_diag::{os_pretty_name, DiagLog, Record, Tone, RECORD_CAP, SCORE_FLOOR, SCORE_SCALE};
use immurok_client::open_fp_diag_stream;
use immurok_common::fp_diag::{DiagMsg, DiagState};

use crate::gate_dialog::ParentCloseGuard;
use crate::pages::run_blocking;

type Rgb = (f64, f64, f64);
const GREEN: Rgb = (0.20, 0.82, 0.48);
const BLUE: Rgb = (0.21, 0.52, 0.89);
const RED: Rgb = (0.88, 0.11, 0.14);
const ORANGE: Rgb = (1.0, 0.47, 0.0);
const WHITE: Rgb = (1.0, 1.0, 1.0);
const GREY: Rgb = (0.5, 0.5, 0.5);

fn tone_rgb(tone: Tone) -> Rgb {
    match tone {
        Tone::Good => GREEN,
        Tone::Bad => RED,
        Tone::Warn => ORANGE,
        Tone::Dim => GREY,
    }
}

// ── small drawing pieces ────────────────────────────────────────────────

fn capsule(cr: &gtk::cairo::Context, x: f64, y: f64, w: f64, h: f64) {
    let r = (h / 2.0).min(w / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, std::f64::consts::FRAC_PI_2);
    cr.arc(x + r, y + r, r, std::f64::consts::FRAC_PI_2, 3.0 * std::f64::consts::FRAC_PI_2);
    cr.close_path();
}

fn area(w: i32, h: i32) -> gtk::DrawingArea {
    gtk::DrawingArea::builder().content_width(w).content_height(h).valign(gtk::Align::Center).build()
}

/// Filled status dot.
fn dot(rgb: Rgb) -> gtk::DrawingArea {
    let a = area(7, 7);
    a.set_draw_func(move |_, cr, w, h| {
        cr.set_source_rgb(rgb.0, rgb.1, rgb.2);
        cr.arc(w as f64 / 2.0, h as f64 / 2.0, w.min(h) as f64 / 2.0, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    });
    a
}

/// Finger marker in the LED legend: hollow = lifted, filled = held down.
fn finger_mark(filled: bool) -> gtk::DrawingArea {
    let a = area(8, 8);
    a.set_draw_func(move |_, cr, w, h| {
        cr.set_source_rgba(GREY.0, GREY.1, GREY.2, 0.9);
        let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
        if filled {
            cr.arc(cx, cy, 4.0, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        } else {
            cr.set_line_width(1.0);
            cr.arc(cx, cy, 3.5, 0.0, std::f64::consts::TAU);
            let _ = cr.stroke();
        }
    });
    a
}

/// The device's light bar, drawn long and flat like the real one.
fn led(rgb: Rgb) -> gtk::DrawingArea {
    let a = area(18, 7);
    a.set_draw_func(move |_, cr, w, h| {
        let (w, h) = (w as f64, h as f64);
        capsule(cr, 1.0, 1.0, w - 2.0, h - 2.0);
        cr.set_source_rgb(rgb.0, rgb.1, rgb.2);
        let _ = cr.fill_preserve();
        // The white light needs an outline to show on a light background.
        cr.set_source_rgba(GREY.0, GREY.1, GREY.2, 0.5);
        cr.set_line_width(0.5);
        let _ = cr.stroke();
    });
    a
}

/// Score bar; the tick marks the firmware's pass score.
fn score_bar(score: u16) -> gtk::DrawingArea {
    let a = area(60, 5);
    a.set_hexpand(true);
    a.set_draw_func(move |_, cr, w, h| {
        let (w, h) = (w as f64, h as f64);
        let scale = SCORE_SCALE as f64;
        capsule(cr, 0.0, 0.0, w, h);
        cr.set_source_rgba(GREY.0, GREY.1, GREY.2, 0.2);
        let _ = cr.fill();
        let fill = ((score as f64 / scale).min(1.0) * w).max(h);
        let rgb = if score >= SCORE_FLOOR { GREEN } else { RED };
        capsule(cr, 0.0, 0.0, fill, h);
        cr.set_source_rgb(rgb.0, rgb.1, rgb.2);
        let _ = cr.fill();
        let floor_x = (SCORE_FLOOR as f64 / scale * w).round();
        cr.set_source_rgba(GREY.0, GREY.1, GREY.2, 0.9);
        cr.rectangle(floor_x, 0.0, 1.0, h);
        let _ = cr.fill();
    });
    a
}

// ── small widget pieces ─────────────────────────────────────────────────

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::builder().label(text).xalign(0.0).build();
    for c in classes {
        l.add_css_class(c);
    }
    l
}

fn caption(text: &str) -> gtk::Label {
    label(text, &["caption", "dim-label"])
}

/// A fixed-width, single-line cell in a log row.
fn cell(text: &str, width: i32, xalign: f32, dim: bool) -> gtk::Label {
    let l = label(text, &["caption", "numeric"]);
    if dim {
        l.add_css_class("dim-label");
    }
    l.set_xalign(xalign);
    l.set_width_request(width);
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    l
}

/// Rounded background box with 10 px of padding around `child`.
fn card(child: &impl IsA<gtk::Widget>) -> gtk::Box {
    let c = gtk::Box::new(gtk::Orientation::Vertical, 0);
    c.add_css_class("card");
    child.set_margin_top(10);
    child.set_margin_bottom(10);
    child.set_margin_start(10);
    child.set_margin_end(10);
    c.append(child);
    c
}

/// Captioned card.
fn panel(title: &str, body: &impl IsA<gtk::Widget>) -> gtk::Box {
    let p = gtk::Box::new(gtk::Orientation::Vertical, 6);
    p.append(&caption(title));
    p.append(&card(body));
    p
}

fn stat_tile(title: &str) -> (gtk::Box, gtk::Label) {
    let inner = gtk::Box::new(gtk::Orientation::Vertical, 2);
    inner.append(&caption(title));
    let value = label("-", &["title-2", "numeric"]);
    inner.append(&value);
    (card(&inner), value)
}

fn clear_children(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

/// What the device's light does during a touch, so each log line can be
/// read against it: green (scan) → blue (matching), then either lift →
/// blue (success) / red (failed), or keep holding → white (lock).
fn led_legend() -> gtk::Box {
    let item = |rgb: Rgb, text: &str| {
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        b.append(&led(rgb));
        b.append(&caption(text));
        b
    };
    let arrow = || caption("→");
    // Both finger labels share a width so the arrows after them line up.
    let finger_width = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
    let finger = |filled: bool, text: &str| {
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        b.append(&finger_mark(filled));
        b.append(&caption(text));
        finger_width.add_widget(&b);
        b
    };

    let lift = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    lift.append(&finger(false, "Lift"));
    lift.append(&arrow());
    lift.append(&item(BLUE, "Success"));
    lift.append(&caption("/"));
    lift.append(&item(RED, "Failed"));
    let hold = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    hold.append(&finger(true, "Hold"));
    hold.append(&arrow());
    hold.append(&item(WHITE, "Lock"));
    let branches = gtk::Box::new(gtk::Orientation::Vertical, 3);
    branches.append(&lift);
    branches.append(&hold);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    row.append(&item(GREEN, "Scan"));
    row.append(&arrow());
    row.append(&item(BLUE, "Matching"));
    row.append(&arrow());
    row.append(&branches);
    row
}

// ── the window ──────────────────────────────────────────────────────────

struct Ui {
    notice: gtk::Label,
    touches: gtk::Label,
    rate: gtk::Label,
    score: gtk::Label,
    time: gtk::Label,
    advice: gtk::Label,
    slots: gtk::Box,
    failures: gtk::Box,
    rows: gtk::Box,
    rows_empty: gtk::Label,
    clear: gtk::Button,
    copy: gtk::Button,
    log: RefCell<DiagLog>,
    row_count: Cell<usize>,
    slot_name: Box<dyn Fn(u8) -> String>,
    /// `app … / firmware … / <os>` line of the report.
    report_header: String,
}

impl Ui {
    fn set_notice(&self, text: Option<&str>) {
        self.notice.set_visible(text.is_some());
        if let Some(t) = text {
            self.notice.set_text(t);
        }
    }

    fn handle(&self, msg: DiagMsg) {
        let now = glib::DateTime::now_local()
            .ok()
            .and_then(|d| d.format("%H:%M:%S").ok())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let record = match msg {
            DiagMsg::State(s) => {
                self.set_notice(match s {
                    DiagState::Running => None,
                    DiagState::Unsupported => Some("Requires firmware 1.9.5 or later."),
                    DiagState::Disconnected => Some("Device not connected"),
                });
                return;
            }
            DiagMsg::Touch(e) => self.log.borrow_mut().push_touch(&now, &e).clone(),
            DiagMsg::LongPress => self.log.borrow_mut().push_long_press(&now).clone(),
        };
        self.rows.prepend(&self.record_row(&record));
        if self.row_count.get() >= RECORD_CAP {
            if let Some(last) = self.rows.last_child() {
                self.rows.remove(&last);
            }
        } else {
            self.row_count.set(self.row_count.get() + 1);
        }
        self.refresh();
    }

    fn clear_log(&self) {
        self.log.borrow_mut().clear();
        clear_children(&self.rows);
        self.row_count.set(0);
        self.refresh();
    }

    fn record_row(&self, r: &Record) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.append(&cell(&r.time, 58, 0.0, true));
        row.append(&dot(tone_rgb(r.kind.tone())));
        row.append(&cell(r.kind.title(), 170, 0.0, r.kind.tone() == Tone::Dim));
        let name = r.slot.map(|s| (self.slot_name)(s)).unwrap_or_default();
        row.append(&cell(&name, 110, 0.0, false));
        match r.score {
            Some(score) => {
                row.append(&score_bar(score));
                row.append(&cell(&score.to_string(), 34, 1.0, false));
            }
            None => {
                let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                spacer.set_hexpand(true);
                row.append(&spacer);
            }
        }
        let ms = r.elapsed_ms.map(|m| format!("{m} ms")).unwrap_or_default();
        row.append(&cell(&ms, 62, 1.0, true));
        row
    }

    /// Recompute everything that is derived from the log.
    fn refresh(&self) {
        let log = self.log.borrow();
        let dash = || "-".to_string();

        self.touches.set_text(&log.touches().to_string());
        let rate = log.success_rate();
        self.rate.set_text(&rate.map(|r| format!("{r}%")).unwrap_or_else(dash));
        for c in ["success", "warning", "error"] {
            self.rate.remove_css_class(c);
        }
        // Too few touches to judge: leave the figure uncoloured.
        if let Some(r) = rate.filter(|_| log.touches() >= 5) {
            self.rate.add_css_class(if r >= 90 {
                "success"
            } else if r >= 70 {
                "warning"
            } else {
                "error"
            });
        }
        self.score.set_text(&log.average_score().map(|s| s.to_string()).unwrap_or_else(dash));
        self.time.set_text(&log.average_match_ms().map(|m| format!("{m} ms")).unwrap_or_else(dash));
        self.advice.set_text(log.advice().text());

        clear_children(&self.slots);
        let stats = log.slot_stats();
        if stats.is_empty() {
            self.slots.append(&label("No matches yet", &["dim-label"]));
        }
        for s in stats {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let name = label(&(self.slot_name)(s.slot), &[]);
            name.set_hexpand(true);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            row.append(&name);
            row.append(&label(&format!("{} hits", s.hits), &["dim-label", "numeric"]));
            let spread = label(&format!("{} / {} / {}", s.min, s.avg, s.max), &["numeric"]);
            if s.min < SCORE_FLOOR {
                spread.add_css_class("error");
            }
            row.append(&spread);
            self.slots.append(&row);
        }

        clear_children(&self.failures);
        let failures = log.failure_counts();
        if failures.is_empty() {
            self.failures.append(&label("No failures yet", &["dim-label"]));
        }
        for (kind, count) in failures {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.append(&dot(tone_rgb(kind.tone())));
            let title = label(kind.title(), &[]);
            title.set_hexpand(true);
            title.set_ellipsize(gtk::pango::EllipsizeMode::End);
            row.append(&title);
            row.append(&label(&count.to_string(), &["numeric"]));
            self.failures.append(&row);
        }

        let empty = log.is_empty();
        self.rows_empty.set_visible(empty);
        self.rows.set_visible(!empty);
        self.clear.set_sensitive(!empty);
        self.copy.set_sensitive(!empty);
    }
}

/// Whether the device firmware reports touch outcomes at all. Older
/// firmware gets the plain one-touch test instead of this window.
pub fn supported(device_version: &str) -> bool {
    immurok_client::fp_diag::supports_fp_diag(device_version)
}

/// Show the window and resolve when it is closed. `slot_name` maps a slot to
/// the name the user gave that finger; it is used on screen only, never in
/// the report.
pub async fn run(parent: &impl IsA<gtk::Window>, firmware: &str, slot_name: impl Fn(u8) -> String + 'static) {
    let window = gtk::Window::builder()
        .transient_for(parent)
        .destroy_with_parent(true)
        .modal(true)
        .resizable(false)
        .title("Fingerprint Test")
        .build();
    let _parent_close = ParentCloseGuard::new(parent, &window);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 14);
    root.set_margin_top(20);
    root.set_margin_bottom(20);
    root.set_margin_start(20);
    root.set_margin_end(20);
    root.set_width_request(620);

    let heading = gtk::Box::new(gtk::Orientation::Vertical, 4);
    heading.append(&label("Fingerprint Test", &["heading"]));
    let subtitle = label(
        "Touch the sensor a few times the way you normally do. Touches here are for testing only: nothing unlocks, and a long press will not lock the screen.",
        &["dim-label"],
    );
    subtitle.set_wrap(true);
    subtitle.set_max_width_chars(60);
    heading.append(&subtitle);
    root.append(&heading);

    let legend = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    legend.append(&caption("LED sequence"));
    legend.append(&led_legend());
    root.append(&legend);

    let notice = label("", &["warning"]);
    notice.set_wrap(true);
    notice.set_max_width_chars(60);
    notice.set_visible(false);
    root.append(&notice);

    let tiles = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    tiles.set_homogeneous(true);
    let (touches_tile, touches) = stat_tile("Touches");
    let (rate_tile, rate) = stat_tile("Success rate");
    let (score_tile, score) = stat_tile("Avg score");
    let (time_tile, time) = stat_tile("Avg time");
    for t in [&touches_tile, &rate_tile, &score_tile, &time_tile] {
        tiles.append(t);
    }
    root.append(&tiles);

    let advice = label("", &[]);
    advice.set_wrap(true);
    advice.set_max_width_chars(60);
    root.append(&card(&advice));

    let columns = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    columns.set_homogeneous(true);
    let slots = gtk::Box::new(gtk::Orientation::Vertical, 5);
    let failures = gtk::Box::new(gtk::Orientation::Vertical, 5);
    let slots_panel = panel(&format!("Score by finger: min / avg / max ({SCORE_FLOOR} or higher passes)"), &slots);
    slots_panel.set_valign(gtk::Align::Start);
    let failures_panel = panel("Failure reasons", &failures);
    failures_panel.set_valign(gtk::Align::Start);
    columns.append(&slots_panel);
    columns.append(&failures_panel);
    root.append(&columns);

    let rows = gtk::Box::new(gtk::Orientation::Vertical, 5);
    let rows_empty = label("Waiting for a touch...", &["dim-label"]);
    rows_empty.set_valign(gtk::Align::Start);
    let log_body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    log_body.append(&rows_empty);
    log_body.append(&rows);
    // Keep the rows clear of the overlay scrollbar.
    log_body.set_margin_end(10);
    let scroller = gtk::ScrolledWindow::builder()
        .child(&log_body)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(170)
        .max_content_height(170)
        .build();
    root.append(&panel("Touch log", &scroller));

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let clear = gtk::Button::with_label("Clear");
    let copy = gtk::Button::with_label("Copy Report");
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let done = gtk::Button::with_label("Done");
    done.add_css_class("suggested-action");
    buttons.append(&clear);
    buttons.append(&copy);
    buttons.append(&spacer);
    buttons.append(&done);
    root.append(&buttons);

    window.set_child(Some(&root));
    window.set_default_widget(Some(&done));

    let os = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|body| os_pretty_name(&body))
        .unwrap_or_else(|| "Linux".to_string());
    let firmware = if firmware.is_empty() { "?" } else { firmware };
    let ui = Rc::new(Ui {
        notice,
        touches,
        rate,
        score,
        time,
        advice,
        slots,
        failures,
        rows,
        rows_empty,
        clear,
        copy,
        log: RefCell::new(DiagLog::new()),
        row_count: Cell::new(0),
        slot_name: Box::new(slot_name),
        report_header: format!("app {} / firmware {} / {}", env!("CARGO_PKG_VERSION"), firmware, os),
    });
    ui.refresh();

    // Handlers hold the Ui weakly: the window owns these buttons, and `ui`
    // is dropped when this function returns.
    let weak = Rc::downgrade(&ui);
    ui.clear.connect_clicked(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.clear_log();
        }
    });
    let weak = Rc::downgrade(&ui);
    ui.copy.connect_clicked(move |button| {
        let Some(ui) = weak.upgrade() else { return };
        button.clipboard().set_text(&ui.log.borrow().report(&ui.report_header));
        button.set_label("Copied");
        let button = button.downgrade();
        glib::timeout_add_local_once(Duration::from_millis(1500), move || {
            if let Some(b) = button.upgrade() {
                b.set_label("Copy Report");
            }
        });
    });
    let w = window.downgrade();
    done.connect_clicked(move |_| {
        if let Some(w) = w.upgrade() {
            w.close();
        }
    });

    // Closing the socket is what ends diagnostic mode, so it happens on
    // every way out of the window (Done, Alt+F4, parent closing).
    let stream: Rc<RefCell<Option<UnixStream>>> = Rc::new(RefCell::new(None));
    let closed = Rc::new(Cell::new(false));
    let (closed_tx, closed_rx) = async_channel::bounded::<()>(1);
    let (s, c) = (stream.clone(), closed.clone());
    window.connect_close_request(move |_| {
        c.set(true);
        if let Some(s) = s.borrow_mut().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        let _ = closed_tx.try_send(());
        glib::Propagation::Proceed
    });

    window.present();

    let weak = Rc::downgrade(&ui);
    let c = closed.clone();
    glib::spawn_future_local(async move {
        let opened = run_blocking(open_fp_diag_stream).await;
        if c.get() {
            return; // closed while connecting; dropping `opened` hangs up
        }
        let Some(ui) = weak.upgrade() else { return };
        let (sock, reader) = match opened.and_then(|r| r.ok()).and_then(|s| Some((s.try_clone().ok()?, s))) {
            Some(pair) => pair,
            None => {
                ui.set_notice(Some("Cannot reach immurok-daemon. Is it running?"));
                return;
            }
        };
        *stream.borrow_mut() = Some(sock);
        drop(ui);

        let (tx, rx) = async_channel::unbounded::<String>();
        std::thread::spawn(move || {
            for line in BufReader::new(reader).lines() {
                let Ok(l) = line else { break };
                if tx.send_blocking(l).is_err() {
                    break;
                }
            }
        });
        while let Ok(line) = rx.recv().await {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(msg) = DiagMsg::from_line(&line) {
                ui.handle(msg);
            }
        }
        // The daemon hung up on us: it restarted, or it predates this
        // stream and answered with an error line.
        if !c.get() {
            if let Some(ui) = weak.upgrade() {
                ui.set_notice(Some(
                    "The daemon closed the test stream. Update or restart immurok-daemon, then reopen this window.",
                ));
            }
        }
    });

    let _ = closed_rx.recv().await;
}
