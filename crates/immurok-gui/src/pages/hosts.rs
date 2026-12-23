//! "Two Hosts" group on the Device page (spec §11): one card per host slot,
//! Link / Unlink on this computer's slot, gated Unlink on the other one.
//! Firmware without dual-host support (or a disconnected device) falls back
//! to a single Link / Unlink button.
//!
//! Terminology (docs/setup-wizard-flow.md): the desktop's Bluetooth step is
//! "connect"; the app-level ECDH key exchange is "link". "Pair" only names
//! the daemon wire commands.

use std::cell::Cell;
use std::rc::Rc;
use adw::prelude::*;
use gtk::glib;
use gtk4 as gtk;
use libadwaita as adw;

use immurok_client::hosts::{clear_other_slot, clear_own_slot, HostSlots};
use immurok_client::status::DeviceStatus;
use immurok_client::fp_routing::{self, Change, RoutingStatus};

use crate::errors::friendly;
use crate::gate_dialog;
use crate::link_guide;
use crate::settings_store;

use super::{confirm, run_blocking};

// Shown on the other computer's slot card when there is no button to offer:
// the slot is empty, or it is taken and this computer is not paired yet (the
// firmware refuses SLOT:CLEAR:<n> from an unpaired host).
const EMPTY_SLOT_HINT: &str = "To fill this slot, open immurok on that computer and click \"Link This Computer\".";
const FOREIGN_SLOT_HINT: &str =
    "Linked to another computer. Link this computer first to manage this slot.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Pair,
    Unpair,
    Unbind(u8),
    AddPc(u8),
    Restore(u8),
    ManagedUnlink(u8),
}

struct HostCard {
    root: gtk::Box,
    icon: gtk::Image,
    badge: gtk::Label,
    state: gtk::Label,
    action: gtk::Button,
    other_hint: gtk::Label,
    pending: Cell<Option<Action>>,
    restore: gtk::Button,
}

impl HostCard {
    fn build(n: u8) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("card");
        root.set_hexpand(true);
        let inner = gtk::Box::new(gtk::Orientation::Vertical, 6);
        inner.set_margin_top(14);
        inner.set_margin_bottom(14);
        inner.set_margin_start(14);
        inner.set_margin_end(14);
        root.append(&inner);

        let icon = gtk::Image::from_icon_name("computer-symbolic");
        icon.set_pixel_size(36);
        let title = gtk::Label::new(Some(&format!("Host {n}")));
        title.add_css_class("heading");
        let badge = gtk::Label::builder().label("This computer").visible(false).build();
        badge.add_css_class("caption");
        badge.add_css_class("accent");
        let state = gtk::Label::new(Some("○ Not linked"));
        state.add_css_class("dim-label");
        let action = gtk::Button::builder().visible(false).halign(gtk::Align::Center).build();
        let other_hint = gtk::Label::builder()
            .label(EMPTY_SLOT_HINT)
            .wrap(true)
            .justify(gtk::Justification::Center)
            .visible(false)
            .build();
        other_hint.add_css_class("dim-label");
        other_hint.add_css_class("caption");
        inner.append(&icon);
        inner.append(&title);
        inner.append(&badge);
        inner.append(&state);
        inner.append(&action);
        inner.append(&other_hint);
        let restore = gtk::Button::builder().label("Restore unlock assignments").visible(false).build();
        inner.append(&restore);
        Self { root, icon, badge, state, action, other_hint, pending: Cell::new(None), restore }
    }

    fn show(&self, bound: bool, mine: bool, this_computer: bool) {
        self.badge.set_visible(this_computer);
        self.state.set_text(if bound { "● Linked" } else { "○ Not linked" });
        if bound {
            self.icon.add_css_class("accent");
        } else {
            self.icon.remove_css_class("accent");
        }
        let action = match (mine, bound) {
            (true, true) => Some(Action::Unpair),
            (true, false) => Some(Action::Pair),
            (false, true) => None, // filled in by caller with the slot number
            (false, false) => None,
        };
        self.pending.set(action);
        self.action.set_visible(action.is_some());
        self.other_hint.set_text(EMPTY_SLOT_HINT);
        self.other_hint.set_visible(!mine && !bound);
        if let Some(a) = action {
            self.action.set_label(match a {
                Action::Pair => "Link This Computer",
                Action::Unpair => "Unlink",
                Action::Unbind(_) | Action::ManagedUnlink(_) => "Unlink",
                Action::AddPc(_) => "Add PC",
                Action::Restore(_) => "Restore unlock assignments",
            });
        }
    }

    /// The other computer's slot on a host that has nothing to offer for it:
    /// no button, an explanatory line instead.
    fn show_foreign(&self) {
        self.pending.set(None);
        self.action.set_visible(false);
        self.other_hint.set_text(FOREIGN_SLOT_HINT);
        self.other_hint.set_visible(true);
    }

    fn show_unbind(&self, n: u8) {
        self.pending.set(Some(Action::Unbind(n)));
        self.action.set_label("Unlink");
        self.action.set_visible(true);
        self.other_hint.set_visible(false);
    }
}

