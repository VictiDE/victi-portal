//! What `victi-portals.conf` does with notifications: `Notification` is
//! not ours (`default=gtk`), so xdg-desktop-portal hands it to
//! xdg-desktop-portal-gtk, which sends it to `org.freedesktop.Notifications`:
//! the shell's notifications. Checked with both real portals on a private
//! bus (the gtk one on headless limen, as it needs a display) and a
//! stand-in notification server that records `Notify`.
//!
//! Skipped (with a message) without `LIMEN_BIN`, xdg-desktop-portal or
//! xdg-desktop-portal-gtk.

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{Bus, Process, TestDir, frontend, limen::Limen, portal, private_env};
use zbus::{interface, zvariant::Value};

const GTK: &str = "/usr/lib/xdg-desktop-portal-gtk";

#[derive(Default)]
struct Notified(Vec<(String, String, String)>);

struct Server(Arc<Mutex<Notified>>);

#[interface(name = "org.freedesktop.Notifications")]
impl Server {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: String,
        _replaces_id: u32,
        _app_icon: String,
        summary: String,
        body: String,
        _actions: Vec<String>,
        _hints: HashMap<String, zbus::zvariant::OwnedValue>,
        _expire_timeout: i32,
    ) -> u32 {
        let mut n = self.0.lock().unwrap();
        n.0.push((app_name, summary, body));
        n.0.len() as u32
    }

    fn get_capabilities(&self) -> Vec<String> {
        vec!["body".into(), "actions".into()]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        ("test".into(), "victi".into(), "1".into(), "1.2".into())
    }

    fn close_notification(&self, _id: u32) {}
}

#[test]
fn notifications_go_to_the_shell_through_the_gtk_portal() {
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!("skipping: set LIMEN_BIN to a limen binary"));
        return;
    };
    if !frontend::available() || !Path::new(GTK).exists() {
        crate::skip::skipped(format_args!(
            "skipping: no xdg-desktop-portal or xdg-desktop-portal-gtk"
        ));
        return;
    }
    let dir = TestDir::new("notification");
    let bus = Bus::start(dir.path());
    dir.run();
    let limen = Limen::start(&bin, dir.path(), &bus.address);
    let notified = Arc::new(Mutex::new(Notified::default()));
    let _server = async_io::block_on(async {
        zbus::connection::Builder::address(bus.address.as_str())
            .unwrap()
            .name("org.freedesktop.Notifications")
            .unwrap()
            .serve_at(
                "/org/freedesktop/Notifications",
                Server(Arc::clone(&notified)),
            )
            .unwrap()
            .build()
            .await
            .unwrap()
    });
    let _portal = portal::spawn(
        dir.path(),
        &bus.address,
        Some(&limen.socket),
        &[
            ("VICTI_PORTAL_SOURCE", "output"),
            ("VICTI_PORTAL_UNATTENDED", "1"),
        ],
        "portal.log",
    );
    // The gtk backend, started by hand: the private bus activates nothing.
    let mut command = Command::new(GTK);
    private_env(&mut command, dir.path(), &bus.address);
    command
        .env("WAYLAND_DISPLAY", &limen.socket)
        .env("GDK_BACKEND", "wayland")
        .env("XDG_CURRENT_DESKTOP", "victi")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(dir.path().join("gtk.log")).unwrap());
    let _gtk = Process::spawn("xdg-desktop-portal-gtk", &mut command);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        async_io::block_on(async {
            let client = portal::connect(&bus.address).await;
            portal::wait_owner(&client, "org.freedesktop.impl.portal.desktop.gtk").await;
            portal::wait_owner(&client, victi_portal::dbus::BUS_NAME).await;
        });
        // The frontend, with gtk.portal next to ours.
        let portals = dir.path().join("portals");
        std::fs::create_dir_all(&portals).unwrap();
        std::fs::copy(
            "/usr/share/xdg-desktop-portal/portals/gtk.portal",
            portals.join("gtk.portal"),
        )
        .unwrap();
        let _frontend = frontend::start(dir.path(), &bus.address);
        async_io::block_on(async {
            let client = portal::connect(&bus.address).await;
            portal::wait_owner(&client, frontend::DESKTOP).await;
            let proxy = zbus::Proxy::new(
                &client,
                frontend::DESKTOP,
                frontend::DESKTOP_PATH,
                "org.freedesktop.portal.Notification",
            )
            .await
            .unwrap();
            let () = proxy
                .call(
                    "AddNotification",
                    &(
                        "n1",
                        HashMap::from([
                            ("title", Value::from("Build finished")),
                            ("body", Value::from("All 120 tests passed")),
                        ]),
                    ),
                )
                .await
                .unwrap();
        });
        common::wait_for("the notification", Duration::from_secs(20), || {
            !notified.lock().unwrap().0.is_empty()
        });
        let n = notified.lock().unwrap();
        assert_eq!(n.0[0].1, "Build finished");
        assert_eq!(n.0[0].2, "All 120 tests passed");
    }));
    if let Err(panic) = result {
        for log in ["portal.log", "xdp.log", "gtk.log"] {
            eprintln!("--- {log}\n{}", portal::tail(&dir.path().join(log), 30));
        }
        std::panic::resume_unwind(panic);
    }
}
