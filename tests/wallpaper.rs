//! The Wallpaper portal through the real frontend on headless limen: an
//! application asks to set a picture; the frontend asks our Access dialog
//! first (granted with the keyboard); victi-portal copies it to
//! `$XDG_DATA_HOME/victi/wallpapers/` and hands it to the shell's command.
//!
//! - With a stand-in script for the command: what it is given; with
//!   `show-preview` the Access dialog shows the picture first (kept as
//!   `target/artifacts/wallpaper-preview-dark.png`) and Escape cancels; with
//!   the shell's command missing, the request fails.
//! - With the real shell (`victi-shell` and its wallpaper scene under
//!   scaena, the default command `victi-shell msg wallpaper set PATH
//!   TARGET`): `background` and `both` change the picture on screen, and
//!   `lockscreen` alone, which the shell refuses, is the portal's failure
//!   (2) with the picture left as it was.
//!
//! Skipped (with a message) without `LIMEN_BIN`, xdg-desktop-portal, or
//! the shell's `lib/` next to this checkout; the second also without the
//! shell's and scaena's release builds next to this checkout
//! (`../victi-shell/supervisor/target/release/victi-shell`,
//! `../scaena/target/release/scaena`, or `VICTI_SHELL_BIN`,
//! `VICTI_SCAENA_BIN`).

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use common::{
    Bus, TestDir, frontend,
    limen::{Limen, artifacts, hardware},
    portal,
};
use victi_portal::{dbus::BUS_NAME, image::RgbaImage};
use zbus::zvariant::Value;

const ESC: u32 = 1;
const ENTER: u32 = 28;
const RIGHT: u32 = 106;

