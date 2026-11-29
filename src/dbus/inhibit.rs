//! `org.freedesktop.impl.portal.Inhibit`: `Inhibit` holds what the flags
//! ask for (see [`crate::inhibit`]) until the request is closed;
//! `CreateMonitor` makes a session that hears `StateChanged` (whether the
//! screen is locked, as `screensaver-active`; the session is always
//! running, as VictiDE never asks to end it); `QueryEndResponse` has
//! nothing to answer.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use zbus::{
    interface,
    object_server::{ObjectServer, SignalEmitter},
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

use super::{OBJECT_PATH, Portal, option};
use crate::inhibit::Held;

pub struct Inhibit {
    portal: Arc<Portal>,
    monitors: Arc<Mutex<Vec<OwnedObjectPath>>>,
}

impl Inhibit {
    pub fn new(portal: Arc<Portal>) -> Self {
        Self {
            portal,
            monitors: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

/// An inhibition, at the request's handle, until it is closed.
struct InhibitRequest {
    held: Mutex<Option<Held>>,
    handle: OwnedObjectPath,
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl InhibitRequest {
    async fn close(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        super::from_frontend(conn, &header).await?;
        async {
            if let Some(held) = self.held.lock().unwrap().take() {
                tracing::info!(released = ?held.what, "inhibition ended");
            }
            let server = conn.object_server().clone();
            let handle = self.handle.clone();
            // Not from inside this object's own call: on the side.
            conn.executor()
                .spawn(
                    async move {
                        let _ = server.remove::<InhibitRequest, _>(handle.as_ref()).await;
                    },
                    "inhibit request gone",
                )
                .detach();
        }
        .await;
        Ok(())
    }
}

/// A monitoring session.
struct Monitor {
    path: OwnedObjectPath,
    monitors: Arc<Mutex<Vec<OwnedObjectPath>>>,
}

#[interface(name = "org.freedesktop.impl.portal.Session")]
impl Monitor {
    async fn close(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        super::from_frontend(conn, &header).await?;
        self.monitors.lock().unwrap().retain(|p| *p != self.path);
        let server = conn.object_server().clone();
        let path = self.path.clone();
        conn.executor()
            .spawn(
                async move {
                    let _ = server.remove::<Monitor, _>(path.as_ref()).await;
                },
                "monitor gone",
            )
            .detach();
        Ok(())
    }

    #[zbus(signal)]
    async fn closed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        1
    }
}

fn state(locked: bool) -> HashMap<&'static str, Value<'static>> {
    HashMap::from([
        ("screensaver-active", Value::from(locked)),
        ("session-state", Value::from(1u32)),
    ])
}

#[interface(name = "org.freedesktop.impl.portal.Inhibit")]
impl Inhibit {
    #[allow(clippy::too_many_arguments)]
    async fn inhibit(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _window: String,
        flags: u32,
        options: HashMap<String, OwnedValue>,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        super::from_frontend(conn, &header).await?;
        async {
            let reason: String = option(&options, "reason").unwrap_or_default();
            let held = self.portal.inhibitor.inhibit(app_id, flags, reason).await;
            let _ = server
                .at(
                    handle.as_ref(),
                    InhibitRequest {
                        held: Mutex::new(Some(held)),
                        handle: handle.clone(),
                    },
                )
                .await;
        }
        .await;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_monitor(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _window: String,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<u32> {
        super::from_frontend(conn, &header).await?;
        Ok(async {
            tracing::info!(app_id, session = %session_handle.as_str(), "CreateMonitor");
            let exported = server
                .at(
                    session_handle.as_ref(),
                    Monitor {
                        path: session_handle.clone(),
                        monitors: Arc::clone(&self.monitors),
                    },
                )
                .await;
            if !matches!(exported, Ok(true)) {
                return 2;
            }
            let first = {
                let mut m = self.monitors.lock().unwrap();
                m.push(session_handle.clone());
                m.len() == 1
            };
            // The state now, and again whenever the lock changes while some
            // monitor is open.
            let locked = self.portal.lock.locked().await;
            let conn = conn.clone();
            let session = session_handle.clone();
            let emit_now = {
                let conn = conn.clone();
                async move {
                    if let Ok(emitter) = SignalEmitter::new(&conn, OBJECT_PATH) {
                        let _ =
                            Inhibit::state_changed(&emitter, session.as_ref(), state(locked)).await;
                    }
                }
            };
            conn.executor().spawn(emit_now, "monitor state").detach();
            if first {
                let monitors = Arc::clone(&self.monitors);
                let portal = Arc::clone(&self.portal);
                let watch = async move {
                    let mut was = locked;
                    loop {
                        // logind's change signal (or a look now and then).
                        portal.lock.changed(was).await;
                        let open: Vec<OwnedObjectPath> = monitors.lock().unwrap().clone();
                        if open.is_empty() {
                            return;
                        }
                        let now = portal.lock.locked().await;
                        if now != was {
                            was = now;
                            if let Ok(emitter) = SignalEmitter::new(&conn, OBJECT_PATH) {
                                for s in open {
                                    let _ =
                                        Inhibit::state_changed(&emitter, s.as_ref(), state(now))
                                            .await;
                                }
                            }
                        }
                    }
                };
                let executor = self.portal.connection.get().map(|c| c.executor().clone());
                if let Some(executor) = executor {
                    executor.spawn(watch, "lock watch").detach();
                }
            }
            0
        }
        .await)
    }

    async fn query_end_response(
        &self,
        _session_handle: OwnedObjectPath,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        super::from_frontend(conn, &header).await?;
        async {}.await;
        Ok(())
    }

    #[zbus(signal)]
    async fn state_changed(
        emitter: &SignalEmitter<'_>,
        session_handle: ObjectPath<'_>,
        state: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<()>;
}
