//! The D-Bus side: `org.freedesktop.impl.portal.desktop.victi` at
//! `/org/freedesktop/portal/desktop`, called by xdg-desktop-portal.
//!
//! - [`screencast`][]: `org.freedesktop.impl.portal.ScreenCast` (version 5)
//! - [`screenshot`][]: `org.freedesktop.impl.portal.Screenshot` (version 2)
//! - [`settings`][]: `org.freedesktop.impl.portal.Settings` (version 2)
//! - [`session`][]: the `Session` and `Request` objects those create
//!
//! `RemoteDesktop` (input injection) is not served yet.

pub mod access;
pub mod screencast;
pub mod screenshot;
pub mod session;
pub mod settings;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::{
    backend::Backend,
    config::Config,
    lock::{LockState, NeverLocked},
    picker::{Configured, Ui},
    restore::Remembered,
};

pub const BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.victi";
pub const OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";

/// Response codes of portal requests.
pub mod response {
    pub const SUCCESS: u32 = 0;
    pub const CANCELLED: u32 = 1;
    pub const OTHER: u32 = 2;
}

pub type Results = HashMap<String, OwnedValue>;

/// An option from `a{sv}`, converted.
pub fn option<T>(options: &HashMap<String, OwnedValue>, key: &str) -> Option<T>
where
    T: TryFrom<OwnedValue>,
{
    options
        .get(key)
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| T::try_from(v).ok())
}

pub fn value<'a>(v: impl Into<Value<'a>>) -> OwnedValue {
    OwnedValue::try_from(v.into()).expect("a value without file descriptors")
}

/// A screen cast session's state.
#[derive(Debug, Default)]
pub struct CastSession {
    pub app_id: String,
    pub types: u32,
    pub multiple: bool,
    pub cursor_mode: u32,
    pub persist_mode: u32,
    pub restore: Option<Vec<Remembered>>,
    pub selected: bool,
    pub started: bool,
    /// Backend stream ids.
    pub streams: Vec<u64>,
}

/// What the portal is made of: the screen and the questions to the user.
/// Tests put fakes here.
pub struct Services {
    pub backend: Arc<dyn Backend>,
    pub ui: Arc<dyn Ui>,
    /// Whether the session is locked (no dialog then).
    pub lock: Arc<dyn LockState>,
}

impl Services {
    /// `backend`, with the answers of `config` instead of dialogs.
    pub fn configured(backend: Arc<dyn Backend>, config: &Config) -> Self {
        let ui = Arc::new(Configured::new(
            Arc::clone(&backend),
            config.source.as_deref(),
            config.access_answer().unwrap_or(false),
        ));
        Self {
            backend,
            ui,
            lock: Arc::new(NeverLocked),
        }
    }
}

/// Shared by every interface.
pub struct Portal {
    pub backend: Arc<dyn Backend>,
    pub ui: Arc<dyn Ui>,
    pub lock: Arc<dyn LockState>,
    pub config: Config,
    pub sessions: Mutex<HashMap<OwnedObjectPath, CastSession>>,
    pub connection: OnceLock<zbus::Connection>,
}

impl Portal {
    pub fn new(services: Services, config: Config) -> Arc<Self> {
        Arc::new(Self {
            backend: services.backend,
            ui: services.ui,
            lock: services.lock,
            config,
            sessions: Mutex::new(HashMap::new()),
            connection: OnceLock::new(),
        })
    }

    /// Whether a dialog must not be shown now: the session is locked and
    /// the `Ui` would ask someone.
    pub async fn locked(&self) -> bool {
        if !self.ui.interactive() {
            return false;
        }
        let locked = self.lock.locked().await;
        if locked {
            tracing::warn!("the session is locked: no dialog is shown, the request fails");
        }
        locked
    }

    /// Ends a session: stops its streams, removes its object, and if the
    /// backend ended it (`emit`), tells xdg-desktop-portal with `Closed`.
    pub async fn close_session(&self, path: &OwnedObjectPath, emit: bool) {
        let session = self.sessions.lock().unwrap().remove(path);
        let Some(session) = session else {
            return;
        };
        for id in session.streams {
            self.backend.stop_stream(id);
        }
        if let Some(conn) = self.connection.get() {
            if emit
                && let Ok(emitter) = zbus::object_server::SignalEmitter::new(conn, path.as_ref())
            {
                let _ = session::SessionObject::closed(&emitter).await;
            }
            let _ = conn
                .object_server()
                .remove::<session::SessionObject, _>(path.as_ref())
                .await;
        }
        tracing::info!(session = %path.as_str(), "session closed");
    }
}

/// Serves the portal on `builder`'s bus (the session bus, or a private
/// one in tests) and owns the well-known name, answering without dialogs
/// (as `config` says).
pub async fn serve(
    builder: zbus::connection::Builder<'_>,
    backend: Arc<dyn Backend>,
    config: Config,
) -> zbus::Result<(zbus::Connection, Arc<Portal>)> {
    let services = Services::configured(backend, &config);
    serve_with(builder, services, config).await
}

/// [`serve`] with the services given.
pub async fn serve_with(
    builder: zbus::connection::Builder<'_>,
    services: Services,
    config: Config,
) -> zbus::Result<(zbus::Connection, Arc<Portal>)> {
    let dir = config.victi_config_dir();
    let portal = Portal::new(services, config);
    let (settings, changes) = match &dir {
        Some(dir) => settings::Settings::start(dir),
        None => {
            tracing::warn!("no settings directory (no HOME); the theme is the defaults");
            settings::Settings::start(std::path::Path::new("/nonexistent/victi"))
        }
    };
    let conn = builder
        .name(BUS_NAME)?
        .serve_at(
            OBJECT_PATH,
            screencast::ScreenCast::new(Arc::clone(&portal)),
        )?
        .serve_at(
            OBJECT_PATH,
            screenshot::Screenshot::new(Arc::clone(&portal)),
        )?
        .serve_at(OBJECT_PATH, settings)?
        .serve_at(OBJECT_PATH, access::Access::new(Arc::clone(&portal)))?
        .build()
        .await?;
    conn.executor()
        .spawn(
            settings::Settings::emit(conn.clone(), changes),
            "setting changes",
        )
        .detach();
    let _ = portal.connection.set(conn.clone());
    Ok((conn, portal))
}
