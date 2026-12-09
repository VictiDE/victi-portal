//! A real toolkit program on a dark desktop: `zenity` (GTK 4 with
//! libadwaita) on headless limen, with the private bus, the real
//! `xdg-desktop-portal` and the `victi-portal` binary. Without the portal
//! zenity comes up light; with it, and `scheme = "dark"` in `victi.toml`, it
//! comes up dark, and it follows the file when it is rewritten to light and
//! back. The pictures are kept in `target/artifacts/` (`VICTI_PORTAL_ARTIFACTS`):
//! `settings-1-no-portal.png`, `settings-2-dark.png`, `settings-3-light-live.png`,
//! `settings-4-dark-live.png`.
//!
//! Skipped (with a message) without `LIMEN_BIN`, xdg-desktop-portal or zenity.

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use common::{
    Bus, PipeWireDaemons, Process, TestDir,
    limen::{Limen, artifacts},
    private_env,
};
use victi_portal::image::RgbaImage;

const FRONTEND: &str = "/usr/lib/xdg-desktop-portal";

fn victi_toml(scheme: &str) -> String {
    format!("version = 1\n[appearance]\nscheme = \"{scheme}\"\n")
}

fn write_atomic(path: &Path, text: &str) {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

fn zenity_rect(limen: &Limen) -> Option<[f64; 4]> {
    let state = limen.state();
    let window = state["windows"]
        .as_array()?
        .iter()
        .find(|w| w["app_id"].as_str() == Some("zenity") && w["mapped"].as_bool() == Some(true))?;
    let r = window["rect"].as_array()?;
    Some([
        r[0].as_f64()?,
        r[1].as_f64()?,
        r[2].as_f64()?,
        r[3].as_f64()?,
    ])
}

/// The mean of the red, green and blue channels over `rect` (0 to 255).
fn brightness(image: &RgbaImage, rect: [f64; 4]) -> f64 {
    let (x0, y0) = (rect[0] as u32 + 8, rect[1] as u32 + 8);
    let (x1, y1) = (
        ((rect[0] + rect[2]) as u32).min(image.width) - 8,
        ((rect[1] + rect[3]) as u32).min(image.height) - 8,
    );
    let (mut sum, mut n) = (0u64, 0u64);
    for y in y0..y1 {
        for x in x0..x1 {
            let p = image.pixel(x, y);
            sum += u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2]);
            n += 3;
        }
    }
    sum as f64 / n as f64
}

/// Waits for zenity's window to be shown and still, then a picture of the
/// output and the brightness of the window.
fn look(limen: &Limen, name: &str, out: &Path, dir: &Path) -> f64 {
    let deadline = Instant::now() + Duration::from_secs(30);
    let rect = loop {
        if let Some(rect) = zenity_rect(limen) {
            break rect;
        }
        assert!(
            Instant::now() < deadline,
            "zenity never showed a window: {}",
            limen.state()
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    limen.wait_settled();
    // The toolkit draws its first frames a moment after mapping.
    std::thread::sleep(Duration::from_millis(1500));
    limen.wait_settled();
    let image = limen.screenshot(&dir.join(format!("{name}.png")));
    image.save_png(&out.join(format!("{name}.png"))).unwrap();
    let b = brightness(&image, rect);
    eprintln!("{name}: the window is {b:.0} of 255");
    b
}

/// Looks until `want` holds (a toolkit follows a signal a moment later).
fn look_until(
    limen: &Limen,
    name: &str,
    out: &Path,
    dir: &Path,
    want: impl Fn(f64) -> bool,
) -> f64 {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let b = look(limen, name, out, dir);
        if want(b) || Instant::now() > deadline {
            return b;
        }
    }
}

fn zenity(dir: &Path, bus: &str, limen: &Limen, log: &str) -> Process {
    let mut command = Command::new("zenity");
    private_env(&mut command, dir, bus);
    command
        .args(["--info", "--text=A light or a dark window?"])
        .env("WAYLAND_DISPLAY", &limen.socket)
        .env("GTK_USE_PORTAL", "1")
        .env("GTK_A11Y", "none")
        .env("XDG_CURRENT_DESKTOP", "victi")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(dir.join(log)).unwrap());
    if !common::limen::hardware() {
        command.env("VK_ICD_FILENAMES", "/usr/share/vulkan/icd.d/lvp_icd.json");
    }
    Process::spawn("zenity", &mut command)
}

