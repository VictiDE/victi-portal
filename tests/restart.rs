//! Who may call, across restarts: the `victi-portal` binary answers its
//! impl interfaces only to the connection that owns
//! `org.freedesktop.portal.Desktop` now, looked up for each call, so a
//! restarted portal, a restarted frontend and a frontend that comes after
//! the portal are all answered, and nobody else is (see Consent, "Only the
//! frontend may call", in docs/architecture.md).
//!
//! On a private bus with no compositor: the portal runs `unattended` with
//! `access = "grant"`, so an `AccessDialog` from the frontend is answered 0
//! and one from anybody else is `AccessDenied`; a `Screenshot` from the
//! frontend fails as a request (2, no compositor) and is refused to others.
//! The frontend is a stand-in connection that owns the name (as
//! tests/dbus.rs does), and in the last test the real xdg-desktop-portal
//! (skipped with a message where it is not installed).

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{collections::HashMap, os::unix::fs::PermissionsExt, path::Path, time::Duration};

use common::{Bus, Process, TestDir, frontend, portal};
use victi_portal::dbus::BUS_NAME;
use zbus::{
    fdo::RequestNameFlags,
    zvariant::{OwnedValue, Value},
};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const ACCESS: &str = "org.freedesktop.impl.portal.Access";
const REFUSED: &str = "refused a call that does not come from xdg-desktop-portal";

/// What the portal said to a call.
#[derive(Debug, PartialEq)]
enum Answer {
    /// A request's response code.
    Answered(u32),
    /// `org.freedesktop.DBus.Error.AccessDenied`.
    Refused,
}

fn answer(r: zbus::Result<(u32, HashMap<String, OwnedValue>)>) -> Answer {
    match r {
        Ok((code, _)) => Answer::Answered(code),
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.freedesktop.DBus.Error.AccessDenied" =>
        {
            Answer::Refused
        }
        Err(e) => panic!("neither an answer nor a refusal: {e}"),
    }
}

/// `AccessDialog`, as the frontend asks it before a screenshot.
async fn access(conn: &zbus::Connection, token: &str) -> Answer {
    answer(
        portal::call(
            conn,
            ACCESS,
            "AccessDialog",
            &(
                portal::path(&format!(
                    "/org/freedesktop/portal/desktop/request/t/{token}"
                )),
                "org.example.Test",
                "",
                "Allow it?",
                "",
                "",
                HashMap::<&str, Value<'_>>::new(),
            ),
        )
        .await,
    )
}

/// A non-interactive `Screenshot`.
async fn screenshot(conn: &zbus::Connection, token: &str) -> Answer {
    answer(
        portal::call(
            conn,
            portal::SCREENSHOT,
            "Screenshot",
            &(
                portal::path(&format!(
                    "/org/freedesktop/portal/desktop/request/t/{token}"
                )),
                "org.example.Test",
                "",
                HashMap::<&str, Value<'_>>::new(),
            ),
        )
        .await,
    )
}

/// What the frontend may do and a stranger may not, asked from `conn`.
async fn may_call(conn: &zbus::Connection, token: &str) -> bool {
    let a = access(conn, &format!("{token}a")).await;
    let s = screenshot(conn, &format!("{token}s")).await;
    match (a, s) {
        // Granted (unattended), and the screenshot fails as a request: no compositor.
        (Answer::Answered(0), Answer::Answered(2)) => true,
        (Answer::Refused, Answer::Refused) => false,
        other => panic!("{token}: {other:?}"),
    }
}

/// The portal binary on the private bus, with no compositor, granting
/// Access without asking.
fn start_portal(dir: &Path, bus: &str, log: &str) -> Process {
    let nowhere = dir.join("run/wayland-nowhere");
    portal::spawn(
        dir,
        bus,
        Some(&nowhere),
        &[
            ("VICTI_PORTAL_UNATTENDED", "1"),
            ("VICTI_PORTAL_ACCESS", "grant"),
        ],
        log,
    )
}

/// A connection that owns no name: any other process of the session.
async fn stranger(bus: &str) -> zbus::Connection {
    portal::connect(bus).await
}

/// A stand-in for xdg-desktop-portal: it takes the name (and lets the next
/// one take it over, as the real frontend allows).
async fn stand_in(bus: &str) -> zbus::Connection {
    portal::connect_frontend(bus).await
}

async fn wait_gone(client: &zbus::Connection, name: &str) {
    for _ in 0..500 {
        if !portal::has_owner(client, name).await {
            return;
        }
        async_io::Timer::after(Duration::from_millis(20)).await;
    }
    panic!("{name} kept its owner");
}

