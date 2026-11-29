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
    dbus::{self, BUS_NAME, OBJECT_PATH},
    image::RgbaImage,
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
    _dir: TestDir,
    _bus: Bus,
    _service: zbus::Connection,
    client: zbus::Connection,
    backend: FakeBackend,
    shots: std::path::PathBuf,
}

async fn fixture(name: &str, source: Option<&str>) -> Fixture {
    let dir = TestDir::new(name);
    let bus = Bus::start(dir.path());
    let backend = FakeBackend::default();
    let shots = dir.path().join("shots");
    let config = Config {
        source: source.map(str::to_string),
        screenshot_dir: Some(shots.clone()),
        ..Config::default()
    };
    let builder = zbus::connection::Builder::address(bus.address.as_str()).unwrap();
    let (service, _) = dbus::serve(builder, Arc::new(backend.clone()), config)
        .await
        .unwrap();
    let client = zbus::connection::Builder::address(bus.address.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();
    Fixture {
        _dir: dir,
        _bus: bus,
        _service: service,
        client,
        backend,
        shots,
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

fn path(p: &str) -> ObjectPath<'_> {
    ObjectPath::try_from(p).unwrap()
}

/// CreateSession, SelectSources with `options`, Start.
async fn cast(
    f: &Fixture,
    n: u32,
    options: HashMap<&str, Value<'_>>,
) -> (String, (u32, Results)) {
    let session = format!("/org/freedesktop/portal/desktop/session/test/s{n}");
    let (code, results) = call(
        f,
        SCREENCAST,
        "CreateSession",
        &(
            path(&format!("/org/freedesktop/portal/desktop/request/test/c{n}")),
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
            path(&format!("/org/freedesktop/portal/desktop/request/test/s{n}")),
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
            path(&format!("/org/freedesktop/portal/desktop/request/test/t{n}")),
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
        assert_eq!(proxy.get_property::<u32>("AvailableSourceTypes").await.unwrap(), 3);
        assert_eq!(proxy.get_property::<u32>("AvailableCursorModes").await.unwrap(), 3);
        assert_eq!(proxy.get_property::<u32>("version").await.unwrap(), 5);
        let proxy = zbus::Proxy::new(&f.client, BUS_NAME, OBJECT_PATH, SCREENSHOT)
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
        let f = fixture("restore", Some("output:HDMI-A-1")).await;
        let options = HashMap::from([("persist_mode", Value::from(2u32))]);
        let (_, (code, results)) = cast(&f, 1, options).await;
        assert_eq!(code, 0);
        assert_eq!(get::<u32>(&results, "persist_mode"), 2);
        let restore = results["restore_data"].try_clone().unwrap();
        let (vendor, version, _): (String, u32, OwnedValue) =
            restore.try_clone().unwrap().try_into().unwrap();
        assert_eq!((vendor.as_str(), version), ("victi", 1));

        // Later, with nothing configured, the restore data decides.
        let g = fixture("restore2", None).await;
        let options = HashMap::from([
            ("persist_mode", Value::from(2u32)),
            ("restore_data", Value::from(restore)),
        ]);
        let (_, (code, _)) = cast(&g, 1, options).await;
        assert_eq!(code, 0);
        assert_eq!(g.backend.record.lock().unwrap().started[0].1.id, "HDMI-A-1");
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
            closed.next().await.ok_or_else(|| anyhow::anyhow!("no signal"))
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
