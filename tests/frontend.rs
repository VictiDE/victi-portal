//! Through the real frontend: xdg-desktop-portal (`/usr/lib/xdg-desktop-portal`)
//! on a private bus with `XDG_CURRENT_DESKTOP=victi`, our `victi.portal` and
//! `victi-portals.conf`, the `victi-portal` binary, private PipeWire and
//! headless limen. An application's calls: `org.freedesktop.portal.ScreenCast`
//! CreateSession, SelectSources, Start, OpenPipeWireRemote; frames read
//! through the restricted PipeWire connection the frontend hands out, by the
//! test's consumer and by GStreamer's `pipewiresrc`, and compared with
//! limen's screenshot. Screenshot through the frontend needs an Access
//! implementation (xdg-desktop-portal-gtk) and is not tried.
//!
//! Skipped (with a message) without `LIMEN_BIN` or xdg-desktop-portal.

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{
    collections::HashMap,
    os::fd::{AsRawFd, OwnedFd},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use common::{
    Bus, PipeWireDaemons, Process, TestDir,
    limen::{Limen, Seen, artifacts, consume, decode},
    private_env, use_private_env_in_process,
};
use futures_lite::StreamExt;
use victi_portal::{backend::with_timeout, image::RgbaImage};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const FRONTEND: &str = "/usr/lib/xdg-desktop-portal";
const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const DESKTOP_PATH: &str = "/org/freedesktop/portal/desktop";

type Results = HashMap<String, OwnedValue>;

async fn has_owner(client: &zbus::Connection, name: &str) -> bool {
    let dbus = zbus::fdo::DBusProxy::new(client).await.unwrap();
    dbus.name_has_owner(name.try_into().unwrap())
        .await
        .unwrap_or(false)
}

async fn wait_owner(client: &zbus::Connection, name: &str) {
    for _ in 0..500 {
        if has_owner(client, name).await {
            return;
        }
        async_io::Timer::after(Duration::from_millis(20)).await;
    }
    panic!("{name} never appeared on the bus");
}

/// Calls a portal method that answers through a Request's `Response`.
async fn request(
    client: &zbus::Connection,
    interface: &str,
    method: &str,
    token: &str,
    body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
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
    let message = with_timeout(Duration::from_secs(20), async {
        responses
            .next()
            .await
            .ok_or_else(|| anyhow::anyhow!("no Response"))
    })
    .await
    .unwrap_or_else(|e| panic!("{method}: {e}"));
    message.body().deserialize().unwrap()
}

fn path(p: &str) -> ObjectPath<'_> {
    ObjectPath::try_from(p).unwrap()
}

/// GStreamer reads one frame through `fd` into a PNG.
fn gstreamer_frame(
    fd: &OwnedFd,
    node: u32,
    dir: &Path,
    bus: &str,
    out: &Path,
) -> Option<RgbaImage> {
    if Command::new("gst-launch-1.0")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("no gst-launch-1.0: GStreamer was not tried");
        return None;
    }
    let raw = fd.as_raw_fd();
    let mut command = Command::new("gst-launch-1.0");
    private_env(&mut command, dir, bus);
    command
        .args(["-q", "pipewiresrc", "fd=3"])
        .arg(format!("path={node}"))
        .args([
            "num-buffers=1",
            "!",
            "videoconvert",
            "!",
            "pngenc",
            "!",
            "filesink",
        ])
        .arg(format!("location={}", out.display()))
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(dir.join("gst.out")).unwrap())
        .stderr(std::fs::File::create(dir.join("gst.log")).unwrap());
    // SAFETY: only dup2 between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(move || {
            if libc::dup2(raw, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut gst = Process::spawn("gst-launch-1.0", &mut command);
    common::wait_for(
        "GStreamer to write a frame",
        Duration::from_secs(60),
        || !gst.running(),
    );
    let log = std::fs::read_to_string(dir.join("gst.log")).unwrap_or_default();
    assert!(out.exists(), "GStreamer wrote no frame: {log}");
    Some(RgbaImage::load_png(out).unwrap())
}