fn refusals(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .matches(REFUSED)
        .count()
}

/// Runs `f`; on a panic, the portal's logs first.
fn with_logs(dir: &Path, logs: &[&str], f: impl FnOnce()) {
    if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        for log in logs {
            eprintln!("--- {log}\n{}", portal::tail(&dir.join(log), 30));
        }
        std::panic::resume_unwind(panic);
    }
}

/// The portal killed and started again (as the session launcher does after
/// a crash) while the frontend lives: the new portal answers the frontend
/// at once, and still nobody else.
#[test]
fn a_restarted_portal_answers_the_frontend() {
    let dir = TestDir::new("restart-portal");
    let bus = Bus::start(dir.path());
    let mut first = start_portal(dir.path(), &bus.address, "portal1.log");
    with_logs(dir.path(), &["portal1.log", "portal2.log"], || {
        async_io::block_on(async {
            let frontend = stand_in(&bus.address).await;
            let other = stranger(&bus.address).await;
            portal::wait_owner(&frontend, BUS_NAME).await;
            assert!(may_call(&frontend, "before").await, "the frontend");
            assert!(!may_call(&other, "x1").await, "a stranger");

            first.kill();
            wait_gone(&frontend, BUS_NAME).await;
            let _second = start_portal(dir.path(), &bus.address, "portal2.log");
            portal::wait_owner(&frontend, BUS_NAME).await;
            assert!(may_call(&frontend, "after").await, "the frontend, after");
            assert!(!may_call(&other, "x2").await, "a stranger, after");
            // Twice: the second call is not answered from anything the first left.
            assert!(may_call(&frontend, "again").await);
        });
        assert_eq!(refusals(&dir.path().join("portal1.log")), 2);
        assert_eq!(
            refusals(&dir.path().join("portal2.log")),
            2,
            "only the stranger's two calls are refused"
        );
    });
}

/// The frontend restarted while the portal lives: its new connection (a new
/// unique name) is answered, as soon as it owns the name.
#[test]
fn a_restarted_frontend_is_answered() {
    let dir = TestDir::new("restart-frontend");
    let bus = Bus::start(dir.path());
    let _portal = start_portal(dir.path(), &bus.address, "portal.log");
    with_logs(dir.path(), &["portal.log"], || {
        async_io::block_on(async {
            let watch = stranger(&bus.address).await;
            portal::wait_owner(&watch, BUS_NAME).await;
            let first = stand_in(&bus.address).await;
            assert!(may_call(&first, "first").await);
            first.close().await.unwrap();
            wait_gone(&watch, DESKTOP).await;
            // Between the two, nobody is the frontend.
            assert!(!may_call(&watch, "between").await);
            let second = stand_in(&bus.address).await;
            assert!(may_call(&second, "second").await, "the new frontend");
            // And a third time, while the second goes on running.
            let third = stand_in(&bus.address).await;
            assert!(
                may_call(&third, "third").await,
                "the frontend that took over"
            );
            assert!(
                !may_call(&second, "replaced").await,
                "a frontend that lost the name is a stranger"
            );
        });
    });
}

/// The portal started first (D-Bus activation, or the launcher before
/// anything asks), the frontend later: answered from its first call.
#[test]
fn a_frontend_that_comes_later_is_answered() {
    let dir = TestDir::new("restart-late");
    let bus = Bus::start(dir.path());
    let _portal = start_portal(dir.path(), &bus.address, "portal.log");
    with_logs(dir.path(), &["portal.log"], || {
        async_io::block_on(async {
            let early = stranger(&bus.address).await;
            portal::wait_owner(&early, BUS_NAME).await;
            assert!(!portal::has_owner(&early, DESKTOP).await);
            // Asked while there is no frontend at all: refused.
            assert!(!may_call(&early, "early").await);
            async_io::Timer::after(Duration::from_millis(500)).await;
            let frontend = stand_in(&bus.address).await;
            assert!(may_call(&frontend, "late").await, "the late frontend");
            assert!(!may_call(&early, "still").await, "the stranger still");
        });
    });
}

