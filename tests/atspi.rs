//! The consent dialog on the accessibility bus: the source picker, shown
//! by the `victi-portal` binary on headless limen, is a dialog of the
//! portal's on AT-SPI, read and pressed by an assistive technology's side
//! (`tests/atspi.py`, scaena's `tests/limen/atspi.py`) as a screen reader
//! would: its parts, where its own focus is (the portal keeps the keyboard
//! focus itself and says it with `Instance::set_focus`), and a press. Then
//! the Access dialog: Deny focused first, Tab to Allow, Deny pressed.
//! Everything on private buses: the test's session bus with AT-SPI's
//! bus launcher on it, never the user's.
//!
//! Skipped (with a message) without `LIMEN_BIN`, the shell's `lib/` next to
//! this checkout, or dbus-daemon, at-spi-bus-launcher and python3 with Atspi.

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use common::{
    Bus, PipeWireDaemons, TestDir,
    limen::{Limen, hardware},
    portal,
};
use victi_portal::dbus::BUS_NAME;
use zbus::zvariant::Value;

const SIZE: (u32, u32) = (1280, 720);
const TAB: u32 = 15;
const SHIFT: u32 = 42;

/// Whether AT-SPI says the node has the focus.
fn focused(n: &serde_json::Value) -> bool {
    n["states"]
        .as_array()
        .is_some_and(|s| s.iter().any(|s| s == "focused"))
}

fn scenes() -> Option<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/scenes");
    dir.join("lib/tokens.scn").exists().then_some(dir)
}

/// AT-SPI's bus launcher on the test's session bus, with assistive
/// technologies turned on. Its children (the accessibility bus, the
/// registry) are in its process group, which goes with it.
struct Atspi {
    bus: String,
    runtime: PathBuf,
    launcher: Child,
}

