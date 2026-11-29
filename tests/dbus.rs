//! The D-Bus interfaces on a private bus, with a fake screen behind the
//! `Backend` trait: the calls xdg-desktop-portal makes, their answers, and
//! what they do to the streams.

mod common;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{Bus, TestDir};
use futures_lite::StreamExt;
use victi_portal::{
    backend::{Backend, BoxFuture, with_timeout},
    config::Config,
    dbus::{self, BUS_NAME, OBJECT_PATH, Services},
    image::RgbaImage,
    picker::{AccessAnswer, AccessQuestion, Cancel, CastAnswer, CastQuestion, ShotQuestion, Ui},
    source::SourceInfo,
    stream::StreamStarted,
};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

#[derive(Default)]
struct Record {
    started: Vec<(u64, SourceInfo, u32)>,
    stopped: Vec<u64>,
    closed: Vec<Option<Box<dyn FnOnce() + Send>>>,
    next: u64,
}

#[derive(Clone, Default)]
struct FakeBackend {
    record: Arc<Mutex<Record>>,
}

fn fake_sources() -> Vec<SourceInfo> {
    vec![
        SourceInfo {
            position: Some((0, 0)),
            size: Some((1920, 1080)),
            ..SourceInfo::output("DP-1")
        },
        SourceInfo {
            position: Some((1920, 0)),
            size: Some((1280, 720)),
            ..SourceInfo::output("HDMI-A-1")
        },
        SourceInfo::window("limen-window-1", "foot", "shell"),
    ]
}

fn fake_image() -> RgbaImage {
    RgbaImage {
        width: 4,
        height: 2,
        pixels: (0..32).map(|i| (i * 8) as u8).collect(),
    }
}

impl Backend for FakeBackend {
    fn source_types(&self) -> u32 {
        3
    }
    fn cursor_modes(&self) -> u32 {
        3
    }
    fn sources(&self) -> BoxFuture<anyhow::Result<Vec<SourceInfo>>> {
        Box::pin(async { Ok(fake_sources()) })
    }
    fn start_stream(
        &self,
        source: SourceInfo,
        cursor_mode: u32,
        closed: Box<dyn FnOnce() + Send>,
    ) -> BoxFuture<anyhow::Result<(u64, StreamStarted)>> {
        let mut r = self.record.lock().unwrap();
        r.next += 1;
        let id = r.next;
        let size = source.size.unwrap_or((640, 480));
        r.started.push((id, source, cursor_mode));
        r.closed.push(Some(closed));
        Box::pin(async move {
            Ok((
                id,
                StreamStarted {
                    node_id: 40 + id as u32,
                    size: (size.0 as u32, size.1 as u32),
                },
            ))
        })
    }
    fn stop_stream(&self, id: u64) {
        self.record.lock().unwrap().stopped.push(id);
    }
    fn screenshot(&self, _source: SourceInfo) -> BoxFuture<anyhow::Result<RgbaImage>> {
        Box::pin(async { Ok(fake_image()) })
    }
    fn pointer_position(&self, _source: SourceInfo) -> BoxFuture<Option<(i32, i32)>> {
        Box::pin(async { Some((1, 1)) })
    }
}

struct Fixture {
    bus_address: String,
    _dir: TestDir,
    _bus: Bus,
    _service: zbus::Connection,
    client: zbus::Connection,
    backend: FakeBackend,
    shots: std::path::PathBuf,
    /// The settings directory the portal reads victi.toml and limen.toml from.
    config: std::path::PathBuf,
}

async fn fixture(name: &str, source: Option<&str>) -> Fixture {
    fixture_with(name, source, None).await
}

/// `victi_toml` is the content of victi.toml when the portal starts.
async fn fixture_with(name: &str, source: Option<&str>, victi_toml: Option<&str>) -> Fixture {
    fixture_full(name, source, victi_toml, None).await
}

/// With `ui` asking the questions (else the configured answers).
async fn fixture_full(
    name: &str,
    source: Option<&str>,
    victi_toml: Option<&str>,
    ui: Option<Arc<dyn Ui>>,
) -> Fixture {
    fixture_opts(
        name,
        Opts {
            source,
            victi_toml,
            ui,
            ..Opts::default()
        },
    )
    .await
}

#[derive(Default)]
struct Opts<'a> {
    source: Option<&'a str>,
    victi_toml: Option<&'a str>,
    ui: Option<Arc<dyn Ui>>,
    lock: Option<Arc<dyn victi_portal::lock::LockState>>,
    /// Where remembered choices are kept (else in memory).
    state: Option<std::path::PathBuf>,
    indicator: Option<String>,
}

async fn fixture_opts(name: &str, opts: Opts<'_>) -> Fixture {
    let Opts {
        source,
        victi_toml,
        ui,
        lock,
        state,
        indicator,
    } = opts;
    let dir = TestDir::new(name);
    let bus = Bus::start(dir.path());
    if let Some(text) = victi_toml {
        let config_dir = dir.path().join("config/victi");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("victi.toml"), text).unwrap();
    }
    let backend = FakeBackend::default();
    let shots = dir.path().join("shots");
    let config_dir = dir.path().join("config/victi");
    let config = Config {
        source: source.map(str::to_string),
        screenshot_dir: Some(shots.clone()),
        config_dir: Some(config_dir.clone()),
        state_dir: state,
        indicator,
        ..Config::default()
    };
    let builder = zbus::connection::Builder::address(bus.address.as_str()).unwrap();
    let mut services = Services::configured(Arc::new(backend.clone()), &config);
    if let Some(ui) = ui {
        services.ui = ui;
    }
    if let Some(lock) = lock {
        services.lock = lock;
    }
    let (service, _) = dbus::serve_with(builder, services, config).await.unwrap();
    // As xdg-desktop-portal: the impl interfaces answer only its name's owner.
    let client = zbus::connection::Builder::address(bus.address.as_str())
        .unwrap()
        .name("org.freedesktop.portal.Desktop")
        .unwrap()
        .build()
        .await
        .unwrap();
    Fixture {
        bus_address: bus.address.clone(),
        _dir: dir,
        _bus: bus,
        _service: service,
        client,
        backend,
        shots,
        config: config_dir,
    }
}