/// The frontend's own question ("Allow Apps to Set Backgrounds?", our
/// Access dialog), which it asks when it does not remember the answer:
/// granted whenever it comes, until the request is answered.
fn answer<T>(limen: &Limen, asked: std::thread::JoinHandle<T>) -> T {
    while !asked.is_finished() {
        if limen.layers("victi-portal") == 1 {
            limen.wait_layers("victi-portal", 1);
            // A dialog takes no confirmation in its first half second.
            std::thread::sleep(Duration::from_millis(800));
            limen.key(&[], RIGHT);
            limen.key(&[], ENTER);
            common::wait_for("the question to go", Duration::from_secs(20), || {
                limen.layers("victi-portal") == 0
            });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    asked.join().unwrap()
}

fn set_wallpaper(
    bus: &str,
    token: &'static str,
    uri: String,
    preview: bool,
) -> std::thread::JoinHandle<u32> {
    set_wallpaper_on(bus, token, uri, preview, "background")
}

/// `SetWallpaperURI` through the frontend with `set-on` = `target`.
fn set_wallpaper_on(
    bus: &str,
    token: &'static str,
    uri: String,
    preview: bool,
    target: &'static str,
) -> std::thread::JoinHandle<u32> {
    let bus = bus.to_string();
    std::thread::spawn(move || {
        async_io::block_on(async move {
            let client = portal::connect(&bus).await;
            frontend::request(
                &client,
                "org.freedesktop.portal.Wallpaper",
                "SetWallpaperURI",
                token,
                &(
                    "",
                    uri.as_str(),
                    HashMap::from([
                        ("handle_token", Value::from(token)),
                        ("show-preview", Value::from(preview)),
                        ("set-on", Value::from(target)),
                    ]),
                ),
                Duration::from_secs(90),
            )
            .await
            .0
        })
    })
}

#[test]
fn setting_the_wallpaper_through_the_frontend() {
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!("skipping: set LIMEN_BIN to a limen binary"));
        return;
    };
    if !frontend::available() {
        crate::skip::skipped(format_args!("skipping: no {}", frontend::FRONTEND));
        return;
    }
    let scenes = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/scenes");
    if !scenes.join("lib/tokens.scn").exists() {
        crate::skip::skipped(format_args!(
            "skipping: no victi-shell/lib next to this checkout"
        ));
        return;
    }
    let dir = TestDir::new("wallpaper");
    let bus = Bus::start(dir.path());
    dir.run();
    let mut limen = Limen::start_sized(&bin, dir.path(), &bus.address, (1280, 720));
    limen.spawn_client(&["--window", "backdrop=203040", "--pattern", "showcase"]);
    limen.wait_window("backdrop");

    // A picture to set: a gradient.
    let mut pixels = Vec::new();
    for y in 0..360u32 {
        for x in 0..640u32 {
            pixels.extend_from_slice(&[(x * 255 / 640) as u8, (y * 255 / 360) as u8, 160, 255]);
        }
    }
    let picture = dir.path().join("pictures/a sunset.png");
    RgbaImage {
        width: 640,
        height: 360,
        pixels,
    }
    .save_png(&picture)
    .unwrap();
    let uri = victi_portal::dbus::screenshot::file_uri(&picture);

    // The shell's stand-in: writes what it was given.
    let script = dir.path().join("set-wallpaper.sh");
    let said = dir.path().join("said.txt");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho \"$@\" > {}\n", said.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut env = vec![
        ("VICTI_SCENES", scenes.to_str().unwrap().to_string()),
        (
            "VICTI_PORTAL_WALLPAPER",
            script.to_str().unwrap().to_string(),
        ),
    ];
    if !hardware() {
        env.push((
            "VK_ICD_FILENAMES",
            "/usr/share/vulkan/icd.d/lvp_icd.json".into(),
        ));
    }
    let env_ref: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let mut portal_process = portal::spawn(
        dir.path(),
        &bus.address,
        Some(&limen.socket),
        &env_ref,
        "portal.log",
    );
    let _frontend = frontend::start(dir.path(), &bus.address);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        async_io::block_on(async {
            let client = portal::connect(&bus.address).await;
            portal::wait_owner(&client, BUS_NAME).await;
            portal::wait_owner(&client, frontend::DESKTOP).await;
        });

        // Without a preview: copied and handed over.
        let code = answer(
            &limen,
            set_wallpaper(&bus.address, "w1", uri.clone(), false),
        );
        assert_eq!(code, 0, "set");
        let kept = dir.path().join("data/victi/wallpapers/a sunset.png");
        assert_eq!(
            std::fs::read(&kept).unwrap(),
            std::fs::read(&picture).unwrap()
        );
        assert_eq!(
            std::fs::read_to_string(&said).unwrap(),
            format!("{} background\n", kept.display())
        );

        // With a preview: the dialog shows the picture; Escape cancels.
        std::fs::remove_file(&said).unwrap();
        // (The frontend asks its own question once; it remembers the answer.)
        let asked = set_wallpaper(&bus.address, "w2", uri.clone(), true);
        limen.wait_layers("victi-portal", 1);
        std::thread::sleep(Duration::from_millis(1200));
        limen.wait_settled();
        let shot = limen.screenshot(&dir.path().join("preview.png"));
        std::fs::create_dir_all(artifacts()).unwrap();
        shot.save_png(&artifacts().join("wallpaper-preview-dark.png"))
            .unwrap();
        limen.key(&[], ESC);
        assert_eq!(asked.join().unwrap(), 1, "cancelled");
        assert!(!said.exists(), "nothing handed over");

        // The shell without the command: an error, said in the log.
        drop(std::mem::replace(
            &mut portal_process,
            portal::spawn(
                dir.path(),
                &bus.address,
                Some(&limen.socket),
                &[
                    ("VICTI_SCENES", scenes.to_str().unwrap()),
                    ("VK_ICD_FILENAMES", "/usr/share/vulkan/icd.d/lvp_icd.json"),
                    (
                        "VICTI_PORTAL_WALLPAPER",
                        "victi-shell-that-is-not-there msg wallpaper set",
                    ),
                ],
                "portal2.log",
            ),
        ));
        async_io::block_on(async {
            let client = portal::connect(&bus.address).await;
            portal::wait_owner(&client, BUS_NAME).await;
        });
        let code = answer(
            &limen,
            set_wallpaper(&bus.address, "w3", uri.clone(), false),
        );
        assert_eq!(code, 2, "no shell command: an error");
    }));
    if let Err(panic) = result {
        for log in ["portal.log", "portal2.log", "xdp.log"] {
            eprintln!("--- {log}\n{}", portal::tail(&dir.path().join(log), 40));
        }
        std::panic::resume_unwind(panic);
    }
}

/// A binary from the environment, else at `default` (relative to this
/// checkout); `None` if it is not there.
fn built(var: &str, default: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(default))
        .canonicalize()
        .ok()
        .filter(|p| p.is_file())
}

/// The shell's supervisor, in a process group of its own with the scaena
/// processes it starts: stopped as the session stops it (SIGTERM), and
/// whatever of the test's runtime directory is left after that is killed.
struct Shell {
    child: std::process::Child,
}

impl Shell {
    fn start(bin: &Path, scaena: &Path, dir: &Path, bus: &str, socket: &Path) -> Self {
        let scenes = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../victi-shell");
        let mut command = Command::new(bin);
        common::private_env(&mut command, dir, bus);
        command
            .arg("--scenes")
            .arg(scenes.canonicalize().unwrap())
            .arg("--scaena")
            .arg(scaena)
            .arg("--config-dir")
            .arg(dir.join("config/victi"))
            .env("WAYLAND_DISPLAY", socket)
            // The scenes read the theme from the shell, not from a portal.
            .env("PLEAMAR_NO_PORTAL", "1")
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(dir.join("shell.out")).unwrap())
            .stderr(std::fs::File::create(dir.join("shell.log")).unwrap());
        if !hardware() {
            command.env("VK_ICD_FILENAMES", "/usr/share/vulkan/icd.d/lvp_icd.json");
        }
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let child = command.spawn().expect("starting victi-shell");
        Self { child }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        let pid = self.child.id() as i32;
        // SAFETY: signals to the supervisor we started, then to its group.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(50));
        }
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        let _ = self.child.wait();
    }
}