#[test]
fn applications_cast_through_xdg_desktop_portal() {
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!(
            "skipping: set LIMEN_BIN to a limen binary with ext-image-copy-capture"
        ));
        return;
    };
    if !Path::new(FRONTEND).exists() {
        crate::skip::skipped(format_args!("skipping: no {FRONTEND}"));
        return;
    }
    let dir = TestDir::new("frontend");
    let bus = Bus::start(dir.path());
    let daemons = PipeWireDaemons::start(dir.path(), &bus.address);
    use_private_env_in_process(dir.path(), &bus.address);
    let mut limen = Limen::start(&bin, dir.path(), &bus.address);
    let out = artifacts();
    std::fs::create_dir_all(&out).unwrap();
    if limen.spawn_client(&["--window", "backdrop=000000", "--pattern", "showcase"]) {
        limen.wait_window("backdrop");
    }

    // The portal files, where the frontend looks in tests.
    let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
    let portals = dir.path().join("portals");
    std::fs::create_dir_all(&portals).unwrap();
    std::fs::copy(data.join("victi.portal"), portals.join("victi.portal")).unwrap();
    let conf = dir.path().join("config/xdg-desktop-portal");
    std::fs::create_dir_all(&conf).unwrap();
    std::fs::copy(
        data.join("victi-portals.conf"),
        conf.join("victi-portals.conf"),
    )
    .unwrap();
    // With XDG_DESKTOP_PORTAL_DIR set, the frontend may look for the
    // configuration there too.
    std::fs::copy(
        data.join("victi-portals.conf"),
        portals.join("victi-portals.conf"),
    )
    .unwrap();
    let shots = dir.path().join("shots");

    let mut command = Command::new(env!("CARGO_BIN_EXE_victi-portal"));
    private_env(&mut command, dir.path(), &bus.address);
    command
        .env("WAYLAND_DISPLAY", &limen.socket)
        .env("VICTI_PORTAL_LOG", "info")
        .env("VICTI_PORTAL_SCREENSHOT_DIR", &shots)
        // The configured choice: no picker in this test (tests/picker.rs
        // has the dialogs).
        .env("VICTI_PORTAL_SOURCE", "output")
        .env("VICTI_PORTAL_UNATTENDED", "1")
        .stdin(Stdio::null())
        .stderr(std::fs::File::create(dir.path().join("victi-portal.log")).unwrap());
    let portal = Process::spawn("victi-portal", &mut command);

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
            let client = zbus::connection::Builder::address(bus.address.as_str())
                .unwrap()
                .build()
                .await
                .unwrap();
            wait_owner(&client, victi_portal::dbus::BUS_NAME).await;
            wait_owner(&client, DESKTOP).await;

            let cast = "org.freedesktop.portal.ScreenCast";
            let proxy = zbus::Proxy::new(&client, DESKTOP, DESKTOP_PATH, cast)
                .await
                .unwrap();
            let types: u32 = proxy.get_property("AvailableSourceTypes").await.unwrap();
            let cursors: u32 = proxy.get_property("AvailableCursorModes").await.unwrap();
            eprintln!("frontend: source types {types}, cursor modes {cursors}");
            assert_eq!((types, cursors), (3, 7), "hidden, embedded and metadata");

            let (code, results) = request(
                &client,
                cast,
                "CreateSession",
                "c1",
                &(HashMap::from([
                    ("handle_token", Value::from("c1")),
                    ("session_handle_token", Value::from("s1")),
                ]),),
            )
            .await;
            assert_eq!(code, 0, "CreateSession");
            let session: String = results["session_handle"]
                .try_clone()
                .unwrap()
                .try_into()
                .unwrap();
            let (code, _) = request(
                &client,
                cast,
                "SelectSources",
                "c2",
                &(
                    path(&session),
                    HashMap::from([
                        ("handle_token", Value::from("c2")),
                        ("types", Value::from(1u32)),
                    ]),
                ),
            )
            .await;
            assert_eq!(code, 0, "SelectSources");
            let (code, results) = request(
                &client,
                cast,
                "Start",
                "c3",
                &(
                    path(&session),
                    "",
                    HashMap::from([("handle_token", Value::from("c3"))]),
                ),
            )
            .await;
            assert_eq!(code, 0, "Start");
            let streams: Vec<(u32, Results)> =
                results["streams"].try_clone().unwrap().try_into().unwrap();
            let node = streams[0].0;
            eprintln!("frontend Start: node {node}");

            let open = |_: ()| async {
                let fd: zbus::zvariant::OwnedFd = proxy
                    .call(
                        "OpenPipeWireRemote",
                        &(path(&session), HashMap::<&str, Value<'_>>::new()),
                    )
                    .await
                    .unwrap();
                OwnedFd::from(fd)
            };

            // The test's consumer on the restricted connection.
            let fd = open(()).await;
            let seen = Arc::new(Mutex::new(Seen::default()));
            let stop = Arc::new(AtomicBool::new(false));
            let consumer = consume(Some(fd), node, None, Arc::clone(&seen), Arc::clone(&stop));
            common::wait_for(
                "a frame through the frontend",
                Duration::from_secs(20),
                || seen.lock().unwrap().frames >= 1,
            );
            stop.store(true, Ordering::Relaxed);
            consumer.join().unwrap();
            let frame = decode(&seen.lock().unwrap());
            limen.wait_settled();
            let reference = limen.screenshot(&dir.path().join("limen.png"));
            frame.save_png(&out.join("frontend-frame.png")).unwrap();
            let (d, at) = frame.max_difference(&reference);
            eprintln!("frame through xdg-desktop-portal vs limen: max difference {d} at {at:?}");
            assert!(d <= 1);

            // GStreamer, the way browsers' and OBS's pipelines read it.
            let fd = open(()).await;
            let gst_png = dir.path().join("gst.png");
            if let Some(image) = gstreamer_frame(&fd, node, dir.path(), &bus.address, &gst_png) {
                image.save_png(&out.join("gstreamer-frame.png")).unwrap();
                let (d, at) = image.max_difference(&reference);
                eprintln!(
                    "GStreamer pipewiresrc frame vs limen: max difference {d} at {at:?}: {:?} vs {:?}",
                    image.pixel(at.0, at.1),
                    reference.pixel(at.0, at.1)
                );
                assert!(d <= 1);
            }

            // Ending the session through the frontend.
            let session_proxy = zbus::Proxy::new(
                &client,
                DESKTOP,
                path(&session),
                "org.freedesktop.portal.Session",
            )
            .await
            .unwrap();
            let () = session_proxy.call("Close", &()).await.unwrap();

            // Screenshot is not tried here: the frontend serves it only
            // with an Access implementation (xdg-desktop-portal-gtk asks
            // the user), which this test does not run. The impl interface
            // is covered by tests/dbus.rs.
            let _ = &reference;
        });
    }));
    if result.is_err() {
        for log in ["victi-portal.log", "xdp.log", "gst.log"] {
            let text = std::fs::read_to_string(dir.path().join(log)).unwrap_or_default();
            eprintln!(
                "--- {log}\n{}",
                text.lines()
                    .rev()
                    .take(40)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }
    drop(frontend);
    drop(portal);
    drop(limen);
    drop(daemons);
    drop(bus);
    drop(dir);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