type Results = HashMap<String, OwnedValue>;

async fn call(
    f: &Fixture,
    interface: &str,
    method: &str,
    body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
) -> (u32, Results) {
    let proxy = zbus::Proxy::new(&f.client, BUS_NAME, OBJECT_PATH, interface.to_string())
        .await
        .unwrap();
    proxy.call(method, body).await.unwrap()
}

const SCREENCAST: &str = "org.freedesktop.impl.portal.ScreenCast";
const SCREENSHOT: &str = "org.freedesktop.impl.portal.Screenshot";
const SETTINGS: &str = "org.freedesktop.impl.portal.Settings";

fn path(p: &str) -> ObjectPath<'_> {
    ObjectPath::try_from(p).unwrap()
}

/// CreateSession, SelectSources with `options`, Start.
async fn cast(f: &Fixture, n: u32, options: HashMap<&str, Value<'_>>) -> (String, (u32, Results)) {
    let session = format!("/org/freedesktop/portal/desktop/session/test/s{n}");
    let (code, results) = call(
        f,
        SCREENCAST,
        "CreateSession",
        &(
            path(&format!(
                "/org/freedesktop/portal/desktop/request/test/c{n}"
            )),
            path(&session),
            "org.example.App",
            HashMap::<&str, Value<'_>>::new(),
        ),
    )
    .await;
    assert_eq!(code, 0);
    assert_eq!(
        String::try_from(results["session_id"].try_clone().unwrap()).unwrap(),
        session
    );
    let (code, _) = call(
        f,
        SCREENCAST,
        "SelectSources",
        &(
            path(&format!(
                "/org/freedesktop/portal/desktop/request/test/s{n}"
            )),
            path(&session),
            "org.example.App",
            options,
        ),
    )
    .await;
    if code != 0 {
        return (session, (code, Results::new()));
    }
    let start = call(
        f,
        SCREENCAST,
        "Start",
        &(
            path(&format!(
                "/org/freedesktop/portal/desktop/request/test/t{n}"
            )),
            path(&session),
            "org.example.App",
            "",
            HashMap::<&str, Value<'_>>::new(),
        ),
    )
    .await;
    (session, start)
}

fn streams(results: &Results) -> Vec<(u32, HashMap<String, OwnedValue>)> {
    results["streams"].try_clone().unwrap().try_into().unwrap()
}

fn get<T: TryFrom<OwnedValue>>(map: &HashMap<String, OwnedValue>, key: &str) -> T
where
    T::Error: std::fmt::Debug,
{
    T::try_from(map[key].try_clone().unwrap()).unwrap()
}

#[test]
fn properties() {
    async_io::block_on(async {
        let f = fixture("props", None).await;
        let proxy = zbus::Proxy::new(&f.client, BUS_NAME, OBJECT_PATH, SCREENCAST)
            .await
            .unwrap();
        assert_eq!(
            proxy
                .get_property::<u32>("AvailableSourceTypes")
                .await
                .unwrap(),
            3
        );
        assert_eq!(
            proxy
                .get_property::<u32>("AvailableCursorModes")
                .await
                .unwrap(),
            3
        );
        assert_eq!(proxy.get_property::<u32>("version").await.unwrap(), 5);
        let proxy = zbus::Proxy::new(&f.client, BUS_NAME, OBJECT_PATH, SCREENSHOT)
            .await
            .unwrap();
        assert_eq!(proxy.get_property::<u32>("version").await.unwrap(), 3);
        assert_eq!(
            proxy.get_property::<u32>("AvailableTargets").await.unwrap(),
            7
        );
        let proxy = zbus::Proxy::new(&f.client, BUS_NAME, OBJECT_PATH, SETTINGS)
            .await
            .unwrap();
        assert_eq!(proxy.get_property::<u32>("version").await.unwrap(), 2);
    });
}

#[test]
fn default_cast_is_the_first_output() {
    async_io::block_on(async {
        let f = fixture("default", None).await;
        let (_, (code, results)) = cast(&f, 1, HashMap::new()).await;
        assert_eq!(code, 0);
        let streams = streams(&results);
        assert_eq!(streams.len(), 1);
        let (node, props) = &streams[0];
        assert_eq!(*node, 41);
        assert_eq!(get::<u32>(props, "source_type"), 1);
        assert_eq!(get::<(i32, i32)>(props, "size"), (1920, 1080));
        assert_eq!(get::<(i32, i32)>(props, "position"), (0, 0));
        // Not persisted unless asked.
        assert!(!results.contains_key("restore_data"));
        let r = f.backend.record.lock().unwrap();
        assert_eq!(r.started[0].1.id, "DP-1");
        assert_eq!(r.started[0].2, 1, "hidden cursor by default");
    });
}

