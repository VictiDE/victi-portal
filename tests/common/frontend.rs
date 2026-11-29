//! The real xdg-desktop-portal (`/usr/lib/xdg-desktop-portal`) on the
//! test's private bus, choosing victi-portal through `data/victi.portal`
//! and `data/victi-portals.conf` (`XDG_CURRENT_DESKTOP=victi`), and the
//! calls an application makes on it.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use futures_lite::StreamExt;
use victi_portal::backend::with_timeout;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

use super::{Process, private_env};

pub const FRONTEND: &str = "/usr/lib/xdg-desktop-portal";
pub const DESKTOP: &str = "org.freedesktop.portal.Desktop";
pub const DESKTOP_PATH: &str = "/org/freedesktop/portal/desktop";

pub fn available() -> bool {
    Path::new(FRONTEND).exists()
}

/// Puts the portal files where the frontend looks and starts it.
pub fn start(dir: &Path, bus: &str) -> Process {
    let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
    let portals = dir.join("portals");
    std::fs::create_dir_all(&portals).unwrap();
    std::fs::copy(data.join("victi.portal"), portals.join("victi.portal")).unwrap();
    let conf = dir.join("config/xdg-desktop-portal");
    std::fs::create_dir_all(&conf).unwrap();
    for to in [
        conf.join("victi-portals.conf"),
        portals.join("victi-portals.conf"),
    ] {
        std::fs::copy(data.join("victi-portals.conf"), to).unwrap();
    }
    let mut command = Command::new(FRONTEND);
    private_env(&mut command, dir, bus);
    command
        .env("XDG_CURRENT_DESKTOP", "victi")
        .env("XDG_DESKTOP_PORTAL_DIR", &portals)
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(dir.join("xdp.out")).unwrap())
        .stderr(std::fs::File::create(dir.join("xdp.log")).unwrap());
    Process::spawn("xdg-desktop-portal", &mut command)
}

pub type Results = HashMap<String, OwnedValue>;

/// Calls a portal method that answers through a Request's `Response`.
pub async fn request(
    client: &zbus::Connection,
    interface: &str,
    method: &str,
    token: &str,
    body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
    timeout: Duration,
) -> (u32, Results) {
    let sender = client
        .unique_name()
        .unwrap()
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    let path = format!("{DESKTOP_PATH}/request/{sender}/{token}");
    let req = zbus::Proxy::new(client, DESKTOP, path, "org.freedesktop.portal.Request")
        .await
        .unwrap();
    let mut responses = req.receive_signal("Response").await.unwrap();
    let proxy = zbus::Proxy::new(client, DESKTOP, DESKTOP_PATH, interface.to_string())
        .await
        .unwrap();
    let handle: OwnedObjectPath = proxy.call(method, body).await.unwrap();
    assert!(handle.as_str().ends_with(token), "handle {handle:?}");
    let message = with_timeout(timeout, async {
        responses
            .next()
            .await
            .ok_or_else(|| anyhow::anyhow!("no Response"))
    })
    .await
    .unwrap_or_else(|e| panic!("{method}: {e}"));
    message.body().deserialize().unwrap()
}
