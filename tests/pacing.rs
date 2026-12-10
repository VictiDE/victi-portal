//! Screen cast pacing, end to end with headless limen at 60 Hz: an
//! animating window (a new colour at every frame callback) makes every
//! output frame a changed one, the portal (served in this process, as in
//! `limen.rs`) casts the output and then the window, and a PipeWire
//! consumer counts the frames and their intervals. A cast of a changing
//! 60 Hz output must carry (nearly) every frame limen renders, at 55 frames
//! a second or more; a still screen must send nothing.
//!
//! Intervals are measured on limen's presentation times (the buffers'
//! `pts`), and the frames are compared with what limen rendered in the same
//! time, so a loaded machine where limen itself renders fewer frames does
//! not fail the test. When limen's copies come back within a frame, the
//! cast must carry 90 % of the frames limen rendered or more, and 55 a
//! second when limen rendered 56 or more. `ext-image-copy-capture` has one
//! frame in flight per session, so when the copy of a frame takes longer
//! than a refresh (lavapipe on a busy machine) the frames rendered
//! meanwhile cannot be captured by anyone; then the test checks what the
//! portal decides: the frame after one that arrived is limen's next frame
//! after it, not one a timer waited for.
//!
//! Shared memory on lavapipe; on the GPU (`LIMEN_TEST_GPU=hardware`) the
//! same with dmabufs too. Skipped (with a message) without `LIMEN_BIN`.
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
    animate::Animation,
    limen::{Limen, Seen, consume},
    use_private_env_in_process,
};
use victi_portal::{
    backend::LimenBackend,
    capture::{CaptureClient, SessionEvent},
    config::Config,
    dbus::{self, BUS_NAME, OBJECT_PATH},
    format::PixelFormat,
    source::SourceKind,
    stream::StreamSettings,
};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

type Results = HashMap<String, OwnedValue>;

fn path(p: &str) -> ObjectPath<'_> {
    ObjectPath::try_from(p).unwrap()
}

/// CreateSession, SelectSources (`types`), Start through the impl
/// interface; the first stream's node.
async fn start_cast(client: &zbus::Connection, n: u32, types: u32) -> u32 {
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
    let streams: Vec<(u32, Results)> = results["streams"].try_clone().unwrap().try_into().unwrap();
    streams[0].0
}

/// What a consumer saw in a stretch of time, and what limen rendered then.
#[derive(Debug)]
struct Measured {
    case: String,
    frames: usize,
    /// Frames a second, from the first and last frame's pts.
    fps: f64,
    /// Intervals between frames (pts), in milliseconds.
    median_ms: f64,
    p90_ms: f64,
    max_ms: f64,
    /// From limen's presentation time to the consumer's buffer, in ms.
    latency_median_ms: f64,
    latency_p90_ms: f64,
    latency_max_ms: f64,
    /// From a frame's arrival to the presentation of the next one, in ms
    /// (median): how long the next frame was waited for.
    wait_median_ms: f64,
    /// Frames limen rendered in the same time, and its rate.
    limen_frames: u64,
    limen_fps: f64,
}

impl Measured {
    fn line(&self) -> String {
        format!(
            "{:<22} {:>4} frames {:>6.1} fps | interval median {:>5.1} ms, p90 {:>5.1}, max {:>6.1} | \
             latency median {:>5.1} ms, max {:>6.1} | next frame {:>5.1} ms after | \
             limen {:>4} frames {:>6.1} fps",
            self.case,
            self.frames,
            self.fps,
            self.median_ms,
            self.p90_ms,
            self.max_ms,
            self.latency_median_ms,
            self.latency_max_ms,
            self.wait_median_ms,
            self.limen_frames,
            self.limen_fps
        )
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i]
}

fn limen_frames(limen: &Limen) -> u64 {
    limen.state()["frames"].as_u64().unwrap_or(0)
}

