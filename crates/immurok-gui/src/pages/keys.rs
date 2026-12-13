//! Keys page: SSH / OTP / API entries from the daemon cache, one collapsible
//! row per category (collapsed by default).
//!
//! Secrets are shown briefly and nowhere else — the TUI's `SecretMessage`
//! rule. An OTP code is shown inline on its row with a countdown ring and a
//! Copy button (the row's other buttons hide meanwhile); it is cleared when
//! its 30 s TOTP period ends, on reload, or when the page is switched away
//! (`clear_codes`). An API value is never shown: Copy puts it on the
//! clipboard and clears it after 30 s if it is still there. Delete goes through
//! the device's fingerprint gate, so the button shows a "touch" hint while
//! waiting.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use adw::prelude::*;
use gtk::glib;
use gtk4 as gtk;
use libadwaita as adw;

use immurok_client::keys::{
    capacity, delete_key, get_api, get_otp, list_keys, ssh_fingerprint, ssh_public_key_line, KeyCategory, KeyEntry,
};

use super::{confirm, run_blocking};

/// Whether a connection-state update means the daemon's key cache may have
/// changed behind the page's back, so the rows must be re-read.
///
/// Every transition counts, in both directions. Connecting is when the
/// daemon syncs the cache off the device (`sync_ssh_keys`), so the entries
/// on screen are whatever the *previous* device left behind until that
/// lands. Disconnecting is the tail of an unpair — the device reboots and
/// drops the link right after the daemon purged the cache — so the rows are
/// stale there too. `None` is the first update after construction, which
/// already loaded once.
fn cache_may_have_changed(previous: Option<bool>, now: bool) -> bool {
    matches!(previous, Some(p) if p != now)
}

/// Every toast on this page hides after this many seconds.
const TOAST_SECS: u32 = 2;

/// TOTP period the device computes codes for.
const OTP_PERIOD_SECS: f64 = 30.0;
/// The countdown ring turns red for the last few seconds, like macOS.
const OTP_URGENT_SECS: f64 = 5.0;

/// Seconds left in the TOTP period at `unix_secs`, in `(0, 30]`.
fn otp_remaining(unix_secs: f64) -> f64 {
    OTP_PERIOD_SECS - unix_secs.rem_euclid(OTP_PERIOD_SECS)
}

fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Countdown ring for a shown OTP code: the arc is the part of the current
/// TOTP period that is left, green, red in the last 5 s.
fn otp_ring() -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .content_width(20)
        .content_height(20)
        .valign(gtk::Align::Center)
        .tooltip_text("Time left for this code")
        .build();
    area.set_draw_func(|area, cr, w, h| {
        #[allow(deprecated)]
        let ctx = area.style_context();
        #[allow(deprecated)]
        let fg = ctx.color();
        let rem = otp_remaining(unix_now());
        #[allow(deprecated)]
        let arc = if rem <= OTP_URGENT_SECS {
            ctx.lookup_color("error_color").unwrap_or(gtk::gdk::RGBA::new(0.88, 0.11, 0.14, 1.0))
        } else {
            ctx.lookup_color("success_color").unwrap_or(gtk::gdk::RGBA::new(0.18, 0.76, 0.49, 1.0))
        };
        let (cx, cy) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
        let r = cx.min(cy) - 2.0;
        let top = -std::f64::consts::FRAC_PI_2;
        cr.set_line_width(2.5);
        cr.set_source_rgba(f64::from(fg.red()), f64::from(fg.green()), f64::from(fg.blue()), 0.15);
        cr.arc(cx, cy, r, 0.0, 2.0 * std::f64::consts::PI);
        let _ = cr.stroke();
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.set_source_rgba(f64::from(arc.red()), f64::from(arc.green()), f64::from(arc.blue()), 1.0);
        cr.arc(cx, cy, r, top, top + 2.0 * std::f64::consts::PI * rem / OTP_PERIOD_SECS);
        let _ = cr.stroke();
    });
    area.add_tick_callback(|w, _| {
        w.queue_draw();
        glib::ControlFlow::Continue
    });
    area
}

