//! The Wallpaper portal through the real frontend on headless limen: an
//! application asks to set a picture; the frontend asks our Access dialog
//! first (granted with the keyboard); victi-portal copies it to
//! `$XDG_DATA_HOME/victi/wallpapers/` and hands it to the shell's command
//! (here a stand-in script, as `victi-shell msg wallpaper set` does not
//! exist yet); with `show-preview` the Access dialog shows the picture
//! first (kept as `target/artifacts/wallpaper-preview-dark.png`) and Escape
//! cancels; with the shell's command missing, the request fails.
//!
//! Skipped (with a message) without `LIMEN_BIN`, xdg-desktop-portal, or
//! the shell's `lib/` next to this checkout.

mod common;

use std::{collections::HashMap, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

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
                        ("set-on", Value::from("background")),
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
        eprintln!("skipping: set LIMEN_BIN to a limen binary");
        return;
    };
    if !frontend::available() {
        eprintln!("skipping: no {}", frontend::FRONTEND);
        return;
    }
    let scenes = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/scenes");
    if !scenes.join("lib/tokens.scn").exists() {
        eprintln!("skipping: no victi-shell/lib next to this checkout");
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
