//! What happens around a screen cast, on headless limen with private
//! PipeWire and the `victi-portal` binary:
//!
//! - many sessions at once (four casts, each of the output and a window):
//!   every stream gives frames, limen counts them all, and `StopAll` of
//!   `org.victi.portal.Captures1` ends them all (limen counts none after);
//! - a window that closes mid-cast: its stream ends and the session is
//!   closed (`Closed`);
//! - the session locked by a lock program: a window stream shows nothing of
//!   the window (black, as limen captures it), and the window again after
//!   the unlock;
//! - an output unplugged mid-cast: the same as a window;
//! - limen restarting: the session is closed, and a new cast works once
//!   limen is back.
//!
//! Skipped (with a message) without `LIMEN_BIN`.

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
    Bus, PipeWireDaemons, Process, TestDir,
    limen::{Limen, Seen, consume, decode},
    lock::LockClient,
    portal,
};
use futures_lite::StreamExt;
use victi_portal::{backend::with_timeout, dbus::BUS_NAME};
use zbus::zvariant::Value;

/// A consumer of `node` until dropped.
struct Watch {
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Watch {
    fn new(node: u32) -> Self {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = consume(None, node, None, Arc::clone(&seen), Arc::clone(&stop));
        Self {
            seen,
            stop,
            thread: Some(thread),
        }
    }

    fn frames(&self) -> usize {
        self.seen.lock().unwrap().frames
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn spawn_portal(
    dir: &std::path::Path,
    bus: &str,
    limen: &Limen,
    source: &str,
    log: &str,
) -> Process {
    portal::spawn(
        dir,
        bus,
        Some(&limen.socket),
        &[
            ("VICTI_PORTAL_SOURCE", source),
            ("VICTI_PORTAL_UNATTENDED", "1"),
        ],
        log,
    )
}

async fn closed(client: &zbus::Connection, session: &str) -> zbus::proxy::SignalStream<'static> {
    zbus::Proxy::new(
        client,
        BUS_NAME,
        session.to_string(),
        "org.freedesktop.impl.portal.Session",
    )
    .await
    .unwrap()
    .receive_signal("Closed")
    .await
    .unwrap()
}

async fn expect_closed(mut stream: zbus::proxy::SignalStream<'static>, what: &str) {
    with_timeout(Duration::from_secs(15), async {
        stream
            .next()
            .await
            .ok_or_else(|| anyhow::anyhow!("no Closed"))
    })
    .await
    .unwrap_or_else(|e| panic!("{what}: {e}"));
}

/// The largest channel value of an image (0: all black).
fn brightest(image: &victi_portal::image::RgbaImage) -> u8 {
    image
        .pixels
        .chunks(4)
        .map(|p| p[0].max(p[1]).max(p[2]))
        .max()
        .unwrap_or(0)
}

#[test]
fn casts_survive_what_happens_around_them() {
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!("skipping: set LIMEN_BIN to a limen binary"));
        return;
    };
    let dir = TestDir::new("robust");
    let bus = Bus::start(dir.path());
    let daemons = PipeWireDaemons::start(dir.path(), &bus.address);
    common::use_private_env_in_process(dir.path(), &bus.address);
    let mut limen = Limen::start(&bin, dir.path(), &bus.address);
    // Client 0: the window everything casts; client 1: one that closes.
    limen.spawn_client(&["--window", "victim=c04040"]);
    limen.wait_window("victim");
    limen.spawn_client(&["--window", "doomed=40c040"]);
    limen.wait_window("doomed");
    let mut portal_process = spawn_portal(
        dir.path(),
        &bus.address,
        &limen,
        "output,window:victim",
        "portal.log",
    );
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        async_io::block_on(async {
            let client = portal::connect_frontend(&bus.address).await;
            portal::wait_owner(&client, BUS_NAME).await;

            // ── many sessions at once ──────────────────────────────────
            let both = || {
                HashMap::from([
                    ("types", Value::from(3u32)),
                    ("multiple", Value::from(true)),
                ])
            };
            let mut watches = Vec::new();
            let mut nodes = Vec::new();
            for i in 0..4 {
                let (_, (code, results)) = portal::cast(&client, &format!("m{i}"), both()).await;
                assert_eq!(code, 0, "cast {i}");
                for (node, _) in portal::streams(&results) {
                    nodes.push(node);
                    watches.push(Watch::new(node));
                }
            }
            nodes.sort();
            nodes.dedup();
            assert_eq!(nodes.len(), 8, "eight streams, each its own node");
            common::wait_for("a frame on every stream", Duration::from_secs(30), || {
                watches.iter().all(|w| w.frames() >= 1)
            });
            let (outputs, windows) = limen.captures();
            eprintln!("limen counts {outputs} output and {windows} window captures");
            assert!(outputs >= 4 && windows >= 4, "limen sees every session");
            let captures = zbus::proxy::Builder::<zbus::Proxy>::new(&client)
                .destination(BUS_NAME)
                .unwrap()
                .path("/org/victi/portal")
                .unwrap()
                .interface("org.victi.portal.Captures1")
                .unwrap()
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
                .unwrap();
            let () = captures.call("StopAll", &()).await.unwrap();
            drop(watches);
            common::wait_for("limen to count no capture", Duration::from_secs(15), || {
                limen.captures() == (0, 0)
            });

            // ── a window that closes ───────────────────────────────────
            drop(std::mem::replace(
                &mut portal_process,
                spawn_portal(
                    dir.path(),
                    &bus.address,
                    &limen,
                    "window:doomed",
                    "portal2.log",
                ),
            ));
            portal::wait_owner(&client, BUS_NAME).await;
            let windows = || HashMap::from([("types", Value::from(2u32))]);
            let (session, (code, results)) = portal::cast(&client, "w", windows()).await;
            assert_eq!(code, 0);
            let watch = Watch::new(portal::streams(&results)[0].0);
            common::wait_for("a window frame", Duration::from_secs(20), || {
                watch.frames() >= 1
            });
            let gone = closed(&client, &session).await;
            limen.stop_client(1);
            expect_closed(gone, "the window closed").await;
            drop(watch);

            // ── the session locked ─────────────────────────────────────
            drop(std::mem::replace(
                &mut portal_process,
                spawn_portal(
                    dir.path(),
                    &bus.address,
                    &limen,
                    "window:victim",
                    "portal3.log",
                ),
            ));
            portal::wait_owner(&client, BUS_NAME).await;
            let (_, (code, results)) = portal::cast(&client, "l", windows()).await;
            assert_eq!(code, 0);
            let watch = Watch::new(portal::streams(&results)[0].0);
            common::wait_for("a window frame", Duration::from_secs(20), || {
                watch.frames() >= 1
            });
            assert!(
                brightest(&decode(&watch.seen.lock().unwrap())) > 100,
                "the window shows"
            );
            let lock = LockClient::lock(&limen.socket);
            common::wait_for("the lock", Duration::from_secs(15), || lock.is_locked());
            common::wait_for(
                "a black frame while locked",
                Duration::from_secs(15),
                || {
                    let s = watch.seen.lock().unwrap();
                    s.last.is_some() && brightest(&decode(&s)) == 0
                },
            );
            drop(lock);
            common::wait_for(
                "the window after the unlock",
                Duration::from_secs(15),
                || brightest(&decode(&watch.seen.lock().unwrap())) > 100,
            );
            drop(watch);

            // ── an output unplugged ────────────────────────────────────
            let added = limen.debug("output-add 320x240");
            assert!(added.0.contains("\"ok\":true"), "output-add: {}", added.0);
            let name = limen.state()["outputs"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|o| o["name"].as_str())
                .find(|n| *n != "HEADLESS-1")
                .expect("a second output")
                .to_string();
            drop(std::mem::replace(
                &mut portal_process,
                spawn_portal(
                    dir.path(),
                    &bus.address,
                    &limen,
                    &format!("output:{name}"),
                    "portal4.log",
                ),
            ));
            portal::wait_owner(&client, BUS_NAME).await;
            let screens = || HashMap::from([("types", Value::from(1u32))]);
            let (session, (code, results)) = portal::cast(&client, "o", screens()).await;
            assert_eq!(code, 0);
            let watch = Watch::new(portal::streams(&results)[0].0);
            common::wait_for("an output frame", Duration::from_secs(20), || {
                watch.frames() >= 1
            });
            let (_, size) = watch
                .seen
                .lock()
                .unwrap()
                .format
                .map(|f| (f.0, f.1))
                .unwrap();
            assert_eq!(size, (320, 240), "the second output's stream");
            let gone = closed(&client, &session).await;
            let removed = limen.debug(&format!("output-remove {name}"));
            assert!(
                removed.0.contains("\"ok\":true"),
                "output-remove: {}",
                removed.0
            );
            expect_closed(gone, "the output was unplugged").await;
            drop(watch);
        });

