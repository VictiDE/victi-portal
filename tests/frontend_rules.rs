//! What the real xdg-desktop-portal (the installed version) does before it
//! calls a backend, observed with a stand-in backend that records every
//! call: which requests it asks `Access` for, what it passes to
//! `Screenshot` and `PickColor`, and what it does when Access says no.
//! The portal's security does not rest on these rules (victi-portal asks
//! for itself, see `docs/architecture.md`, "Consent"); this test says what
//! the frontend adds, and notices if a new version changes it.
//!
//! Skipped (with a message) without xdg-desktop-portal.

mod common;
#[path = "skip/mod.rs"]
mod skip;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{Bus, TestDir, frontend, portal};
use zbus::{
    interface,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

#[derive(Default)]
struct Calls {
    /// (method, app id, options' keys and values as text)
    seen: Vec<(String, String, String)>,
    grant: bool,
}

type Shared = Arc<Mutex<Calls>>;

fn describe(options: &HashMap<String, OwnedValue>) -> String {
    let mut keys: Vec<String> = options.iter().map(|(k, v)| format!("{k}={v:?}")).collect();
    keys.sort();
    keys.join(",")
}

struct Access(Shared);

#[interface(name = "org.freedesktop.impl.portal.Access")]
impl Access {
    #[allow(clippy::too_many_arguments)]
    fn access_dialog(
        &self,
        _handle: OwnedObjectPath,
        app_id: String,
        _parent: String,
        title: String,
        _subtitle: String,
        _body: String,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let mut c = self.0.lock().unwrap();
        c.seen.push(("AccessDialog".into(), app_id, title));
        (if c.grant { 0 } else { 1 }, HashMap::new())
    }
}

struct Screenshot(Shared);

#[interface(name = "org.freedesktop.impl.portal.Screenshot")]
impl Screenshot {
    fn screenshot(
        &self,
        _handle: OwnedObjectPath,
        app_id: String,
        _parent: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        self.0
            .lock()
            .unwrap()
            .seen
            .push(("Screenshot".into(), app_id, describe(&options)));
        let uri = OwnedValue::try_from(Value::from("file:///nowhere.png")).unwrap();
        (0, HashMap::from([("uri".to_string(), uri)]))
    }

    fn pick_color(
        &self,
        _handle: OwnedObjectPath,
        app_id: String,
        _parent: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        self.0
            .lock()
            .unwrap()
            .seen
            .push(("PickColor".into(), app_id, describe(&options)));
        let colour = OwnedValue::try_from(Value::from((0.5f64, 0.5f64, 0.5f64))).unwrap();
        (0, HashMap::from([("color".to_string(), colour)]))
    }

    #[zbus(property)]
    fn available_targets(&self) -> u32 {
        7
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        3
    }
}

fn methods(calls: &Shared) -> Vec<String> {
    calls
        .lock()
        .unwrap()
        .seen
        .iter()
        .map(|(m, ..)| m.clone())
        .collect()
}

#[test]
fn what_the_frontend_asks_before_the_backend() {
    if !frontend::available() {
        crate::skip::skipped(format_args!("skipping: no {}", frontend::FRONTEND));
        return;
    }
    let dir = TestDir::new("frontend-rules");
    let bus = Bus::start(dir.path());
    dir.run();
    let calls: Shared = Arc::new(Mutex::new(Calls {
        grant: true,
        ..Calls::default()
    }));
    let _backend = async_io::block_on(async {
        zbus::connection::Builder::address(bus.address.as_str())
            .unwrap()
            .name(victi_portal::dbus::BUS_NAME)
            .unwrap()
            .serve_at(victi_portal::dbus::OBJECT_PATH, Access(Arc::clone(&calls)))
            .unwrap()
            .serve_at(
                victi_portal::dbus::OBJECT_PATH,
                Screenshot(Arc::clone(&calls)),
            )
            .unwrap()
            .build()
            .await
            .unwrap()
    });
    let _frontend = frontend::start(dir.path(), &bus.address);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        async_io::block_on(async {
            let client = portal::connect(&bus.address).await;
            portal::wait_owner(&client, frontend::DESKTOP).await;
            let shot = |token: &'static str, interactive: bool| {
                let client = client.clone();
                async move {
                    frontend::request(
                        &client,
                        "org.freedesktop.portal.Screenshot",
                        "Screenshot",
                        token,
                        &(
                            "",
                            HashMap::from([
                                ("handle_token", Value::from(token)),
                                ("interactive", Value::from(interactive)),
                            ]),
                        ),
                        Duration::from_secs(20),
                    )
                    .await
                    .0
                }
            };

            // Not interactive: the frontend asks Access, then the backend
            // (telling it that it checked).
            assert_eq!(shot("a", false).await, 0);
            let seen = calls.lock().unwrap().seen.clone();
            eprintln!("not interactive: {seen:?}");
            assert_eq!(methods(&calls), ["AccessDialog", "Screenshot"]);
            assert!(seen[1].2.contains("permission_store_checked"), "{seen:?}");
            calls.lock().unwrap().seen.clear();

            // Interactive: no Access; the backend must ask by itself.
            assert_eq!(shot("b", true).await, 0);
            let seen = calls.lock().unwrap().seen.clone();
            eprintln!("interactive: {seen:?}");
            assert_eq!(
                methods(&calls),
                ["Screenshot"],
                "Access before an interactive screenshot"
            );
            calls.lock().unwrap().seen.clear();

            // PickColor: no Access either.
            let (code, _) = frontend::request(
                &client,
                "org.freedesktop.portal.Screenshot",
                "PickColor",
                "c",
                &("", HashMap::from([("handle_token", Value::from("c"))])),
                Duration::from_secs(20),
            )
            .await;
            assert_eq!(code, 0);
            let seen = calls.lock().unwrap().seen.clone();
            eprintln!("PickColor: {seen:?}");
            assert_eq!(methods(&calls), ["PickColor"], "Access before PickColor");
            calls.lock().unwrap().seen.clear();

            // Access says no: the backend is not called, the request fails.
            calls.lock().unwrap().grant = false;
            let code = shot("d", false).await;
            eprintln!("denied: code {code}, {:?}", calls.lock().unwrap().seen);
            assert_ne!(code, 0);
            assert_eq!(methods(&calls), ["AccessDialog"]);
        });
    }));
    if let Err(panic) = result {
        eprintln!(
            "--- xdp.log\n{}",
            portal::tail(&dir.path().join("xdp.log"), 30)
        );
        std::panic::resume_unwind(panic);
    }
}