#[test]
fn zenity_comes_up_dark_with_the_portal_and_follows_the_file() {
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!("skipping: set LIMEN_BIN to a limen binary"));
        return;
    };
    if !Path::new(FRONTEND).exists() || Command::new("zenity").arg("--version").output().is_err() {
        crate::skip::skipped(format_args!("skipping: needs {FRONTEND} and zenity"));
        return;
    }
    let dir = TestDir::new("toolkit");
    let bus = Bus::start(dir.path());
    // The portal binary starts its PipeWire side at once, so there is one (it creates the runtime directory).
    let daemons = PipeWireDaemons::start(dir.path(), &bus.address);
    let limen = Limen::start(&bin, dir.path(), &bus.address);
    let out = artifacts();
    std::fs::create_dir_all(&out).unwrap();
    let config = dir.path().join("config/victi");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("victi.toml"), victi_toml("dark")).unwrap();

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Without the portal: light, whatever victi.toml says.
        let mut first = zenity(dir.path(), &bus.address, &limen, "zenity-1.log");
        let none = look(&limen, "settings-1-no-portal", &out, dir.path());
        first.stop();
        drop(first);
        common::wait_for("zenity's window to go", Duration::from_secs(10), || {
            zenity_rect(&limen).is_none()
        });
        assert!(none > 128.0, "without a portal GTK is light ({none:.0})");

        // With it.
        {
            let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
            let portals = dir.path().join("portals");
            std::fs::create_dir_all(&portals).unwrap();
            for (from, to) in [
                ("victi.portal", portals.join("victi.portal")),
                ("victi-portals.conf", portals.join("victi-portals.conf")),
                (
                    "victi-portals.conf",
                    dir.path()
                        .join("config/xdg-desktop-portal/victi-portals.conf"),
                ),
            ] {
                std::fs::create_dir_all(to.parent().unwrap()).unwrap();
                std::fs::copy(data.join(from), to).unwrap();
            }
            let mut command = Command::new(env!("CARGO_BIN_EXE_victi-portal"));
            private_env(&mut command, dir.path(), &bus.address);
            command
                .arg("--config-dir")
                .arg(&config)
                .env("WAYLAND_DISPLAY", &limen.socket)
                .env("VICTI_PORTAL_LOG", "info")
                .stdin(Stdio::null())
                .stderr(std::fs::File::create(dir.path().join("victi-portal.log")).unwrap());
            let _portal = Process::spawn("victi-portal", &mut command);
            let mut command = Command::new(FRONTEND);
            private_env(&mut command, dir.path(), &bus.address);
            command
                .env("XDG_CURRENT_DESKTOP", "victi")
                .env("XDG_DESKTOP_PORTAL_DIR", &portals)
                .stdin(Stdio::null())
                .stdout(std::fs::File::create(dir.path().join("xdp.out")).unwrap())
                .stderr(std::fs::File::create(dir.path().join("xdp.log")).unwrap());
            let _frontend = Process::spawn("xdg-desktop-portal", &mut command);
            // Both names on the bus before the toolkit asks.
            async_io::block_on(async {
                let client = zbus::connection::Builder::address(bus.address.as_str())
                    .unwrap()
                    .build()
                    .await
                    .unwrap();
                let dbus = zbus::fdo::DBusProxy::new(&client).await.unwrap();
                for name in [
                    victi_portal::dbus::BUS_NAME,
                    "org.freedesktop.portal.Desktop",
                ] {
                    let mut ok = false;
                    for _ in 0..500 {
                        if dbus
                            .name_has_owner(name.try_into().unwrap())
                            .await
                            .unwrap_or(false)
                        {
                            ok = true;
                            break;
                        }
                        async_io::Timer::after(Duration::from_millis(20)).await;
                    }
                    assert!(ok, "{name} never appeared");
                }
            });

            let mut second = zenity(dir.path(), &bus.address, &limen, "zenity-2.log");
            let dark = look_until(&limen, "settings-2-dark", &out, dir.path(), |b| b < 128.0);
            assert!(
                dark < 128.0,
                "with the portal and a dark victi.toml zenity is dark ({dark:.0})"
            );

            write_atomic(&config.join("victi.toml"), &victi_toml("light"));
            let light = look_until(&limen, "settings-3-light-live", &out, dir.path(), |b| {
                b > 128.0
            });
            assert!(
                light > 128.0,
                "rewritten to light, the open window follows ({light:.0})"
            );

            write_atomic(&config.join("victi.toml"), &victi_toml("dark"));
            let dark = look_until(&limen, "settings-4-dark-live", &out, dir.path(), |b| {
                b < 128.0
            });
            assert!(dark < 128.0, "and back to dark ({dark:.0})");
            second.stop();
        }
    }));
    if result.is_err() {
        for log in [
            "victi-portal.log",
            "xdp.log",
            "zenity-1.log",
            "zenity-2.log",
            "limen.log",
        ] {
            let text = std::fs::read_to_string(dir.path().join(log)).unwrap_or_default();
            eprintln!(
                "--- {log}\n{}",
                text.lines()
                    .rev()
                    .take(30)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }
    drop(limen);
    drop(daemons);
    drop(bus);
    drop(dir);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
