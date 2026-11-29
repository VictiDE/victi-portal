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

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use common::{Bus, PipeWireDaemons, Process, TestDir, private_env, use_private_env_in_process};
use pipewire as pw;
use victi_portal::{
    backend::LimenBackend,
    capture::{CaptureClient, SessionEvent},
    config::Config,
    dbus::{self, BUS_NAME, OBJECT_PATH},
    format::PixelFormat,
    image::RgbaImage,
    negotiate::Constraints,
    source::SourceKind,
    stream::{PipeWire, StreamSettings},
};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

const LAVAPIPE_ICD: &str = "/usr/share/vulkan/icd.d/lvp_icd.json";
const SIZE: (u32, u32) = (640, 480);

fn hardware() -> bool {
    std::env::var("LIMEN_TEST_GPU").as_deref() == Ok("hardware")
}

fn artifacts() -> PathBuf {
    std::env::var_os("VICTI_PORTAL_ARTIFACTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/artifacts"))
}

struct Limen {
    process: Process,
    socket: PathBuf,
    debug: PathBuf,
    stub: Option<PathBuf>,
    clients: Vec<Process>,
    dir: PathBuf,
    bus: String,
}

impl Limen {
    fn start(bin: &Path, dir: &Path, bus: &str) -> Self {
        let socket = dir.join("run/wayland-limen");
        let debug = dir.join("run/limen-debug");
        let mut command = Command::new(bin);
        private_env(&mut command, dir, bus);
        command
            .args(["--backend", "headless", "--size"])
            .arg(format!("{}x{}", SIZE.0, SIZE.1))
            .arg("--socket")
            .arg(&socket)
            .arg("--debug-socket")
            .arg(&debug)
            .arg("--fallback-placement")
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(dir.join("limen.out")).unwrap())
            .stderr(std::fs::File::create(dir.join("limen.log")).unwrap());
        if !hardware() {
            command.env("VK_ICD_FILENAMES", LAVAPIPE_ICD);
        }
        let process = Process::spawn("limen", &mut command);
        common::wait_for("limen's sockets", Duration::from_secs(30), || {
            socket.exists() && debug.exists()
        });
        let stub = std::env::var_os("LIMEN_STUB_CLIENT")
            .map(PathBuf::from)
            .or_else(|| Some(bin.with_file_name("stub-client")))
            .filter(|p| p.exists());
        Self {
            process,
            socket,
            debug,
            stub,
            clients: Vec::new(),
            dir: dir.to_path_buf(),
            bus: bus.to_string(),
        }
    }

    fn debug(&self, request: &str) -> serde_json_lite::Reply {
        let mut stream = UnixStream::connect(&self.debug).expect("connecting to the debug socket");
        stream.write_all(format!("{request}\n").as_bytes()).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json_lite::Reply(line)
    }

    fn settled(&self) -> bool {
        self.debug("state").0.contains("\"settled\":true")
    }

    /// Waits until a window with `app_id` is shown and everything settled.
    fn wait_window(&self, app_id: &str) {
        let needle = format!("\"app_id\":\"{app_id}\"");
        common::wait_for(&format!("window {app_id}"), Duration::from_secs(30), || {
            let state = self.debug("state").0;
            state.contains(&needle) && state.contains("\"settled\":true")
        });
    }

    fn wait_settled(&self) {
        common::wait_for("limen to settle", Duration::from_secs(30), || self.settled());
    }

    fn screenshot(&self, path: &Path) -> RgbaImage {
        let reply = self.debug(&format!("screenshot {}", path.display()));
        assert!(reply.0.contains("\"ok\":true"), "screenshot: {}", reply.0);
        RgbaImage::load_png(path).unwrap()
    }

    fn spawn_client(&mut self, args: &[&str]) -> bool {
        let Some(stub) = &self.stub else {
            return false;
        };
        let mut command = Command::new(stub);
        private_env(&mut command, &self.dir, &self.bus);
        command
            .args(args)
            .env("WAYLAND_DISPLAY", &self.socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !hardware() {
            command.env("VK_ICD_FILENAMES", LAVAPIPE_ICD);
        }
        self.clients.push(Process::spawn("stub-client", &mut command));
        true
    }
}