#[test]
fn configured_sources_types_multiple_and_close() {
    async_io::block_on(async {
        let f = fixture("multi", Some("output:HDMI-A-1,window:foot")).await;
        let options = HashMap::from([
            ("types", Value::from(3u32)),
            ("multiple", Value::from(true)),
            ("cursor_mode", Value::from(2u32)),
        ]);
        let (session, (code, results)) = cast(&f, 1, options).await;
        assert_eq!(code, 0);
        let streams = streams(&results);
        assert_eq!(streams.len(), 2);
        assert_eq!(get::<u32>(&streams[1].1, "source_type"), 2);
        {
            let r = f.backend.record.lock().unwrap();
            let ids: Vec<&str> = r.started.iter().map(|s| s.1.id.as_str()).collect();
            assert_eq!(ids, ["HDMI-A-1", "limen-window-1"]);
            assert!(r.started.iter().all(|s| s.2 == 2), "embedded cursor");
        }
        // Monitors only, not multiple: the window spec is skipped.
        let options = HashMap::from([("types", Value::from(1u32))]);
        let (_, (code, results)) = cast(&f, 2, options).await;
        assert_eq!(code, 0);
        assert_eq!(self::streams(&results).len(), 1);

        // The application closes the first session: its streams stop.
        let proxy = zbus::Proxy::new(
            &f.client,
            BUS_NAME,
            path(&session),
            "org.freedesktop.impl.portal.Session",
        )
        .await
        .unwrap();
        let () = proxy.call("Close", &()).await.unwrap();
        common_wait(|| f.backend.record.lock().unwrap().stopped.len() == 2).await;
        assert_eq!(f.backend.record.lock().unwrap().stopped, vec![1, 2]);
        // The object is gone.
        common_wait_async(|| async {
            let p = zbus::Proxy::new(
                &f.client,
                BUS_NAME,
                path(&session),
                "org.freedesktop.impl.portal.Session",
            )
            .await
            .unwrap();
            p.call::<_, _, ()>("Close", &()).await.is_err()
        })
        .await;
    });
}

#[test]
fn restore_data_brings_the_choice_back() {
    async_io::block_on(async {
        let state = TestDir::new("restore-state");
        let opts = |source: Option<&'static str>| Opts {
            source,
            state: Some(state.path().to_path_buf()),
            ..Opts::default()
        };
        let restore = {
            let f = fixture_opts("restore", opts(Some("output:HDMI-A-1"))).await;
            let options = HashMap::from([("persist_mode", Value::from(2u32))]);
            let (_, (code, results)) = cast(&f, 1, options).await;
            assert_eq!(code, 0);
            assert_eq!(get::<u32>(&results, "persist_mode"), 2);
            let restore = results["restore_data"].try_clone().unwrap();
            let (vendor, version, _): (String, u32, OwnedValue) =
                restore.try_clone().unwrap().try_into().unwrap();
            assert_eq!((vendor.as_str(), version), ("victi", 2));
            restore
        };
        // The portal restarts (a new one with the same state), with
        // nothing configured: the restore data decides.
        let with_restore = || {
            HashMap::from([
                ("persist_mode", Value::from(2u32)),
                ("restore_data", Value::from(restore.try_clone().unwrap())),
            ])
        };
        let g = fixture_opts("restore2", opts(None)).await;
        let (_, (code, results)) = cast(&g, 1, with_restore()).await;
        assert_eq!(code, 0);
        assert_eq!(g.backend.record.lock().unwrap().started[0].1.id, "HDMI-A-1");
        // The same grant again, not a new one.
        assert_eq!(
            results["restore_data"].try_clone().unwrap(),
            restore.try_clone().unwrap()
        );

        // Another portal, without that state: the token restores nothing.
        let h = fixture_opts("restore3", Opts::default()).await;
        let (_, (code, _)) = cast(&h, 1, with_restore()).await;
        assert_eq!(code, 0);
        assert_eq!(h.backend.record.lock().unwrap().started[0].1.id, "DP-1");

        // Forgotten from the shell: asked again (here, the first output).
        let captures = captures_proxy(&g).await;
        let remembered: Vec<RememberedEntry> = captures.get_property("Remembered").await.unwrap();
        assert_eq!(remembered.len(), 1);
        assert_eq!(remembered[0].1, "org.example.App");
        assert_eq!(remembered[0].3[0].1, "HDMI-A-1");
        let n: u32 = captures
            .call("Forget", &("org.example.App",))
            .await
            .unwrap();
        assert_eq!(n, 1);
        let (_, (code, _)) = cast(&g, 2, with_restore()).await;
        assert_eq!(code, 0);
        assert_eq!(g.backend.record.lock().unwrap().started[1].1.id, "DP-1");
        // Version 1 tokens (before grants) still restore.
        let v1 = victi_portal::restore::encode_v1(&[SourceInfo::output("HDMI-A-1")]);
        let options = HashMap::from([
            ("persist_mode", Value::from(2u32)),
            ("restore_data", Value::from(v1)),
        ]);
        let (_, (code, _)) = cast(&h, 2, options).await;
        assert_eq!(code, 0);
        assert_eq!(h.backend.record.lock().unwrap().started[1].1.id, "HDMI-A-1");
    });
}

/// The shell's view; its properties read fresh each time (a cached one
/// follows PropertiesChanged, which may come after the read).
async fn captures_proxy(f: &Fixture) -> zbus::Proxy<'static> {
    zbus::proxy::Builder::new(&f.client)
        .destination(BUS_NAME)
        .unwrap()
        .path("/org/victi/portal")
        .unwrap()
        .interface("org.victi.portal.Captures1")
        .unwrap()
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .unwrap()
}

/// `Remembered`: id, app id, last used, sources (type, id, title).
type RememberedEntry = (String, String, u64, Vec<(u32, String, String)>);

type SessionEntry = (zbus::zvariant::OwnedObjectPath, HashMap<String, OwnedValue>);

