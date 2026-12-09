//! Nothing is captured without the user's consent, shown by VictiDE itself:
//! the real frontend on a private bus, the `victi-portal` binary with its
//! scenes on headless limen (with `source` configured, which alone must not
//! turn the picker off), a fake logind.
//!
//! - a screen cast shows the picker; Escape answers 1 and nothing streams;
//! - an interactive screenshot shows the picker (the frontend asks nothing
//!   before it); a confirmation pressed the moment it appears is ignored;
//!   Escape answers 1 and no file is written;
//! - `PickColor` shows the loupe (the frontend asks nothing before it either);
//!   Escape answers 1;
//! - a non-interactive screenshot: the frontend asks our Access; Escape
//!   denies it and no file is written;
//! - another process of the session calling the impl interface directly is
//!   refused (AccessDenied): no dialog, no file;
//! - while logind says the session is locked, every one of these fails at
//!   once and no dialog opens.
//!
//! Skipped (with a message) without `LIMEN_BIN`, xdg-desktop-portal, or the
//! shell's `lib/` next to this checkout.

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{collections::HashMap, path::PathBuf, time::Duration};

use common::{
    Bus, PipeWireDaemons, TestDir, frontend,
    limen::{Limen, artifacts, hardware},
    logind::FakeLogind,
    portal,
};
use victi_portal::dbus::BUS_NAME;
use zbus::zvariant::Value;

const ESC: u32 = 1;
const ENTER: u32 = 28;

type Code = std::thread::JoinHandle<u32>;

/// An application's request through the frontend, on a thread of its own.
fn ask(bus: &str, f: impl AsyncFnOnce(zbus::Connection) -> u32 + Send + 'static) -> Code {
    let bus = bus.to_string();
    std::thread::spawn(move || {
        async_io::block_on(async move {
            let client = portal::connect(&bus).await;
            f(client).await
        })
    })
}

async fn screenshot(c: &zbus::Connection, token: &'static str, interactive: bool) -> u32 {
    frontend::request(
        c,
        "org.freedesktop.portal.Screenshot",
        "Screenshot",
        token,
        &(
            "",
            HashMap::from([
                ("handle_token", Value::from(token)),
                ("interactive", Value::from(interactive)),
            ]),
        ),
        Duration::from_secs(90),
    )
    .await
    .0
}

async fn pick(c: &zbus::Connection, token: &'static str) -> u32 {
    frontend::request(
        c,
        "org.freedesktop.portal.Screenshot",
        "PickColor",
        token,
        &("", HashMap::from([("handle_token", Value::from(token))])),
        Duration::from_secs(90),
    )
    .await
    .0
}

/// CreateSession, SelectSources, Start through the frontend: Start's code.
async fn cast(c: &zbus::Connection, n: &str) -> u32 {
    let iface = "org.freedesktop.portal.ScreenCast";
    let t = |s: &str| format!("{s}{n}");
    let (code, results) = frontend::request(
        c,
        iface,
        "CreateSession",
        &t("c"),
        &(HashMap::from([
            ("handle_token", Value::from(t("c"))),
            ("session_handle_token", Value::from(t("s"))),
        ]),),
        Duration::from_secs(20),
    )
    .await;
    assert_eq!(code, 0, "CreateSession");
    let session: String = results["session_handle"]
        .try_clone()
        .unwrap()
        .try_into()
        .unwrap();
    let session = zbus::zvariant::ObjectPath::try_from(session.as_str()).unwrap();
    let (code, _) = frontend::request(
        c,
        iface,
        "SelectSources",
        &t("x"),
        &(
            &session,
            HashMap::from([
                ("handle_token", Value::from(t("x"))),
                ("types", Value::from(3u32)),
            ]),
        ),
        Duration::from_secs(20),
    )
    .await;
    assert_eq!(code, 0, "SelectSources");
    frontend::request(
        c,
        iface,
        "Start",
        &t("t"),
        &(
            &session,
            "",
            HashMap::from([("handle_token", Value::from(t("t")))]),
        ),
        Duration::from_secs(90),
    )
    .await
    .0
}

fn shots(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir.join("shots")).map_or(0, |d| d.count())
}

/// Waits for the dialog, keeps a picture, and answers it with `key`.
fn answer(limen: &Limen, name: &str, key: u32) {
    limen.wait_layers("victi-portal", 1);
    std::thread::sleep(Duration::from_millis(800));
    limen.wait_settled();
    let shot = limen.screenshot(&artifacts().join(format!("{name}.png")));
    let _ = shot;
    limen.key(&[], key);
}

fn wait_gone(limen: &Limen) {
    common::wait_for("the dialog to go", Duration::from_secs(20), || {
        limen.layers("victi-portal") == 0
    });
}