/// Processes other than this one whose environment names `run` as their
/// runtime directory (everything the test started has it).
fn left_in(run: &Path) -> Vec<i32> {
    let want = format!("XDG_RUNTIME_DIR={}", run.display());
    let me = std::process::id() as i32;
    let mut out = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|p| p.parse::<i32>().ok())
        else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Ok(env) = std::fs::read(format!("/proc/{pid}/environ")) else {
            continue;
        };
        if env.split(|b| *b == 0).any(|v| v == want.as_bytes()) {
            out.push(pid);
        }
    }
    out
}

/// `w` × `h`, four quarters of these colours (top left, top right, bottom
/// left, bottom right).
fn quarters(w: u32, h: u32, c: [[u8; 3]; 4]) -> RgbaImage {
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let q = usize::from(x >= w / 2) + 2 * usize::from(y >= h / 2);
            pixels.extend_from_slice(&[c[q][0], c[q][1], c[q][2], 255]);
        }
    }
    RgbaImage {
        width: w,
        height: h,
        pixels,
    }
}

fn pixel(image: &RgbaImage, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * image.width + x) * 4) as usize;
    [image.pixels[i], image.pixels[i + 1], image.pixels[i + 2]]
}

fn near(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 16)
}

/// Where the quarters are looked at on a 1280 × 720 screen: well inside
/// each, below the bar.
const POINTS: [(u32, u32); 4] = [(320, 250), (960, 250), (320, 560), (960, 560)];

fn shows(limen: &Limen, path: &Path, c: [[u8; 3]; 4]) -> bool {
    let shot = limen.screenshot(path);
    POINTS
        .iter()
        .zip(c)
        .all(|(&(x, y), c)| near(pixel(&shot, x, y), c))
}

const RED: [u8; 3] = [220, 40, 40];
const GREEN: [u8; 3] = [40, 180, 60];
const BLUE: [u8; 3] = [40, 80, 220];
const YELLOW: [u8; 3] = [230, 200, 40];

