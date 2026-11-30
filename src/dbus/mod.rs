//! The D-Bus side: `org.freedesktop.impl.portal.desktop.victi` at
//! `/org/freedesktop/portal/desktop`, called by xdg-desktop-portal.
//!
//! - [`screencast`][]: `org.freedesktop.impl.portal.ScreenCast` (version 5)
//! - [`screenshot`][]: `org.freedesktop.impl.portal.Screenshot` (version 2)
//! - [`settings`][]: `org.freedesktop.impl.portal.Settings` (version 2)
//! - [`session`][]: the `Session` and `Request` objects those create
//! - [`screensaver`][]: `org.freedesktop.ScreenSaver` and
//!   `org.freedesktop.PowerManagement.Inhibit` for unsandboxed programs,
//!   under their own bus names on the same connection
//!
//! `RemoteDesktop` (input injection) is not served yet.

pub mod access;
pub mod captures;
pub mod inhibit;
pub mod screencast;
pub mod screensaver;
pub mod screenshot;
pub mod session;
pub mod settings;
pub mod wallpaper;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::{
    backend::Backend,
    config::Config,
    grants::Grants,
    inhibit::Inhibitor,
    lock::{LockState, NeverLocked},
    picker::{Configured, Ui},
    restore::Restore,
    source::SourceInfo,
};

pub const BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.victi";
pub const OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";

/// The frontend's bus name: only its owner may call the impl interfaces.
pub const FRONTEND: &str = "org.freedesktop.portal.Desktop";

/// Refuses a call that does not come from xdg-desktop-portal: the caller's
/// unique name must own [`FRONTEND`]. Flatpak's D-Bus proxy already keeps
/// sandboxed applications away from `org.freedesktop.impl.portal.*`; this
/// keeps out the session's other processes too, so that no request skips
/// the frontend's own checks (the permission store, Access before a
/// non-interactive screenshot) or claims another application's app id.
///
/// The owner is asked of the bus for every call (`GetNameOwner`), never
/// kept: the frontend may start after the portal, be restarted (a new
/// unique name), or be replaced, and the answer is whoever owns the name
/// when the call is handled. Unique names are never given twice, so a
/// frontend that went away cannot be confused with the one that came
/// after it. (Tested across restarts in `tests/restart.rs`.)
pub async fn from_frontend(
    conn: &zbus::Connection,
    header: &zbus::message::Header<'_>,
) -> zbus::fdo::Result<()> {
    let Some(sender) = header.sender() else {
        return Err(zbus::fdo::Error::AccessDenied(
            "a call with no sender".into(),
        ));
    };
    let dbus = zbus::fdo::DBusProxy::new(conn).await?;
    let owner = dbus
        .get_name_owner(zbus::names::BusName::try_from(FRONTEND).expect("a bus name"))
        .await
        .ok();
    if owner
        .as_ref()
        .is_some_and(|o| o.as_str() == sender.as_str())
    {
        return Ok(());
    }
    let member = header.member().map(|m| m.to_string()).unwrap_or_default();
    // Who the frontend is now, so a refusal says why: nobody (it is not
    // running), or another connection.
    let frontend = owner.as_ref().map_or("nobody", |o| o.as_str());
    tracing::warn!(
        sender = sender.as_str(),
        member,
        frontend,
        "refused a call that does not come from xdg-desktop-portal"
    );
    Err(zbus::fdo::Error::AccessDenied(format!(
        "only {FRONTEND} may call this"
    )))
}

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
    pub restore: Option<Restore>,
    pub selected: bool,
    pub started: bool,
    /// Backend stream ids.
    pub streams: Vec<u64>,
    /// What is shared, with each stream's PipeWire node.
    pub shared: Vec<(SourceInfo, u32)>,
    /// When the streams started (seconds since 1970).
    pub since: u64,
}

/// What the portal is made of: the screen and the questions to the user.
/// Tests put fakes here.
pub struct Services {
    pub backend: Arc<dyn Backend>,
    pub ui: Arc<dyn Ui>,
    /// Whether the session is locked (no dialog then).
    pub lock: Arc<dyn LockState>,
    /// What the Inhibit portal holds with.
    pub inhibitor: Arc<dyn Inhibitor>,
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
            inhibitor: Arc::new(crate::inhibit::Nothing),
        }
    }
}