#[test]
fn the_shell_sees_and_stops_captures() {
    async_io::block_on(async {
        let marks = TestDir::new("indicator-marks");
        let script = marks.path().join("indicator.sh");
        let log = marks.path().join("indicator.log");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho \"$*\" >> {}\n", log.display()),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let f = fixture_opts(
            "captures",
            Opts {
                source: Some("output:HDMI-A-1,window:foot"),
                indicator: Some(format!("{} bar capture", script.display())),
                ..Opts::default()
            },
        )
        .await;
        let captures = captures_proxy(&f).await;
        assert!(!captures.get_property::<bool>("Active").await.unwrap());
        let options = HashMap::from([
            ("types", Value::from(3u32)),
            ("multiple", Value::from(true)),
        ]);
        let (s1, (code, _)) = cast(&f, 1, options).await;
        assert_eq!(code, 0);
        let (s2, (code, _)) = cast(&f, 2, HashMap::new()).await;
        assert_eq!(code, 0);
        assert!(captures.get_property::<bool>("Active").await.unwrap());
        let sessions: Vec<SessionEntry> = captures.get_property("Sessions").await.unwrap();
        assert_eq!(sessions.len(), 2);
        let first = sessions.iter().find(|(p, _)| p.as_str() == s1).unwrap();
        assert_eq!(get::<String>(&first.1, "app_id"), "org.example.App");
        assert_eq!(get::<String>(&first.1, "kind"), "screencast");
        let sources: Vec<(u32, String, String, u32)> = get(&first.1, "sources");
        assert_eq!(
            sources,
            vec![
                (1, "HDMI-A-1".to_string(), "HDMI-A-1".to_string(), 41),
                (2, "limen-window-1".to_string(), "shell".to_string(), 42),
            ]
        );
        // The shell stops one: its streams end and the application hears Closed.
        let session = zbus::Proxy::new(
            &f.client,
            BUS_NAME,
            path(&s1),
            "org.freedesktop.impl.portal.Session",
        )
        .await
        .unwrap();
        let mut closed = session.receive_signal("Closed").await.unwrap();
        let () = captures.call("Stop", &(path(&s1),)).await.unwrap();
        common_timeout(closed.next()).await.expect("Closed");
        common_wait(|| f.backend.record.lock().unwrap().stopped.len() == 2).await;
        let sessions: Vec<SessionEntry> = captures.get_property("Sessions").await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].0.as_str(), s2);
        assert!(
            captures
                .call::<_, _, ()>("Stop", &(path("/no/such"),))
                .await
                .is_err()
        );
        // And the rest.
        let () = captures.call("StopAll", &()).await.unwrap();
        common_wait_async(|| async { !captures.get_property::<bool>("Active").await.unwrap() })
            .await;
        // The indicator command heard it start once and stop once.
        common_wait(|| std::fs::read_to_string(&log).is_ok_and(|t| t.lines().count() == 2)).await;
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "bar capture on\nbar capture off\n"
        );
    });
}

#[test]
fn unsupported_cursor_mode_fails() {
    async_io::block_on(async {
        let f = fixture("cursor", None).await;
        let options = HashMap::from([("cursor_mode", Value::from(4u32))]);
        let (_, (code, _)) = cast(&f, 1, options).await;
        assert_eq!(code, 2);
        assert!(f.backend.record.lock().unwrap().started.is_empty());
    });
}

#[test]
fn a_stream_ending_closes_the_session() {
    async_io::block_on(async {
        let f = fixture("ended", None).await;
        let (session, (code, _)) = cast(&f, 1, HashMap::new()).await;
        assert_eq!(code, 0);
        let proxy = zbus::Proxy::new(
            &f.client,
            BUS_NAME,
            path(&session),
            "org.freedesktop.impl.portal.Session",
        )
        .await
        .unwrap();
        let mut closed = proxy.receive_signal("Closed").await.unwrap();
        // The source goes away: the backend calls the stream's `closed`.
        let callback = f.backend.record.lock().unwrap().closed[0].take().unwrap();
        callback();
        let signal = with_timeout(Duration::from_secs(5), async {
            closed
                .next()
                .await
                .ok_or_else(|| anyhow::anyhow!("no signal"))
        })
        .await
        .unwrap();
        assert_eq!(signal.header().member().unwrap().as_str(), "Closed");
        common_wait(|| f.backend.record.lock().unwrap().stopped == vec![1]).await;
    });
}

#[test]
fn screenshot_and_pick_color() {
    async_io::block_on(async {
        let f = fixture("shot", None).await;
        let (code, results) = call(
            &f,
            SCREENSHOT,
            "Screenshot",
            &(
                path("/org/freedesktop/portal/desktop/request/test/shot"),
                "org.example.App",
                "",
                HashMap::from([("interactive", Value::from(true))]),
            ),
        )
        .await;
        assert_eq!(code, 0);
        let uri: String = get(&results, "uri");
        let file = uri.strip_prefix("file://").unwrap().replace("%20", " ");
        assert!(file.starts_with(f.shots.to_str().unwrap()), "{file}");
        let image = RgbaImage::load_png(std::path::Path::new(&file)).unwrap();
        assert_eq!(image, fake_image());

        let (code, results) = call(
            &f,
            SCREENSHOT,
            "PickColor",
            &(
                path("/org/freedesktop/portal/desktop/request/test/pick"),
                "org.example.App",
                "",
                HashMap::<&str, Value<'_>>::new(),
            ),
        )
        .await;
        assert_eq!(code, 0);
        let (r, g, b): (f64, f64, f64) = get(&results, "color");
        let [er, eg, eb, _] = fake_image().pixel(1, 1);
        assert_eq!(
            (r, g, b),
            (
                f64::from(er) / 255.0,
                f64::from(eg) / 255.0,
                f64::from(eb) / 255.0
            )
        );
    });
}

async fn common_wait(mut done: impl FnMut() -> bool) {
    for _ in 0..250 {
        if done() {
            return;
        }
        async_io::Timer::after(Duration::from_millis(20)).await;
    }
    panic!("timed out");
}

async fn common_wait_async<F: std::future::Future<Output = bool>>(mut done: impl FnMut() -> F) {
    for _ in 0..250 {
        if done().await {
            return;
        }
        async_io::Timer::after(Duration::from_millis(20)).await;
    }
    panic!("timed out");
}

const APPEARANCE: &str = "org.freedesktop.appearance";
const DARK_TOML: &str =
    "version = 1\n[appearance]\nscheme = \"dark\"\naccent = \"#ff0033\"\nhigh_contrast = true\n";

async fn read(f: &Fixture, namespace: &str, key: &str) -> zbus::Result<OwnedValue> {
    let proxy = zbus::Proxy::new(&f.client, BUS_NAME, OBJECT_PATH, SETTINGS)
        .await
        .unwrap();
    proxy.call("Read", &(namespace, key)).await
}

