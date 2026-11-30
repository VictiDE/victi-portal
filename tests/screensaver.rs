//! `org.freedesktop.ScreenSaver` and `org.freedesktop.PowerManagement.Inhibit`
//! on a private bus: cookies held with what the Inhibit portal holds (here a
//! fake that counts), released by `UnInhibit` from their own caller only,
//! and when the caller leaves the bus; two callers at once; a caller's
//! limit; and the names already served by another program (the portal says
//! so once, keeps serving the portal, and takes the name when the other
//! program lets go).

mod common;

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{Bus, TestDir, portal};
use victi_portal::{
    backend::BoxFuture,
    config::Config,
    dbus::{
        self, BUS_NAME, Services,
        screensaver::{PER_CALLER, POWER_MANAGEMENT, POWER_MANAGEMENT_PATH, SCREENSAVER},
    },
    inhibit::{Held, Inhibitor, flags},
};

/// Records what is held and drops.
#[derive(Default)]
struct Fake {
    /// (app, flags, reason) of every inhibition taken.
    taken: Mutex<Vec<(String, u32, String)>>,
    /// How many are held now.
    held: Arc<Mutex<usize>>,
}

struct Token(Arc<Mutex<usize>>);

impl Drop for Token {
    fn drop(&mut self) {
        *self.0.lock().unwrap() -= 1;
    }
}

impl Inhibitor for Fake {
    fn inhibit(&self, app_id: String, flags: u32, reason: String) -> BoxFuture<Held> {
        self.taken.lock().unwrap().push((app_id, flags, reason));
        *self.held.lock().unwrap() += 1;
        let token = Token(Arc::clone(&self.held));
        Box::pin(async move {
            Held {
                parts: vec![Box::new(token)],
                what: vec!["fake".into()],
            }
        })
    }
}

impl Fake {
    fn held(&self) -> usize {
        *self.held.lock().unwrap()
    }
}

async fn serve(bus: &str, dir: &Path, fake: Arc<Fake>) -> zbus::Connection {
    let backend = Arc::new(victi_portal::backend::LimenBackend::new(
        None,
        victi_portal::stream::StreamSettings {
            max_fps: 60,
            dmabuf: false,
        },
    ));
    let config = Config {
        config_dir: Some(dir.join("config/victi")),
        ..Config::default()
    };
    let services = Services {
        inhibitor: fake,
        ..Services::configured(backend, &config)
    };
    let builder = zbus::connection::Builder::address(bus).unwrap();
    let (conn, _) = dbus::serve_with(builder, services, config).await.unwrap();
    conn
}

async fn proxy<'a>(
    conn: &zbus::Connection,
    name: &'a str,
    path: &'a str,
    interface: &'a str,
) -> zbus::Proxy<'a> {
    zbus::Proxy::new(conn, name, path, interface).await.unwrap()
}

