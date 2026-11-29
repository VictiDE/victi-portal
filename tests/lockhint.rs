//! The session's lock state as the portal reads it: logind's `LockedHint`
//! of the portal's own session, read afresh, with its change signal heard;
//! and the old behaviour (as if unlocked, said once) without a logind.
//! Against a fake logind on a private bus, never the system's.

mod common;

use std::time::{Duration, Instant};

use common::{Bus, TestDir, logind::FakeLogind};
use victi_portal::lock::{LockState, Logind};

#[test]
fn the_hint_of_the_portals_session_and_its_changes() {
    let dir = TestDir::new("lockhint");
    let bus = Bus::start(dir.path());
    let logind = async_io::block_on(FakeLogind::start(&bus.address));
    // No XDG_SESSION_ID: the session is the one `auto` names, found by its
    // Id, then by its own path.
    let lock = Logind::new(Some(bus.address.clone()), None);
    assert!(!async_io::block_on(lock.locked()));
    assert_eq!(logind.state.lock().unwrap().asked, ["31"]);
    logind.set_locked(true);
    assert!(async_io::block_on(lock.locked()), "read afresh");

    // A change is heard by its signal: well before the two seconds the
    // portal used to poll at, each time.
    for want in [false, true, false] {
        let begun = Instant::now();
        let waiting = std::thread::scope(|s| {
            let w = s.spawn(|| async_io::block_on(lock.changed(!want)));
            std::thread::sleep(Duration::from_millis(300));
            logind.set_locked(want);
            w.join().unwrap();
            begun.elapsed()
        });
        assert!(
            waiting < Duration::from_millis(1500),
            "the change to {want} took {waiting:?}"
        );
        assert_eq!(async_io::block_on(lock.locked()), want);
    }
    // A change made before the wait began is not waited for.
    logind.set_locked_quietly(true);
    let begun = Instant::now();
    async_io::block_on(lock.changed(false));
    assert!(begun.elapsed() < Duration::from_millis(1000));

    // XDG_SESSION_ID names the session outright.
    let named = Logind::new(Some(bus.address.clone()), Some("31".into()));
    assert!(async_io::block_on(named.locked()));
    // One that logind does not know: as if unlocked (said once).
    let unknown = Logind::new(Some(bus.address.clone()), Some("99".into()));
    assert!(!async_io::block_on(unknown.locked()));
    assert!(logind.state.lock().unwrap().asked.iter().any(|a| a == "99"));
}

#[test]
fn without_logind_the_session_counts_as_unlocked() {
    let dir = TestDir::new("nologind");
    let lock = Logind::new(
        Some(format!("unix:path={}/no-bus", dir.path().display())),
        None,
    );
    assert!(!async_io::block_on(lock.locked()));
    // And the wait for a change does not spin: it waits like the old poll.
    let begun = Instant::now();
    async_io::block_on(lock.changed(false));
    assert!(begun.elapsed() >= Duration::from_millis(1500));
}