/// The portal and the real shell together: an application sets a picture
/// through xdg-desktop-portal, the portal runs the default
/// `victi-shell msg wallpaper set PATH TARGET`, and the shell's wallpaper
/// shows it.
#[test]
fn the_shell_shows_the_wallpaper_the_portal_sets() {
    let Some(bin) = std::env::var_os("LIMEN_BIN").map(PathBuf::from) else {
        crate::skip::skipped(format_args!("skipping: set LIMEN_BIN to a limen binary"));
        return;
    };
    if !frontend::available() {
        crate::skip::skipped(format_args!("skipping: no {}", frontend::FRONTEND));
        return;
    }
    let scenes = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/scenes");
    if !scenes.join("lib/tokens.scn").exists() {
        crate::skip::skipped(format_args!(
            "skipping: no victi-shell/lib next to this checkout"
        ));
        return;
    }
    let Some(shell_bin) = built(
        "VICTI_SHELL_BIN",
        "../victi-shell/supervisor/target/release/victi-shell",
    ) else {
        crate::skip::skipped(format_args!(
            "skipping: victi-shell is not built (cargo build --release in ../victi-shell/supervisor, or set VICTI_SHELL_BIN)"
        ));
        return;
    };
    let Some(scaena) = built("VICTI_SCAENA_BIN", "../scaena/target/release/scaena") else {
        crate::skip::skipped(format_args!(
            "skipping: scaena is not built (cargo build --release in ../scaena, or set VICTI_SCAENA_BIN)"
        ));
        return;
    };
    let dir = TestDir::new("wallpaper-shell");
    let bus = Bus::start(dir.path());
    dir.run();
    // No motion: a change of wallpaper is a cut, not a cross-fade.
    std::fs::create_dir_all(dir.path().join("config/victi")).unwrap();
    std::fs::write(
        dir.path().join("config/victi/victi.toml"),
        "version = 1\n[appearance]\nreduced_motion = true\n",
    )
    .unwrap();
    let limen = Limen::start_sized(&bin, dir.path(), &bus.address, (1280, 720));
    let shell = Shell::start(&shell_bin, &scaena, dir.path(), &bus.address, &limen.socket);
    let wallpaper_up = || {
        limen.state()["layers"].as_array().is_some_and(|l| {
            l.iter().any(|l| {
                l["namespace"]
                    .as_str()
                    .is_some_and(|n| n.starts_with("victi-wallpaper"))
                    && l["mapped"].as_bool() == Some(true)
            })
        })
    };
    let shell_log = || portal::tail(&dir.path().join("shell.log"), 40);
    let deadline = Instant::now() + Duration::from_secs(90);
    while !wallpaper_up() {
        assert!(
            Instant::now() < deadline,
            "the shell's wallpaper never came up\n{}",
            shell_log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    limen.wait_settled();

    let first = [RED, GREEN, BLUE, YELLOW];
    let second = [YELLOW, BLUE, GREEN, RED];
    let pictures = dir.path().join("pictures");
    let save = |name: &str, c: [[u8; 3]; 4]| {
        let path = pictures.join(name);
        quarters(1280, 720, c).save_png(&path).unwrap();
        victi_portal::dbus::screenshot::file_uri(&path)
    };
    let a = save("a sunset.png", first);
    let b = save("b.png", second);
    let c = save("c.png", [GREEN; 4]);

    // The shell's own command, the portal's default: victi-shell msg
    // wallpaper set, by its path (it is not on PATH here).
    let command = format!("{} msg wallpaper set", shell_bin.display());
    let mut env = vec![
        ("VICTI_SCENES", scenes.to_str().unwrap().to_string()),
        ("VICTI_PORTAL_WALLPAPER", command),
    ];
    if !hardware() {
        env.push((
            "VK_ICD_FILENAMES",
            "/usr/share/vulkan/icd.d/lvp_icd.json".into(),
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
    let _frontend = frontend::start(dir.path(), &bus.address);
    let shot = dir.path().join("shot.png");
    let wait_shows = |c: [[u8; 3]; 4], what: &str| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !shows(&limen, &shot, c) {
            if Instant::now() > deadline {
                let image = limen.screenshot(&shot);
                std::fs::create_dir_all(artifacts()).unwrap();
                let _ = image.save_png(&artifacts().join("wallpaper-shell-failed.png"));
                panic!(
                    "{what}: the screen shows {:?}\n{}",
                    POINTS.map(|(x, y)| pixel(&image, x, y)),
                    shell_log()
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        async_io::block_on(async {
            let client = portal::connect(&bus.address).await;
            portal::wait_owner(&client, BUS_NAME).await;
            portal::wait_owner(&client, frontend::DESKTOP).await;
        });
        assert!(
            !shows(&limen, &shot, first),
            "the picture is on screen before it is set"
        );

        // `background`: the desktop's wallpaper.
        let code = answer(
            &limen,
            set_wallpaper_on(&bus.address, "s1", a.clone(), false, "background"),
        );
        assert_eq!(code, 0, "background");
        wait_shows(first, "background");
        std::fs::create_dir_all(artifacts()).unwrap();
        let _ = limen.screenshot(&artifacts().join("wallpaper-shell-background.png"));

        // `both`: the same wallpaper, as there is only the one.
        let code = answer(
            &limen,
            set_wallpaper_on(&bus.address, "s2", b.clone(), false, "both"),
        );
        assert_eq!(code, 0, "both");
        wait_shows(second, "both");

        // `lockscreen` alone: the shell refuses it, the portal fails the
        // request, and the screen keeps the picture it had.
        let code = answer(
            &limen,
            set_wallpaper_on(&bus.address, "s3", c.clone(), false, "lockscreen"),
        );
        assert_eq!(code, 2, "lockscreen alone is the portal's failure");
        std::thread::sleep(Duration::from_millis(1500));
        limen.wait_settled();
        assert!(
            shows(&limen, &shot, second),
            "the picture changed for the lock screen alone"
        );
        let log = std::fs::read_to_string(dir.path().join("portal.log")).unwrap();
        assert!(
            log.contains("the lock screen has no wallpaper of its own"),
            "the shell's reason is in the portal's log\n{log}"
        );
    }));
    if let Err(panic) = result {
        for log in ["portal.log", "xdp.log", "shell.log"] {
            eprintln!("--- {log}\n{}", portal::tail(&dir.path().join(log), 40));
        }
        drop(shell);
        std::panic::resume_unwind(panic);
    }
    drop(_portal);
    drop(shell);
    // Everything of the shell's went with it (limen, the bus and the
    // frontend go when the test ends).
    let left: Vec<i32> = left_in(&dir.path().join("run"))
        .into_iter()
        .filter(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .is_ok_and(|c| c.starts_with("scaena") || c.starts_with("victi-shell"))
        })
        .collect();
    for pid in &left {
        // SAFETY: a process with the test's own runtime directory.
        unsafe { libc::kill(*pid, libc::SIGKILL) };
    }
    assert!(left.is_empty(), "the shell left {left:?}");
}