async fn wait(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        async_io::Timer::after(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn cookies_are_held_until_let_go_or_their_caller_leaves() {
    let dir = TestDir::new("screensaver");
    let bus = Bus::start(dir.path());
    let fake = Arc::new(Fake::default());
    async_io::block_on(async {
        let _service = serve(&bus.address, dir.path(), Arc::clone(&fake)).await;
        let a = portal::connect(&bus.address).await;
        let b = portal::connect(&bus.address).await;
        portal::wait_owner(&a, SCREENSAVER).await;
        for name in POWER_MANAGEMENT {
            portal::wait_owner(&a, name).await;
        }
        let ss_a = proxy(&a, SCREENSAVER, "/org/freedesktop/ScreenSaver", SCREENSAVER).await;
        let ss_b = proxy(&b, SCREENSAVER, "/ScreenSaver", SCREENSAVER).await;

        // A holds idleness back; cookies start at 1.
        let cookie_a: u32 = ss_a
            .call("Inhibit", &("Firefox", "Playing video"))
            .await
            .unwrap();
        assert!(cookie_a >= 1);
        assert_eq!(fake.held(), 1);
        assert_eq!(
            fake.taken.lock().unwrap()[0],
            (
                "Firefox".to_string(),
                flags::IDLE,
                "Playing video".to_string()
            )
        );

        // B, on the other path: two holders.
        let cookie_b: u32 = ss_b.call("Inhibit", &("mpv", "")).await.unwrap();
        assert_ne!(cookie_a, cookie_b);
        assert_eq!(fake.held(), 2);
        assert_eq!(
            fake.taken.lock().unwrap()[1].2,
            "asked through org.freedesktop.ScreenSaver",
            "an empty reason is said as the API"
        );

        // B cannot let go of A's cookie; an unknown cookie is an error.
        let refused: zbus::Result<()> = ss_b.call("UnInhibit", &(cookie_a,)).await;
        assert!(
            matches!(&refused, Err(zbus::Error::MethodError(name, _, _))
                if name.as_str() == "org.freedesktop.DBus.Error.AccessDenied"),
            "{refused:?}"
        );
        let unknown: zbus::Result<()> = ss_a.call("UnInhibit", &(9999u32,)).await;
        assert!(unknown.is_err());
        assert_eq!(fake.held(), 2);

        // A lets go.
        let () = ss_a.call("UnInhibit", &(cookie_a,)).await.unwrap();
        assert_eq!(fake.held(), 1);
        let again: zbus::Result<()> = ss_a.call("UnInhibit", &(cookie_a,)).await;
        assert!(again.is_err(), "a cookie goes once");

        // B leaves the bus without letting go: its cookie goes with it.
        drop(ss_b);
        let _ = b.close().await;
        wait("B's cookie to go", || fake.held() == 0).await;

        // A connection may hold only so many.
        let mut cookies = Vec::new();
        for _ in 0..PER_CALLER {
            let c: u32 = ss_a.call("Inhibit", &("Loop", "again")).await.unwrap();
            cookies.push(c);
        }
        let over: zbus::Result<u32> = ss_a.call("Inhibit", &("Loop", "again")).await;
        assert!(over.is_err(), "{over:?}");
        assert_eq!(fake.held(), PER_CALLER);
        for c in cookies {
            let () = ss_a.call("UnInhibit", &(c,)).await.unwrap();
        }
        assert_eq!(fake.held(), 0);

        // PowerManagement holds suspend; HasInhibit and its signal follow.
        let c = portal::connect(&bus.address).await;
        let pm = proxy(
            &c,
            POWER_MANAGEMENT[0],
            POWER_MANAGEMENT_PATH,
            POWER_MANAGEMENT[1],
        )
        .await;
        // Heard on a connection that stays.
        let watcher = proxy(
            &a,
            POWER_MANAGEMENT[0],
            POWER_MANAGEMENT_PATH,
            POWER_MANAGEMENT[1],
        )
        .await;
        let mut changes = watcher.receive_signal("HasInhibitChanged").await.unwrap();
        let has: bool = pm.call("HasInhibit", &()).await.unwrap();
        assert!(!has);
        let cookie: u32 = pm
            .call("Inhibit", &("Transmission", "Downloading"))
            .await
            .unwrap();
        assert!(cookie >= 1);
        assert_eq!(fake.taken.lock().unwrap().last().unwrap().1, flags::SUSPEND);
        let has: bool = pm.call("HasInhibit", &()).await.unwrap();
        assert!(has);
        use futures_lite::StreamExt;
        let signal = changes.next().await.unwrap();
        let (on,): (bool,) = signal.body().deserialize().unwrap();
        assert!(on);
        // The second name answers too.
        let pm2 = proxy(
            &a,
            POWER_MANAGEMENT[1],
            POWER_MANAGEMENT_PATH,
            POWER_MANAGEMENT[1],
        )
        .await;
        let has: bool = pm2.call("HasInhibit", &()).await.unwrap();
        assert!(has);
        // The caller leaves: HasInhibit goes false and is said.
        drop(pm);
        let _ = c.close().await;
        wait("the PowerManagement cookie to go", || fake.held() == 0).await;
        let signal = changes.next().await.unwrap();
        let (on,): (bool,) = signal.body().deserialize().unwrap();
        assert!(!on);
        let has: bool = pm2.call("HasInhibit", &()).await.unwrap();
        assert!(!has);
    });
}

/// Another program serves `org.freedesktop.ScreenSaver` first: the portal
/// starts all the same, says so once, and takes the name when the program
/// lets go of it.
#[test]
fn a_name_another_program_holds_is_waited_for() {
    let dir = TestDir::new("screensaver-taken");
    let bus = Bus::start(dir.path());
    async_io::block_on(async {
        let other = portal::connect(&bus.address).await;
        let reply = other
            .request_name_with_flags(SCREENSAVER, zbus::fdo::RequestNameFlags::DoNotQueue.into())
            .await
            .unwrap();
        assert_eq!(reply, zbus::fdo::RequestNameReply::PrimaryOwner);
        let before = portal::connect(&bus.address).await;
        assert!(portal::has_owner(&before, SCREENSAVER).await);
        let _portal = portal::spawn(dir.path(), &bus.address, None, &[], "portal.log");
        let client = portal::connect(&bus.address).await;
        portal::wait_owner(&client, BUS_NAME).await;
        // It serves: the Settings portal answers.
        let read: zbus::Result<zbus::zvariant::OwnedValue> = portal::call(
            &client,
            portal::SETTINGS,
            "Read",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .await;
        assert!(read.is_ok(), "{read:?}");
        let log = dir.path().join("portal.log");
        let said = || {
            std::fs::read_to_string(&log)
                .unwrap_or_default()
                .matches("org.freedesktop.ScreenSaver is served by")
                .count()
        };
        for _ in 0..500 {
            if said() >= 1 {
                break;
            }
            async_io::Timer::after(Duration::from_millis(20)).await;
        }
        assert_eq!(
            said(),
            1,
            "the portal said nothing:\n{}",
            portal::tail(&log, 30)
        );
        let dbus = zbus::fdo::DBusProxy::new(&client).await.unwrap();
        let owner = |dbus: zbus::fdo::DBusProxy<'static>| async move {
            dbus.get_name_owner(SCREENSAVER.try_into().unwrap())
                .await
                .unwrap()
                .to_string()
        };
        assert_eq!(
            owner(dbus.clone()).await,
            other.unique_name().unwrap().to_string(),
            "the portal did not take the name"
        );
        // The other program lets go: the portal has it, and answers.
        other.release_name(SCREENSAVER).await.unwrap();
        let portal_name = dbus
            .get_name_owner(BUS_NAME.try_into().unwrap())
            .await
            .unwrap()
            .to_string();
        for _ in 0..250 {
            if owner(dbus.clone()).await == portal_name {
                break;
            }
            async_io::Timer::after(Duration::from_millis(20)).await;
        }
        assert_eq!(owner(dbus.clone()).await, portal_name);
        let ss = proxy(
            &client,
            SCREENSAVER,
            "/org/freedesktop/ScreenSaver",
            SCREENSAVER,
        )
        .await;
        let cookie: u32 = ss.call("Inhibit", &("Test", "now")).await.unwrap();
        let () = ss.call("UnInhibit", &(cookie,)).await.unwrap();
        assert_eq!(said(), 1, "said once:\n{}", portal::tail(&log, 30));
    });
}
