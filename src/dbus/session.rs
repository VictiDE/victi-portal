//! `org.freedesktop.impl.portal.Session` and
//! `org.freedesktop.impl.portal.Request` objects.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use zbus::{interface, object_server::SignalEmitter, zvariant::OwnedObjectPath};

use super::Portal;

/// A screen cast session, at the path xdg-desktop-portal chose.
pub struct SessionObject {
    pub portal: Arc<Portal>,
    pub path: OwnedObjectPath,
}

#[interface(name = "org.freedesktop.impl.portal.Session")]
impl SessionObject {
    /// The application (through the frontend) ends the session.
    async fn close(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        super::from_frontend(conn, &header).await?;
        async {
            let portal = Arc::clone(&self.portal);
            let path = self.path.clone();
            // Removing this object from inside its own method call would wait
            // for the call to finish; do it on the side.
            if let Some(conn) = self.portal.connection.get() {
                conn.executor()
                    .spawn(
                        async move { portal.close_session(&path, false).await },
                        "close session",
                    )
                    .detach();
            }
        }
        .await;
        Ok(())
    }

    /// The backend ended the session.
    #[zbus(signal)]
    pub async fn closed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        1
    }
}

/// A request in progress, at the handle xdg-desktop-portal passed. `Close`
/// marks it as cancelled: a dialog it shows goes away and the request
/// answers 1.
pub struct RequestObject {
    pub cancelled: Arc<AtomicBool>,
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl RequestObject {
    async fn close(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        super::from_frontend(conn, &header).await?;
        self.cancelled.store(true, Ordering::Relaxed);
        Ok(())
    }
}

/// Exports a `Request` at `handle` while it lives.
pub struct RequestGuard {
    conn: zbus::Connection,
    handle: OwnedObjectPath,
    pub cancelled: Arc<AtomicBool>,
}

impl RequestGuard {
    pub async fn new(conn: &zbus::Connection, handle: &OwnedObjectPath) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let _ = conn
            .object_server()
            .at(
                handle.as_ref(),
                RequestObject {
                    cancelled: Arc::clone(&cancelled),
                },
            )
            .await;
        Self {
            conn: conn.clone(),
            handle: handle.clone(),
            cancelled,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub async fn finish(self) {
        let _ = self
            .conn
            .object_server()
            .remove::<RequestObject, _>(self.handle.as_ref())
            .await;
    }
}
