//! The theme through the real frontend: `/usr/lib/xdg-desktop-portal` on a
//! private bus with `XDG_CURRENT_DESKTOP=victi`, our `victi.portal` and
//! `victi-portals.conf`, and this crate's D-Bus service in the test process
//! (with no screen behind it: only `Settings` is asked). An application's
//! calls on `org.freedesktop.portal.Settings` see the colour scheme of
//! `victi.toml`, and see it change when the file is rewritten.
//!
//! Skipped (with a message) without xdg-desktop-portal.

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

use common::{Bus, Process, TestDir, private_env};
use futures_lite::StreamExt;
use victi_portal::{
    backend::{Backend, BoxFuture, with_timeout},
    config::Config,
    dbus,
    image::RgbaImage,
    source::SourceInfo,
    stream::StreamStarted,
};
use zbus::zvariant::OwnedValue;

const FRONTEND: &str = "/usr/lib/xdg-desktop-portal";
const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const DESKTOP_PATH: &str = "/org/freedesktop/portal/desktop";
const SETTINGS: &str = "org.freedesktop.portal.Settings";
const APPEARANCE: &str = "org.freedesktop.appearance";

/// A backend with no screen: this test only asks for settings.
struct NoScreen;

impl Backend for NoScreen {
    fn source_types(&self) -> u32 {
        0
    }
    fn cursor_modes(&self) -> u32 {
        0
    }
    fn sources(&self) -> BoxFuture<anyhow::Result<Vec<SourceInfo>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn start_stream(
        &self,
        _: SourceInfo,
        _: u32,
        _: Box<dyn FnOnce() + Send>,
    ) -> BoxFuture<anyhow::Result<(u64, StreamStarted)>> {
        Box::pin(async { Err(anyhow::anyhow!("no screen")) })
    }
    fn stop_stream(&self, _: u64) {}
    fn screenshot(&self, _: SourceInfo) -> BoxFuture<anyhow::Result<RgbaImage>> {
        Box::pin(async { Err(anyhow::anyhow!("no screen")) })
    }
    fn pointer_position(&self, _: SourceInfo) -> BoxFuture<Option<(i32, i32)>> {
        Box::pin(async { None })
    }
}

fn victi_toml(scheme: &str, accent: &str) -> String {
    format!("version = 1\n[appearance]\nscheme = \"{scheme}\"\naccent = \"{accent}\"\n")
}