/// Counts what `seen` gets for `span`.
fn measure(case: &str, limen: &Limen, seen: &Mutex<Seen>, span: Duration) -> Measured {
    let f0 = limen_frames(limen);
    let t0 = Instant::now();
    let i0 = seen.lock().unwrap().frames;
    std::thread::sleep(span);
    let i1 = seen.lock().unwrap().frames;
    let f1 = limen_frames(limen);
    let elapsed = t0.elapsed().as_secs_f64();
    let s = seen.lock().unwrap();
    let pts = &s.pts[i0..i1];
    let received = &s.received_ns[i0..i1];
    let mut intervals: Vec<f64> = pts.windows(2).map(|w| (w[1] - w[0]) as f64 / 1e6).collect();
    intervals.sort_by(f64::total_cmp);
    let mut latency: Vec<f64> = pts
        .iter()
        .zip(received)
        .map(|(p, r)| (r - p) as f64 / 1e6)
        .collect();
    latency.sort_by(f64::total_cmp);
    let mut waits: Vec<f64> = pts[1.min(pts.len())..]
        .iter()
        .zip(received)
        .map(|(next, r)| (next - r) as f64 / 1e6)
        .collect();
    waits.sort_by(f64::total_cmp);
    let fps = if pts.len() >= 2 {
        (pts.len() - 1) as f64 / ((pts[pts.len() - 1] - pts[0]) as f64 / 1e9)
    } else {
        0.0
    };
    Measured {
        case: case.to_string(),
        frames: pts.len(),
        fps,
        median_ms: percentile(&intervals, 0.5),
        p90_ms: percentile(&intervals, 0.9),
        max_ms: intervals.last().copied().unwrap_or(f64::NAN),
        latency_median_ms: percentile(&latency, 0.5),
        latency_p90_ms: percentile(&latency, 0.9),
        latency_max_ms: latency.last().copied().unwrap_or(f64::NAN),
        wait_median_ms: percentile(&waits, 0.5),
        limen_frames: f1 - f0,
        limen_fps: (f1 - f0) as f64 / elapsed,
    }
}

/// A cast of `types` (1 the output, 2 the window), consumed with
/// `modifiers` (dmabufs) or in shared memory: measured while the window
/// animates, then while it is still.
fn cast(
    client: &zbus::Connection,
    limen: &Limen,
    animation: &Animation,
    n: u32,
    types: u32,
    modifiers: Option<Vec<u64>>,
) -> (Measured, Measured) {
    let what = if types == 1 { "output" } else { "window" };
    let memory = if modifiers.is_some() { "dmabuf" } else { "shm" };
    let node = async_io::block_on(start_cast(client, n, types));
    let dmabuf = modifiers.is_some();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let consumer = consume(None, node, modifiers, Arc::clone(&seen), Arc::clone(&stop));
    common::wait_for("the first frame", Duration::from_secs(20), || {
        seen.lock().unwrap().frames >= 1
    });
    if dmabuf {
        assert!(
            seen.lock().unwrap().dmabuf_frames >= 1,
            "not a dmabuf stream"
        );
    }
    animation.run(true);
    // Into its stride.
    std::thread::sleep(Duration::from_millis(500));
    let moving = measure(
        &format!("{what} {memory} moving"),
        limen,
        &seen,
        Duration::from_secs(2),
    );
    animation.run(false);
    // The last changed frames come through.
    std::thread::sleep(Duration::from_millis(300));
    let still = measure(
        &format!("{what} {memory} still"),
        limen,
        &seen,
        Duration::from_secs(1),
    );
    eprintln!("{}", moving.line());
    eprintln!("{}", still.line());
    stop.store(true, Ordering::Relaxed);
    consumer.join().unwrap();
    (moving, still)
}

