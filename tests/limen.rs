//! End to end with headless limen, under a private runtime directory: a
//! private D-Bus daemon, a private PipeWire with WirePlumber (device
//! monitors off), limen (`LIMEN_BIN`) with stub clients, and the portal
//! served in this process. The test opens a screen cast through the impl
//! interface, starts it, pulls frames from the PipeWire node with a small
//! consumer and compares a frame with limen's own screenshot.
//!
//! Skipped (with a message) when `LIMEN_BIN` is not set. lavapipe renders
//! unless `LIMEN_TEST_GPU=hardware`; on lavapipe limen offers no dmabufs,
//! so the stream is in shared memory; on the GPU a second consumer asks
//! for dmabufs and the stream must negotiate a modifier.
//!
//! One test function: it sets this process's PipeWire environment.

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
    time::{Duration, Instant},
};

use common::{
    Bus, PipeWireDaemons, TestDir,
    limen::{Limen, SIZE, Seen, artifacts, consume, decode},
    use_private_env_in_process,
};
use victi_portal::{
    backend::LimenBackend,
    capture::{CaptureClient, SessionEvent},
    config::Config,
    dbus::{self, BUS_NAME, OBJECT_PATH},
    format::PixelFormat,
    negotiate::Constraints,
    source::SourceKind,
    stream::StreamSettings,
};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

fn path(p: &str) -> ObjectPath<'_> {
    ObjectPath::try_from(p).unwrap()
}

type Results = HashMap<String, OwnedValue>;