impl Atspi {
    fn start(bus: &str, runtime: &Path) -> Option<Atspi> {
        let python = Command::new("python3")
            .args(["-I", "-c", "import gi; gi.require_version('Atspi', '2.0')"])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        let path = [
            "/usr/lib/at-spi-bus-launcher",
            "/usr/libexec/at-spi-bus-launcher",
        ]
        .into_iter()
        .map(Path::new)
        .find(|p| p.is_file())
        .filter(|_| python)?;
        let mut c = Command::new(path);
        c.arg("--launch-immediately")
            .env("DBUS_SESSION_BUS_ADDRESS", bus)
            .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nonexistent")
            .env("XDG_RUNTIME_DIR", runtime)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        std::os::unix::process::CommandExt::process_group(&mut c, 0);
        let launcher = c.spawn().ok()?;
        let atspi = Atspi {
            bus: bus.to_string(),
            runtime: runtime.to_path_buf(),
            launcher,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !atspi
            .gdbus(&[
                "--dest",
                "org.freedesktop.DBus",
                "--object-path",
                "/org/freedesktop/DBus",
                "--method",
                "org.freedesktop.DBus.NameHasOwner",
                "org.a11y.Bus",
            ])
            .contains("true")
        {
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        atspi.gdbus(&[
            "--dest",
            "org.a11y.Bus",
            "--object-path",
            "/org/a11y/bus",
            "--method",
            "org.freedesktop.DBus.Properties.Set",
            "org.a11y.Status",
            "IsEnabled",
            "<true>",
        ]);
        Some(atspi)
    }

    fn gdbus(&self, args: &[&str]) -> String {
        Command::new("gdbus")
            .args(["call", "--address", &self.bus])
            .args(args)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    }

    /// `tests/atspi.py` with these arguments, on the private buses.
    fn client(&self, args: &[&str]) -> std::process::Output {
        Command::new("python3")
            .arg("-I")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/atspi.py"))
            .args(args)
            .env("DBUS_SESSION_BUS_ADDRESS", &self.bus)
            .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nonexistent")
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env_remove("AT_SPI_BUS_ADDRESS")
            // No GVFS daemons started on the private bus for the client.
            .env("GIO_USE_VFS", "local")
            .env("GVFS_DISABLE_FUSE", "1")
            .output()
            .unwrap()
    }

    /// The nodes of the window `name`, read until `ready` holds (or 20 s
    /// went by).
    fn tree_until(
        &self,
        name: &str,
        ready: impl Fn(&[serde_json::Value]) -> bool,
    ) -> Vec<serde_json::Value> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let out = self.client(&[name, "tree"]);
            let nodes: Vec<serde_json::Value> = BufReader::new(&out.stdout[..])
                .lines()
                .map_while(Result::ok)
                .filter_map(|l| serde_json::from_str(&l).ok())
                .collect();
            if ready(&nodes) || Instant::now() > deadline {
                return nodes;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

impl Drop for Atspi {
    fn drop(&mut self) {
        // SAFETY: a signal to the process group of the launcher we started.
        unsafe { libc::kill(-(self.launcher.id() as i32), libc::SIGTERM) };
        let _ = self.launcher.wait();
    }
}

/// The source picker is a dialog named "Share your screen" on AT-SPI: its
/// tabs, the windows' cards by their titles, the options, Cancel and Share,
/// with their roles; nothing the dialog does not show (no picture's path);
/// and Cancel pressed through AT-SPI cancels, as a hand's press.
#[test]
fn the_consent_dialog_is_read_over_at_spi() {
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!("skipping: set LIMEN_BIN to a limen binary"));
        return;
    };
    let Some(scenes) = scenes() else {
        crate::skip::skipped(format_args!(
            "skipping: no victi-shell/lib next to this checkout"
        ));
        return;
    };
    let dir = TestDir::new("atspi");
    let bus = Bus::start(dir.path());
    let run = dir.run();
    let Some(atspi) = Atspi::start(&bus.address, &run) else {
        crate::skip::skipped(format_args!(
            "skipped: no dbus-daemon, at-spi-bus-launcher or python3 with Atspi here"
        ));
        return;
    };
    let _daemons = PipeWireDaemons::start(dir.path(), &bus.address);
    common::use_private_env_in_process(dir.path(), &bus.address);
    let mut limen = Limen::start_sized(&bin, dir.path(), &bus.address, SIZE);
    assert!(
        limen.spawn_client(&["--window", "editor=3060c0"]),
        "no stub-client next to limen"
    );
    limen.wait_window("editor");
    let mut env = vec![("VICTI_SCENES", scenes.to_str().unwrap().to_string())];
    if !hardware() {
        env.push((
            "VK_ICD_FILENAMES",
            "/usr/share/vulkan/icd.d/lvp_icd.json".to_string(),
        ));
    }
    let env_ref: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let _portal = portal::spawn(
        dir.path(),
        &bus.address,
        Some(&limen.socket),
        &env_ref,
        "portal.log",
    );
    async_io::block_on(async {
        let client = portal::connect_frontend(&bus.address).await;
        portal::wait_owner(&client, BUS_NAME).await;
    });
    let address = bus.address.clone();
    let cast = std::thread::spawn(move || {
        async_io::block_on(async move {
            let client = portal::connect_frontend(&address).await;
            let options = HashMap::from([("types", Value::from(3u32))]);
            portal::cast(&client, "a11y", options).await.1
        })
    });
    limen.wait_layers("victi-portal", 1);

    // Share's group is as large as its row is measured, which a first
    // layout may not know yet: until then Share's words are also told as a
    // label outside its button (twice in 7 runs).
    let ready = |n: &[serde_json::Value]| {
        n.iter().any(|n| n["name"] == "Cancel")
            && n.iter().any(|n| n["name"] == "Windows")
            && n.iter().any(|n| n["name"] == "Share")
            && !n
                .iter()
                .any(|n| n["name"] == "Share" && n["role"] == "label")
    };
    // (A press over AT-SPI acts on the node itself, since scaena 6d93896:
    // no need to wait for the dialog's layout to settle first.)
    let nodes = atspi.tree_until("Share your screen", ready);
    for n in &nodes {
        println!(
            "{}{} «{}» {} {}",
            "  ".repeat(n["depth"].as_u64().unwrap_or(0) as usize),
            n["role"].as_str().unwrap_or(""),
            n["name"].as_str().unwrap_or(""),
            n["states"],
            n["window"]
        );
    }
    println!("pointer: {}", limen.state()["pointer"]);
    let log = || portal::tail(&dir.path().join("portal.log"), 40);
    assert!(!nodes.is_empty(), "the dialog is not on the bus\n{}", log());
    assert_eq!(nodes[0]["role"], "dialog", "{nodes:?}");
    assert_eq!(nodes[0]["name"], "Share your screen", "{nodes:?}");
    let role = |name: &str| {
        nodes
            .iter()
            .find(|n| n["name"] == name)
            .map(|n| n["role"].as_str().unwrap_or("").to_string())
    };
    for tab in ["Screens", "Windows"] {
        assert_eq!(role(tab).as_deref(), Some("page tab"), "{tab}: {nodes:?}");
    }
    for button in ["Cancel", "Share"] {
        let r = role(button).unwrap_or_default();
        assert!(
            r == "push button" || r == "button",
            "{button} is a {r:?}: {nodes:?}"
        );
    }
    assert!(
        nodes
            .iter()
            .any(|n| n["role"] == "list item" || n["role"] == "table cell" || n["role"] == "item"),
        "no card of a screen: {nodes:?}"
    );
    // What is only drawn is not told: the pictures' paths.
    let all = serde_json::to_string(&nodes).unwrap();
    for hidden in [".png", "victi-portal-"] {
        assert!(!all.contains(hidden), "«{hidden}» was told: {all}");
    }

    // The dialog's own focus, told as the focused node: first the screen's
    // card (the first entry of the first tab), then where Tab takes it.
    // (A walk of the tree is no snapshot: read while the focus moves, it
    // can find the node that had it still focused beside the one that has
    // it now; read again until one is.)
    let focused_after = |what: &str, want: &dyn Fn(&serde_json::Value) -> bool| {
        let nodes = atspi.tree_until("Share your screen", |n| {
            let f: Vec<_> = n.iter().filter(|n| focused(n)).collect();
            f.len() == 1 && want(f[0])
        });
        let f: Vec<_> = nodes.iter().filter(|n| focused(n)).collect();
        assert!(
            f.len() == 1 && want(f[0]),
            "{what}: the focused nodes are {f:?}\n{}",
            log()
        );
    };
    focused_after("at first", &|n| {
        n["role"] == "list item" || n["role"] == "table cell" || n["role"] == "item"
    });
    limen.key(&[], TAB);
    focused_after("after Tab", &|n| n["name"] == "Cancel");
    limen.key(&[], TAB);
    focused_after("after Tab, Tab", &|n| n["name"] == "Share");
    limen.key(&[SHIFT], TAB);
    focused_after("after Shift+Tab", &|n| n["name"] == "Cancel");

    // Cancel, pressed through AT-SPI: the request is cancelled. (A press
    // the bridge does not answer in time is tried again; the dialog is
    // ended with Escape if none works, so the test never hangs.)
    let deadline = Instant::now() + Duration::from_secs(30);
    while !cast.is_finished() && Instant::now() < deadline {
        let out = atspi.client(&["Share your screen", "press", "Cancel"]);
        println!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let pressed = Instant::now();
        while !cast.is_finished() && pressed.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    if !cast.is_finished() {
        limen.key(&[], 1);
        let _ = cast.join();
        panic!("Cancel pressed over AT-SPI did not cancel\n{}", log());
    }
    let (code, results) = cast.join().unwrap();
    assert_eq!(
        code,
        1,
        "Cancel pressed over AT-SPI cancels: {results:?}\n{}",
        log()
    );
    common::wait_for("the overlay to go", Duration::from_secs(20), || {
        limen.layers("victi-portal") == 0
    });

    // The Access dialog: Deny has the focus first, and a screen reader
    // hears it; Tab takes it to Allow; Deny pressed over AT-SPI denies.
    let address = bus.address.clone();
    let asked = std::thread::spawn(move || {
        async_io::block_on(async move {
            let client = portal::connect_frontend(&address).await;
            let r: (u32, HashMap<String, zbus::zvariant::OwnedValue>) = portal::call(
                &client,
                "org.freedesktop.impl.portal.Access",
                "AccessDialog",
                &(
                    portal::path("/org/freedesktop/portal/desktop/request/t/access"),
                    "org.example.Test",
                    "",
                    "Allow it to take a screenshot?",
                    "",
                    "",
                    HashMap::<&str, Value<'_>>::new(),
                ),
            )
            .await
            .unwrap();
            r.0
        })
    });
    limen.wait_layers("victi-portal", 1);
    let title = "Allow it to take a screenshot?";
    let focused_in = |what: &str, want: &str| {
        let nodes = atspi.tree_until(title, |n| n.iter().any(|n| focused(n) && n["name"] == want));
        let f: Vec<_> = nodes.iter().filter(|n| focused(n)).collect();
        assert!(
            f.len() == 1 && f[0]["name"] == want,
            "{what}: the focused nodes are {f:?}\n{}",
            log()
        );
    };
    focused_in("at first", "Deny");
    limen.key(&[], TAB);
    focused_in("after Tab", "Allow");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !asked.is_finished() && Instant::now() < deadline {
        let out = atspi.client(&[title, "press", "Deny"]);
        println!("{}", String::from_utf8_lossy(&out.stdout));
        let pressed = Instant::now();
        while !asked.is_finished() && pressed.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    if !asked.is_finished() {
        limen.key(&[], 1);
        let _ = asked.join();
        panic!("Deny pressed over AT-SPI did not deny\n{}", log());
    }
    assert_eq!(asked.join().unwrap(), 1, "denied\n{}", log());
    common::wait_for("the dialog to go", Duration::from_secs(20), || {
        limen.layers("victi-portal") == 0
    });
}
