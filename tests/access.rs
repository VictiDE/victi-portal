//! The Access dialog through the real frontend: an application asks
//! `org.freedesktop.portal.Screenshot` for a screenshot; xdg-desktop-portal
//! asks our `Access` first, which shows its scene on headless limen. The
//! keyboard grants it (Deny has the focus first) and the screenshot comes;
//! Escape denies it and none comes; while logind (a fake one on the private
//! bus) says the session is locked no dialog opens and the request fails.
//! Pictures of the dialog in dark, light and high contrast are kept in
//! `target/artifacts/access-*.png`.
//!
//! Skipped (with a message) without `LIMEN_BIN`, xdg-desktop-portal, or
//! the shell's `lib/` next to this checkout.

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

use common::{
    Bus, TestDir, frontend,
    limen::{Limen, artifacts, hardware},
    logind::FakeLogind,
    portal,
};
use victi_portal::dbus::BUS_NAME;
use zbus::zvariant::Value;

const ESC: u32 = 1;
const ENTER: u32 = 28;
const RIGHT: u32 = 106;

fn set_theme(dir: &Path, scheme: &str, high_contrast: bool) {
    let config = dir.join("config/victi");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("victi.toml"),
        format!(
            "version = 1\n[appearance]\nscheme = \"{scheme}\"\nhigh_contrast = {high_contrast}\n"
        ),
    )
    .unwrap();
}

/// `Screenshot` through the frontend, on a thread of its own.
fn screenshot(bus: &str, token: &'static str) -> std::thread::JoinHandle<(u32, frontend::Results)> {
    let bus = bus.to_string();
    std::thread::spawn(move || {
        async_io::block_on(async move {
            let client = portal::connect(&bus).await;
            frontend::request(
                &client,
                "org.freedesktop.portal.Screenshot",
                "Screenshot",
                token,
                &("", HashMap::from([("handle_token", Value::from(token))])),
                Duration::from_secs(90),
            )
            .await
        })
    })
}

fn look(limen: &Limen, dir: &Path, name: &str) {
    limen.wait_layers("victi-portal", 1);
    std::thread::sleep(Duration::from_millis(1000));
    limen.wait_settled();
    let shot = limen.screenshot(&dir.join(format!("{name}.png")));
    let out = artifacts();
    std::fs::create_dir_all(&out).unwrap();
    shot.save_png(&out.join(format!("{name}.png"))).unwrap();
}

fn wait_gone(limen: &Limen) {
    common::wait_for("the dialog to go", Duration::from_secs(20), || {
        limen.layers("victi-portal") == 0
    });
}

#[test]
fn access_through_the_frontend() {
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
    let dir = TestDir::new("access");
    let bus = Bus::start(dir.path());
    dir.run();
    let mut limen = Limen::start_sized(&bin, dir.path(), &bus.address, (1280, 720));
    limen.spawn_client(&["--window", "backdrop=203040", "--pattern", "showcase"]);
    limen.wait_window("backdrop");
    set_theme(dir.path(), "dark", false);
    let logind = async_io::block_on(FakeLogind::start(&bus.address));
    let mut env = vec![("VICTI_SCENES", scenes.to_str().unwrap().to_string())];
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

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        async_io::block_on(async {
            let client = portal::connect(&bus.address).await;
            portal::wait_owner(&client, BUS_NAME).await;
            portal::wait_owner(&client, frontend::DESKTOP).await;
        });

        // Granted with the keyboard: Right to Grant, Enter.
        let shot = screenshot(&bus.address, "s1");
        look(&limen, dir.path(), "access-dark");
        limen.key(&[], RIGHT);
        limen.key(&[], ENTER);
        let (code, results) = shot.join().unwrap();
        assert_eq!(code, 0, "granted");
        let uri: String = results["uri"].try_clone().unwrap().try_into().unwrap();
        assert!(uri.starts_with("file://"), "{uri}");
        wait_gone(&limen);

        // Denied, in light and high contrast: Escape, or Enter on Deny.
        for (scheme, hc, name, key) in [
            ("light", false, "access-light", ESC),
            ("dark", true, "access-high-contrast-dark", ENTER),
            ("light", true, "access-high-contrast-light", ESC),
        ] {
            set_theme(dir.path(), scheme, hc);
            let shot = screenshot(&bus.address, "s2");
            look(&limen, dir.path(), name);
            limen.key(&[], key);
            let (code, results) = shot.join().unwrap();
            assert_ne!(code, 0, "denied ({name})");
            assert!(!results.contains_key("uri"));
            wait_gone(&limen);
        }

        // Locked: no dialog, the request fails at once.
        logind.set_locked(true);
        let shot = screenshot(&bus.address, "s3");
        let (code, _) = shot.join().unwrap();
        assert_ne!(code, 0, "no screenshot while locked");
        assert_eq!(limen.layers("victi-portal"), 0, "no dialog while locked");
        logind.set_locked(false);
    }));
    if let Err(panic) = result {
        for log in ["portal.log", "xdp.log"] {
            eprintln!("--- {log}\n{}", portal::tail(&dir.path().join(log), 60));
        }
        std::panic::resume_unwind(panic);
    }
}
