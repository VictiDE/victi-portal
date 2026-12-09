//! Cursor mode "metadata" (4) on headless limen: the stream's buffers
//! carry `SPA_META_Cursor` with the pointer's position (the hotspot, in
//! the output's pixels, from limen's cursor session) and its image (limen's
//! arrow, through the cursor session's own capture); when only the pointer
//! moves, buffers with no picture (empty chunks) carry it; away from the
//! output the image is empty.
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
    Bus, PipeWireDaemons, TestDir,
    limen::{Limen, Seen, consume_with},
    portal,
};
use victi_portal::dbus::BUS_NAME;
use zbus::zvariant::Value;

#[test]
fn the_pointer_as_stream_metadata() {
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!("skipping: set LIMEN_BIN to a limen binary"));
        return;
    };
    let dir = TestDir::new("cursor");
    let bus = Bus::start(dir.path());
    let daemons = PipeWireDaemons::start(dir.path(), &bus.address);
    common::use_private_env_in_process(dir.path(), &bus.address);
    let mut limen = Limen::start(&bin, dir.path(), &bus.address);
    limen.spawn_client(&["--window", "backdrop=203040"]);
    limen.wait_window("backdrop");
    let _portal = portal::spawn(
        dir.path(),
        &bus.address,
        Some(&limen.socket),
        &[
            ("VICTI_PORTAL_SOURCE", "output"),
            ("VICTI_PORTAL_UNATTENDED", "1"),
        ],
        "portal.log",
    );
    let log = dir.path().join("portal.log");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let node = async_io::block_on(async {
            let client = portal::connect_frontend(&bus.address).await;
            portal::wait_owner(&client, BUS_NAME).await;
            let options = HashMap::from([
                ("types", Value::from(1u32)),
                ("cursor_mode", Value::from(4u32)),
            ]);
            let (_, (code, results)) = portal::cast(&client, "c", options).await;
            assert_eq!(code, 0, "Start with the cursor as metadata");
            portal::streams(&results)[0].0
        });
        let seen = Arc::new(Mutex::new(Seen::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let consumer = consume_with(None, node, None, true, Arc::clone(&seen), Arc::clone(&stop));
        common::wait_for("the first frame", Duration::from_secs(20), || {
            seen.lock().unwrap().frames >= 1
        });
        limen.wait_settled();

        // The pointer over the output: its position and the arrow.
        limen.pointer(100.0, 120.0);
        common::wait_for("the pointer at (100, 120)", Duration::from_secs(10), || {
            seen.lock()
                .unwrap()
                .cursors
                .last()
                .is_some_and(|c| c.0 == (100, 120) && c.1.is_some())
        });
        let arrow = seen.lock().unwrap().cursors.last().unwrap().1.unwrap();
        eprintln!("cursor image: {arrow:?}");
        assert!(arrow.0 > 0 && arrow.0 <= 64 && arrow.1 > 0 && arrow.1 <= 64);

        // Only the pointer moves: buffers without a picture carry it.
        let (frames, only) = {
            let s = seen.lock().unwrap();
            (s.frames, s.cursor_only)
        };
        for (x, y) in [(200.0, 150.0), (300.0, 200.0), (310.5, 240.0)] {
            limen.pointer(x, y);
            std::thread::sleep(Duration::from_millis(60));
        }
        common::wait_for("the pointer at (310, 240)", Duration::from_secs(10), || {
            seen.lock()
                .unwrap()
                .cursors
                .last()
                .is_some_and(|c| c.0 == (310, 240))
        });
        {
            let s = seen.lock().unwrap();
            eprintln!(
                "{} frames, {} cursor-only buffers, last cursor {:?}",
                s.frames,
                s.cursor_only,
                s.cursors.last()
            );
            assert!(s.cursor_only > only, "no buffer carried the pointer alone");
            assert_eq!(
                s.frames, frames,
                "the picture did not change, no frame came"
            );
        }
        stop.store(true, Ordering::Relaxed);
        consumer.join().unwrap();
    }));
    if let Err(panic) = result {
        eprintln!("--- victi-portal.log\n{}", portal::tail(&log, 60));
        std::panic::resume_unwind(panic);
    }
    drop(limen);
    drop(daemons);
}
