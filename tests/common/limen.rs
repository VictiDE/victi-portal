//! Headless limen and a PipeWire consumer, for the end-to-end tests.

use std::{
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

use pipewire as pw;
use victi_portal::{format::PixelFormat, image::RgbaImage};

use super::{Process, private_env};

const LAVAPIPE_ICD: &str = "/usr/share/vulkan/icd.d/lvp_icd.json";
pub const SIZE: (u32, u32) = (640, 480);

pub fn hardware() -> bool {
    std::env::var("LIMEN_TEST_GPU").as_deref() == Ok("hardware")
}

pub fn artifacts() -> PathBuf {
    std::env::var_os("VICTI_PORTAL_ARTIFACTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/artifacts"))
}

pub struct Limen {
    process: Process,
    pub socket: PathBuf,
    pub debug: PathBuf,
    pub stub: Option<PathBuf>,
    clients: Vec<Process>,
    dir: PathBuf,
    bus: String,
}

impl Limen {
    pub fn start(bin: &Path, dir: &Path, bus: &str) -> Self {
        Self::start_sized(bin, dir, bus, SIZE)
    }

    /// With one output of `size`.
    pub fn start_sized(bin: &Path, dir: &Path, bus: &str, size: (u32, u32)) -> Self {
        Self::start_args(
            bin,
            dir,
            bus,
            &["--size".to_string(), format!("{}x{}", size.0, size.1)],
        )
    }