        // ── limen restarting ───────────────────────────────────────────
        async_io::block_on(async {
            let client = portal::connect_frontend(&bus.address).await;
            let screens = || HashMap::from([("types", Value::from(1u32))]);
            let (session, (code, _)) = portal::cast(&client, "r1", screens()).await;
            assert_eq!(code, 0);
            let gone = closed(&client, &session).await;
            limen.stop();
            expect_closed(gone, "limen went away").await;
            let (_, (code, _)) = portal::cast(&client, "r2", screens()).await;
            assert_eq!(code, 2, "no compositor, no cast");
        });
        let limen2 = Limen::start(&bin, dir.path(), &bus.address);
        async_io::block_on(async {
            let client = portal::connect_frontend(&bus.address).await;
            let screens = || {
                HashMap::from([
                    ("types", Value::from(1u32)),
                    ("cursor_mode", Value::from(1u32)),
                ])
            };
            // The portal still serves output:NAME of the old second output;
            // the first output is what remains.
            let (_, (code, results)) = portal::cast(&client, "r3", screens()).await;
            assert_eq!(code, 0, "a cast once limen is back");
            let watch = Watch::new(portal::streams(&results)[0].0);
            common::wait_for(
                "a frame from the new limen",
                Duration::from_secs(20),
                || watch.frames() >= 1,
            );
        });
        drop(limen2);
    }));
    if let Err(panic) = result {
        for log in ["portal.log", "portal2.log", "portal3.log", "portal4.log"] {
            eprintln!("--- {log}\n{}", portal::tail(&dir.path().join(log), 30));
        }
        std::panic::resume_unwind(panic);
    }
    drop(portal_process);
    drop(daemons);
}