/// An OTP code currently shown on a row, and how to put the row back.
struct ShownCode {
    row: adw::ActionRow,
    /// Subtitle markup before the code replaced it.
    subtitle: String,
    /// The row's own buttons, hidden while the code is up.
    hidden: Vec<gtk::Widget>,
    /// Ring + Copy, removed again on clear.
    added: Vec<gtk::Widget>,
    /// Restored as the row's activatable widget.
    primary: gtk::Button,
}

/// Title/subtitle for the clickable empty-state row shown when a category
/// has no entries yet.
fn empty_hint(cat: KeyCategory) -> (&'static str, &'static str) {
    match cat {
        KeyCategory::Otp => ("Add your first OTP entry", "Generates a 6-digit code after you touch the device"),
        KeyCategory::Api => ("Add your first API key", "Copies the stored value after you touch the device"),
        KeyCategory::Ssh => ("Add your first SSH key", "Public key can be copied; signing goes through the SSH agent"),
    }
}

pub struct KeysPage {
    root: gtk::Widget,
    groups: Vec<(KeyCategory, adw::ExpanderRow)>,
    add_buttons: Vec<(KeyCategory, gtk::Button)>,
    rows: RefCell<Vec<(adw::ExpanderRow, adw::ActionRow)>>,
    counts: RefCell<HashMap<KeyCategory, usize>>,
    /// `None` until the first Dashboard poll reports a connection state.
    connected: Cell<Option<bool>>,
    toasts: adw::ToastOverlay,
    /// Rows currently showing an inline OTP code, so `clear_codes` can
    /// restore them.
    shown: RefCell<Vec<ShownCode>>,
    /// Bumped every time a code is shown; a pending 30 s timeout only clears
    /// if the generation still matches, so an old timer firing after a
    /// newer code was shown (or `clear_codes` already ran) is a no-op.
    code_gen: Cell<u32>,
}

