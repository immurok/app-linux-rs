//! Mirrors Cinnamon's screensaver state into logind's `LockedHint`.
//!
//! The daemon decides "is the screen locked?" from the owner session's
//! `LockedHint` and nothing else (see the daemon's `screen.rs`). GNOME and KDE
//! set that hint themselves. `cinnamon-screensaver` never does, so on Cinnamon
//! the daemon saw a permanently unlocked screen and a touch on the lock screen
//! was ignored — even though Cinnamon honours the `loginctl unlock-session`
//! the daemon would have sent.
//!
//! The daemon has no session bus, but this agent does. So the agent listens to
//! `org.cinnamon.ScreenSaver` and writes what it hears into the hint; the
//! daemon needs no change and no new protocol line.
//!
//! Scope, deliberately narrow:
//!
//! - Only Cinnamon's own bus name is watched. The generic
//!   `org.freedesktop.ScreenSaver` is also implemented by KDE, which sets the
//!   hint itself; mirroring it would have two writers fighting over one flag.
//!   On every other desktop this task receives nothing and writes nothing.
//! - The interface exposes "active", not "locked" (there is no locked signal
//!   or getter). With a lock delay configured the screensaver is briefly
//!   active without being locked; a touch in that window just dismisses it.
//! - The hint is never cleared on exit, or an agent restart while the screen
//!   is locked would report it unlocked.
//!
//! `SetLockedHint` is open to any process of the session's own user, so this
//! grants nothing a same-uid process did not already have.

use std::time::Duration;

use futures_lite::StreamExt;
use zbus::message::Type as MessageType;
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, MatchRule, MessageStream, Proxy};

const SAVER_NAME: &str = "org.cinnamon.ScreenSaver";
const SAVER_PATH: &str = "/org/cinnamon/ScreenSaver";
const SAVER_IFACE: &str = "org.cinnamon.ScreenSaver";

const LOGIND: &str = "org.freedesktop.login1";

const RETRY_MIN: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(300);

/// What the screensaver told us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    /// State read once when we start (or when the screensaver (re)appears).
    Initial(bool),
    /// An `ActiveChanged` signal.
    Changed(bool),
    /// The screensaver left the bus (quit or crashed).
    Gone,
}

/// Decide what to write to `LockedHint`, if anything.
///
/// `mirrored` is whether *we* last wrote `true`. It is what keeps this from
/// touching a hint it does not own: a state merely read, or a screensaver
/// vanishing, clears the hint only when we were the one who set it.
fn decide(mirrored: &mut bool, event: Event) -> Option<bool> {
    let write = match event {
        Event::Changed(active) => Some(active),
        Event::Initial(true) => Some(true),
        Event::Initial(false) | Event::Gone => mirrored.then_some(false),
    };
    if let Some(locked) = write {
        *mirrored = locked;
    }
    write
}

