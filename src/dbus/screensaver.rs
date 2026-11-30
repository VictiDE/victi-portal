// Parts of this file are adapted from niri (https://github.com/YaLTeR/niri),
// src/dbus/freedesktop_screensaver.rs at commit 0e0d706c, Copyright (C) the niri authors, GPL-3.0-or-later.
// Modified for VictiDE by The VictiDE authors, 2026-11-30.

//! The session bus's older inhibit APIs, for programs outside a sandbox
//! that do not use the Inhibit portal (Chromium and Electron, Firefox, VLC,
//! mpv, SDL games):
//!
//! - `org.freedesktop.ScreenSaver` at `/org/freedesktop/ScreenSaver` and
//!   `/ScreenSaver`: `Inhibit(application, reason) -> cookie` holds idleness
//!   back (no lock for idleness, no blanking), `UnInhibit(cookie)` lets go;
//! - `org.freedesktop.PowerManagement.Inhibit` at
//!   `/org/freedesktop/PowerManagement/Inhibit` (bus names
//!   `org.freedesktop.PowerManagement` and
//!   `org.freedesktop.PowerManagement.Inhibit`): the same for suspend, and
//!   `HasInhibit`.
//!
//! Each cookie holds what the Inhibit portal holds for the same flag
//! ([`crate::inhibit`]): idle is logind's `idle` lock and a Wayland idle
//! inhibitor on the portal's one-pixel surface (what victi-lock's idle lock
//! and limen's idleness honour), suspend is logind's `sleep` lock. logind's
//! locks name the application and its reason, so the shell's session menu
//! (which reads logind's inhibitors) says who holds one.
//!
//! A cookie belongs to the connection that asked for it: only that
//! connection may let it go, and when the connection leaves the bus
//! (`NameOwnerChanged`) every cookie it held goes with it. Cookies start
//! at 1 (some programs take 0 for "none").
//!
//! The names are asked for without taking them from another program: if
//! another program serves them (a screensaver daemon the user runs), the
//! portal says so once in its log and waits in the bus's queue, answering
//! when that program lets go.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use futures_lite::StreamExt;
use zbus::{
    fdo, interface,
    message::Header,
    names::{BusName, OwnedUniqueName, WellKnownName},
};

use crate::inhibit::{Held, Inhibitor, flags};

pub const SCREENSAVER: &str = "org.freedesktop.ScreenSaver";
pub const SCREENSAVER_PATHS: [&str; 2] = ["/org/freedesktop/ScreenSaver", "/ScreenSaver"];
pub const POWER_MANAGEMENT: [&str; 2] = [
    "org.freedesktop.PowerManagement",
    "org.freedesktop.PowerManagement.Inhibit",
];
pub const POWER_MANAGEMENT_PATH: &str = "/org/freedesktop/PowerManagement/Inhibit";

/// Cookies one connection may hold at once on one interface: a program
/// that never lets go cannot make the portal open connections without end.
pub const PER_CALLER: usize = 16;

struct Cookie {
    owner: OwnedUniqueName,
    app: String,
    _held: Held,
}

#[derive(Default)]
struct State {
    next: u32,
    cookies: HashMap<u32, Cookie>,
}

/// The cookies of one interface, and what each holds.
#[derive(Clone)]
pub struct Cookies {
    /// The interface, for the log.
    api: &'static str,
    /// The Inhibit portal's flag a cookie holds.
    flag: u32,
    inhibitor: Arc<dyn Inhibitor>,
    state: Arc<Mutex<State>>,
}

impl Cookies {
    fn new(api: &'static str, flag: u32, inhibitor: Arc<dyn Inhibitor>) -> Self {
        Self {
            api,
            flag,
            inhibitor,
            state: Arc::new(Mutex::new(State {
                next: 1,
                cookies: HashMap::new(),
            })),
        }
    }