/// A process that grabs `org.freedesktop.portal.Desktop` while the frontend
/// is down is the frontend as far as the bus can tell, and is answered;
/// once the name is the real frontend's again, it is a stranger. (Nothing
/// on the session bus keeps the name for xdg-desktop-portal, which itself
/// allows being replaced: see docs/architecture.md, "Only the frontend may
/// call".)
#[test]
fn whoever_owns_the_name_is_the_frontend() {
    let dir = TestDir::new("restart-impostor");
    let bus = Bus::start(dir.path());
    let _portal = start_portal(dir.path(), &bus.address, "portal.log");
    with_logs(dir.path(), &["portal.log"], || {
        async_io::block_on(async {
            let real = stand_in(&bus.address).await;
            portal::wait_owner(&real, BUS_NAME).await;
            assert!(may_call(&real, "real").await);
            real.close().await.unwrap();

            let impostor = portal::connect(&bus.address).await;
            wait_gone(&impostor, DESKTOP).await;
            impostor
                .request_name_with_flags(DESKTOP, RequestNameFlags::DoNotQueue.into())
                .await
                .unwrap();
            assert!(
                may_call(&impostor, "impostor").await,
                "the name's owner is answered"
            );
            impostor.release_name(DESKTOP).await.unwrap();
            assert!(!may_call(&impostor, "released").await);

            let back = stand_in(&bus.address).await;
            assert!(may_call(&back, "back").await);
            assert!(!may_call(&impostor, "after").await);
        });
    });
}

/// With the real xdg-desktop-portal: an application sets a wallpaper
/// through it (the frontend asks our Access, then our Wallpaper), and keeps
/// being able to after the portal is killed and started again, and after
/// the frontend is killed and started again. Nothing is refused.
#[test]
fn the_real_frontend_across_restarts() {
    if !frontend::available() {
        crate::skip::skipped(format_args!("skipping: no {}", frontend::FRONTEND));
        return;
    }
    let dir = TestDir::new("restart-real");
    let bus = Bus::start(dir.path());
    dir.run();
    let picture = dir.path().join("pictures/a.png");
    victi_portal::image::RgbaImage {
        width: 4,
        height: 4,
        pixels: vec![200; 64],
    }
    .save_png(&picture)
    .unwrap();
    let uri = victi_portal::dbus::screenshot::file_uri(&picture);
    let script = dir.path().join("set-wallpaper.sh");
    let said = dir.path().join("said.txt");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho \"$@\" >> {}\n", said.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let nowhere = dir.path().join("run/wayland-nowhere");
    let start = |log: &str| {
        portal::spawn(
            dir.path(),
            &bus.address,
            Some(&nowhere),
            &[
                ("VICTI_PORTAL_UNATTENDED", "1"),
                ("VICTI_PORTAL_ACCESS", "grant"),
                ("VICTI_PORTAL_WALLPAPER", script.to_str().unwrap()),
            ],
            log,
        )
    };
    let set = |client: &zbus::Connection, token: &'static str| {
        let uri = uri.clone();
        let client = client.clone();
        async move {
            frontend::request(
                &client,
                "org.freedesktop.portal.Wallpaper",
                "SetWallpaperURI",
                token,
                &(
                    "",
                    uri.as_str(),
                    HashMap::from([
                        ("handle_token", Value::from(token)),
                        ("show-preview", Value::from(false)),
                        ("set-on", Value::from("background")),
                    ]),
                ),
                Duration::from_secs(30),
            )
            .await
            .0
        }
    };
    let logs = ["portal1.log", "portal2.log", "xdp.log"];
    // The portal first, the frontend after it.
    let mut portal1 = start("portal1.log");
    with_logs(dir.path(), &logs, || {
        async_io::block_on(async {
            let app = portal::connect(&bus.address).await;
            portal::wait_owner(&app, BUS_NAME).await;
            let mut xdp = frontend::start(dir.path(), &bus.address);
            portal::wait_owner(&app, DESKTOP).await;
            assert_eq!(set(&app, "w1").await, 0, "set, first");

            // The portal killed and started again.
            portal1.kill();
            wait_gone(&app, BUS_NAME).await;
            let _portal2 = start("portal2.log");
            portal::wait_owner(&app, BUS_NAME).await;
            assert_eq!(set(&app, "w2").await, 0, "set, after the portal's restart");

            // The frontend killed and started again (its log starts over).
            xdp.kill();
            wait_gone(&app, DESKTOP).await;
            let _xdp = frontend::start(dir.path(), &bus.address);
            portal::wait_owner(&app, DESKTOP).await;
            assert_eq!(
                set(&app, "w3").await,
                0,
                "set, after the frontend's restart"
            );
        });
        let lines = std::fs::read_to_string(&said).unwrap();
        assert_eq!(lines.lines().count(), 3, "{lines}");
        for log in ["portal1.log", "portal2.log"] {
            assert_eq!(refusals(&dir.path().join(log)), 0, "{log}");
        }
    });
}
