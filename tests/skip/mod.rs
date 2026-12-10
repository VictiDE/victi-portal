//! A test that cannot run here says so where it is seen, and is counted.
//!
//! Rust's test harness knows no "skipped": a test that needs what this
//! machine or this run lacks (a binary named by an environment variable,
//! a program such as dbus-daemon) returns early and counts as passed, and
//! what it printed with `eprintln!` is swallowed with a passing test's
//! output. So a suite run without its variables passed in a second and
//! looked green. Now every skip
//!
//! - is written to the terminal at once, past the harness's capture:
//!   `SKIPPED <test>: <why>`;
//! - is counted, and the test process ends with one line per reason,
//!   `SKIPPED: <n> test(s) of <target>: <why>`;
//! - fails instead, with `VICTI_TEST_STRICT=1`, when it is for want of an
//!   environment variable (`… is not set`, `set VAR …`): the run of every
//!   suite (victi-session `dev/e2e-all`) sets it, so a suite it runs cannot
//!   pass by doing nothing.
//!
//! The same file in every repository's tests (`tests/skip/mod.rs`); a test
//! crate takes it with `#[path = "skip/mod.rs"] mod skip;` (or
//! `"../skip/mod.rs"` from a directory of its own).

#![allow(dead_code)]

use std::{
    collections::BTreeMap,
    fmt,
    io::Write,
    sync::{Mutex, Once},
};

static SKIPS: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());
static SUMMARY: Once = Once::new();

unsafe extern "C" {
    fn atexit(f: extern "C" fn()) -> std::os::raw::c_int;
}

/// The test target's name: the binary's, without Cargo's hash.
fn target_name() -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    match stem.rsplit_once('-') {
        Some((name, hash)) if hash.chars().all(|c| c.is_ascii_hexdigit()) => name.to_string(),
        _ => stem,
    }
}

extern "C" fn summary() {
    let skips = SKIPS.lock().unwrap_or_else(|e| e.into_inner());
    let mut err = std::io::stderr();
    for (why, n) in skips.iter() {
        let _ = writeln!(err, "SKIPPED: {n} test(s) of {}: {why}", target_name());
    }
}

/// Whether `why` is the want of an environment variable.
fn unset(why: &str) -> bool {
    why.contains("not set")
        || ["set VICTI_", "set LIMEN_", "set METATOR_", "set SCAENA_"]
            .iter()
            .any(|p| why.contains(p))
}

/// Records that the running test stops here (`why`); the caller returns
/// right after.
#[track_caller]
pub fn skipped(why: fmt::Arguments<'_>) {
    let why = why.to_string();
    let why = why
        .trim()
        .trim_start_matches("skipping")
        .trim_start_matches("skipped")
        .trim_start_matches(':')
        .trim()
        .to_string();
    let test = std::thread::current()
        .name()
        .unwrap_or("a test")
        .to_string();
    if unset(&why) && std::env::var("VICTI_TEST_STRICT").is_ok_and(|v| v == "1") {
        panic!("{test} would be skipped, which VICTI_TEST_STRICT=1 forbids: {why}");
    }
    // Not `eprintln!`: the harness captures that for a passing test.
    let _ = writeln!(std::io::stderr(), "SKIPPED {test}: {why}");
    *SKIPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(why)
        .or_default() += 1;
    SUMMARY.call_once(|| {
        // SAFETY: registers a plain function that only writes to stderr.
        unsafe { atexit(summary) };
    });
}