    /// How many cookies are held.
    pub fn len(&self) -> usize {
        self.state.lock().unwrap().cookies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    async fn inhibit(
        &self,
        conn: &zbus::Connection,
        header: &Header<'_>,
        app: &str,
        reason: &str,
    ) -> fdo::Result<u32> {
        let Some(sender) = header.sender() else {
            return Err(fdo::Error::Failed("no sender".into()));
        };
        let owner = OwnedUniqueName::from(sender.to_owned());
        let mine = |s: &State| s.cookies.values().filter(|c| c.owner == owner).count();
        if mine(&self.state.lock().unwrap()) >= PER_CALLER {
            return Err(fdo::Error::LimitsExceeded(format!(
                "at most {PER_CALLER} inhibitors per connection"
            )));
        }
        let reason = if reason.is_empty() {
            format!("asked through {}", self.api)
        } else {
            reason.to_string()
        };
        let held = self
            .inhibitor
            .inhibit(app.to_string(), self.flag, reason)
            .await;
        let cookie = {
            let mut s = self.state.lock().unwrap();
            let mut cookie = None;
            for _ in 0..3 {
                let c = s.next;
                s.next = s.next.wrapping_add(1).max(1);
                if !s.cookies.contains_key(&c) {
                    cookie = Some(c);
                    break;
                }
            }
            let Some(cookie) = cookie else {
                return Err(fdo::Error::Failed("no cookie is free".into()));
            };
            s.cookies.insert(
                cookie,
                Cookie {
                    owner: owner.clone(),
                    app: app.to_string(),
                    _held: held,
                },
            );
            cookie
        };
        tracing::info!(
            api = self.api,
            app,
            cookie,
            caller = owner.as_str(),
            "inhibited"
        );
        // The caller may have left while this was being held: its
        // `NameOwnerChanged` then came before the cookie was there to go.
        let there = match fdo::DBusProxy::new(conn).await {
            Ok(dbus) => dbus
                .name_has_owner(BusName::Unique(owner.as_ref()))
                .await
                .unwrap_or(true),
            Err(_) => true,
        };
        if !there {
            self.forget(&owner);
        }
        Ok(cookie)
    }

    fn uninhibit(&self, header: &Header<'_>, cookie: u32) -> fdo::Result<()> {
        let sender = header.sender().map(|s| s.as_str().to_string());
        let gone = {
            let mut s = self.state.lock().unwrap();
            match s.cookies.get(&cookie) {
                None => return Err(fdo::Error::InvalidArgs(format!("no cookie {cookie}"))),
                Some(c) if Some(c.owner.as_str()) != sender.as_deref() => {
                    return Err(fdo::Error::AccessDenied(format!(
                        "cookie {cookie} belongs to another connection"
                    )));
                }
                Some(_) => s.cookies.remove(&cookie),
            }
        };
        if let Some(c) = gone {
            tracing::info!(api = self.api, app = c.app, cookie, "uninhibited");
        }
        Ok(())
    }

    /// Lets go of every cookie of `owner`, a connection that left.
    fn forget(&self, owner: &str) {
        let gone: Vec<(u32, Cookie)> = {
            let mut s = self.state.lock().unwrap();
            let ids: Vec<u32> = s
                .cookies
                .iter()
                .filter(|(_, c)| c.owner.as_str() == owner)
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter()
                .filter_map(|id| s.cookies.remove(&id).map(|c| (id, c)))
                .collect()
        };
        for (cookie, c) in gone {
            tracing::info!(
                api = self.api,
                app = c.app,
                cookie,
                caller = owner,
                "the caller left: uninhibited"
            );
        }
    }
}

/// `org.freedesktop.ScreenSaver`.
pub struct ScreenSaver(pub Cookies);

#[interface(name = "org.freedesktop.ScreenSaver")]
impl ScreenSaver {
    async fn inhibit(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
        application_name: &str,
        reason_for_inhibit: &str,
    ) -> fdo::Result<u32> {
        self.0
            .inhibit(conn, &header, application_name, reason_for_inhibit)
            .await
    }

    async fn un_inhibit(&self, #[zbus(header)] header: Header<'_>, cookie: u32) -> fdo::Result<()> {
        self.0.uninhibit(&header, cookie)
    }
}

/// `org.freedesktop.PowerManagement.Inhibit`.
pub struct PowerManagement(pub Cookies);

#[interface(name = "org.freedesktop.PowerManagement.Inhibit")]
impl PowerManagement {
    async fn inhibit(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
        application: &str,
        reason: &str,
    ) -> fdo::Result<u32> {
        let cookie = self.0.inhibit(conn, &header, application, reason).await?;
        self.changed(conn).await;
        Ok(cookie)
    }

    async fn un_inhibit(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
        cookie: u32,
    ) -> fdo::Result<()> {
        self.0.uninhibit(&header, cookie)?;
        self.changed(conn).await;
        Ok(())
    }

    async fn has_inhibit(&self) -> bool {
        !self.0.is_empty()
    }

    #[zbus(signal)]
    async fn has_inhibit_changed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        has_inhibit: bool,
    ) -> zbus::Result<()>;
}

