//! Whether the session is locked: no dialog of the portal opens then.
//!
//! limen already shows nothing but the lock while the session is locked
//! (an overlay of ours would not be drawn, and would get no input), but the
//! request would wait behind the lock, and appear after the unlock without
//! the user having asked anything. So a dialog is refused while locked.
//!
//! A plain Wayland client cannot see the lock: `ext-session-lock-v1` tells
//! only the locker, and limen tells the window manager
//! (`limen_window_manager_v1.session_locked`). What is there for everyone
//! is logind's `LockedHint` of the session, which a lock program sets
//! (`org.freedesktop.login1.Session.SetLockedHint`) as GNOME's and KDE's
//! do. [`Logind`] reads it from `/org/freedesktop/login1/session/auto` (the
//! caller's session) on the system bus, or on the bus
//! `VICTI_PORTAL_LOGIND_BUS` names (tests run a fake logind on a private
//! bus). victi-lock does not set it yet: see `docs/architecture.md`.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use crate::backend::BoxFuture;

pub trait LockState: Send + Sync + 'static {
    fn locked(&self) -> BoxFuture<bool>;
}

/// Never locked (tests of other things).
pub struct NeverLocked;

impl LockState for NeverLocked {
    fn locked(&self) -> BoxFuture<bool> {
        Box::pin(async { false })
    }
}

/// logind's `LockedHint`.
pub struct Logind(Arc<Inner>);

struct Inner {
    /// The bus's address; `None` is the system bus.
    address: Option<String>,
    conn: Mutex<Option<zbus::Connection>>,
    warned: AtomicBool,
}

impl Logind {
    pub fn new(address: Option<String>) -> Self {
        Self(Arc::new(Inner {
            address,
            conn: Mutex::new(None),
            warned: AtomicBool::new(false),
        }))
    }

    /// From the environment: `VICTI_PORTAL_LOGIND_BUS`, else the system bus.
    pub fn from_env() -> Self {
        Self::new(
            std::env::var("VICTI_PORTAL_LOGIND_BUS")
                .ok()
                .filter(|a| !a.is_empty()),
        )
    }
}

impl Inner {
    async fn connection(&self) -> zbus::Result<zbus::Connection> {
        if let Some(c) = self.conn.lock().unwrap().clone() {
            return Ok(c);
        }
        let c = match &self.address {
            Some(a) => {
                zbus::connection::Builder::address(a.as_str())?
                    .build()
                    .await?
            }
            None => zbus::Connection::system().await?,
        };
        *self.conn.lock().unwrap() = Some(c.clone());
        Ok(c)
    }

    async fn read(&self) -> zbus::Result<bool> {
        let conn = self.connection().await?;
        let proxy = zbus::Proxy::new(
            &conn,
            "org.freedesktop.login1",
            "/org/freedesktop/login1/session/auto",
            "org.freedesktop.login1.Session",
        )
        .await?;
        proxy
            .get_property::<bool>("LockedHint")
            .await
            .map_err(Into::into)
    }
}

impl LockState for Logind {
    fn locked(&self) -> BoxFuture<bool> {
        let inner = Arc::clone(&self.0);
        Box::pin(async move {
            match inner.read().await {
                Ok(locked) => locked,
                Err(err) => {
                    // A connection that failed is made again next time.
                    inner.conn.lock().unwrap().take();
                    if !inner.warned.swap(true, Ordering::Relaxed) {
                        tracing::warn!(
                            "cannot read logind's LockedHint ({err}); dialogs are shown as if unlocked"
                        );
                    }
                    false
                }
            }
        })
    }
}