impl Drop for Limen {
    fn drop(&mut self) {
        self.clients.clear();
        self.process.stop();
    }
}

/// The few bits of JSON the test reads.
mod serde_json_lite {
    pub struct Reply(pub String);
}

/// What the test consumer saw.
#[derive(Default)]
struct Seen {
    format: Option<(PixelFormat, (u32, u32), Option<u64>)>,
    frames: usize,
    dmabuf_frames: usize,
    /// The latest frame read from memory, with its stride.
    last: Option<(Vec<u8>, usize)>,
    times: Vec<Instant>,
    pts: Vec<i64>,
}

/// A PipeWire consumer of `node` on its own thread. With `modifiers`, it
/// offers those as a dmabuf format first, like a browser or OBS.
fn consume(
    node: u32,
    modifiers: Option<Vec<u64>>,
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        use pw::spa;
        use spa::pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value};
        use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle};
        use libspa_sys as sys;

        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None).unwrap();
        let context = pw::context::ContextRc::new(&mainloop, None).unwrap();
        let core = context.connect_rc(None).unwrap();
        let stream = pw::stream::StreamRc::new(
            core,
            "victi-portal-test-consumer",
            pw::properties::properties! {
                *pw::keys::MEDIA_TYPE => "Video",
                *pw::keys::MEDIA_CATEGORY => "Capture",
                *pw::keys::MEDIA_ROLE => "Screen",
            },
        )
        .unwrap();
        let seen_p = Arc::clone(&seen);
        let seen_f = Arc::clone(&seen);
        let _listener = stream
            .add_local_listener_with_user_data(())
            .param_changed(move |stream, _, id, pod| {
                let Some(pod) = pod else { return };
                if id != sys::SPA_PARAM_Format {
                    return;
                }
                // Ask for the header (timestamps) and damage, as
                // GStreamer's pipewiresrc does.
                let metas = victi_portal::pods::metas();
                let mut params: Vec<&Pod> =
                    metas.iter().map(|b| Pod::from_bytes(b).unwrap()).collect();
                let _ = stream.update_params(&mut params);
                let mut info = spa::param::video::VideoInfoRaw::new();
                if info.parse(pod).is_err() {
                    return;
                }
                let format = PixelFormat::from_spa(info.format().as_raw());
                let modifier = info
                    .flags()
                    .contains(spa::param::video::VideoFlags::MODIFIER)
                    .then(|| info.modifier());
                if let Some(format) = format {
                    seen_p.lock().unwrap().format = Some((
                        format,
                        (info.size().width, info.size().height),
                        modifier,
                    ));
                }
            })
            .process(move |stream, _| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let pts = buffer
                    .find_meta::<spa::buffer::meta::MetaHeader>()
                    .map(|h| h.pts())
                    .unwrap_or(-1);
                let datas = buffer.datas_mut();
                if datas.is_empty() {
                    return;
                }
                let data = &mut datas[0];
                let (size, stride, offset) = (
                    data.chunk().size() as usize,
                    data.chunk().stride() as usize,
                    data.chunk().offset() as usize,
                );
                if size == 0 {
                    return;
                }
                let dmabuf = data.type_() == spa::buffer::DataType::DmaBuf;
                let bytes = data.data().map(|d| d[offset..offset + size].to_vec());
                let mut s = seen_f.lock().unwrap();
                s.frames += 1;
                s.times.push(Instant::now());
                s.pts.push(pts);
                if dmabuf {
                    s.dmabuf_frames += 1;
                }
                if let Some(bytes) = bytes {
                    s.last = Some((bytes, stride));
                }
            })
            .register()
            .unwrap();

        let mut params_bytes = Vec::new();
        let formats: Vec<Id> = PixelFormat::ALL.iter().map(|f| Id(f.spa())).collect();
        let base = |modifier: Option<&Vec<u64>>| {
            let mut properties = vec![
                Property {
                    key: sys::SPA_FORMAT_mediaType,
                    flags: PropertyFlags::empty(),
                    value: Value::Id(Id(sys::SPA_MEDIA_TYPE_video)),
                },
                Property {
                    key: sys::SPA_FORMAT_mediaSubtype,
                    flags: PropertyFlags::empty(),
                    value: Value::Id(Id(sys::SPA_MEDIA_SUBTYPE_raw)),
                },
                Property {
                    key: sys::SPA_FORMAT_VIDEO_format,
                    flags: PropertyFlags::empty(),
                    value: Value::Choice(ChoiceValue::Id(Choice(
                        ChoiceFlags::empty(),
                        ChoiceEnum::Enum {
                            default: formats[0],
                            alternatives: formats.clone(),
                        },
                    ))),
                },
            ];
            if let Some(list) = modifier {
                let values: Vec<i64> = list.iter().map(|m| *m as i64).collect();
                properties.push(Property {
                    key: sys::SPA_FORMAT_VIDEO_modifier,
                    flags: PropertyFlags::MANDATORY | PropertyFlags::DONT_FIXATE,
                    value: Value::Choice(ChoiceValue::Long(Choice(
                        ChoiceFlags::empty(),
                        ChoiceEnum::Enum {
                            default: values[0],
                            alternatives: values.clone(),
                        },
                    ))),
                });
            }
            properties.push(Property {
                key: sys::SPA_FORMAT_VIDEO_size,
                flags: PropertyFlags::empty(),
                value: Value::Choice(ChoiceValue::Rectangle(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: Rectangle {
                            width: 640,
                            height: 480,
                        },
                        min: Rectangle {
                            width: 1,
                            height: 1,
                        },
                        max: Rectangle {
                            width: 8192,
                            height: 8192,
                        },
                    },
                ))),
            });
            properties.push(Property {
                key: sys::SPA_FORMAT_VIDEO_framerate,
                flags: PropertyFlags::empty(),
                value: Value::Choice(ChoiceValue::Fraction(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: Fraction { num: 0, denom: 1 },
                        min: Fraction { num: 0, denom: 1 },
                        max: Fraction {
                            num: 1000,
                            denom: 1,
                        },
                    },
                ))),
            });
            victi_portal::pods::serialize(Object {
                type_: sys::SPA_TYPE_OBJECT_Format,
                id: sys::SPA_PARAM_EnumFormat,
                properties,
            })
        };
        if let Some(list) = &modifiers {
            params_bytes.push(base(Some(list)));
        } else {
            params_bytes.push(base(None));
        }
        let mut params: Vec<&Pod> = params_bytes
            .iter()
            .map(|b| Pod::from_bytes(b).unwrap())
            .collect();
        stream
            .connect(
                spa::utils::Direction::Input,
                Some(node),
                pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
                &mut params,
            )
            .unwrap();
        let ml = mainloop.downgrade();
        let timer = mainloop.loop_().add_timer(move |_| {
            if stop.load(Ordering::Relaxed)
                && let Some(ml) = ml.upgrade()
            {
                ml.quit();
            }
        });
        let _ = timer.update_timer(
            Some(Duration::from_millis(20)),
            Some(Duration::from_millis(20)),
        );
        mainloop.run();
        let _ = stream.disconnect();
    })
}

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