impl PowerManagement {
    async fn changed(&self, conn: &zbus::Connection) {
        if let Ok(emitter) = zbus::object_server::SignalEmitter::new(conn, POWER_MANAGEMENT_PATH) {
            let _ = Self::has_inhibit_changed(&emitter, !self.0.is_empty()).await;
        }
    }
}

/// Serves both interfaces on `conn` and asks for their names. Nothing here
/// is fatal: a name another program holds, or a bus that refuses it, is
/// said once in the log and the portal goes on without it.
pub async fn serve(conn: &zbus::Connection, inhibitor: Arc<dyn Inhibitor>) -> (Cookies, Cookies) {
    let screensaver = Cookies::new(SCREENSAVER, flags::IDLE, Arc::clone(&inhibitor));
    let power = Cookies::new(POWER_MANAGEMENT[1], flags::SUSPEND, inhibitor);

    // Hear callers leave before anyone can call.
    let left = match fdo::DBusProxy::new(conn).await {
        Ok(dbus) => dbus
            .receive_name_owner_changed_with_args(&[(2, "")])
            .await
            .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    match left {
        Ok(mut left) => {
            let (s, p) = (screensaver.clone(), power.clone());
            let conn2 = conn.clone();
            let watch = async move {
                while let Some(signal) = left.next().await {
                    let Ok(args) = signal.args() else { continue };
                    let BusName::Unique(name) = args.name() else {
                        continue;
                    };
                    let had_power = !p.is_empty();
                    s.forget(name.as_str());
                    p.forget(name.as_str());
                    if had_power
                        && p.is_empty()
                        && let Ok(emitter) =
                            zbus::object_server::SignalEmitter::new(&conn2, POWER_MANAGEMENT_PATH)
                    {
                        let _ = PowerManagement::has_inhibit_changed(&emitter, false).await;
                    }
                }
            };
            conn.executor()
                .spawn(watch, "inhibit callers leaving")
                .detach();
        }
        Err(e) => tracing::warn!(
            "cannot hear callers leave ({e}): their cookies stay until they let go of them"
        ),
    }

    let server = conn.object_server();
    for path in SCREENSAVER_PATHS {
        if let Err(e) = server.at(path, ScreenSaver(screensaver.clone())).await {
            tracing::warn!("cannot serve {SCREENSAVER} at {path}: {e}");
        }
    }
    if let Err(e) = server
        .at(POWER_MANAGEMENT_PATH, PowerManagement(power.clone()))
        .await
    {
        tracing::warn!(
            "cannot serve {} at {POWER_MANAGEMENT_PATH}: {e}",
            POWER_MANAGEMENT[1]
        );
    }
    for name in std::iter::once(SCREENSAVER).chain(POWER_MANAGEMENT) {
        own(conn, name).await;
    }
    (screensaver, power)
}

/// Asks for `name`, queued behind a program that holds it.
async fn own(conn: &zbus::Connection, name: &'static str) {
    // Heard before asking, so that a name given at once is not missed.
    let acquired = match fdo::DBusProxy::new(conn).await {
        Ok(dbus) => dbus
            .receive_name_acquired_with_args(&[(0, name)])
            .await
            .ok(),
        Err(_) => None,
    };
    // No flags (zbus's default would replace the owner): never take the
    // name from its owner, wait in the queue behind it.
    match conn
        .request_name_with_flags(name, enumflags2::BitFlags::empty())
        .await
    {
        Ok(fdo::RequestNameReply::PrimaryOwner | fdo::RequestNameReply::AlreadyOwner) => {
            tracing::info!("serving {name}");
        }
        Ok(fdo::RequestNameReply::InQueue) => {
            let owner = match fdo::DBusProxy::new(conn).await {
                Ok(dbus) => dbus
                    .get_name_owner(BusName::WellKnown(
                        WellKnownName::from_static_str_unchecked(name),
                    ))
                    .await
                    .map(|o| o.to_string())
                    .unwrap_or_else(|_| "another program".into()),
                Err(_) => "another program".into(),
            };
            tracing::warn!(
                "{name} is served by {owner}; the portal waits until it lets go and answers then"
            );
            if let Some(mut acquired) = acquired {
                conn.executor()
                    .spawn(
                        async move {
                            if acquired.next().await.is_some() {
                                tracing::info!("serving {name}: its owner let go");
                            }
                        },
                        "name acquired",
                    )
                    .detach();
            }
        }
        Ok(fdo::RequestNameReply::Exists) => {
            tracing::warn!("{name} is served by another program; the portal does not serve it");
        }
        Err(e) => tracing::warn!("cannot own {name}: {e}; the portal does not serve it"),
    }
}