async fn read_all(
    f: &Fixture,
    namespaces: &[&str],
) -> HashMap<String, HashMap<String, OwnedValue>> {
    let proxy = zbus::Proxy::new(&f.client, BUS_NAME, OBJECT_PATH, SETTINGS)
        .await
        .unwrap();
    proxy.call("ReadAll", &(namespaces,)).await.unwrap()
}

#[test]
fn settings_read_all_and_read() {
    async_io::block_on(async {
        let f = fixture_with("settings-read", None, Some(DARK_TOML)).await;
        let all = read_all(&f, &[]).await;
        let mut names: Vec<&str> = all.keys().map(String::as_str).collect();
        names.sort();
        assert_eq!(
            names,
            [
                APPEARANCE,
                "org.gnome.desktop.a11y.interface",
                "org.gnome.desktop.interface"
            ]
        );
        let appearance = &all[APPEARANCE];
        assert_eq!(get::<u32>(appearance, "color-scheme"), 1);
        assert_eq!(get::<u32>(appearance, "contrast"), 1);
        assert_eq!(get::<u32>(appearance, "reduced-motion"), 0);
        let (r, g, b) = get::<(f64, f64, f64)>(appearance, "accent-color");
        assert_eq!((r, g, b), (1.0, 0.0, 0.2));
        let gnome = &all["org.gnome.desktop.interface"];
        assert_eq!(get::<String>(gnome, "color-scheme"), "prefer-dark");
        assert!(get::<bool>(gnome, "enable-animations"));
        assert_eq!(get::<String>(gnome, "cursor-theme"), "default");
        assert_eq!(get::<i32>(gnome, "cursor-size"), 24);

        // Filters: a prefix glob, an exact name, none that match.
        let some = read_all(&f, &["org.freedesktop.*"]).await;
        assert_eq!(some.keys().collect::<Vec<_>>(), [APPEARANCE]);
        assert_eq!(read_all(&f, &[APPEARANCE, "org.example"]).await.len(), 1);
        assert!(read_all(&f, &["org.example"]).await.is_empty());

        // Read: one value as a variant; unknown names are NotFound.
        let v = read(&f, APPEARANCE, "color-scheme").await.unwrap();
        assert_eq!(u32::try_from(v).unwrap(), 1);
        for (ns, key) in [(APPEARANCE, "nope"), ("org.example", "color-scheme")] {
            match read(&f, ns, key).await {
                Err(zbus::Error::MethodError(name, _, _)) => {
                    assert_eq!(name.as_str(), "org.freedesktop.portal.Error.NotFound");
                }
                other => panic!("{ns} {key}: {other:?}"),
            }
        }
    });
}

#[test]
fn settings_default_without_files_and_with_a_bad_file() {
    async_io::block_on(async {
        // No file at all: the defaults (dark).
        let f = fixture("settings-none", None).await;
        let v = read(&f, APPEARANCE, "color-scheme").await.unwrap();
        assert_eq!(u32::try_from(v).unwrap(), 1);
        // A file that is not valid: the defaults, the portal still answers.
        let f = fixture_with(
            "settings-bad",
            None,
            Some("[appearance]\nscheme = \"purple\"\n"),
        )
        .await;
        let v = read(&f, APPEARANCE, "color-scheme").await.unwrap();
        assert_eq!(u32::try_from(v).unwrap(), 1);
    });
}

#[test]
fn settings_change_when_the_file_is_rewritten() {
    async_io::block_on(async {
        let f = fixture_with("settings-live", None, Some(DARK_TOML)).await;
        let proxy = zbus::Proxy::new(&f.client, BUS_NAME, OBJECT_PATH, SETTINGS)
            .await
            .unwrap();
        let mut changed = proxy.receive_signal("SettingChanged").await.unwrap();

        write_atomic(
            &f.config.join("victi.toml"),
            "version = 1\n[appearance]\nscheme = \"light\"\naccent = \"#ff0033\"\nhigh_contrast = true\n",
        );
        // Two keys changed: both namespaces' colour scheme, nothing else.
        let mut seen = Vec::new();
        for _ in 0..2 {
            let message = common_timeout(changed.next()).await.expect("a signal");
            let (ns, key, value): (String, String, OwnedValue) =
                message.body().deserialize().unwrap();
            seen.push((ns, key, value));
        }
        seen.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            (seen[0].0.as_str(), seen[0].1.as_str()),
            (APPEARANCE, "color-scheme")
        );
        assert_eq!(u32::try_from(seen[0].2.try_clone().unwrap()).unwrap(), 2);
        assert_eq!(
            (seen[1].0.as_str(), seen[1].1.as_str()),
            ("org.gnome.desktop.interface", "color-scheme")
        );
        assert_eq!(
            String::try_from(seen[1].2.try_clone().unwrap()).unwrap(),
            "prefer-light"
        );
        let v = read(&f, APPEARANCE, "color-scheme").await.unwrap();
        assert_eq!(u32::try_from(v).unwrap(), 2);

        // An invalid file changes nothing; the next good one is followed.
        write_atomic(
            &f.config.join("victi.toml"),
            "[appearance]\nscheme = \"purple\"\n",
        );
        async_io::Timer::after(Duration::from_millis(500)).await;
        let v = read(&f, APPEARANCE, "color-scheme").await.unwrap();
        assert_eq!(u32::try_from(v).unwrap(), 2, "the last good value stays");
        write_atomic(
            &f.config.join("victi.toml"),
            "version = 1\n[appearance]\nscheme = \"dark\"\nreduced_motion = true\n",
        );
        let mut keys = Vec::new();
        while keys.len() < 7 {
            let message = common_timeout(changed.next()).await.expect("a signal");
            let (ns, key, _): (String, String, OwnedValue) = message.body().deserialize().unwrap();
            keys.push(format!("{ns} {key}"));
        }
        keys.sort();
        assert_eq!(
            keys,
            [
                "org.freedesktop.appearance accent-color",
                "org.freedesktop.appearance color-scheme",
                "org.freedesktop.appearance contrast",
                "org.freedesktop.appearance reduced-motion",
                "org.gnome.desktop.a11y.interface high-contrast",
                "org.gnome.desktop.interface color-scheme",
                "org.gnome.desktop.interface enable-animations",
            ]
        );
        // And nothing more.
        assert!(
            with_timeout(Duration::from_millis(500), async {
                Ok(changed.next().await)
            })
            .await
            .is_err()
        );
    });
}

