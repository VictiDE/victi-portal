//! The portal without its connections: the `victi-portal` binary on a
//! private bus with no PipeWire (and, first, no compositor) still answers
//! `Settings` and starts; `ScreenCast` answers an error while PipeWire is
//! missing, and works once it is there; when PipeWire goes away the
//! session is closed, and when it comes back a new cast works.
//!
//! The second test needs `LIMEN_BIN` (skipped with a message without it).

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use common::{
    Bus, PipeWireDaemons, TestDir,
    limen::{Limen, Seen, consume},
    portal::{self, SETTINGS},
    use_private_env_in_process,
};
use futures_lite::StreamExt;
use victi_portal::{backend::with_timeout, dbus::BUS_NAME};
use zbus::zvariant::{OwnedValue, Value};

#[test]
fn settings_answer_without_a_compositor_or_pipewire() {
    let dir = TestDir::new("lazy-none");
    let bus = Bus::start(dir.path());
    std::fs::create_dir_all(dir.path().join("config/victi")).unwrap();
    std::fs::write(
        dir.path().join("config/victi/victi.toml"),
        "version = 1\n[appearance]\nscheme = \"light\"\n",
    )
    .unwrap();
    // A socket that does not exist: no compositor.
    let nowhere = dir.path().join("run/wayland-nowhere");
    let mut process = portal::spawn(
        dir.path(),
        &bus.address,
        Some(&nowhere),
        &[
            ("VICTI_PORTAL_SOURCE", "output"),
            ("VICTI_PORTAL_UNATTENDED", "1"),
        ],
        "portal.log",
    );
    async_io::block_on(async {
        let client = portal::connect_frontend(&bus.address).await;
        portal::wait_owner(&client, BUS_NAME).await;
        let v: OwnedValue = portal::call(
            &client,
            SETTINGS,
            "Read",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .await
        .unwrap();
        assert_eq!(u32::try_from(v).unwrap(), 2, "light from victi.toml");
        // A screen cast and a screenshot fail as requests, not as a crash.
        let (_, (code, _)) = portal::cast(&client, "a", HashMap::new()).await;
        assert_eq!(code, 2, "ScreenCast.Start without a compositor");
        let (code, _) = portal::screenshot(&client, "shot").await;
        assert_eq!(code, 2, "Screenshot without a compositor");
        // Still there, still answering.
        let v: OwnedValue = portal::call(
            &client,
            SETTINGS,
            "Read",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .await
        .unwrap();
        assert_eq!(u32::try_from(v).unwrap(), 2);
    });
    assert!(
        process.running(),
        "{}",
        portal::tail(&dir.path().join("portal.log"), 30)
    );
}

async fn closed_signal(
    client: &zbus::Connection,
    session: &str,
) -> zbus::proxy::SignalStream<'static> {
    let proxy = zbus::Proxy::new(
        client,
        BUS_NAME,
        session.to_string(),
        "org.freedesktop.impl.portal.Session",
    )
    .await
    .unwrap();
    proxy.receive_signal("Closed").await.unwrap()
}

/// Pulls one frame from `node` through the private PipeWire.
fn one_frame(node: u32) {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let consumer = consume(None, node, None, Arc::clone(&seen), Arc::clone(&stop));
    common::wait_for("a frame", Duration::from_secs(20), || {
        seen.lock().unwrap().frames >= 1
    });
    stop.store(true, Ordering::Relaxed);
    consumer.join().unwrap();
}

#[test]
fn pipewire_comes_and_goes() {
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!(
            "skipping: set LIMEN_BIN to a limen binary with ext-image-copy-capture"
        ));
        return;
    };
    let dir = TestDir::new("lazy-pipewire");
    let bus = Bus::start(dir.path());
    dir.run();
    use_private_env_in_process(dir.path(), &bus.address);
    let limen = Limen::start(&bin, dir.path(), &bus.address);
    let _portal = portal::spawn(
        dir.path(),
        &bus.address,
        Some(&limen.socket),
        // The configured choice: no picker in this test.
        &[
            ("VICTI_PORTAL_SOURCE", "output"),
            ("VICTI_PORTAL_UNATTENDED", "1"),
        ],
        "portal.log",
    );
    let log = dir.path().join("portal.log");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        async_io::block_on(async {
            let client = portal::connect_frontend(&bus.address).await;
            portal::wait_owner(&client, BUS_NAME).await;

            // No PipeWire: a screenshot works, a screen cast is an error.
            let (code, results) = portal::screenshot(&client, "shot").await;
            assert_eq!(code, 0, "Screenshot without PipeWire");
            assert!(results.contains_key("uri"));
            let (_, (code, _)) = portal::cast(&client, "a", HashMap::new()).await;
            assert_eq!(code, 2, "ScreenCast.Start without PipeWire");

            // PipeWire arrives: the next cast works.
            let daemons = PipeWireDaemons::start(dir.path(), &bus.address);
            let options = || HashMap::from([("types", Value::from(1u32))]);
            let (session, (code, results)) = portal::cast(&client, "b", options()).await;
            assert_eq!(code, 0, "ScreenCast.Start once PipeWire is there");
            let node = portal::streams(&results)[0].0;
            one_frame(node);

            // PipeWire goes: the session is closed from our side.
            let mut closed = closed_signal(&client, &session).await;
            drop(daemons);
            with_timeout(Duration::from_secs(10), async {
                closed
                    .next()
                    .await
                    .ok_or_else(|| anyhow::anyhow!("no Closed"))
            })
            .await
            .expect("Closed after PipeWire went away");
            let (_, (code, _)) = portal::cast(&client, "c", options()).await;
            assert_eq!(code, 2, "ScreenCast.Start while PipeWire is gone");

            // And back again.
            let _daemons = PipeWireDaemons::start(dir.path(), &bus.address);
            let (_, (code, results)) = portal::cast(&client, "d", options()).await;
            assert_eq!(code, 0, "ScreenCast.Start after PipeWire came back");
            one_frame(portal::streams(&results)[0].0);
        });
    }));
    if let Err(panic) = result {
        eprintln!("--- victi-portal.log\n{}", portal::tail(&log, 60));
        std::panic::resume_unwind(panic);
    }
}
