//! The `victi-portal` binary on a private bus, and the calls
//! xdg-desktop-portal makes on its impl interfaces.

use std::{
    collections::HashMap,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

use victi_portal::dbus::{BUS_NAME, OBJECT_PATH};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

use super::{Process, private_env};

pub type Results = HashMap<String, OwnedValue>;

pub fn path(p: &str) -> ObjectPath<'_> {
    ObjectPath::try_from(p).unwrap()
}

/// Starts the binary with the private environment; `wayland` is limen's
/// socket, if any. Its log is `dir/victi-portal.log` (or `log`).
pub fn spawn(
    dir: &Path,
    bus: &str,
    wayland: Option<&Path>,
    env: &[(&str, &str)],
    log: &str,
) -> Process {
    let mut command = Command::new(env!("CARGO_BIN_EXE_victi-portal"));
    private_env(&mut command, dir, bus);
    std::fs::create_dir_all(dir.join("run")).unwrap();
    if let Some(socket) = wayland {
        command.env("WAYLAND_DISPLAY", socket);
    }
    command
        .env("VICTI_PORTAL_LOG", "info,victi_portal=debug")
        .env("VICTI_CONFIG_DIR", dir.join("config/victi"))
        .env("VICTI_PORTAL_SCREENSHOT_DIR", dir.join("shots"))
        .stdin(Stdio::null())
        .stderr(std::fs::File::create(dir.join(log)).unwrap());
    for (k, v) in env {
        command.env(k, v);
    }
    Process::spawn("victi-portal", &mut command)
}

pub async fn connect(bus: &str) -> zbus::Connection {
    zbus::connection::Builder::address(bus)
        .unwrap()
        .build()
        .await
        .unwrap()
}

/// A connection that owns `org.freedesktop.portal.Desktop`, as
/// xdg-desktop-portal does: the portal's impl interfaces answer only it.
/// (Taken over by the next one made, so a test's calls may come from
/// several.)
pub async fn connect_frontend(bus: &str) -> zbus::Connection {
    let conn = connect(bus).await;
    use zbus::fdo::RequestNameFlags;
    conn.request_name_with_flags(
        "org.freedesktop.portal.Desktop",
        RequestNameFlags::ReplaceExisting | RequestNameFlags::AllowReplacement,
    )
    .await
    .unwrap();
    conn
}

pub async fn has_owner(client: &zbus::Connection, name: &str) -> bool {
    let dbus = zbus::fdo::DBusProxy::new(client).await.unwrap();
    dbus.name_has_owner(name.try_into().unwrap())
        .await
        .unwrap_or(false)
}

pub async fn wait_owner(client: &zbus::Connection, name: &str) {
    for _ in 0..1000 {
        if has_owner(client, name).await {
            return;
        }
        async_io::Timer::after(Duration::from_millis(20)).await;
    }
    panic!("{name} never appeared on the bus");
}

/// A method of the portal's impl interface.
pub async fn call<R>(
    client: &zbus::Connection,
    interface: &str,
    method: &str,
    body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
) -> zbus::Result<R>
where
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    let proxy = zbus::Proxy::new(client, BUS_NAME, OBJECT_PATH, interface.to_string())
        .await
        .unwrap();
    proxy.call(method, body).await
}

pub const SCREENCAST: &str = "org.freedesktop.impl.portal.ScreenCast";
pub const SCREENSHOT: &str = "org.freedesktop.impl.portal.Screenshot";
pub const SETTINGS: &str = "org.freedesktop.impl.portal.Settings";

/// CreateSession, SelectSources with `options`, Start, as the frontend
/// calls them: the session's path and Start's answer (or SelectSources'
/// if that failed).
pub async fn cast(
    client: &zbus::Connection,
    name: &str,
    options: HashMap<&str, Value<'_>>,
) -> (String, (u32, Results)) {
    let session = format!("/org/freedesktop/portal/desktop/session/t/{name}");
    let (code, _): (u32, Results) = call(
        client,
        SCREENCAST,
        "CreateSession",
        &(
            path(&format!(
                "/org/freedesktop/portal/desktop/request/t/{name}c"
            )),
            path(&session),
            "org.example.Test",
            HashMap::<&str, Value<'_>>::new(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(code, 0, "CreateSession");
    let (code, results): (u32, Results) = call(
        client,
        SCREENCAST,
        "SelectSources",
        &(
            path(&format!(
                "/org/freedesktop/portal/desktop/request/t/{name}s"
            )),
            path(&session),
            "org.example.Test",
            options,
        ),
    )
    .await
    .unwrap();
    if code != 0 {
        return (session, (code, results));
    }
    let answer = call(
        client,
        SCREENCAST,
        "Start",
        &(
            path(&format!(
                "/org/freedesktop/portal/desktop/request/t/{name}t"
            )),
            path(&session),
            "org.example.Test",
            "",
            HashMap::<&str, Value<'_>>::new(),
        ),
    )
    .await
    .unwrap();
    (session, answer)
}

pub fn streams(results: &Results) -> Vec<(u32, Results)> {
    results["streams"].try_clone().unwrap().try_into().unwrap()
}

/// A non-interactive `Screenshot`: its answer.
pub async fn screenshot(client: &zbus::Connection, name: &str) -> (u32, Results) {
    call(
        client,
        SCREENSHOT,
        "Screenshot",
        &(
            path(&format!("/org/freedesktop/portal/desktop/request/t/{name}")),
            "org.example.Test",
            "",
            HashMap::<&str, Value<'_>>::new(),
        ),
    )
    .await
    .unwrap()
}

/// The last lines of a log, for a failing test's output.
pub fn tail(path: &Path, lines: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}