/// Replaces the file the way an editor does.
fn write_atomic(path: &Path, text: &str) {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

async fn wait_owner(client: &zbus::Connection, name: &str) {
    let dbus = zbus::fdo::DBusProxy::new(client).await.unwrap();
    for _ in 0..500 {
        if dbus
            .name_has_owner(name.try_into().unwrap())
            .await
            .unwrap_or(false)
        {
            return;
        }
        async_io::Timer::after(Duration::from_millis(20)).await;
    }
    panic!("{name} never appeared on the bus");
}

async fn read_one(proxy: &zbus::Proxy<'_>, namespace: &str, key: &str) -> OwnedValue {
    proxy.call("ReadOne", &(namespace, key)).await.unwrap()
}

#[test]
fn applications_read_the_colour_scheme_through_xdg_desktop_portal() {
    if !Path::new(FRONTEND).exists() {
        crate::skip::skipped(format_args!("skipping: no {FRONTEND}"));
        return;
    }
    let dir = TestDir::new("settings-frontend");
    let bus = Bus::start(dir.path());
    let config = dir.path().join("config/victi");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("victi.toml"), victi_toml("dark", "#5b8def")).unwrap();

    // The portal files, where the frontend looks in tests.
    let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
    let portals = dir.path().join("portals");
    std::fs::create_dir_all(&portals).unwrap();
    for (from, to) in [
        ("victi.portal", portals.join("victi.portal")),
        ("victi-portals.conf", portals.join("victi-portals.conf")),
        (
            "victi-portals.conf",
            dir.path()
                .join("config/xdg-desktop-portal/victi-portals.conf"),
        ),
    ] {
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(data.join(from), to).unwrap();
    }

    let mut command = Command::new(FRONTEND);
    private_env(&mut command, dir.path(), &bus.address);
    command
        .env("XDG_CURRENT_DESKTOP", "victi")
        .env("XDG_DESKTOP_PORTAL_DIR", &portals)
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(dir.path().join("xdp.out")).unwrap())
        .stderr(std::fs::File::create(dir.path().join("xdp.log")).unwrap());
    let frontend = Process::spawn("xdg-desktop-portal", &mut command);

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        async_io::block_on(async {
            let builder = zbus::connection::Builder::address(bus.address.as_str()).unwrap();
            let (_service, _) = dbus::serve(
                builder,
                Arc::new(NoScreen),
                Config {
                    config_dir: Some(config.clone()),
                    ..Config::default()
                },
            )
            .await
            .unwrap();
            let client = zbus::connection::Builder::address(bus.address.as_str())
                .unwrap()
                .build()
                .await
                .unwrap();
            wait_owner(&client, DESKTOP).await;
            let proxy = zbus::Proxy::new(&client, DESKTOP, DESKTOP_PATH, SETTINGS)
                .await
                .unwrap();

            // The call GTK and Qt make, and the one the issue is about.
            let scheme = read_one(&proxy, APPEARANCE, "color-scheme").await;
            assert_eq!(
                u32::try_from(scheme).unwrap(),
                1,
                "a dark config reads as dark"
            );
            let accent = read_one(&proxy, APPEARANCE, "accent-color").await;
            let (r, g, b): (f64, f64, f64) = accent.try_into().unwrap();
            assert_eq!(
                (r, g, b),
                (
                    f64::from(0x5b) / 255.0,
                    f64::from(0x8d) / 255.0,
                    f64::from(0xef) / 255.0
                )
            );
            let gnome = read_one(&proxy, "org.gnome.desktop.interface", "color-scheme").await;
            assert_eq!(String::try_from(gnome).unwrap(), "prefer-dark");
            let all: HashMap<String, HashMap<String, OwnedValue>> =
                proxy.call("ReadAll", &(vec![APPEARANCE],)).await.unwrap();
            assert_eq!(
                all[APPEARANCE]
                    .keys()
                    .cloned()
                    .collect::<std::collections::BTreeSet<_>>(),
                ["accent-color", "color-scheme", "contrast", "reduced-motion"]
                    .map(String::from)
                    .into()
            );
            let missing: zbus::Result<OwnedValue> =
                proxy.call("ReadOne", &(APPEARANCE, "no-such-key")).await;
            assert!(missing.is_err());

            // Live: the file is rewritten, the frontend forwards the signal.
            let mut changed = proxy.receive_signal("SettingChanged").await.unwrap();
            write_atomic(&config.join("victi.toml"), &victi_toml("light", "#5b8def"));
            let mut seen = HashMap::new();
            while !seen.contains_key(&(APPEARANCE.to_string(), "color-scheme".to_string())) {
                let message = with_timeout(Duration::from_secs(10), async {
                    changed
                        .next()
                        .await
                        .ok_or_else(|| anyhow::anyhow!("signal stream ended"))
                })
                .await
                .expect("SettingChanged through the frontend");
                let (ns, key, value): (String, String, OwnedValue) =
                    message.body().deserialize().unwrap();
                seen.insert((ns, key), value);
            }
            let value = &seen[&(APPEARANCE.to_string(), "color-scheme".to_string())];
            assert_eq!(u32::try_from(value.try_clone().unwrap()).unwrap(), 2);
            let scheme = read_one(&proxy, APPEARANCE, "color-scheme").await;
            assert_eq!(u32::try_from(scheme).unwrap(), 2, "and a read agrees");

            write_atomic(&config.join("victi.toml"), &victi_toml("dark", "#5b8def"));
            for _ in 0..100 {
                let v = read_one(&proxy, APPEARANCE, "color-scheme").await;
                if u32::try_from(v).unwrap() == 1 {
                    return;
                }
                async_io::Timer::after(Duration::from_millis(50)).await;
            }
            panic!("dark again was not followed");
        });
    }));
    if result.is_err() {
        let text = std::fs::read_to_string(dir.path().join("xdp.log")).unwrap_or_default();
        eprintln!("--- xdp.log\n{text}");
    }
    drop(frontend);
    drop(bus);
    drop(dir);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
