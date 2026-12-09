//! The Inhibit portal through the real frontend, on headless limen with a
//! fake logind on the private bus: an application inhibits suspend and
//! idle; logind holds a `sleep:idle` inhibitor for it, and limen does not
//! go idle (an `ext-idle-notify-v1` client with a short timeout hears no
//! `idled`) while the portal's one-pixel surface holds a Wayland idle
//! inhibitor; when the application closes the request, both are let go and
//! the session goes idle. A monitor hears the lock come and go
//! (`screensaver-active`). Then the same for an unsandboxed program through
//! `org.freedesktop.ScreenSaver` (and `org.freedesktop.PowerManagement`),
//! let go when the program leaves the bus.
//!
//! Skipped (with a message) without `LIMEN_BIN` (or, for the portal's
//! test, xdg-desktop-portal).

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{
    collections::HashMap,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use common::{
    Bus, TestDir, frontend,
    limen::{Limen, hardware},
    logind::FakeLogind,
    portal,
};
use futures_lite::StreamExt;
use victi_portal::{backend::with_timeout, dbus::BUS_NAME};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_seat::WlSeat},
};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

/// Counts `idled` of a notification with `timeout_ms`, on its own thread.
struct IdleWatch {
    idled: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

struct Idle(Arc<AtomicU32>);

impl Dispatch<WlRegistry, GlobalListContents> for Idle {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSeat, ()> for Idle {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wayland_client::protocol::wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ExtIdleNotifierV1, ()> for Idle {
    fn event(
        _: &mut Self,
        _: &ExtIdleNotifierV1,
        _: wayland_protocols::ext::idle_notify::v1::client::ext_idle_notifier_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ExtIdleNotificationV1, ()> for Idle {
    fn event(
        state: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_idle_notification_v1::Event::Idled = event {
            state.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl IdleWatch {
    fn start(socket: &Path, timeout_ms: u32) -> Self {
        let idled = Arc::new(AtomicU32::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (i, s) = (Arc::clone(&idled), Arc::clone(&stop));
        let socket = socket.to_path_buf();
        let thread = std::thread::spawn(move || {
            let stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
            let conn = Connection::from_socket(stream).unwrap();
            let (list, mut queue) = registry_queue_init::<Idle>(&conn).unwrap();
            let qh = queue.handle();
            let seat: WlSeat = list.bind(&qh, 1..=1, ()).unwrap();
            let notifier: ExtIdleNotifierV1 = list.bind(&qh, 1..=1, ()).unwrap();
            let _n = notifier.get_idle_notification(timeout_ms, &seat, &qh, ());
            let mut state = Idle(i);
            while !s.load(Ordering::Relaxed) {
                queue.dispatch_pending(&mut state).unwrap();
                conn.flush().unwrap();
                if let Some(guard) = queue.prepare_read() {
                    let fd = guard.connection_fd().as_raw_fd();
                    let mut fds = [libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    }];
                    if unsafe { libc::poll(fds.as_mut_ptr(), 1, 50) } > 0 {
                        let _ = guard.read();
                    }
                }
            }
        });
        Self {
            idled,
            stop,
            thread: Some(thread),
        }
    }

    fn idled(&self) -> u32 {
        self.idled.load(Ordering::Relaxed)
    }
}

impl Drop for IdleWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[test]
fn inhibiting_suspend_and_idle_through_the_frontend() {
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!("skipping: set LIMEN_BIN to a limen binary"));
        return;
    };
    if !frontend::available() {
        crate::skip::skipped(format_args!("skipping: no {}", frontend::FRONTEND));
        return;
    }
    let dir = TestDir::new("inhibit");
    let bus = Bus::start(dir.path());
    dir.run();
    let limen = Limen::start(&bin, dir.path(), &bus.address);
    let logind = async_io::block_on(FakeLogind::start(&bus.address));
    let mut env = vec![
        ("VICTI_PORTAL_SOURCE", "output".to_string()),
        ("VICTI_PORTAL_UNATTENDED", "1".to_string()),
    ];
    if !hardware() {
        env.push((
            "VK_ICD_FILENAMES",
            "/usr/share/vulkan/icd.d/lvp_icd.json".into(),
        ));
    }
    let env_ref: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let _portal = portal::spawn(
        dir.path(),
        &bus.address,
        Some(&limen.socket),
        &env_ref,
        "portal.log",
    );
    let _frontend = frontend::start(dir.path(), &bus.address);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        async_io::block_on(async {
            let client = portal::connect(&bus.address).await;
            portal::wait_owner(&client, BUS_NAME).await;
            portal::wait_owner(&client, frontend::DESKTOP).await;
            let inhibit = zbus::Proxy::new(
                &client,
                frontend::DESKTOP,
                frontend::DESKTOP_PATH,
                "org.freedesktop.portal.Inhibit",
            )
            .await
            .unwrap();

            // Suspend and idle, for a reason.
            let handle: OwnedObjectPath = inhibit
                .call(
                    "Inhibit",
                    &(
                        "",
                        12u32,
                        HashMap::from([
                            ("handle_token", Value::from("i1")),
                            ("reason", Value::from("Playing a film")),
                        ]),
                    ),
                )
                .await
                .unwrap();
            common::wait_for("logind's inhibitor", Duration::from_secs(10), || {
                logind.held() == ["sleep:idle"]
            });
            {
                let state = logind.state.lock().unwrap();
                let (what, _who, why, mode, _) = &state.inhibits[0];
                assert_eq!(
                    (what.as_str(), why.as_str(), mode.as_str()),
                    ("sleep:idle", "Playing a film", "block")
                );
            }
            common::wait_for("the idle surface", Duration::from_secs(10), || {
                limen.layers("victi-portal-inhibit") == 1
            });
            let watch = IdleWatch::start(&limen.socket, 400);
            async_io::Timer::after(Duration::from_millis(1500)).await;
            assert_eq!(watch.idled(), 0, "the session went idle while inhibited");

            // The application lets go.
            let request = zbus::Proxy::new(
                &client,
                frontend::DESKTOP,
                handle.as_str(),
                "org.freedesktop.portal.Request",
            )
            .await
            .unwrap();
            let () = request.call("Close", &()).await.unwrap();
            common::wait_for("logind's inhibitor to go", Duration::from_secs(10), || {
                logind.held().is_empty()
            });
            common::wait_for("the idle surface to go", Duration::from_secs(10), || {
                limen.layers("victi-portal-inhibit") == 0
            });
            common::wait_for("idleness", Duration::from_secs(10), || watch.idled() >= 1);
            drop(watch);

            // A monitor hears the lock.
            let mut states = inhibit.receive_signal("StateChanged").await.unwrap();
            let (code, results) = frontend::request(
                &client,
                "org.freedesktop.portal.Inhibit",
                "CreateMonitor",
                "m1",
                &(
                    "",
                    HashMap::from([
                        ("handle_token", Value::from("m1")),
                        ("session_handle_token", Value::from("ms1")),
                    ]),
                ),
                Duration::from_secs(20),
            )
            .await;
            assert_eq!(code, 0, "CreateMonitor");
            assert!(results.contains_key("session_handle"));
            let screensaver = |m: zbus::Message| -> bool {
                let (_, state): (OwnedObjectPath, HashMap<String, OwnedValue>) =
                    m.body().deserialize().unwrap();
                bool::try_from(state["screensaver-active"].try_clone().unwrap()).unwrap()
            };
            let first = with_timeout(Duration::from_secs(10), async {
                states
                    .next()
                    .await
                    .ok_or_else(|| anyhow::anyhow!("no StateChanged"))
            })
            .await
            .unwrap();
            assert!(!screensaver(first));
            logind.set_locked(true);
            let locked = with_timeout(Duration::from_secs(10), async {
                states
                    .next()
                    .await
                    .ok_or_else(|| anyhow::anyhow!("no StateChanged"))
            })
            .await
            .unwrap();
            assert!(screensaver(locked), "the monitor heard the lock");
        });
    }));
    if let Err(panic) = result {
        for log in ["portal.log", "xdp.log"] {
            eprintln!("--- {log}\n{}", portal::tail(&dir.path().join(log), 60));
        }
        std::panic::resume_unwind(panic);
    }
}

/// `org.freedesktop.ScreenSaver.Inhibit` from an unsandboxed program (no
/// frontend in the way) holds the same as the portal's idle flag: logind's
/// `idle` lock in the program's name and limen's idle inhibitor, so an
/// `ext-idle-notify-v1` client (victi-lock's idle lock) hears no idleness;
/// when the program leaves the bus without `UnInhibit`, both go and the
/// session goes idle. `org.freedesktop.PowerManagement.Inhibit` holds
/// logind's `sleep` lock the same way.
#[test]
fn the_screensaver_api_holds_idleness_until_its_caller_leaves() {
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!("skipping: set LIMEN_BIN to a limen binary"));
        return;
    };
    let dir = TestDir::new("screensaver-idle");
    let bus = Bus::start(dir.path());
    dir.run();
    let limen = Limen::start(&bin, dir.path(), &bus.address);
    let logind = async_io::block_on(FakeLogind::start(&bus.address));
    let mut env = Vec::new();
    if !hardware() {
        env.push((
            "VK_ICD_FILENAMES",
            "/usr/share/vulkan/icd.d/lvp_icd.json".to_string(),
        ));
    }
    let env_ref: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let _portal = portal::spawn(
        dir.path(),
        &bus.address,
        Some(&limen.socket),
        &env_ref,
        "portal.log",
    );
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        async_io::block_on(async {
            let player = portal::connect(&bus.address).await;
            portal::wait_owner(&player, "org.freedesktop.ScreenSaver").await;
            let screensaver = zbus::Proxy::new(
                &player,
                "org.freedesktop.ScreenSaver",
                "/org/freedesktop/ScreenSaver",
                "org.freedesktop.ScreenSaver",
            )
            .await
            .unwrap();
            let cookie: u32 = screensaver
                .call("Inhibit", &("Firefox", "Playing video"))
                .await
                .unwrap();
            assert!(cookie >= 1);
            common::wait_for("logind's inhibitor", Duration::from_secs(10), || {
                logind.held() == ["idle"]
            });
            {
                let state = logind.state.lock().unwrap();
                let (what, who, why, mode, _) = &state.inhibits[0];
                assert_eq!(
                    (what.as_str(), who.as_str(), why.as_str(), mode.as_str()),
                    ("idle", "Firefox", "Playing video", "block"),
                    "logind names the program, so the session menu can"
                );
            }
            common::wait_for("the idle surface", Duration::from_secs(10), || {
                limen.layers("victi-portal-inhibit") == 1
            });
            let watch = IdleWatch::start(&limen.socket, 400);
            async_io::Timer::after(Duration::from_millis(1500)).await;
            assert_eq!(watch.idled(), 0, "the session went idle while inhibited");

            // The player goes away without UnInhibit.
            drop(screensaver);
            let _ = player.close().await;
            common::wait_for("logind's inhibitor to go", Duration::from_secs(10), || {
                logind.held().is_empty()
            });
            common::wait_for("the idle surface to go", Duration::from_secs(10), || {
                limen.layers("victi-portal-inhibit") == 0
            });
            common::wait_for("idleness", Duration::from_secs(10), || watch.idled() >= 1);
            drop(watch);

            // PowerManagement: suspend, let go with UnInhibit.
            let downloader = portal::connect(&bus.address).await;
            let power = zbus::Proxy::new(
                &downloader,
                "org.freedesktop.PowerManagement",
                "/org/freedesktop/PowerManagement/Inhibit",
                "org.freedesktop.PowerManagement.Inhibit",
            )
            .await
            .unwrap();
            let cookie: u32 = power
                .call("Inhibit", &("Transmission", "Downloading"))
                .await
                .unwrap();
            common::wait_for("logind's sleep inhibitor", Duration::from_secs(10), || {
                logind.held() == ["sleep"]
            });
            assert_eq!(limen.layers("victi-portal-inhibit"), 0, "suspend only");
            let () = power.call("UnInhibit", &(cookie,)).await.unwrap();
            common::wait_for(
                "logind's sleep inhibitor to go",
                Duration::from_secs(10),
                || logind.held().is_empty(),
            );
        });
    }));
    if let Err(panic) = result {
        eprintln!(
            "--- portal.log\n{}",
            portal::tail(&dir.path().join("portal.log"), 60)
        );
        std::panic::resume_unwind(panic);
    }
}
