//! The dialogs on headless limen: the `victi-portal` binary with its scenes
//! (`data/scenes`, which links the shell's `lib/`), a private bus, private
//! PipeWire, and windows of the stub client. Keys and the pointer come in
//! through limen's debug socket, as a person's would; what is shown is
//! read back from limen's screenshots, which are kept in
//! `target/artifacts/` (`VICTI_PORTAL_ARTIFACTS`): the picker in dark,
//! light and high contrast, an area being selected, the loupe.
//!
//! - a screen cast: the picker opens with the screens' and the windows'
//!   tabs; the keyboard moves to the windows, chooses one, turns the
//!   pointer off and remembers; Enter shares it; Escape cancels another;
//! - an interactive screenshot of an area dragged with the pointer, and
//!   one of a whole window chosen with the keyboard;
//! - a colour picked under the loupe, equal to limen's own pixel.
//!
//! Skipped (with a message) without `LIMEN_BIN`, or without the shell's
//! `lib/` next to this checkout.

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

use common::{
    Bus, PipeWireDaemons, TestDir,
    limen::{Limen, artifacts, hardware},
    portal::{self, Results, SCREENCAST, SCREENSHOT, path},
};
use victi_portal::{dbus::BUS_NAME, image::RgbaImage};
use zbus::zvariant::Value;

// Linux key codes.
const ESC: u32 = 1;
const TAB: u32 = 15;
const ENTER: u32 = 28;
const CTRL: u32 = 29;
const SHIFT: u32 = 42;
const SPACE: u32 = 57;
const UP: u32 = 103;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;
const DOWN: u32 = 108;

const SIZE: (u32, u32) = (1280, 720);

fn scenes() -> Option<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/scenes");
    dir.join("lib/tokens.scn").exists().then_some(dir)
}

fn victi_toml(scheme: &str, high_contrast: bool) -> String {
    format!("version = 1\n[appearance]\nscheme = \"{scheme}\"\nhigh_contrast = {high_contrast}\n")
}

fn set_theme(dir: &Path, scheme: &str, high_contrast: bool) {
    let config = dir.join("config/victi");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("victi.toml"), victi_toml(scheme, high_contrast)).unwrap();
}

/// A call made on a thread of its own (it waits for the user).
fn in_background<T: Send + 'static>(
    bus: &str,
    f: impl AsyncFnOnce(zbus::Connection) -> T + Send + 'static,
) -> std::thread::JoinHandle<T> {
    let bus = bus.to_string();
    std::thread::spawn(move || {
        async_io::block_on(async move {
            let client = portal::connect_frontend(&bus).await;
            f(client).await
        })
    })
}

/// Waits for the dialog's overlay, lets its pictures load, and keeps a
/// picture of the screen as `name`.
fn look(limen: &Limen, dir: &Path, layers: usize, name: &str) -> RgbaImage {
    limen.wait_layers("victi-portal", layers);
    std::thread::sleep(Duration::from_millis(1200));
    limen.wait_settled();
    let shot = limen.screenshot(&dir.join(format!("{name}.png")));
    let out = artifacts();
    std::fs::create_dir_all(&out).unwrap();
    shot.save_png(&out.join(format!("{name}.png"))).unwrap();
    shot
}

fn wait_gone(limen: &Limen) {
    common::wait_for("the overlay to go", Duration::from_secs(20), || {
        limen.layers("victi-portal") == 0
    });
}

async fn start_cast(
    client: &zbus::Connection,
    name: &str,
    options: HashMap<&str, Value<'_>>,
) -> (u32, Results) {
    portal::cast(client, name, options).await.1
}

async fn screenshot(client: &zbus::Connection, name: &str, target: Option<u32>) -> (u32, Results) {
    let mut options = HashMap::from([("interactive", Value::from(true))]);
    if let Some(t) = target {
        options.insert("target", Value::from(t));
    }
    portal::call(
        client,
        SCREENSHOT,
        "Screenshot",
        &(
            path(&format!("/org/freedesktop/portal/desktop/request/t/{name}")),
            "org.example.Test",
            "",
            options,
        ),
    )
    .await
    .unwrap()
}

fn uri_image(results: &Results) -> RgbaImage {
    let uri: String = results["uri"].try_clone().unwrap().try_into().unwrap();
    let raw = uri.strip_prefix("file://").unwrap();
    let mut bytes = Vec::new();
    let b = raw.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            bytes.push(
                u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap(), 16).unwrap(),
            );
            i += 3;
        } else {
            bytes.push(b[i]);
            i += 1;
        }
    }
    RgbaImage::load_png(Path::new(&String::from_utf8(bytes).unwrap())).unwrap()
}