/// Runs forever. Failures (no session bus, no logind) are logged and retried
/// with a capped backoff; they never reach the rest of the agent.
pub async fn monitor() {
    let mut backoff = RETRY_MIN;
    let mut mirrored = false;
    loop {
        match monitor_inner(&mut mirrored).await {
            Ok(()) => eprintln!("immurok-session-agent: lock-hint: bus stream ended"),
            Err(e) => eprintln!("immurok-session-agent: lock-hint: {e}"),
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(RETRY_MAX);
    }
}

async fn monitor_inner(mirrored: &mut bool) -> Result<(), String> {
    let session = Connection::session()
        .await
        .map_err(|e| format!("session bus unavailable: {e}"))?;
    let system = Connection::system()
        .await
        .map_err(|e| format!("system bus unavailable: {e}"))?;

    // Subscribe before reading the current state so a change in between is
    // not lost.
    let active_rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(SAVER_NAME)
        .and_then(|b| b.interface(SAVER_IFACE))
        .and_then(|b| b.member("ActiveChanged"))
        .map_err(|e| format!("match rule: {e}"))?
        .build();
    let owner_rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender("org.freedesktop.DBus")
        .and_then(|b| b.interface("org.freedesktop.DBus"))
        .and_then(|b| b.member("NameOwnerChanged"))
        .and_then(|b| b.arg(0, SAVER_NAME))
        .map_err(|e| format!("match rule: {e}"))?
        .build();
    let mut active = MessageStream::for_match_rule(active_rule, &session, None)
        .await
        .map_err(|e| format!("subscribe failed: {e}"))?;
    let mut owner = MessageStream::for_match_rule(owner_rule, &session, None)
        .await
        .map_err(|e| format!("subscribe failed: {e}"))?;

    if let Some(state) = saver_active(&session).await {
        apply(&system, mirrored, Event::Initial(state)).await;
    }

    loop {
        tokio::select! {
            msg = active.next() => {
                let msg = match msg {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => return Err(format!("bus stream error: {e}")),
                    None => return Ok(()),
                };
                match msg.body().deserialize::<bool>() {
                    Ok(state) => apply(&system, mirrored, Event::Changed(state)).await,
                    Err(e) => eprintln!("immurok-session-agent: lock-hint: bad ActiveChanged: {e}"),
                }
            }
            msg = owner.next() => {
                let msg = match msg {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => return Err(format!("bus stream error: {e}")),
                    None => return Ok(()),
                };
                let Ok((_, _, new_owner)) = msg.body().deserialize::<(String, String, String)>()
                else { continue };
                if new_owner.is_empty() {
                    apply(&system, mirrored, Event::Gone).await;
                } else if let Some(state) = saver_active(&session).await {
                    apply(&system, mirrored, Event::Initial(state)).await;
                }
            }
        }
    }
}

async fn apply(system: &Connection, mirrored: &mut bool, event: Event) {
    let Some(locked) = decide(mirrored, event) else { return };
    match set_locked_hint(system, locked).await {
        Ok(()) => eprintln!("immurok-session-agent: lock-hint: LockedHint={locked}"),
        Err(e) => eprintln!("immurok-session-agent: lock-hint: SetLockedHint({locked}) failed: {e}"),
    }
}

/// The screensaver's current state, or `None` when it is not on the bus.
///
/// Checks for an owner first: `cinnamon-screensaver` is bus-activatable, and a
/// bare `GetActive` would *start* it on desktops that merely have it installed.
async fn saver_active(session: &Connection) -> Option<bool> {
    let has_owner = session
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "NameHasOwner",
            &(SAVER_NAME),
        )
        .await
        .ok()?
        .body()
        .deserialize::<bool>()
        .ok()?;
    if !has_owner {
        return None;
    }
    session
        .call_method(Some(SAVER_NAME), SAVER_PATH, Some(SAVER_IFACE), "GetActive", &())
        .await
        .ok()?
        .body()
        .deserialize::<bool>()
        .ok()
}

/// Set the hint on this user's graphical session — logind's `Display`
/// session, the same one the daemon reads (`loginctl show-user -p Display`).
///
/// Resolved on every call rather than cached: the agent outlives a log-out /
/// log-in cycle when lingering is enabled, and the session id changes.
async fn set_locked_hint(system: &Connection, locked: bool) -> Result<(), String> {
    let uid = unsafe { libc::getuid() };
    let user = Proxy::new(
        system,
        LOGIND,
        format!("/org/freedesktop/login1/user/_{uid}"),
        "org.freedesktop.login1.User",
    )
    .await
    .map_err(|e| e.to_string())?;
    let (id, path): (String, OwnedObjectPath) = user
        .get_property("Display")
        .await
        .map_err(|e| format!("no Display session: {e}"))?;
    if id.is_empty() {
        return Err("user has no graphical session".into());
    }
    system
        .call_method(
            Some(LOGIND),
            path,
            Some("org.freedesktop.login1.Session"),
            "SetLockedHint",
            &(locked),
        )
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_are_mirrored_both_ways() {
        let mut mirrored = false;
        assert_eq!(decide(&mut mirrored, Event::Changed(true)), Some(true));
        assert!(mirrored);
        assert_eq!(decide(&mut mirrored, Event::Changed(false)), Some(false));
        assert!(!mirrored);
    }

    #[test]
    fn inactive_at_startup_leaves_the_hint_alone() {
        // We have not written anything, so the hint is not ours to clear.
        let mut mirrored = false;
        assert_eq!(decide(&mut mirrored, Event::Initial(false)), None);
        assert!(!mirrored);
    }

    #[test]
    fn active_at_startup_sets_the_hint() {
        // Agent restarted while the screen was locked.
        let mut mirrored = false;
        assert_eq!(decide(&mut mirrored, Event::Initial(true)), Some(true));
        assert!(mirrored);
    }

    #[test]
    fn screensaver_vanishing_clears_only_what_we_set() {
        let mut mirrored = false;
        assert_eq!(decide(&mut mirrored, Event::Gone), None);

        decide(&mut mirrored, Event::Changed(true));
        assert_eq!(decide(&mut mirrored, Event::Gone), Some(false));
        assert!(!mirrored);
    }

    #[test]
    fn screensaver_restart_while_we_hold_the_hint_clears_it() {
        let mut mirrored = false;
        decide(&mut mirrored, Event::Changed(true));
        assert_eq!(decide(&mut mirrored, Event::Initial(false)), Some(false));
    }
}