#[test]
fn a_cast_of_a_changing_60_hz_screen_carries_every_frame() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!(
            "skipping: set LIMEN_BIN to a limen binary with ext-image-copy-capture"
        ));
        return;
    };
    let dir = TestDir::new("pacing");
    let bus = Bus::start(dir.path());
    let daemons = PipeWireDaemons::start(dir.path(), &bus.address);
    use_private_env_in_process(dir.path(), &bus.address);
    let limen = Limen::start(&bin, dir.path(), &bus.address);
    let animation = Animation::start(&limen.socket, "animation");
    limen.wait_window("animation");

    let capture = CaptureClient::connect(Some(&limen.socket)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let sources = loop {
        let sources = async_io::block_on(capture.sources()).unwrap();
        if sources.iter().any(|s| s.kind == SourceKind::Window) || Instant::now() > deadline {
            break sources;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let output = sources
        .iter()
        .find(|s| s.kind == SourceKind::Output)
        .expect("limen lists an output")
        .clone();
    assert!(
        sources.iter().any(|s| s.app_id == "animation"),
        "limen lists the window: {sources:?}"
    );
    // The output's dmabuf modifiers, if limen offers dmabufs (a GPU).
    let (tx, rx) = std::sync::mpsc::channel();
    let session = capture.open_session(&output, false, move |e| {
        let _ = tx.send(e);
    });
    let constraints = match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        SessionEvent::Constraints(c) => c,
        SessionEvent::Stopped => panic!("the session stopped"),
    };
    capture.close_session(session);
    let modifiers: Option<Vec<u64>> = constraints.dmabuf_device.map(|_| {
        constraints
            .dmabuf
            .iter()
            .find(|(f, _)| *f == PixelFormat::Xrgb8888)
            .map(|(_, m)| m.clone())
            .unwrap_or_default()
    });

    let backend = Arc::new(LimenBackend::with_capture(
        capture.clone(),
        StreamSettings {
            max_fps: 60,
            dmabuf: true,
        },
    ));
    let (client, service) = async_io::block_on(async {
        let builder = zbus::connection::Builder::address(bus.address.as_str()).unwrap();
        let (service, _) = dbus::serve(
            builder,
            backend,
            Config {
                config_dir: Some(dir.path().join("config/victi")),
                ..Config::default()
            },
        )
        .await
        .unwrap();
        let client = zbus::connection::Builder::address(bus.address.as_str())
            .unwrap()
            .name("org.freedesktop.portal.Desktop")
            .unwrap()
            .build()
            .await
            .unwrap();
        (client, service)
    });

    let mut results = Vec::new();
    results.push(cast(&client, &limen, &animation, 1, 1, None));
    results.push(cast(&client, &limen, &animation, 2, 2, None));
    if let Some(m) = &modifiers {
        results.push(cast(&client, &limen, &animation, 3, 1, Some(m.clone())));
        results.push(cast(&client, &limen, &animation, 4, 2, Some(m.clone())));
    } else {
        eprintln!("limen offers no dmabufs here (lavapipe): shared memory only");
    }
    eprintln!("--- pacing at max_framerate 60 on a 60 Hz output");
    for (moving, still) in &results {
        eprintln!("{}", moving.line());
        eprintln!("{}", still.line());
    }

    for (moving, still) in &results {
        // limen's frame period while the window changed.
        let period = 1000.0 / moving.limen_fps;
        if moving.latency_p90_ms < 0.8 * period {
            // Copies come back within a frame: every frame is captured.
            assert!(
                moving.frames as f64 >= 0.9 * moving.limen_frames as f64,
                "{}: {} frames of the {} limen rendered",
                moving.case,
                moving.frames,
                moving.limen_frames
            );
            if moving.limen_fps >= 56.0 {
                assert!(
                    moving.fps >= 55.0 && moving.median_ms <= 1000.0 / 55.0,
                    "{}: {:.1} frames a second, a median interval of {:.1} ms",
                    moving.case,
                    moving.fps,
                    moving.median_ms
                );
            }
        } else {
            // Copies take longer than a frame: the frames rendered
            // meanwhile cannot be captured. The portal must still ask for
            // the next frame as soon as one arrives: it is limen's next
            // frame after that, on average half a period later, where a
            // timer of 1/max_framerate made it at least 16.7 ms and half a
            // period. Only the slowest tenth of the copies may be slow
            // (a median of 3 ms, a p90 of 14 ms on a loaded machine): the
            // others come back early in the frame, and the next frame is
            // a period less that copy later (13 to 14 ms). Less than 0.9 of a
            // period tells that from a timer still.
            eprintln!(
                "{}: limen's copies took {:.1} ms (p90) of a {:.1} ms frame (a loaded machine): \
                 the rate is not checked",
                moving.case, moving.latency_p90_ms, period
            );
            assert!(
                moving.wait_median_ms < 0.9 * period,
                "{}: the next frame came {:.1} ms after the last arrived (limen's period {:.1} ms)",
                moving.case,
                moving.wait_median_ms,
                period
            );
        }
        assert!(
            still.frames <= 2,
            "{}: {} frames while nothing changed",
            still.case,
            still.frames
        );
    }

    drop(client);
    drop(service);
    drop(capture);
    drop(animation);
    drop(limen);
    drop(daemons);
}