impl KeysPage {
    pub fn new(toasts: &adw::ToastOverlay) -> Rc<Self> {
        let page = adw::PreferencesPage::new();
        let list = adw::PreferencesGroup::new();
        page.add(&list);
        let mut groups = Vec::new();
        let mut add_buttons = Vec::new();
        for cat in [KeyCategory::Otp, KeyCategory::Api, KeyCategory::Ssh] {
            let g = adw::ExpanderRow::builder()
                .title(format!("{} (0/{})", cat.label(), capacity(cat)))
                .expanded(false)
                .build();
            let add = gtk::Button::builder()
                .icon_name("list-add-symbolic")
                .valign(gtk::Align::Center)
                .tooltip_text(format!("Add {} entry", cat.label()))
                .build();
            add.add_css_class("flat");
            g.add_action(&add);
            list.add(&g);
            groups.push((cat, g));
            add_buttons.push((cat, add));
        }
        let this = Rc::new(Self {
            root: page.upcast(),
            groups,
            add_buttons,
            rows: RefCell::new(Vec::new()),
            counts: RefCell::new(HashMap::new()),
            connected: Cell::new(None),
            toasts: toasts.clone(),
            shown: RefCell::new(Vec::new()),
            code_gen: Cell::new(0),
        });
        for (cat, btn) in &this.add_buttons {
            let cat = *cat;
            let weak = Rc::downgrade(&this);
            btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.open_add(cat);
                }
            });
        }
        // The daemon cache changes without the page knowing: a connect-time
        // sync, a key added from the CLI, an unpair purging it. Re-read every
        // time the page comes back into view — a GtkStack unmaps the pages it
        // is not showing, so this fires on each switch into Keys. Without it
        // the rows were whatever was cached at window construction, forever.
        let weak = Rc::downgrade(&this);
        this.root.connect_map(move |_| {
            if let Some(p) = weak.upgrade() {
                p.reload();
            }
        });
        this.refresh_add_buttons();
        this.reload();
        this
    }

    pub fn widget(&self) -> &gtk::Widget {
        &self.root
    }

    fn toast(&self, text: &str) {
        let t = adw::Toast::new(text);
        t.set_timeout(TOAST_SECS);
        self.toasts.add_toast(t);
    }

    pub fn reload(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let entries = run_blocking(list_keys).await.unwrap_or_default();
            if let Some(this) = weak.upgrade() {
                this.populate(entries);
            }
        });
    }

    /// Hide every inline OTP code (page switch, reload, expiry).
    pub fn clear_codes(&self) {
        self.code_gen.set(self.code_gen.get().wrapping_add(1));
        for c in self.shown.borrow_mut().drain(..) {
            c.row.set_subtitle(&c.subtitle);
            for w in &c.added {
                c.row.remove(w);
            }
            for w in &c.hidden {
                w.set_visible(true);
            }
            c.row.set_activatable_widget(Some(&c.primary));
        }
    }

    /// Show `code` on `row` until its TOTP period ends: big monospace code,
    /// then a countdown ring and a Copy button in place of the row's own
    /// buttons (`primary` and its siblings).
    fn show_code(self: &Rc<Self>, row: &adw::ActionRow, primary: &gtk::Button, code: &str) {
        self.clear_codes();
        let gen = self.code_gen.get();
        let subtitle = row.subtitle().map(|s| s.to_string()).unwrap_or_default();
        let pretty = if code.len() == 6 { format!("{} {}", &code[..3], &code[3..]) } else { code.to_string() };
        row.set_subtitle(&format!(
            "<span font_family=\"monospace\" size=\"x-large\" weight=\"bold\">{}</span>",
            glib::markup_escape_text(&pretty)
        ));

        let mut hidden = Vec::new();
        if let Some(parent) = primary.parent() {
            let mut child = parent.first_child();
            while let Some(w) = child {
                child = w.next_sibling();
                if w.is_visible() {
                    w.set_visible(false);
                    hidden.push(w);
                }
            }
        }

        let ring = otp_ring();
        let copy = gtk::Button::builder().icon_name("edit-copy-symbolic").valign(gtk::Align::Center).tooltip_text("Copy code").build();
        copy.add_css_class("flat");
        {
            let code = code.to_string();
            let this = Rc::downgrade(self);
            copy.connect_clicked(move |_| {
                if let Some(display) = gtk::gdk::Display::default() {
                    display.clipboard().set_text(&code);
                }
                if let Some(this) = this.upgrade() {
                    this.toast("Code copied");
                }
            });
        }
        row.add_suffix(&ring);
        row.add_suffix(&copy);
        row.set_activatable_widget(Some(&copy));

        let this = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_secs_f64(otp_remaining(unix_now())), move || {
            if let Some(this) = this.upgrade() {
                if this.code_gen.get() == gen {
                    this.clear_codes();
                }
            }
        });
        self.shown.borrow_mut().push(ShownCode {
            row: row.clone(),
            subtitle,
            hidden,
            added: vec![ring.upcast(), copy.upcast()],
            primary: primary.clone(),
        });
    }

    fn populate(self: &Rc<Self>, entries: Vec<KeyEntry>) {
        self.clear_codes();
        for (group, row) in self.rows.borrow_mut().drain(..) {
            group.remove(&row);
        }
        let mut counts: HashMap<KeyCategory, usize> = HashMap::new();
        for e in &entries {
            *counts.entry(e.category).or_default() += 1;
        }
        for (cat, group) in &self.groups {
            let n = counts.get(cat).copied().unwrap_or(0);
            group.set_title(&format!("{} ({}/{})", cat.label(), n, capacity(*cat)));
            if n == 0 {
                let (t, s) = empty_hint(*cat);
                let row = adw::ActionRow::builder().title(t).subtitle(s).activatable(true).build();
                row.add_prefix(&gtk::Image::from_icon_name("list-add-symbolic"));
                let weak = Rc::downgrade(self);
                let cat = *cat;
                row.connect_activated(move |_| {
                    if let Some(this) = weak.upgrade() {
                        this.open_add(cat);
                    }
                });
                group.add_row(&row);
                self.rows.borrow_mut().push((group.clone(), row));
            }
        }
        *self.counts.borrow_mut() = counts;
        self.refresh_add_buttons();

        for entry in entries {
            let Some((_, group)) = self.groups.iter().find(|(c, _)| *c == entry.category) else { continue };
            let subtitle = match entry.category {
                KeyCategory::Otp => entry.service.clone(),
                KeyCategory::Api => String::new(),
                KeyCategory::Ssh => ssh_fingerprint(&entry),
            };
            // Title and subtitle are Pango markup (`AdwPreferencesRow`), so a
            // key named `a&b` would otherwise render blank and warn.
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&entry.name))
                .subtitle(glib::markup_escape_text(&subtitle))
                .build();

            let primary = gtk::Button::builder()
                .label(match entry.category {
                    KeyCategory::Otp => "Get code",
                    KeyCategory::Api => "Copy",
                    KeyCategory::Ssh => "Copy public key",
                })
                .valign(gtk::Align::Center)
                .build();
            let delete = gtk::Button::builder()
                .icon_name("user-trash-symbolic")
                .valign(gtk::Align::Center)
                .tooltip_text("Delete (requires a touch on the device)")
                .build();
            delete.add_css_class("flat");
            row.add_suffix(&primary);
            row.add_suffix(&delete);
            row.set_activatable_widget(Some(&primary));

            let this = Rc::downgrade(self);
            let e = entry.clone();
            primary.connect_clicked(move |b| {
                let Some(this) = this.upgrade() else { return };
                // Recover the row from the button rather than capturing it:
                // `primary` is a child of `row`, so a captured `row` clone
                // held by this closure (itself owned by `primary`) would be
                // row → button → closure → row, a cycle `group.remove(&row)`
                // never breaks.
                let Some(row) = b.ancestor(adw::ActionRow::static_type()).and_downcast::<adw::ActionRow>() else { return };
                this.primary_action(b.clone(), row, e.clone());
            });
            let this = Rc::downgrade(self);
            let e = entry.clone();
            delete.connect_clicked(move |b| {
                let Some(this) = this.upgrade() else { return };
                this.delete_action(b.clone(), e.clone());
            });

            group.add_row(&row);
            self.rows.borrow_mut().push((group.clone(), row));
        }
    }

    /// Fed from the Dashboard poll; the add buttons need a live device, and
    /// a changed connection state means the cache behind the rows moved.
    pub fn set_connected(self: &Rc<Self>, connected: bool) {
        let previous = self.connected.replace(Some(connected));
        if previous == Some(connected) {
            return;
        }
        self.refresh_add_buttons();
        if cache_may_have_changed(previous, connected) {
            self.reload();
        }
    }

    fn refresh_add_buttons(&self) {
        let counts = self.counts.borrow();
        for (cat, btn) in &self.add_buttons {
            let n = counts.get(cat).copied().unwrap_or(0);
            let full = n >= capacity(*cat) as usize;
            let (sensitive, tip) = if self.connected.get() != Some(true) {
                (false, "Device not connected".to_string())
            } else if full {
                (false, "Keystore full — delete an entry first".to_string())
            } else {
                (true, format!("Add {} entry", cat.label()))
            };
            btn.set_sensitive(sensitive);
            btn.set_tooltip_text(Some(&tip));
        }
    }

    fn open_add(self: &Rc<Self>, cat: KeyCategory) {
        if self.connected.get() != Some(true) {
            self.toast("Device not connected");
            return;
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            let Some(win) = this.root.root().and_then(|r| r.downcast::<gtk::Window>().ok()) else { return };
            if let Some(name) = crate::key_add_dialog::run(&win, cat).await {
                this.toast(&format!("{} '{}' added", cat.label(), glib::markup_escape_text(&name)));
                // The daemon re-syncs its cache after a successful write;
                // give it a beat before re-reading.
                glib::timeout_future(Duration::from_millis(500)).await;
                this.reload();
            }
        });
    }

    fn primary_action(self: &Rc<Self>, button: gtk::Button, row: adw::ActionRow, entry: KeyEntry) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            match entry.category {
                KeyCategory::Ssh => {
                    let line = ssh_public_key_line(&entry);
                    if let Some(display) = gtk::gdk::Display::default() {
                        display.clipboard().set_text(&line);
                        this.toast("Public key copied");
                    }
                }
                KeyCategory::Otp | KeyCategory::Api => {
                    let original = button.label().map(|l| l.to_string()).unwrap_or_default();
                    button.set_sensitive(false);
                    button.set_label("Touch the device…");
                    let name = entry.name.clone();
                    let cat = entry.category;
                    let r = run_blocking(move || match cat {
                        KeyCategory::Otp => get_otp(&name),
                        _ => get_api(&name),
                    })
                    .await;
                    button.set_label(&original);
                    button.set_sensitive(true);
                    // `AdwToast:title` is Pango markup; a name containing
                    // `&` / `<` would render blank. The API value itself only
                    // goes to the clipboard — never logged, never displayed.
                    match r {
                        Some(Ok(value)) if entry.category == KeyCategory::Otp => this.show_code(&row, &button, &value),
                        Some(Ok(value)) => match gtk::gdk::Display::default() {
                            Some(display) => {
                                let clipboard = display.clipboard();
                                clipboard.set_text(&value);
                                crate::output::clear_later(clipboard, &value, || {});
                                this.toast(&format!(
                                    "'{}' copied, cleared in {} s",
                                    glib::markup_escape_text(&entry.name),
                                    crate::output::CLIPBOARD_CLEAR_AFTER.as_secs()
                                ));
                            }
                            None => this.toast("Copy failed: no display"),
                        },
                        Some(Err(e)) => this.toast(&format!("Read failed: {}", glib::markup_escape_text(&e))),
                        None => {}
                    }
                }
            }
        });
    }

    fn delete_action(self: &Rc<Self>, button: gtk::Button, entry: KeyEntry) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            let Some(win) = button.root().and_then(|r| r.downcast::<gtk::Window>().ok()) else { return };
            let ok = confirm(
                &win,
                &format!("Delete {} \"{}\"?", entry.category.label(), entry.name),
                "This requires a touch on the device and cannot be undone.",
                "Delete",
            )
            .await;
            if !ok {
                return;
            }
            button.set_sensitive(false);
            this.toast("Touch the device to confirm deletion…");
            let (cat, idx) = (entry.category, entry.index);
            let r = run_blocking(move || delete_key(cat, idx)).await;
            button.set_sensitive(true);
            match r {
                Some(Ok(())) => {
                    this.toast("Deleted");
                    // The daemon re-syncs its cache after a successful delete;
                    // give it a beat before re-reading.
                    glib::timeout_future(Duration::from_millis(500)).await;
                    this.reload();
                }
                Some(Err(e)) => this.toast(&format!("Delete failed: {}", glib::markup_escape_text(&e))),
                None => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{cache_may_have_changed, otp_remaining};

    /// The ring and the code's expiry follow the 30 s TOTP period.
    #[test]
    fn otp_remaining_counts_down_within_the_period() {
        // 1_700_000_010 is a period boundary (multiple of 30).
        assert_eq!(otp_remaining(1_700_000_020.0), 20.0);
        assert_eq!(otp_remaining(1_700_000_039.5), 0.5);
        // At the boundary a fresh period starts: full 30 s, never 0.
        assert_eq!(otp_remaining(1_700_000_010.0), 30.0);
    }

    /// The first poll after construction must not re-read: `new()` already
    /// loaded, and reloading would throw away a just-shown OTP code.
    #[test]
    fn first_update_is_not_a_change() {
        assert!(!cache_may_have_changed(None, true));
        assert!(!cache_may_have_changed(None, false));
    }

    /// Connecting is when the daemon syncs the cache off the device — until
    /// then the rows are the previous device's entries, which is exactly the
    /// bug: after relinking to a new device the GUI kept showing the old
    /// device's OTP names even though the daemon cache was already empty.
    #[test]
    fn reconnect_reloads() {
        assert!(cache_may_have_changed(Some(false), true));
    }

    /// Disconnecting is the tail of an unpair (device reboots and drops the
    /// link right after the daemon purged the cache), so re-read there too.
    #[test]
    fn disconnect_reloads() {
        assert!(cache_may_have_changed(Some(true), false));
    }

    #[test]
    fn a_repeated_state_does_not_reload() {
        assert!(!cache_may_have_changed(Some(true), true));
        assert!(!cache_may_have_changed(Some(false), false));
    }
}