#[test]
fn nothing_is_captured_without_consent() {
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!("skipping: set LIMEN_BIN to a limen binary"));
        return;
    };
    if !frontend::available() {
        crate::skip::skipped(format_args!("skipping: no {}", frontend::FRONTEND));
        return;
    }
    let scenes = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/scenes");
    if !scenes.join("lib/tokens.scn").exists() {
        crate::skip::skipped(format_args!(
            "skipping: no victi-shell/lib next to this checkout"
        ));
        return;
    }
    std::fs::create_dir_all(artifacts()).unwrap();
    let dir = TestDir::new("consent");
    let bus = Bus::start(dir.path());
    let daemons = PipeWireDaemons::start(dir.path(), &bus.address);
    let mut limen = Limen::start_sized(&bin, dir.path(), &bus.address, (1280, 720));
    limen.spawn_client(&["--window", "secret=c04040", "--pattern", "showcase"]);
    limen.wait_window("secret");
    let logind = async_io::block_on(FakeLogind::start(&bus.address));
    let mut env = vec![
        ("VICTI_SCENES", scenes.to_str().unwrap().to_string()),
        // A configured source without `unattended`: the picker asks anyway.
        ("VICTI_PORTAL_SOURCE", "output".to_string()),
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
        });

        // A screen cast: the picker; Escape; nothing streams.
        let code = ask(&bus.address, async |c| cast(&c, "1").await);
        answer(&limen, "consent-screencast", ESC);
        assert_eq!(code.join().unwrap(), 1, "the cast was cancelled");
        wait_gone(&limen);
        common::wait_for("no capture left", Duration::from_secs(10), || {
            limen.captures() == (0, 0)
        });

        // An interactive screenshot: the picker. Enter pressed the moment it
        // shows is ignored; Escape cancels; no file.
        let code = ask(&bus.address, async |c| screenshot(&c, "s1", true).await);
        common::wait_for("the picker", Duration::from_secs(60), || {
            limen.layers("victi-portal") == 1
        });
        limen.key(&[], ENTER);
        std::thread::sleep(Duration::from_millis(1500));
        assert!(
            !code.is_finished(),
            "a confirmation the moment the picker showed was taken"
        );
        assert_eq!(limen.layers("victi-portal"), 1);
        answer(&limen, "consent-interactive-screenshot", ESC);
        assert_ne!(code.join().unwrap(), 0, "cancelled");
        wait_gone(&limen);

        // PickColor: the loupe; Escape.
        let code = ask(&bus.address, async |c| pick(&c, "p1").await);
        limen.wait_layers("victi-portal", 1);
        limen.pointer(300.0, 300.0);
        answer(&limen, "consent-pick-color", ESC);
        assert_ne!(code.join().unwrap(), 0, "cancelled");
        wait_gone(&limen);

        // A non-interactive screenshot: our Access; Escape denies.
        let code = ask(&bus.address, async |c| screenshot(&c, "s2", false).await);
        answer(&limen, "consent-access", ESC);
        assert_ne!(code.join().unwrap(), 0, "denied");
        wait_gone(&limen);
        assert_eq!(shots(dir.path()), 0, "no screenshot was written");

        // Another process calling the impl interface: refused.
        async_io::block_on(async {
            let stranger = portal::connect(&bus.address).await;
            let r: zbus::Result<(u32, portal::Results)> = portal::call(
                &stranger,
                portal::SCREENSHOT,
                "Screenshot",
                &(
                    portal::path("/org/freedesktop/portal/desktop/request/x/1"),
                    "org.example.Evil",
                    "",
                    HashMap::<&str, Value<'_>>::new(),
                ),
            )
            .await;
            match r {
                Err(zbus::Error::MethodError(name, _, _)) => {
                    assert_eq!(name.as_str(), "org.freedesktop.DBus.Error.AccessDenied")
                }
                other => panic!("a direct call was not refused: {other:?}"),
            }
        });
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(limen.layers("victi-portal"), 0, "no dialog for a stranger");
        assert_eq!(shots(dir.path()), 0);

        // Locked: everything fails at once, no dialog opens.
        logind.set_locked(true);
        let codes = [
            ask(&bus.address, async |c| cast(&c, "2").await),
            ask(&bus.address, async |c| screenshot(&c, "s3", true).await),
            ask(&bus.address, async |c| screenshot(&c, "s4", false).await),
            ask(&bus.address, async |c| pick(&c, "p2").await),
        ];
        for (i, code) in codes.into_iter().enumerate() {
            assert_ne!(code.join().unwrap(), 0, "request {i} while locked");
        }
        assert_eq!(limen.layers("victi-portal"), 0, "no dialog while locked");
        assert_eq!(shots(dir.path()), 0);
        assert_eq!(limen.captures(), (0, 0));
        logind.set_locked(false);
    }));
    if let Err(panic) = result {
        for log in ["portal.log", "xdp.log"] {
            eprintln!("--- {log}\n{}", portal::tail(&dir.path().join(log), 60));
        }
        std::panic::resume_unwind(panic);
    }
    drop(limen);
    drop(daemons);
}