#[test]
fn the_dialogs_on_limen() {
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
    let dir = TestDir::new("picker");
    let bus = Bus::start(dir.path());
    let daemons = PipeWireDaemons::start(dir.path(), &bus.address);
    common::use_private_env_in_process(dir.path(), &bus.address);
    let mut limen = Limen::start_sized(&bin, dir.path(), &bus.address, SIZE);
    // A detailed backdrop and two windows to choose from.
    assert!(
        limen.spawn_client(&["--window", "backdrop=203040", "--pattern", "showcase"]),
        "no stub-client next to limen"
    );
    limen.wait_window("backdrop");
    limen.spawn_client(&["--window", "editor=3060c0"]);
    limen.wait_window("editor");
    limen.spawn_client(&["--window", "terminal=40a060"]);
    limen.wait_window("terminal");
    set_theme(dir.path(), "dark", false);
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
    let log = dir.path().join("portal.log");

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        async_io::block_on(async {
            let client = portal::connect_frontend(&bus.address).await;
            portal::wait_owner(&client, BUS_NAME).await;
        });

        // ── a screen cast: the picker, in dark ─────────────────────────
        let cast = in_background(&bus.address, async |c| {
            let options = HashMap::from([
                ("types", Value::from(3u32)),
                ("cursor_mode", Value::from(2u32)),
                ("persist_mode", Value::from(2u32)),
            ]);
            start_cast(&c, "pick1", options).await
        });
        let screens = look(&limen, dir.path(), 1, "picker-dark-screens");
        // The windows' tab, the second window, the pointer off, remember on.
        limen.key(&[CTRL], TAB);
        limen.key(&[], RIGHT);
        let windows = look(&limen, dir.path(), 1, "picker-dark-windows");
        assert!(
            screens.max_difference(&windows).0 > 40,
            "the windows' tab looks like the screens' tab"
        );
        limen.key(&[], DOWN);
        limen.key(&[], SPACE);
        limen.key(&[], TAB);
        limen.key(&[], SPACE);
        look(&limen, dir.path(), 1, "picker-dark-options");
        limen.key(&[], ENTER);
        let (code, results) = cast.join().unwrap();
        assert_eq!(code, 0, "the picker's choice");
        let streams = portal::streams(&results);
        assert_eq!(streams.len(), 1);
        let kind: u32 = streams[0].1["source_type"]
            .try_clone()
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(kind, 2, "a window");
        let persist: u32 = results["persist_mode"]
            .try_clone()
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(persist, 2, "remembered");
        assert!(results.contains_key("restore_data"));
        wait_gone(&limen);

        // ── Escape cancels; the picker in light and in high contrast ──
        for (scheme, hc, name) in [
            ("light", false, "picker-light"),
            ("dark", true, "picker-high-contrast-dark"),
            ("light", true, "picker-high-contrast-light"),
        ] {
            set_theme(dir.path(), scheme, hc);
            let cast = in_background(&bus.address, async |c| {
                let options = HashMap::from([
                    ("types", Value::from(3u32)),
                    ("multiple", Value::from(true)),
                ]);
                start_cast(&c, "pick2", options).await
            });
            look(&limen, dir.path(), 1, name);
            limen.key(&[], ESC);
            let (code, _) = cast.join().unwrap();
            assert_eq!(code, 1, "Escape cancels ({name})");
            wait_gone(&limen);
        }
        set_theme(dir.path(), "dark", false);

        // ── an interactive screenshot of an area ───────────────────────
        let reference = limen.screenshot(&dir.path().join("before-area.png"));
        let shot = in_background(&bus.address, async |c| screenshot(&c, "area", None).await);
        look(&limen, dir.path(), 1, "screenshot-picker-dark");
        // The Area tab, then Enter: the outputs' frames to drag on.
        limen.key(&[CTRL], TAB);
        limen.key(&[CTRL], TAB);
        limen.key(&[], ENTER);
        wait_gone(&limen);
        limen.wait_layers("victi-portal", 1);
        limen.pointer(300.0, 200.0);
        limen.button(true);
        limen.pointer(500.0, 300.0);
        limen.pointer(700.0, 450.0);
        look(&limen, dir.path(), 1, "region-dark");
        limen.button(false);
        let (code, results) = shot.join().unwrap();
        assert_eq!(code, 0, "the area");
        let image = uri_image(&results);
        assert_eq!((image.width, image.height), (400, 250));
        let (d, at) = image.max_difference(&reference.crop(300, 200, 400, 250));
        assert!(
            d <= 1,
            "the area is not the screen as it was: {d} at {at:?}"
        );
        wait_gone(&limen);

        // ── an interactive screenshot of a window, with the keyboard ───
        let shot = in_background(&bus.address, async |c| {
            screenshot(&c, "window", Some(2)).await
        });
        look(&limen, dir.path(), 1, "screenshot-window-picker");
        limen.key(&[], ENTER);
        let (code, results) = shot.join().unwrap();
        assert_eq!(code, 0, "a window");
        let image = uri_image(&results);
        assert!(
            image.width < SIZE.0 && image.height <= SIZE.1,
            "a window, not the screen"
        );
        wait_gone(&limen);

        // ── a colour under the loupe ───────────────────────────────────
        let reference = limen.screenshot(&dir.path().join("before-colour.png"));
        let pick = in_background(&bus.address, async |c| {
            portal::call::<(u32, Results)>(
                &c,
                SCREENSHOT,
                "PickColor",
                &(
                    path("/org/freedesktop/portal/desktop/request/t/colour"),
                    "org.example.Test",
                    "",
                    HashMap::<&str, Value<'_>>::new(),
                ),
            )
            .await
            .unwrap()
        });
        limen.wait_layers("victi-portal", 1);
        // At the edge of the backdrop window, where the loupe has
        // something to show.
        limen.pointer(410.0, 300.0);
        // The keyboard moves the point a pixel at a time.
        limen.key(&[], LEFT);
        limen.key(&[], UP);
        limen.key(&[SHIFT], RIGHT);
        look(&limen, dir.path(), 1, "loupe-dark");
        limen.key(&[], ENTER);
        let (code, results) = pick.join().unwrap();
        assert_eq!(code, 0, "a colour");
        let (r, g, b): (f64, f64, f64) = results["color"].try_clone().unwrap().try_into().unwrap();
        let p = reference.pixel(419, 299);
        let want = (
            f64::from(p[0]) / 255.0,
            f64::from(p[1]) / 255.0,
            f64::from(p[2]) / 255.0,
        );
        assert_eq!((r, g, b), want, "the pixel under the point");
        wait_gone(&limen);

        // ── the area and the loupe in light and high contrast ─────────
        for (scheme, hc, name) in [
            ("light", false, "light"),
            ("dark", true, "high-contrast-dark"),
            ("light", true, "high-contrast-light"),
        ] {
            set_theme(dir.path(), scheme, hc);
            let shot = in_background(&bus.address, async |c| {
                screenshot(&c, "area2", Some(4)).await
            });
            limen.wait_layers("victi-portal", 1);
            limen.pointer(260.0, 160.0);
            limen.button(true);
            limen.pointer(520.0, 330.0);
            limen.pointer(760.0, 470.0);
            look(&limen, dir.path(), 1, &format!("region-{name}"));
            limen.key(&[], ESC);
            limen.button(false);
            assert_eq!(
                shot.join().unwrap().0,
                1,
                "Escape cancels the area ({name})"
            );
            wait_gone(&limen);

            let pick = in_background(&bus.address, async |c| {
                portal::call::<(u32, Results)>(
                    &c,
                    SCREENSHOT,
                    "PickColor",
                    &(
                        path("/org/freedesktop/portal/desktop/request/t/colour2"),
                        "org.example.Test",
                        "",
                        HashMap::<&str, Value<'_>>::new(),
                    ),
                )
                .await
                .unwrap()
            });
            limen.wait_layers("victi-portal", 1);
            limen.pointer(410.0, 300.0);
            limen.key(&[], LEFT);
            look(&limen, dir.path(), 1, &format!("loupe-{name}"));
            limen.key(&[], ESC);
            assert_eq!(
                pick.join().unwrap().0,
                1,
                "Escape cancels the colour ({name})"
            );
            wait_gone(&limen);
        }
        let _ = SCREENCAST;
    }));
    if let Err(panic) = result {
        eprintln!("--- victi-portal.log\n{}", portal::tail(&log, 80));
        std::panic::resume_unwind(panic);
    }
    drop(limen);
    drop(daemons);
}