/// CreateSession, SelectSources, Start through the impl interface; the
/// node ids of the streams.
async fn start_cast(client: &zbus::Connection, n: u32, types: u32) -> Vec<(u32, Results)> {
    let proxy = zbus::Proxy::new(
        client,
        BUS_NAME,
        OBJECT_PATH,
        "org.freedesktop.impl.portal.ScreenCast",
    )
    .await
    .unwrap();
    let session = format!("/org/freedesktop/portal/desktop/session/t/s{n}");
    let (code, _): (u32, Results) = proxy
        .call(
            "CreateSession",
            &(
                path(&format!("/org/freedesktop/portal/desktop/request/t/c{n}")),
                path(&session),
                "org.example.Test",
                HashMap::<&str, Value<'_>>::new(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(code, 0);
    let (code, _): (u32, Results) = proxy
        .call(
            "SelectSources",
            &(
                path(&format!("/org/freedesktop/portal/desktop/request/t/s{n}")),
                path(&session),
                "org.example.Test",
                HashMap::from([("types", Value::from(types))]),
            ),
        )
        .await
        .unwrap();
    assert_eq!(code, 0);
    let (code, results): (u32, Results) = proxy
        .call(
            "Start",
            &(
                path(&format!("/org/freedesktop/portal/desktop/request/t/t{n}")),
                path(&session),
                "org.example.Test",
                "",
                HashMap::<&str, Value<'_>>::new(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(code, 0, "Start failed");
    results["streams"].try_clone().unwrap().try_into().unwrap()
}

/// The constraints limen gives an output session, read with our client.
fn constraints(capture: &CaptureClient, output: &victi_portal::source::SourceInfo) -> Constraints {
    let (tx, rx) = std::sync::mpsc::channel();
    let session = capture.open_session(output, false, move |e| {
        let _ = tx.send(e);
    });
    let c = match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        SessionEvent::Constraints(c) => c,
        SessionEvent::Stopped => panic!("the session stopped"),
    };
    capture.close_session(session);
    c
}

#[test]
fn screen_cast_through_pipewire_matches_limens_screenshot() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!(
            "skipping: set LIMEN_BIN to a limen binary with ext-image-copy-capture"
        ));
        return;
    };
    let dir = TestDir::new("limen");
    let bus = Bus::start(dir.path());
    let daemons = PipeWireDaemons::start(dir.path(), &bus.address);
    use_private_env_in_process(dir.path(), &bus.address);
    let mut limen = Limen::start(&bin, dir.path(), &bus.address);
    let out = artifacts();
    std::fs::create_dir_all(&out).unwrap();

    // A picture with detail, and a window to cast.
    let have_clients =
        limen.spawn_client(&["--window", "backdrop=000000", "--pattern", "showcase"]);
    if have_clients {
        limen.wait_window("backdrop");
    }

    // The Wayland side alone first.
    let capture = CaptureClient::connect(Some(&limen.socket)).unwrap();
    // Toplevels arrive as events after the connection; give them a moment.
    let mut sources = async_io::block_on(capture.sources()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while have_clients
        && !sources.iter().any(|s| s.kind == SourceKind::Window)
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(50));
        sources = async_io::block_on(capture.sources()).unwrap();
    }
    eprintln!("sources: {sources:?}");
    let output = sources
        .iter()
        .find(|s| s.kind == SourceKind::Output)
        .expect("limen lists an output")
        .clone();
    let window_listed = sources
        .iter()
        .any(|s| s.kind == SourceKind::Window && s.app_id == "backdrop");
    if have_clients && !window_listed {
        eprintln!(
            "WARNING: limen lists no toplevel in ext-foreign-toplevel-list; no window stream"
        );
    }
    let c = constraints(&capture, &output);
    eprintln!("output constraints: {c:?}");
    assert_eq!(c.size, SIZE);
    assert!(c.shm.contains(&PixelFormat::Xrgb8888));
    let shot = async_io::block_on(capture.screenshot(&output, false)).unwrap();
    limen.wait_settled();
    let reference = limen.screenshot(&dir.path().join("limen.png"));
    reference
        .save_png(&out.join("limen-screenshot.png"))
        .unwrap();
    shot.save_png(&out.join("wayland-capture.png")).unwrap();
    let (d, at) = shot.max_difference(&reference);
    eprintln!("Wayland capture vs limen screenshot: max difference {d} at {at:?}");
    assert!(d <= 1, "the captured frame differs by {d} at {at:?}");

    // The portal, served here on the private bus.
    let backend = Arc::new(LimenBackend::with_capture(
        capture.clone(),
        StreamSettings {
            max_fps: 60,
            dmabuf: true,
        },
    ));
    let (client, _service) = async_io::block_on(async {
        let builder = zbus::connection::Builder::address(bus.address.as_str()).unwrap();
        let (service, _) = dbus::serve(
            builder,
            backend,
            Config {
                screenshot_dir: Some(dir.path().join("shots")),
                config_dir: Some(dir.path().join("config/victi")),
                ..Config::default()
            },
        )
        .await
        .unwrap();
        // The impl interfaces answer only the owner of the frontend's name.
        let client = zbus::connection::Builder::address(bus.address.as_str())
            .unwrap()
            .name("org.freedesktop.portal.Desktop")
            .unwrap()
            .build()
            .await
            .unwrap();
        (client, service)
    });

    let streams = async_io::block_on(start_cast(&client, 1, 1));
    assert_eq!(streams.len(), 1);
    let node = streams[0].0;
    eprintln!("ScreenCast node {node}, {:?}", streams[0].1.keys());

    // Shared memory: a consumer without dmabuf support.
    let seen = Arc::new(Mutex::new(Seen::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let consumer = consume(None, node, None, Arc::clone(&seen), Arc::clone(&stop));
    common::wait_for("the first frame", Duration::from_secs(20), || {
        seen.lock().unwrap().frames >= 1
    });
    // More frames: every new window changes the picture.
    let mut changes = 0;
    if have_clients {
        for (i, colour) in ["ff0000", "00ff00", "0000ff"].iter().enumerate() {
            let app = format!("w{i}={colour}");
            limen.spawn_client(&["--window", &app]);
            limen.wait_window(&format!("w{i}"));
            changes += 1;
            let want = 1 + changes;
            common::wait_for("a frame after a change", Duration::from_secs(20), || {
                seen.lock().unwrap().frames >= want
            });
        }
        limen.wait_settled();
    }
    // Let the last frame of the settled scene arrive (no frame for 700 ms:
    // on a loaded machine the last one can come well after limen settled),
    // then check that an unchanged scene sends nothing more.
    let mut count_settled = seen.lock().unwrap().frames;
    loop {
        std::thread::sleep(Duration::from_millis(700));
        let now = seen.lock().unwrap().frames;
        if now == count_settled {
            break;
        }
        count_settled = now;
    }
    std::thread::sleep(Duration::from_millis(1000));
    let count_after = seen.lock().unwrap().frames;
    let reference = limen.screenshot(&dir.path().join("limen-after.png"));
    let frame = decode(&seen.lock().unwrap());
    {
        let s = seen.lock().unwrap();
        eprintln!(
            "consumer: format {:?}, {} frames ({} while idle), pts {:?}",
            s.format,
            s.frames,
            count_after - count_settled,
            s.pts
        );
        assert!(
            s.pts.iter().all(|p| *p > 0),
            "every frame has a header with pts"
        );
        assert!(s.pts.windows(2).all(|w| w[1] > w[0]), "pts go forward");
        assert!(
            s.format.unwrap().2.is_none(),
            "shared memory has no modifier"
        );
    }
    frame.save_png(&out.join("pipewire-frame.png")).unwrap();
    reference
        .save_png(&out.join("limen-screenshot-after.png"))
        .unwrap();
    let (d, at) = frame.max_difference(&reference);
    eprintln!("PipeWire frame vs limen screenshot: max difference {d} at {at:?}");
    assert!(d <= 1, "the PipeWire frame differs by {d} at {at:?}");
    assert!(seen.lock().unwrap().frames > changes);
    assert_eq!(
        count_after, count_settled,
        "frames came while nothing changed"
    );
    stop.store(true, Ordering::Relaxed);
    consumer.join().unwrap();

    // A window, if limen lists one.
    if window_listed {
        let streams = async_io::block_on(start_cast(&client, 2, 2));
        let node = streams[0].0;
        let seen = Arc::new(Mutex::new(Seen::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let consumer = consume(None, node, None, Arc::clone(&seen), Arc::clone(&stop));
        common::wait_for("a window frame", Duration::from_secs(20), || {
            seen.lock().unwrap().frames >= 1
        });
        let frame = decode(&seen.lock().unwrap());
        frame.save_png(&out.join("pipewire-window.png")).unwrap();
        let first = seen.lock().unwrap().format.unwrap();
        eprintln!("window stream: {first:?}");
        // Another window makes the columns narrower: the window's buffer
        // size changes, limen fails the frame in flight with
        // buffer_constraints, and the stream renegotiates to the new size.
        limen.spawn_client(&["--window", "w9=ffff00"]);
        limen.wait_window("w9");
        common::wait_for(
            "the window stream at its new size",
            Duration::from_secs(20),
            || {
                let s = seen.lock().unwrap();
                s.format.is_some_and(|f| f.1 != first.1)
                    && s.last.as_ref().is_some_and(|(b, stride)| {
                        b.len() == stride * s.format.unwrap().1.1 as usize
                    })
            },
        );
        let resized = decode(&seen.lock().unwrap());
        resized
            .save_png(&out.join("pipewire-window-resized.png"))
            .unwrap();
        eprintln!(
            "window stream after a resize: {:?}",
            seen.lock().unwrap().format
        );
        stop.store(true, Ordering::Relaxed);
        consumer.join().unwrap();
    }

    // dmabufs, where limen offers them (a GPU).
    if c.dmabuf_device.is_some() {
        let modifiers: Vec<u64> = c
            .dmabuf
            .iter()
            .find(|(f, _)| *f == PixelFormat::Xrgb8888)
            .map(|(_, m)| m.clone())
            .unwrap_or_default();
        eprintln!("asking for dmabufs with modifiers {modifiers:x?}");
        let streams = async_io::block_on(start_cast(&client, 3, 1));
        let node = streams[0].0;
        let seen = Arc::new(Mutex::new(Seen::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let consumer = consume(
            None,
            node,
            Some(modifiers.clone()),
            Arc::clone(&seen),
            Arc::clone(&stop),
        );
        common::wait_for("a dmabuf frame", Duration::from_secs(20), || {
            seen.lock().unwrap().dmabuf_frames >= 1
        });
        let s = seen.lock().unwrap();
        let (_, _, modifier) = s.format.unwrap();
        eprintln!("dmabuf stream: {:?}", s.format);
        assert!(modifier.is_some_and(|m| modifiers.contains(&m)));
        drop(s);
        stop.store(true, Ordering::Relaxed);
        consumer.join().unwrap();
    } else {
        eprintln!("limen offers no dmabufs here (lavapipe): the dmabuf stream was not tested");
    }

    drop(client);
    drop(_service);
    drop(capture);
    drop(limen);
    drop(daemons);
}