    /// With `args` for the outputs (`--size WxH` or `--outputs ...`).
    pub fn start_args(bin: &Path, dir: &Path, bus: &str, outputs: &[String]) -> Self {
        let socket = dir.join("run/wayland-limen");
        let debug = dir.join("run/limen-debug");
        let mut command = Command::new(bin);
        private_env(&mut command, dir, bus);
        command
            .args(["--backend", "headless"])
            .args(outputs)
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
        super::wait_for("limen's sockets", Duration::from_secs(30), || {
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

    pub fn debug(&self, request: &str) -> serde_json_lite::Reply {
        let mut stream = UnixStream::connect(&self.debug).expect("connecting to the debug socket");
        stream.write_all(format!("{request}\n").as_bytes()).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json_lite::Reply(line)
    }

    /// A key pressed and released (a Linux key code), with `mods` held.
    pub fn key(&self, mods: &[u32], code: u32) {
        for m in mods {
            self.debug(&format!("key {m} press"));
        }
        self.debug(&format!("key {code} press"));
        self.debug(&format!("key {code} release"));
        for m in mods.iter().rev() {
            self.debug(&format!("key {m} release"));
        }
        std::thread::sleep(Duration::from_millis(60));
    }

    /// The pointer to (x, y) of the layout.
    pub fn pointer(&self, x: f64, y: f64) {
        self.debug(&format!("pointer {x} {y}"));
    }

    /// The left button.
    pub fn button(&self, pressed: bool) {
        self.debug(&format!(
            "button 272 {}",
            if pressed { "press" } else { "release" }
        ));
    }

    /// The layer surfaces called `namespace` that are mapped.
    pub fn layers(&self, namespace: &str) -> usize {
        self.state()["layers"].as_array().map_or(0, |l| {
            l.iter()
                .filter(|l| {
                    l["namespace"].as_str() == Some(namespace)
                        && l["mapped"].as_bool() == Some(true)
                })
                .count()
        })
    }

    /// Waits until `n` layers called `namespace` are mapped and the scene
    /// settled (a scene's first frames on lavapipe take a while).
    pub fn wait_layers(&self, namespace: &str, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !(self.layers(namespace) == n && self.settled()) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {n} {namespace} layers; limen state: {}",
                self.state()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn settled(&self) -> bool {
        self.debug("state").0.contains("\"settled\":true")
    }

    /// limen's `state` as JSON.
    pub fn state(&self) -> serde_json::Value {
        let reply: serde_json::Value = serde_json::from_str(&self.debug("state").0).unwrap();
        // Objects come back with "ok" added; other values under "value".
        match reply.get("value") {
            Some(value) => value.clone(),
            None => reply,
        }
    }

    /// Waits until a window with `app_id` is visible and everything settled.
    pub fn wait_window(&self, app_id: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let shown = || {
            let state = self.state();
            let shown = state["windows"].as_array().is_some_and(|w| {
                w.iter().any(|w| {
                    w["app_id"].as_str() == Some(app_id)
                        && w["visible"].as_bool() == Some(true)
                        && w["mapped"].as_bool() == Some(true)
                })
            });
            shown && state["settled"].as_bool() == Some(true)
        };
        while !shown() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for window {app_id}; limen state: {}",
                self.state()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn wait_settled(&self) {
        super::wait_for("limen to settle", Duration::from_secs(30), || {
            self.settled()
        });
    }

    pub fn screenshot(&self, path: &Path) -> RgbaImage {
        let reply = self.debug(&format!("screenshot {}", path.display()));
        assert!(reply.0.contains("\"ok\":true"), "screenshot: {}", reply.0);
        RgbaImage::load_png(path).unwrap()
    }

    pub fn spawn_client(&mut self, args: &[&str]) -> bool {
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
        self.clients
            .push(Process::spawn("stub-client", &mut command));
        true
    }
}

impl Limen {
    /// Stops the `i`th client started (its windows close).
    pub fn stop_client(&mut self, i: usize) {
        self.clients[i].stop();
    }

    /// Stops limen itself (a crash or a restart); its clients go with it.
    pub fn stop(&mut self) {
        self.clients.clear();
        self.process.stop();
    }

    /// Live capture sessions per output and per window id, from `state`.
    pub fn captures(&self) -> (u64, u64) {
        let state = self.state();
        let sum = |key: &str| {
            state["capture"][key]
                .as_object()
                .map_or(0, |m| m.values().filter_map(|v| v.as_u64()).sum())
        };
        (sum("outputs"), sum("windows"))
    }
}

impl Drop for Limen {
    fn drop(&mut self) {
        self.clients.clear();
        self.process.stop();
    }
}

/// The few bits of JSON the test reads.
pub mod serde_json_lite {
    pub struct Reply(pub String);
}

/// A cursor meta: the position, and the bitmap's size if it had one.
pub type CursorSeen = ((i32, i32), Option<(u32, u32)>);

/// What the test consumer saw.
#[derive(Default)]
pub struct Seen {
    pub format: Option<(PixelFormat, (u32, u32), Option<u64>)>,
    pub frames: usize,
    pub dmabuf_frames: usize,
    /// The latest frame read from memory, with its stride.
    pub last: Option<(Vec<u8>, usize)>,
    pub times: Vec<Instant>,
    pub pts: Vec<i64>,
    /// When each frame came, on the monotonic clock (as `pts`).
    pub received_ns: Vec<i64>,
    /// Cursor metas seen: position, and the bitmap's size if it had one.
    pub cursors: Vec<CursorSeen>,
    /// Buffers that carried the cursor and no picture.
    pub cursor_only: usize,
}

/// A PipeWire consumer of `node` on its own thread. With `modifiers`, it
/// offers those as a dmabuf format first, like a browser or OBS.
pub fn consume(
    fd: Option<std::os::fd::OwnedFd>,
    node: u32,
    modifiers: Option<Vec<u64>>,
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    consume_with(fd, node, modifiers, false, seen, stop)
}

/// [`consume`], asking for the cursor meta too when `cursor`.
pub fn consume_with(
    fd: Option<std::os::fd::OwnedFd>,
    node: u32,
    modifiers: Option<Vec<u64>>,
    cursor: bool,
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        use libspa_sys as sys;
        use pw::spa;
        use spa::pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value};
        use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle};

        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None).unwrap();
        let context = pw::context::ContextRc::new(&mainloop, None).unwrap();
        let core = match fd {
            Some(fd) => context.connect_fd_rc(fd, None).unwrap(),
            None => context.connect_rc(None).unwrap(),
        };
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
                let mut metas = victi_portal::pods::metas();
                if cursor {
                    metas.push(victi_portal::pods::cursor_meta());
                }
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
                    seen_p.lock().unwrap().format =
                        Some((format, (info.size().width, info.size().height), modifier));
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
                let cursor_meta = buffer
                    .find_meta::<spa::buffer::meta::MetaCursor>()
                    .filter(|c| c.id() != 0)
                    .map(|c| {
                        let p = c.position();
                        let bitmap = c.bitmap().and_then(|b| {
                            let raw = b.as_raw();
                            (raw.offset != 0).then_some((raw.size.width, raw.size.height))
                        });
                        ((p.x, p.y), bitmap)
                    });
                let empty = buffer.datas_mut().iter_mut().all(|d| d.chunk().size() == 0);
                if let Some(c) = cursor_meta {
                    let mut s = seen_f.lock().unwrap();
                    s.cursors.push(c);
                    if empty {
                        s.cursor_only += 1;
                    }
                }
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
                s.received_ns.push(monotonic_ns());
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

/// `CLOCK_MONOTONIC` in nanoseconds, the clock of limen's presentation
/// times.
pub fn monotonic_ns() -> i64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec * 1_000_000_000 + t.tv_nsec
}

pub fn decode(seen: &Seen) -> RgbaImage {
    let (format, size, _) = seen.format.expect("no format");
    let (bytes, stride) = seen.last.as_ref().expect("no frame from memory");
    RgbaImage::from_rows(format, bytes, *stride, size).unwrap()
}