pub struct HostsGroup {
    group: adw::PreferencesGroup,
    /// "simple" (label + one button) | "cards"
    stack: gtk::Stack,
    simple_label: gtk::Label,
    simple_button: gtk::Button,
    cards: [HostCard; 2],
    hint: gtk::Label,
    toasts: adw::ToastOverlay,
    paired: Cell<bool>,
    connected: Cell<bool>,
    slots: Cell<Option<HostSlots>>,
    routing: Cell<Option<RoutingStatus>>,
    routing_unavailable: Cell<bool>,
    busy: Cell<bool>,
    simple_pending: Cell<Option<Action>>,
}

impl HostsGroup {
    pub fn new(toasts: &adw::ToastOverlay) -> Rc<Self> {
        let group = adw::PreferencesGroup::builder().title("Two Hosts").build();

        let simple = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let simple_label = gtk::Label::builder().wrap(true).xalign(0.0).build();
        simple_label.add_css_class("dim-label");
        let simple_button = gtk::Button::builder().label("Link This Computer").halign(gtk::Align::Start).visible(false).build();
        simple.append(&simple_label);
        simple.append(&simple_button);

        let cards_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        cards_box.set_homogeneous(true);
        let cards = [HostCard::build(1), HostCard::build(2)];
        cards_box.append(&cards[0].root);
        cards_box.append(&cards[1].root);

        let stack = gtk::Stack::new();
        // Homogeneous-by-default would size the stack to the taller "cards"
        // child even while showing "simple" (disconnected text + Unpair),
        // leaving ~110px of blank space above the Firmware group.
        stack.set_vhomogeneous(false);
        stack.add_named(&simple, Some("simple"));
        stack.add_named(&cards_box, Some("cards"));
        stack.set_visible_child_name("simple");

        let hint = gtk::Label::builder().wrap(true).xalign(0.0).build();
        hint.add_css_class("dim-label");
        hint.add_css_class("caption");
        let column = gtk::Box::new(gtk::Orientation::Vertical, 8);
        column.append(&stack);
        column.append(&hint);
        group.add(&column);

        let this = Rc::new(Self {
            group,
            stack,
            simple_label,
            simple_button,
            cards,
            hint,
            toasts: toasts.clone(),
            paired: Cell::new(false),
            connected: Cell::new(false),
            slots: Cell::new(None),
            routing: Cell::new(None),
            routing_unavailable: Cell::new(false),
            busy: Cell::new(false),
            simple_pending: Cell::new(None),
        });

        for (i, card) in this.cards.iter().enumerate() {
            let weak = Rc::downgrade(&this);
            card.action.connect_clicked(move |_| {
                if let Some(g) = weak.upgrade() {
                    if let Some(a) = g.cards[i].pending.get() {
                        g.run(a);
                    }
                }
            });
        }
        let weak = Rc::downgrade(&this);
        this.simple_button.connect_clicked(move |_| {
            if let Some(g) = weak.upgrade() {
                if let Some(a) = g.simple_pending.get() {
                    g.run(a);
                }
            }
        });
        this.simple_label.set_text("Connecting to daemon…");
        for (index, card) in this.cards.iter().enumerate() {
            let weak = Rc::downgrade(&this);
            card.restore.connect_clicked(move |_| {
                if let Some(group) = weak.upgrade() {
                    group.run(Action::Restore(index as u8 + 1));
                }
            });
        }
        this
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.group.upcast_ref()
    }

    fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::new(text));
    }

    fn window(&self) -> Option<gtk::Window> {
        self.group.root().and_then(|r| r.downcast::<gtk::Window>().ok())
    }

    /// Feed the Dashboard's poll result. Skipped while an operation is
    /// running so a tick cannot stomp the buttons mid-flight.
    pub fn apply(&self, status: &DeviceStatus, paired: bool, slots: Option<HostSlots>, routing: Result<Option<RoutingStatus>, String>) {
        self.paired.set(paired);
        self.connected.set(status.connected);
        self.slots.set(slots);
        self.routing_unavailable.set(routing.is_err());
        self.routing.set(routing.ok().flatten());
        if self.busy.get() {
            return;
        }
        self.render();
    }

    pub fn apply_daemon_down(&self) {
        self.connected.set(false);
        self.slots.set(None);
        self.routing.set(None);
        if self.busy.get() {
            return;
        }
        self.stack.set_visible_child_name("simple");
        self.simple_label.set_text("Daemon unavailable.");
        self.simple_button.set_visible(false);
        self.hint.set_text("");
    }

    fn render(&self) {
        let paired = self.paired.get();
        let connected = self.connected.get();
        let slots = self.slots.get();

        let simple_mode = |label: &str, action: Option<Action>| {
            self.stack.set_visible_child_name("simple");
            self.simple_label.set_text(label);
            self.simple_pending.set(action);
            self.simple_button.set_visible(action.is_some());
            self.simple_button.set_label(match action {
                Some(Action::Unpair) => "Unlink",
                _ => "Link This Computer",
            });
            self.hint.set_text("");
        };

        if !connected {
            simple_mode(
                "Device not connected. Link status will appear once connected.",
                paired.then_some(Action::Unpair),
            );
            return;
        }
        if self.routing_unavailable.get() {
            simple_mode("Fingerprint assignment status is temporarily unavailable.", None);
            return;
        }
        let Some(slots) = slots else {
            simple_mode(
                "Host status unavailable.",
                Some(if paired { Action::Unpair } else { Action::Pair }),
            );
            return;
        };
        if !slots.supported {
            simple_mode(
                "This firmware does not support two hosts.",
                Some(if paired { Action::Unpair } else { Action::Pair }),
            );
            return;
        }

        // "This computer" is ONLY ever `slots.mine` — the slot the daemon
        // proved by challenge-response (`parse_slot_owner`: never guess).
        // Paired but unproven (the device is presenting the other slot, or
        // the challenge failed) used to fall back to `active`, which labels
        // a foreign — possibly empty — slot as ours and offers Unbind on
        // our own pairing.
        if paired && slots.mine.is_none() {
            simple_mode("Could not verify which host slot belongs to this computer.", Some(Action::Unpair));
            return;
        }
        // Not paired: the slot the device is presenting is where pairing
        // will land, so that card gets Pair. The other card never gets
        // Unbind — the firmware refuses SLOT:CLEAR:<n> from an unpaired
        // host — so it keeps the "pair from that computer" hint.
        let target = slots.mine.unwrap_or(slots.active);
        for (i, card) in self.cards.iter().enumerate() {
            let n = (i + 1) as u8;
            let bound = slots.bound(n);
            let mine = n == target;
            card.show(bound, mine, slots.mine == Some(n));
            card.restore.set_visible(false);
            if let Some(routing) = self.routing.get() {
                if paired && slots.mine.is_some() {
                    let last = bound && !slots.both_bound();
                    card.pending.set(if last { None } else {
                        Some(if bound { Action::ManagedUnlink(n) } else { Action::AddPc(n) })
                    });
                    card.action.set_label(if bound { "Unlink" } else { "Add PC" });
                    card.action.set_visible(!last);
                    card.other_hint.set_text("Link another PC before unlinking this one.");
                    card.other_hint.set_visible(last);
                    card.restore.set_visible(bound && routing.dormant & (1 << (n - 1)) != 0);
                    continue;
                }
            }
            if !mine && bound {
                if paired {
                    card.show_unbind(n);
                } else {
                    card.show_foreign();
                }
            }
        }
        self.stack.set_visible_child_name("cards");
        self.hint.set_text(if self.routing.get().is_some() {
            "Fingerprints are assigned on the Fingerprints page."
        } else if slots.both_bound() {
            "Both host slots are in use. To swap one out, unlink it on that computer first."
        } else {
            "This device can be linked to up to two computers. Touch the switch fingerprint to move between them."
        });
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        for c in &self.cards {
            c.action.set_sensitive(!busy);
            c.restore.set_sensitive(!busy);
        }
        self.simple_button.set_sensitive(!busy);
        if !busy {
            self.render();
        }
    }

    fn run(self: &Rc<Self>, action: Action) {
        if self.busy.get() {
            return;
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            let Some(win) = this.window() else { return };
            match action {
                Action::Unpair => this.unpair(&win).await,
                Action::Pair => this.pair().await,
                Action::Unbind(n) => this.unbind(&win, n).await,
                Action::AddPc(n) => this.manage(&win, n, action).await,
                Action::Restore(n) => this.manage(&win, n, action).await,
                Action::ManagedUnlink(n) => this.manage(&win, n, action).await,
            }
        });
    }

    async fn manage(self: &Rc<Self>, win: &gtk::Window, n: u8, action: Action) {
        let Some(status) = self.routing.get() else { return; };
        let (title, message) = match action {
            Action::AddPc(_) => ("Add another PC", "Open a short linking window. Open immurok on the new PC and choose Link This Computer."),
            Action::Restore(_) => ("Restore unlock assignments", ""),
            Action::ManagedUnlink(_) => ("Unlink PC", "This PC will stop receiving unlock events. Its routes will stay dormant."),
            _ => return,
        };
        self.set_busy(true);
        let mut revision = status.revision;
        let message = if matches!(action, Action::Restore(_)) {
            let Some(Ok(Some(snapshot))) = run_blocking(fp_routing::snapshot).await else {
                self.toast("Could not load the assignments to restore. Try again.");
                self.set_busy(false);
                return;
            };
            revision = snapshot.status.revision;
            let names: Vec<_> = snapshot.fingers.iter().enumerate().filter_map(|(slot, route)| {
                let route = route.as_ref().filter(|route| route.host == n)?;
                Some(if route.name.is_empty() { format!("Finger {}", slot + 1) } else { route.name.clone() })
            }).collect();
            let names = if names.is_empty() { "None".to_owned() } else { names.join(", ") };
            format!("Restore the saved unlock assignments for PC {n}?\n\nAffected fingerprints: {names}")
        } else {
            message.to_owned()
        };
        if !confirm(win, title, &message, "Continue").await {
            self.set_busy(false);
            return;
        }
        let cancel = fp_routing::SaveCancellation::default();
        let request = cancel.clone();
        let result = gate_dialog::run_with_cancel(win, title, "Touch an enrolled finger on the device to confirm.", move || {
            let change = match action {
                Action::AddPc(_) => Change::Add(n),
                Action::Restore(_) => Change::Restore(n),
                Action::ManagedUnlink(_) => Change::Unlink(n),
                _ => unreachable!(),
            };
            fp_routing::save_cancellable(revision, change, &request)
        }, move || cancel.cancel()).await;
        if let Some(result) = result {
            match result {
                Ok(()) if matches!(action, Action::AddPc(_)) => self.toast("Linking window opened. Continue on the new PC."),
                Ok(()) => self.toast("Host settings saved"),
                Err(error) => self.toast(&format!("Host settings not saved: {}", glib::markup_escape_text(&error))),
            }
        }
        self.set_busy(false);
    }

    async fn unpair(self: &Rc<Self>, win: &gtk::Window) {
        if !confirm(
            win,
            "Unlink from this computer?",
            "The device clears this computer's host slot and the link key stored here is deleted. Fingerprints and keys on the device, and the other host's link, are not affected.",
            "Unlink",
        )
        .await
        {
            return;
        }
        self.set_busy(true);
        let r = run_blocking(clear_own_slot).await;
        match r {
            Some(Ok(())) => {
                self.toast("Unlinked");
                let mut s = settings_store::load();
                s.clear_fingerprint_names();
                // The device has to be linked again before anything works,
                // so the setup wizard comes back on the next launch.
                s.setup_completed = false;
                let _ = settings_store::save(&s);
            }
            Some(Err(e)) => self.toast(&format!("Unlink failed: {}", glib::markup_escape_text(&friendly(&e)))),
            None => {}
        }
        self.set_busy(false);
    }

    /// The link itself runs in the shared guide (`link_guide`), the same
    /// dialog the setup wizard opens, so the checklist and the device
    /// picture are identical from both entry points.
    async fn pair(self: &Rc<Self>) {
        let Some(win) = self.window() else { return };
        self.set_busy(true);
        // The guide keeps the failure explanation on screen until the user
        // closes it, so only the outcome is echoed here.
        match link_guide::run(&win).await {
            Ok(()) => self.toast("Linked"),
            Err(_) => self.toast("Linking failed"),
        }
        self.set_busy(false);
    }

    async fn unbind(self: &Rc<Self>, win: &gtk::Window, n: u8) {
        let ok = confirm(
            win,
            &format!("Unlink Host {n}?"),
            "That computer will no longer be able to authenticate with this device until it links again. Requires one touch of an enrolled finger.",
            "Unlink",
        )
        .await;
        if !ok {
            return;
        }
        self.set_busy(true);
        let r = gate_dialog::run(
            win,
            &format!("Unlink Host {n}"),
            "Touch an enrolled finger on the device to confirm unlinking the other host.",
            move || clear_other_slot(n),
        )
        .await;
        match r {
            Some(Ok(())) => self.toast(&format!("Host {n} unlinked")),
            Some(Err(e)) => {
                self.toast(&format!("Unlink failed: {}", glib::markup_escape_text(&friendly(&e))))
            }
            None => {}
        }
        self.set_busy(false);
    }
}
