//! `--version` prints `NAME X.Y.Z (VictiDE X.Y.Z, REVISION)`: X.Y.Z the
//! crate's version, which is VictiDE's, and REVISION the short commit the
//! program was built from, with `-dirty`, or `unknown` (src/victi_version.rs).

use std::process::Command;

/// What `binary --version` says after `NAME X.Y.Z (VictiDE X.Y.Z, REVISION)`.
fn says_its_version(name: &str, binary: &str) -> String {
    let out = Command::new(binary).arg("--version").output().unwrap();
    assert!(out.status.success(), "{name} --version: {out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let line = text.lines().next().unwrap_or_default();
    let v = env!("CARGO_PKG_VERSION");
    let rest = line
        .strip_prefix(&format!("{name} {v} (VictiDE {v}, "))
        .unwrap_or_else(|| panic!("{name} --version: {line:?}"));
    let (revision, tail) = rest.split_once(')').unwrap_or_else(|| panic!("{line:?}"));
    let hash = revision.strip_suffix("-dirty").unwrap_or(revision);
    assert!(
        revision == "unknown" || (hash.len() == 7 && hash.bytes().all(|b| b.is_ascii_hexdigit())),
        "{name} --version: revision {revision:?} in {line:?}"
    );
    tail.to_owned()
}

#[test]
fn version_says_victide_and_the_revision() {
    assert_eq!(
        says_its_version("victi-portal", env!("CARGO_BIN_EXE_victi-portal")),
        ""
    );
}