#[test]
fn the_cursor_comes_from_limen_toml() {
    async_io::block_on(async {
        let f = fixture("settings-cursor", None).await;
        let proxy = zbus::Proxy::new(&f.client, BUS_NAME, OBJECT_PATH, SETTINGS)
            .await
            .unwrap();
        let mut changed = proxy.receive_signal("SettingChanged").await.unwrap();
        write_atomic(
            &f.config.join("limen.toml"),
            "version = 1\n[cursor]\ntheme = \"Bibata\"\nsize = 32\n",
        );
        let mut keys = Vec::new();
        for _ in 0..2 {
            let message = common_timeout(changed.next()).await.expect("a signal");
            let (ns, key, value): (String, String, OwnedValue) =
                message.body().deserialize().unwrap();
            assert_eq!(ns, "org.gnome.desktop.interface");
            keys.push((key, value));
        }
        keys.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(keys[0].0, "cursor-size");
        assert_eq!(i32::try_from(keys[0].1.try_clone().unwrap()).unwrap(), 32);
        assert_eq!(keys[1].0, "cursor-theme");
        assert_eq!(
            String::try_from(keys[1].1.try_clone().unwrap()).unwrap(),
            "Bibata"
        );
    });
}

/// Replaces `path` the way an editor does, so the watcher never sees a half file.
fn write_atomic(path: &std::path::Path, text: &str) {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

async fn common_timeout<F: std::future::Future>(f: F) -> F::Output {
    with_timeout(Duration::from_secs(10), async { Ok(f.await) })
        .await
        .expect("timed out waiting for a signal")
}

// ── the picker's place in the requests ───────────────────────────────

/// How the fake picker answers.
#[derive(Clone)]
enum Answer {
    /// These sources (by id), this cursor mode, remember or not.
    Choose(Vec<&'static str>, u32, bool),
    Cancel,
    /// Waits until the request is closed.
    UntilClosed,
}

#[derive(Default)]
struct Asked {
    casts: Vec<CastQuestion>,
    shots: Vec<ShotQuestion>,
    colours: usize,
}

struct FakeUi {
    answer: Answer,
    asked: Arc<Mutex<Asked>>,
}

impl Ui for FakeUi {
    fn choose_sources(
        &self,
        q: CastQuestion,
        cancel: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<CastAnswer>>> {
        self.asked.lock().unwrap().casts.push(q.clone());
        let answer = self.answer.clone();
        Box::pin(async move {
            Ok(match answer {
                Answer::Choose(ids, cursor_mode, remember) => Some(CastAnswer {
                    sources: ids
                        .iter()
                        .map(|id| q.sources.iter().find(|s| s.id == *id).unwrap().clone())
                        .collect(),
                    cursor_mode,
                    remember,
                }),
                Answer::Cancel => None,
                Answer::UntilClosed => {
                    while !cancel.is_cancelled() {
                        async_io::Timer::after(Duration::from_millis(10)).await;
                    }
                    None
                }
            })
        })
    }
    fn screenshot(
        &self,
        q: ShotQuestion,
        _: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<RgbaImage>>> {
        self.asked.lock().unwrap().shots.push(q);
        let answer = self.answer.clone();
        Box::pin(async move {
            Ok(match answer {
                Answer::Choose(..) => Some(fake_image().crop(1, 0, 2, 2)),
                _ => None,
            })
        })
    }
    fn pick_color(&self, _: String, _: Cancel) -> BoxFuture<anyhow::Result<Option<[f64; 3]>>> {
        self.asked.lock().unwrap().colours += 1;
        let answer = self.answer.clone();
        Box::pin(async move {
            Ok(match answer {
                Answer::Choose(..) => Some([1.0, 0.5, 0.0]),
                _ => None,
            })
        })
    }
    fn access(&self, q: AccessQuestion, _: Cancel) -> BoxFuture<anyhow::Result<AccessAnswer>> {
        let granted = matches!(self.answer, Answer::Choose(..));
        Box::pin(async move {
            Ok(AccessAnswer {
                granted,
                toggles: q
                    .toggles
                    .iter()
                    .map(|(id, _, _)| (id.clone(), "true".into()))
                    .collect(),
            })
        })
    }
}

async fn with_ui(name: &str, answer: Answer) -> (Fixture, Arc<Mutex<Asked>>) {
    let asked = Arc::new(Mutex::new(Asked::default()));
    let ui = Arc::new(FakeUi {
        answer,
        asked: Arc::clone(&asked),
    });
    (fixture_full(name, None, None, Some(ui)).await, asked)
}

#[test]
fn the_picker_answers_start() {
    async_io::block_on(async {
        let (f, asked) = with_ui("pick", Answer::Choose(vec!["limen-window-1"], 1, false)).await;
        let options = HashMap::from([
            ("types", Value::from(3u32)),
            ("cursor_mode", Value::from(2u32)),
            ("persist_mode", Value::from(2u32)),
        ]);
        let (_, (code, results)) = cast(&f, 1, options).await;
        assert_eq!(code, 0);
        // The question carried what the application asked for.
        {
            let a = asked.lock().unwrap();
            assert_eq!(a.casts.len(), 1);
            let q = &a.casts[0];
            assert_eq!(
                (q.types, q.multiple, q.cursor_mode, q.persist_mode),
                (3, false, 2, 2)
            );
            assert_eq!(q.app_id, "org.example.App");
            assert_eq!(q.sources.len(), 3);
        }
        let streams = streams(&results);
        assert_eq!(get::<u32>(&streams[0].1, "source_type"), 2);
        // The pointer was turned off in the picker, and nothing remembered.
        assert_eq!(f.backend.record.lock().unwrap().started[0].2, 1);
        assert_eq!(get::<u32>(&results, "persist_mode"), 0);
        assert!(!results.contains_key("restore_data"));

        // Remembered: restore data, and the next time no question.
        let (g, asked) = with_ui("pick2", Answer::Choose(vec!["HDMI-A-1"], 1, true)).await;
        let options = || HashMap::from([("persist_mode", Value::from(2u32))]);
        let (_, (code, results)) = cast(&g, 1, options()).await;
        assert_eq!(code, 0);
        assert_eq!(get::<u32>(&results, "persist_mode"), 2);
        let restore = results["restore_data"].try_clone().unwrap();
        let mut again = options();
        again.insert("restore_data", Value::from(restore));
        let (_, (code, _)) = cast(&g, 2, again).await;
        assert_eq!(code, 0);
        assert_eq!(
            asked.lock().unwrap().casts.len(),
            1,
            "restored without asking"
        );
        let r = g.backend.record.lock().unwrap();
        assert_eq!(r.started[1].1.id, "HDMI-A-1");
    });
}

#[test]
fn cancelling_the_picker_cancels_start() {
    async_io::block_on(async {
        let (f, _) = with_ui("pick-cancel", Answer::Cancel).await;
        let (session, (code, _)) = cast(&f, 1, HashMap::new()).await;
        assert_eq!(code, 1, "cancelled");
        assert!(f.backend.record.lock().unwrap().started.is_empty());
        // The session is gone.
        let p = zbus::Proxy::new(
            &f.client,
            BUS_NAME,
            path(&session),
            "org.freedesktop.impl.portal.Session",
        )
        .await
        .unwrap();
        common_wait_async(|| async { p.call::<_, _, ()>("Close", &()).await.is_err() }).await;
    });
}

#[test]
fn closing_the_request_closes_the_picker() {
    async_io::block_on(async {
        let (f, asked) = with_ui("pick-close", Answer::UntilClosed).await;
        let session = "/org/freedesktop/portal/desktop/session/test/close";
        let proxy = zbus::Proxy::new(&f.client, BUS_NAME, OBJECT_PATH, SCREENCAST)
            .await
            .unwrap();
        let empty = HashMap::<&str, Value<'_>>::new;
        let _: (u32, Results) = proxy
            .call(
                "CreateSession",
                &(
                    path("/org/freedesktop/portal/desktop/request/test/cc"),
                    path(session),
                    "a",
                    empty(),
                ),
            )
            .await
            .unwrap();
        let _: (u32, Results) = proxy
            .call(
                "SelectSources",
                &(
                    path("/org/freedesktop/portal/desktop/request/test/cs"),
                    path(session),
                    "a",
                    empty(),
                ),
            )
            .await
            .unwrap();
        let handle = "/org/freedesktop/portal/desktop/request/test/ct";
        let body = (path(handle), path(session), "a", "", empty());
        let start = proxy.call::<_, _, (u32, Results)>("Start", &body);
        let close = async {
            // Once the picker is up, the application gives up.
            common_wait(|| asked.lock().unwrap().casts.len() == 1).await;
            let request = zbus::Proxy::new(
                &f.client,
                BUS_NAME,
                path(handle),
                "org.freedesktop.impl.portal.Request",
            )
            .await
            .unwrap();
            let () = request.call("Close", &()).await.unwrap();
        };
        let ((code, _), ()) =
            futures_lite::future::zip(async { start.await.unwrap() }, close).await;
        assert_eq!(code, 1);
    });
}

#[test]
fn interactive_screenshots_and_colours_ask() {
    async_io::block_on(async {
        let (f, asked) = with_ui("pick-shot", Answer::Choose(vec![], 0, false)).await;
        let shot = |interactive: bool, target: Option<u32>| {
            let mut options = HashMap::from([("interactive", Value::from(interactive))]);
            if let Some(t) = target {
                options.insert("target", Value::from(t));
            }
            options
        };
        let take = |name: &'static str, options: HashMap<&'static str, Value<'static>>| {
            let f = &f;
            async move {
                call(
                    f,
                    SCREENSHOT,
                    "Screenshot",
                    &(
                        path(&format!(
                            "/org/freedesktop/portal/desktop/request/test/{name}"
                        )),
                        "org.example.App",
                        "",
                        options,
                    ),
                )
                .await
            }
        };
        // Interactive: the picker's picture.
        let (code, results) = take("i", shot(true, Some(4))).await;
        assert_eq!(code, 0);
        let uri: String = get(&results, "uri");
        let image = RgbaImage::load_png(&uri_path(&uri)).unwrap();
        assert_eq!(image, fake_image().crop(1, 0, 2, 2));
        assert_eq!(asked.lock().unwrap().shots[0].target, Some(4));
        // Not interactive: no question, the whole output.
        let (code, results) = take("n", shot(false, None)).await;
        assert_eq!(code, 0);
        let uri: String = get(&results, "uri");
        assert_eq!(RgbaImage::load_png(&uri_path(&uri)).unwrap(), fake_image());
        assert_eq!(asked.lock().unwrap().shots.len(), 1);
        // A target this portal does not offer (the active window).
        let (code, _) = take("t", shot(true, Some(8))).await;
        assert_eq!(code, 2);
        // A colour, through the picker.
        let (code, results) = call(
            &f,
            SCREENSHOT,
            "PickColor",
            &(
                path("/org/freedesktop/portal/desktop/request/test/c"),
                "org.example.App",
                "",
                HashMap::<&str, Value<'_>>::new(),
            ),
        )
        .await;
        assert_eq!(code, 0);
        assert_eq!(get::<(f64, f64, f64)>(&results, "color"), (1.0, 0.5, 0.0));
        assert_eq!(asked.lock().unwrap().colours, 1);

        // Cancelled in the picker: response 1.
        let (g, _) = with_ui("pick-shot-cancel", Answer::Cancel).await;
        let (code, _) = call(
            &g,
            SCREENSHOT,
            "Screenshot",
            &(
                path("/org/freedesktop/portal/desktop/request/test/x"),
                "org.example.App",
                "",
                shot(true, None),
            ),
        )
        .await;
        assert_eq!(code, 1);
    });
}

/// The path of a `file://` URI, percent-decoded.
fn uri_path(uri: &str) -> std::path::PathBuf {
    let rest = uri.strip_prefix("file://").unwrap().as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == b'%' {
            let hex = std::str::from_utf8(&rest[i + 1..i + 3]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            i += 3;
        } else {
            out.push(rest[i]);
            i += 1;
        }
    }
    std::path::PathBuf::from(String::from_utf8(out).unwrap())
}

struct Locked;

impl victi_portal::lock::LockState for Locked {
    fn locked(&self) -> BoxFuture<bool> {
        Box::pin(async { true })
    }
}

#[test]
fn no_dialog_while_the_session_is_locked() {
    async_io::block_on(async {
        let asked = Arc::new(Mutex::new(Asked::default()));
        let ui = Arc::new(FakeUi {
            answer: Answer::Choose(vec!["DP-1"], 1, false),
            asked: Arc::clone(&asked),
        });
        let f = fixture_opts(
            "locked",
            Opts {
                ui: Some(ui),
                lock: Some(Arc::new(Locked)),
                ..Opts::default()
            },
        )
        .await;
        let (_, (code, _)) = cast(&f, 1, HashMap::new()).await;
        assert_eq!(code, 2, "no picker while locked");
        let (code, _) = call(
            &f,
            SCREENSHOT,
            "Screenshot",
            &(
                path("/org/freedesktop/portal/desktop/request/test/l"),
                "org.example.App",
                "",
                HashMap::from([("interactive", Value::from(true))]),
            ),
        )
        .await;
        assert_eq!(code, 2, "no interactive screenshot while locked");
        // Not interactive either: nothing is taken while locked.
        let (code, _) = call(
            &f,
            SCREENSHOT,
            "Screenshot",
            &(
                path("/org/freedesktop/portal/desktop/request/test/m"),
                "org.example.App",
                "",
                HashMap::<&str, Value<'_>>::new(),
            ),
        )
        .await;
        assert_eq!(code, 2);
        let a = asked.lock().unwrap();
        assert!(
            a.casts.is_empty() && a.shots.is_empty(),
            "nothing was asked"
        );
        assert!(f.backend.record.lock().unwrap().started.is_empty());
    });
}

#[test]
fn only_the_frontend_may_call() {
    async_io::block_on(async {
        let f = fixture("stranger", None).await;
        // The frontend (the fixture's client) starts a cast.
        let (session, (code, _)) = cast(&f, 1, HashMap::new()).await;
        assert_eq!(code, 0);
        // Any other process of the session is refused, on every interface.
        let stranger = zbus::connection::Builder::address(f.bus_address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let denied = |r: zbus::Result<(u32, Results)>| match r {
            Err(zbus::Error::MethodError(name, _, _)) => {
                assert_eq!(name.as_str(), "org.freedesktop.DBus.Error.AccessDenied")
            }
            other => panic!("not refused: {other:?}"),
        };
        let proxy = |iface: &'static str| {
            let stranger = stranger.clone();
            async move {
                zbus::Proxy::new(&stranger, BUS_NAME, OBJECT_PATH, iface)
                    .await
                    .unwrap()
            }
        };
        let shot = proxy(SCREENSHOT).await;
        denied(
            shot.call(
                "Screenshot",
                &(
                    path("/org/freedesktop/portal/desktop/request/x/1"),
                    "org.example.Evil",
                    "",
                    HashMap::from([("interactive", Value::from(true))]),
                ),
            )
            .await,
        );
        denied(
            shot.call(
                "PickColor",
                &(
                    path("/org/freedesktop/portal/desktop/request/x/2"),
                    "org.example.Evil",
                    "",
                    HashMap::<&str, Value<'_>>::new(),
                ),
            )
            .await,
        );
        let cast_proxy = proxy(SCREENCAST).await;
        denied(
            cast_proxy
                .call(
                    "CreateSession",
                    &(
                        path("/org/freedesktop/portal/desktop/request/x/3"),
                        path("/org/freedesktop/portal/desktop/session/x/3"),
                        "org.example.Evil",
                        HashMap::<&str, Value<'_>>::new(),
                    ),
                )
                .await,
        );
        let access = proxy("org.freedesktop.impl.portal.Access").await;
        denied(
            access
                .call(
                    "AccessDialog",
                    &(
                        path("/org/freedesktop/portal/desktop/request/x/4"),
                        "org.example.Evil",
                        "",
                        "t",
                        "s",
                        "b",
                        HashMap::<&str, Value<'_>>::new(),
                    ),
                )
                .await,
        );
        // Nor can it end another application's session.
        let session_proxy = zbus::Proxy::new(
            &stranger,
            BUS_NAME,
            path(&session),
            "org.freedesktop.impl.portal.Session",
        )
        .await
        .unwrap();
        match session_proxy.call::<_, _, ()>("Close", &()).await {
            Err(zbus::Error::MethodError(name, _, _)) => {
                assert_eq!(name.as_str(), "org.freedesktop.DBus.Error.AccessDenied")
            }
            other => panic!("not refused: {other:?}"),
        }
        assert!(
            f.backend.record.lock().unwrap().stopped.is_empty(),
            "the session goes on"
        );
        assert!(
            !f.shots.exists() || std::fs::read_dir(&f.shots).unwrap().next().is_none(),
            "no screenshot was written"
        );
    });
}
