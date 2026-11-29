//! What the Inhibit portal can hold back, as a plain Wayland client and a
//! logind client:
//!
//! | Flag | Held with |
//! |---|---|
//! | 4 suspend | a logind inhibitor lock, `sleep`, mode `block` |
//! | 8 idle | a logind inhibitor lock, `idle` (for logind's `IdleAction`), and a Wayland idle inhibitor (`zwp_idle_inhibitor_v1`) on a one-pixel transparent overlay surface of the portal's own: limen counts an inhibitor while its surface is drawn, so the session does not go idle (no screen lock for idleness, no blanking) |
//! | 1 logout | nothing: ending the session is victi-session's, which has no inhibitor to take |
//! | 2 user switch | nothing: logind has no inhibitor for it, and VictiDE no switcher |
//!
//! The logind bus is the system bus, or `VICTI_PORTAL_LOGIND_BUS`. A part
//! that cannot be taken (no logind, no compositor) is said in the log and
//! the rest is held.

use std::path::PathBuf;

use crate::backend::BoxFuture;

pub mod flags {
    pub const LOGOUT: u32 = 1;
    pub const USER_SWITCH: u32 = 2;
    pub const SUSPEND: u32 = 4;
    pub const IDLE: u32 = 8;
}

/// What an inhibition holds; dropping it lets everything go.
pub struct Held {
    pub parts: Vec<Box<dyn Send>>,
    /// What is held: logind's `what`s and `wayland-idle`.
    pub what: Vec<String>,
}

pub trait Inhibitor: Send + Sync + 'static {
    fn inhibit(&self, app_id: String, flags: u32, reason: String) -> BoxFuture<Held>;
}

/// logind's `what` for `flags`.
pub fn logind_what(flags: u32) -> Option<String> {
    let mut what = Vec::new();
    if flags & self::flags::SUSPEND != 0 {
        what.push("sleep");
    }
    if flags & self::flags::IDLE != 0 {
        what.push("idle");
    }
    (!what.is_empty()).then(|| what.join(":"))
}

/// Holds nothing (tests of other things, and builds without the overlay).
pub struct Nothing;

impl Inhibitor for Nothing {
    fn inhibit(&self, _: String, _: u32, _: String) -> BoxFuture<Held> {
        Box::pin(async {
            Held {
                parts: Vec::new(),
                what: Vec::new(),
            }
        })
    }
}

/// logind and limen.
pub struct Session {
    /// logind's bus; `None` is the system bus.
    pub logind: Option<String>,
    /// The Wayland socket; `None` is `$WAYLAND_DISPLAY`.
    pub socket: Option<PathBuf>,
}

impl Session {
    pub fn from_env() -> Self {
        Self {
            logind: std::env::var("VICTI_PORTAL_LOGIND_BUS")
                .ok()
                .filter(|a| !a.is_empty()),
            socket: None,
        }
    }
}

async fn logind_lock(
    address: Option<&str>,
    what: &str,
    who: &str,
    why: &str,
) -> zbus::Result<zbus::zvariant::OwnedFd> {
    let conn = match address {
        Some(a) => zbus::connection::Builder::address(a)?.build().await?,
        None => zbus::Connection::system().await?,
    };
    let proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    proxy.call("Inhibit", &(what, who, why, "block")).await
}

impl Inhibitor for Session {
    fn inhibit(&self, app_id: String, flags: u32, reason: String) -> BoxFuture<Held> {
        let logind = self.logind.clone();
        let socket = self.socket.clone();
        Box::pin(async move {
            let mut held = Held {
                parts: Vec::new(),
                what: Vec::new(),
            };
            let who = if app_id.is_empty() {
                "victi-portal".to_string()
            } else {
                app_id.clone()
            };
            let why = if reason.is_empty() {
                "asked through the Inhibit portal".to_string()
            } else {
                reason
            };
            if let Some(what) = logind_what(flags) {
                match logind_lock(logind.as_deref(), &what, &who, &why).await {
                    Ok(fd) => {
                        held.parts.push(Box::new(fd));
                        held.what.push(what);
                    }
                    Err(e) => tracing::warn!("no logind inhibitor for {what}: {e}"),
                }
            }
            if flags & flags::IDLE != 0 {
                match hold_idle(socket) {
                    Ok(Some(hold)) => {
                        held.parts.push(Box::new(hold));
                        held.what.push("wayland-idle".into());
                    }
                    Ok(None) => tracing::warn!("the compositor has no idle inhibitor"),
                    Err(e) => tracing::warn!("no Wayland idle inhibitor: {e:#}"),
                }
            }
            for (bit, name) in [
                (flags::LOGOUT, "logout"),
                (flags::USER_SWITCH, "user switch"),
            ] {
                if flags & bit != 0 {
                    tracing::info!("{name} cannot be inhibited in VictiDE (nothing holds it)");
                }
            }
            tracing::info!(app_id, flags, held = ?held.what, "inhibiting");
            held
        })
    }
}

/// A thread with its own Wayland connection holding the idle inhibitor
/// until dropped.
struct IdleThread {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for IdleThread {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(feature = "picker")]
fn hold_idle(socket: Option<PathBuf>) -> anyhow::Result<Option<IdleThread>> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<anyhow::Result<bool>>();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::Builder::new()
        .name("idle-inhibit".into())
        .spawn(move || {
            let held = (|| -> anyhow::Result<_> {
                let mut overlay = crate::picker::overlay::Overlay::connect(socket.as_deref())?;
                let hold = overlay.hold_idle()?;
                Ok((overlay, hold))
            })();
            let (mut overlay, hold) = match held {
                Ok((o, Some(h))) => (o, h),
                Ok((_, None)) => {
                    let _ = ready_tx.send(Ok(false));
                    return;
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let _ = ready_tx.send(Ok(true));
            // Keep the connection answered until let go.
            loop {
                match stop_rx.recv_timeout(std::time::Duration::from_millis(200)) {
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if overlay.pump(std::time::Duration::ZERO, &[]).is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
            drop(hold);
            drop(overlay);
        })?;
    match ready_rx.recv() {
        Ok(Ok(true)) => Ok(Some(IdleThread {
            stop: Some(stop_tx),
            thread: Some(thread),
        })),
        Ok(Ok(false)) => {
            let _ = thread.join();
            Ok(None)
        }
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => anyhow::bail!("the idle inhibitor's thread died"),
    }
}

#[cfg(not(feature = "picker"))]
fn hold_idle(_: Option<PathBuf>) -> anyhow::Result<Option<IdleThread>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logind_is_asked_for_sleep_and_idle_only() {
        assert_eq!(
            logind_what(flags::SUSPEND | flags::IDLE).as_deref(),
            Some("sleep:idle")
        );
        assert_eq!(logind_what(flags::IDLE).as_deref(), Some("idle"));
        assert_eq!(logind_what(flags::LOGOUT | flags::USER_SWITCH), None);
    }
}
