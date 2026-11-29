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
//! is logind's `LockedHint` of the session, which victi-lock sets once the
//! compositor has confirmed the lock and clears after the unlock
//! (`org.freedesktop.login1.Session.SetLockedHint`, as GNOME's and KDE's
//! lock programs do). [`Logind`] finds the portal's session
//! (`$XDG_SESSION_ID`, else the `Id` of `/org/freedesktop/login1/session/auto`,
//! the caller's session or the user's display session), reads its
//! `LockedHint` afresh for every request, and hears its change signal
//! (`PropertiesChanged`) for the Inhibit portal's `screensaver-active`.
//! The bus is the system bus, or the one `VICTI_PORTAL_LOGIND_BUS` names
//! (tests run a fake logind on a private bus). Without a bus or a logind
//! the portal behaves as before there was a hint: as if unlocked, and it
//! says so once.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures_lite::StreamExt;
use zbus::zvariant::OwnedObjectPath;

use crate::backend::BoxFuture;

/// When no change signal can be had, how often the state is looked at.
pub const POLL: Duration = Duration::from_secs(2);

pub trait LockState: Send + Sync + 'static {
    fn locked(&self) -> BoxFuture<bool>;

    /// Resolves when the state may differ from `known`: on the change
    /// signal, or after a while when there is none. Whoever waits reads
    /// [`LockState::locked`] again.
    fn changed(&self, _known: bool) -> BoxFuture<()> {
        Box::pin(async {
            async_io::Timer::after(POLL).await;
        })
    }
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
    /// `XDG_SESSION_ID`, if the portal runs inside the session.
    session_id: Option<String>,
    conn: Mutex<Option<zbus::Connection>>,
    /// The session's object path, once found.
    session: Mutex<Option<OwnedObjectPath>>,
    warned: AtomicBool,
}

const LOGIND: &str = "org.freedesktop.login1";
const SESSION: &str = "org.freedesktop.login1.Session";
const AUTO: &str = "/org/freedesktop/login1/session/auto";

impl Logind {
    pub fn new(address: Option<String>, session_id: Option<String>) -> Self {
        Self(Arc::new(Inner {
            address,
            session_id: session_id.filter(|s| !s.is_empty()),
            conn: Mutex::new(None),
            session: Mutex::new(None),
            warned: AtomicBool::new(false),
        }))
    }

    /// From the environment: `VICTI_PORTAL_LOGIND_BUS`, else the system bus;
    /// `XDG_SESSION_ID`.
    pub fn from_env() -> Self {
        Self::new(
            std::env::var("VICTI_PORTAL_LOGIND_BUS")
                .ok()
                .filter(|a| !a.is_empty()),
            std::env::var("XDG_SESSION_ID").ok(),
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

    /// The session's own object path: the change signal comes from there,
    /// not from the `auto` alias.
    async fn session_path(&self, conn: &zbus::Connection) -> zbus::Result<OwnedObjectPath> {
        if let Some(p) = self.session.lock().unwrap().clone() {
            return Ok(p);
        }
        let id = match &self.session_id {
            Some(id) => id.clone(),
            None => {
                let auto = proxy(conn, AUTO).await?;
                auto.get_property::<String>("Id").await?
            }
        };
        let manager = zbus::Proxy::new(
            conn,
            LOGIND,
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )
        .await?;
        let path: OwnedObjectPath = manager.call("GetSession", &(id.as_str(),)).await?;
        *self.session.lock().unwrap() = Some(path.clone());
        Ok(path)
    }

    async fn read(&self) -> zbus::Result<bool> {
        let conn = self.connection().await?;
        let path = self.session_path(&conn).await?;
        proxy(&conn, path.as_str())
            .await?
            .get_property::<bool>("LockedHint")
            .await
    }

    /// Waits until the session's `LockedHint` is not `known`: at once if it
    /// already is not, else until its change signal says so.
    async fn change(&self, known: bool) -> zbus::Result<()> {
        let conn = self.connection().await?;
        let path = self.session_path(&conn).await?;
        let session = zbus::proxy::Builder::<zbus::Proxy>::new(&conn)
            .destination(LOGIND)?
            .path(path.clone())?
            .interface(SESSION)?
            .cache_properties(zbus::proxy::CacheProperties::Yes)
            .build()
            .await?;
        let mut changes = session.receive_property_changed::<bool>("LockedHint").await;
        // Subscribed: a change from now on is heard; one before is read here.
        if proxy(&conn, path.as_str())
            .await?
            .get_property::<bool>("LockedHint")
            .await?
            != known
        {
            return Ok(());
        }
        while let Some(change) = changes.next().await {
            if change.get().await.is_ok_and(|now| now != known) {
                return Ok(());
            }
        }
        Err(zbus::Error::Failure("the change signals ended".into()))
    }

    fn forget(&self, err: &zbus::Error) {
        // A connection that failed is made again next time.
        self.conn.lock().unwrap().take();
        self.session.lock().unwrap().take();
        if !self.warned.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "cannot read logind's LockedHint ({err}); as without it, dialogs are shown \
                 and captures answered as if the session were unlocked"
            );
        }
    }
}

/// A proxy of a session object that reads properties afresh.
async fn proxy<'a>(conn: &zbus::Connection, path: &'a str) -> zbus::Result<zbus::Proxy<'a>> {
    zbus::proxy::Builder::<zbus::Proxy>::new(conn)
        .destination(LOGIND)?
        .path(path)?
        .interface(SESSION)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

impl LockState for Logind {
    fn locked(&self) -> BoxFuture<bool> {
        let inner = Arc::clone(&self.0);
        Box::pin(async move {
            match inner.read().await {
                Ok(locked) => locked,
                Err(err) => {
                    inner.forget(&err);
                    false
                }
            }
        })
    }

    fn changed(&self, known: bool) -> BoxFuture<()> {
        let inner = Arc::clone(&self.0);
        Box::pin(async move {
            // The signal, or a look now and then all the same: a signal
            // lost (logind restarted, the bus reconnected) costs at most
            // that long. Without logind, the old polling.
            let signal = async {
                if inner.change(known).await.is_err() {
                    async_io::Timer::after(POLL).await;
                }
            };
            futures_lite::future::or(signal, async {
                async_io::Timer::after(Duration::from_secs(30)).await;
            })
            .await;
        })
    }
}