/// Shared by every interface.
pub struct Portal {
    pub backend: Arc<dyn Backend>,
    pub ui: Arc<dyn Ui>,
    pub lock: Arc<dyn LockState>,
    pub inhibitor: Arc<dyn Inhibitor>,
    pub config: Config,
    pub sessions: Mutex<HashMap<OwnedObjectPath, CastSession>>,
    /// Remembered choices.
    pub grants: Grants,
    /// Whether the indicator was last told something is captured.
    indicator_on: std::sync::atomic::AtomicBool,
    pub connection: OnceLock<zbus::Connection>,
}

impl Portal {
    pub fn new(services: Services, config: Config) -> Arc<Self> {
        let grants = Grants::open(config.state_dir.as_deref());
        Arc::new(Self {
            grants,
            indicator_on: std::sync::atomic::AtomicBool::new(false),
            backend: services.backend,
            ui: services.ui,
            lock: services.lock,
            inhibitor: services.inhibitor,
            config,
            sessions: Mutex::new(HashMap::new()),
            connection: OnceLock::new(),
        })
    }

    /// Whether the session is locked: then no dialog opens and every
    /// capture request (and Access, and Wallpaper) fails.
    pub async fn locked(&self) -> bool {
        let locked = self.lock.locked().await;
        if locked {
            tracing::warn!("the session is locked: the request fails, no dialog opens");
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
        self.captures_changed().await;
    }

    /// The sessions changed: the shell hears it (`Captures1`'s properties,
    /// and the `indicator` command when something starts or stops being
    /// captured).
    pub async fn captures_changed(&self) {
        let active = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .any(|s| !s.shared.is_empty());
        let was = self
            .indicator_on
            .swap(active, std::sync::atomic::Ordering::Relaxed);
        if was != active {
            run_indicator(self.config.indicator.as_deref(), active);
        }
        let Some(conn) = self.connection.get() else {
            return;
        };
        if let Ok(iface) = conn
            .object_server()
            .interface::<_, captures::Captures>(captures::PATH)
            .await
        {
            let emitter = iface.signal_emitter();
            let captures = iface.get().await;
            let _ = captures.sessions_changed(emitter).await;
            let _ = captures.active_changed(emitter).await;
        }
    }

    /// The remembered choices changed.
    pub async fn remembered_changed(&self) {
        let Some(conn) = self.connection.get() else {
            return;
        };
        if let Ok(iface) = conn
            .object_server()
            .interface::<_, captures::Captures>(captures::PATH)
            .await
        {
            let _ = iface
                .get()
                .await
                .remembered_changed(iface.signal_emitter())
                .await;
        }
    }
}

/// Runs the indicator command (`portal.toml`'s `indicator`, words split at
/// spaces, no shell) with `on` or `off`, without waiting for it.
fn run_indicator(command: Option<&str>, on: bool) {
    let Some(command) = command.filter(|c| !c.trim().is_empty()) else {
        return;
    };
    let mut words = command.split_whitespace();
    let Some(program) = words.next() else { return };
    let mut cmd = std::process::Command::new(program);
    cmd.args(words)
        .arg(if on { "on" } else { "off" })
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            // Reaped on the side.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => tracing::debug!("the indicator command {command:?}: {e}"),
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
        .serve_at(OBJECT_PATH, inhibit::Inhibit::new(Arc::clone(&portal)))?
        .serve_at(OBJECT_PATH, wallpaper::Wallpaper::new(Arc::clone(&portal)))?
        .serve_at(captures::PATH, captures::Captures::new(Arc::clone(&portal)))?
        .build()
        .await?;
    conn.executor()
        .spawn(
            settings::Settings::emit(conn.clone(), changes),
            "setting changes",
        )
        .detach();
    let _ = portal.connection.set(conn.clone());
    // The older inhibit APIs of the session bus, held as Inhibit holds.
    screensaver::serve(&conn, Arc::clone(&portal.inhibitor)).await;
    Ok((conn, portal))
}