fn decode(seen: &Seen) -> RgbaImage {
    let (format, size, _) = seen.format.expect("no format");
    let (bytes, stride) = seen.last.as_ref().expect("no frame from memory");
    RgbaImage::from_rows(format, bytes, *stride, size).unwrap()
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
        eprintln!("skipping: set LIMEN_BIN to a limen binary with ext-image-copy-capture");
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
    let have_clients = limen.spawn_client(&["--window", "backdrop=000000", "--pattern", "showcase"]);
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
        eprintln!("WARNING: limen lists no toplevel in ext-foreign-toplevel-list; no window stream");
    }
    let c = constraints(&capture, &output);
    eprintln!("output constraints: {c:?}");
    assert_eq!(c.size, SIZE);
    assert!(c.shm.contains(&PixelFormat::Xrgb8888));
    let shot = async_io::block_on(capture.screenshot(&output, false)).unwrap();
    limen.wait_settled();
    let reference = limen.screenshot(&dir.path().join("limen.png"));
    reference.save_png(&out.join("limen-screenshot.png")).unwrap();
    shot.save_png(&out.join("wayland-capture.png")).unwrap();
    let (d, at) = shot.max_difference(&reference);
    eprintln!("Wayland capture vs limen screenshot: max difference {d} at {at:?}");
    assert!(d <= 1, "the captured frame differs by {d} at {at:?}");

    // The portal, served here on the private bus.
    let pipewire = PipeWire::start(
        capture.clone(),
        StreamSettings {
            max_fps: 60,
            dmabuf: true,
        },
    )
    .unwrap();
    let backend = Arc::new(LimenBackend {
        capture: capture.clone(),
        pipewire,
    });
    let (client, _service) = async_io::block_on(async {
        let builder = zbus::connection::Builder::address(bus.address.as_str()).unwrap();
        let (service, _) = dbus::serve(
            builder,
            backend,
            Config {
                screenshot_dir: Some(dir.path().join("shots")),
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
        (client, service)
    });

    let streams = async_io::block_on(start_cast(&client, 1, 1));
    assert_eq!(streams.len(), 1);
    let node = streams[0].0;
    eprintln!("ScreenCast node {node}, {:?}", streams[0].1.keys());

    // Shared memory: a consumer without dmabuf support.
    let seen = Arc::new(Mutex::new(Seen::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let consumer = consume(node, None, Arc::clone(&seen), Arc::clone(&stop));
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
    // Let the last frame of the settled scene arrive, then check that an
    // unchanged scene sends nothing more.
    std::thread::sleep(Duration::from_millis(500));
    let count_settled = seen.lock().unwrap().frames;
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
        assert!(s.pts.iter().all(|p| *p > 0), "every frame has a header with pts");
        assert!(s.pts.windows(2).all(|w| w[1] > w[0]), "pts go forward");
        assert!(s.format.unwrap().2.is_none(), "shared memory has no modifier");
    }
    frame.save_png(&out.join("pipewire-frame.png")).unwrap();
    reference.save_png(&out.join("limen-screenshot-after.png")).unwrap();
    let (d, at) = frame.max_difference(&reference);
    eprintln!("PipeWire frame vs limen screenshot: max difference {d} at {at:?}");
    assert!(d <= 1, "the PipeWire frame differs by {d} at {at:?}");
    assert!(seen.lock().unwrap().frames >= 1 + changes);
    assert_eq!(count_after, count_settled, "frames came while nothing changed");
    stop.store(true, Ordering::Relaxed);
    consumer.join().unwrap();

    // A window, if limen lists one.
    if window_listed {
        let streams = async_io::block_on(start_cast(&client, 2, 2));
        let node = streams[0].0;
        let seen = Arc::new(Mutex::new(Seen::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let consumer = consume(node, None, Arc::clone(&seen), Arc::clone(&stop));
        common::wait_for("a window frame", Duration::from_secs(20), || {
            seen.lock().unwrap().frames >= 1
        });
        let frame = decode(&seen.lock().unwrap());
        frame.save_png(&out.join("pipewire-window.png")).unwrap();
        eprintln!("window stream: {:?}", seen.lock().unwrap().format);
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
        let consumer = consume(node, Some(modifiers.clone()), Arc::clone(&seen), Arc::clone(&stop));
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
