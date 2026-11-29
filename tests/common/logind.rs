//! A fake logind on the test's private bus: one session, at its own path
//! (`/org/freedesktop/login1/session/_31`, id `31`) and at the `auto` alias,
//! with `Id` and `LockedHint` (whose change is signalled, as logind's is);
//! the manager's `GetSession` (which records the id asked for) and
//! `Inhibit`, which hands out a pipe's end and records what was asked. The
//! portal is pointed at it with `VICTI_PORTAL_LOGIND_BUS`.

use std::{
    os::fd::OwnedFd,
    sync::{Arc, Mutex},
};

use zbus::{interface, zvariant};

pub const SESSION_PATH: &str = "/org/freedesktop/login1/session/_31";
pub const SESSION_ID: &str = "31";

#[derive(Default)]
pub struct State {
    pub locked: bool,
    /// The ids `GetSession` was asked for.
    pub asked: Vec<String>,
    /// (what, who, why, mode), and the read end of each inhibitor's pipe:
    /// readable at end of file once the portal let go.
    pub inhibits: Vec<(String, String, String, String, OwnedFd)>,
}

struct Session(Arc<Mutex<State>>);

#[interface(name = "org.freedesktop.login1.Session")]
impl Session {
    #[zbus(property)]
    fn locked_hint(&self) -> bool {
        self.0.lock().unwrap().locked
    }

    #[zbus(property)]
    fn id(&self) -> String {
        SESSION_ID.to_string()
    }
}

struct Manager(Arc<Mutex<State>>);

#[interface(name = "org.freedesktop.login1.Manager")]
impl Manager {
    fn get_session(&self, id: &str) -> zbus::fdo::Result<zvariant::OwnedObjectPath> {
        self.0.lock().unwrap().asked.push(id.to_string());
        if id != SESSION_ID {
            return Err(zbus::fdo::Error::Failed(format!("no session {id}")));
        }
        Ok(zvariant::OwnedObjectPath::try_from(SESSION_PATH).unwrap())
    }

    fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> zvariant::OwnedFd {
        let (r, w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).unwrap();
        self.0.lock().unwrap().inhibits.push((
            what.to_string(),
            who.to_string(),
            why.to_string(),
            mode.to_string(),
            r,
        ));
        zvariant::OwnedFd::from(w)
    }
}

pub struct FakeLogind {
    pub state: Arc<Mutex<State>>,
    conn: zbus::Connection,
}

impl FakeLogind {
    pub async fn start(bus: &str) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let conn = zbus::connection::Builder::address(bus)
            .unwrap()
            .name("org.freedesktop.login1")
            .unwrap()
            .serve_at(
                "/org/freedesktop/login1/session/auto",
                Session(Arc::clone(&state)),
            )
            .unwrap()
            .serve_at(SESSION_PATH, Session(Arc::clone(&state)))
            .unwrap()
            .serve_at("/org/freedesktop/login1", Manager(Arc::clone(&state)))
            .unwrap()
            .build()
            .await
            .unwrap();
        Self { state, conn }
    }

    /// Sets the hint, and signals the change at the session's path (as
    /// logind does; not at the alias).
    pub fn set_locked(&self, locked: bool) {
        self.state.lock().unwrap().locked = locked;
        async_io::block_on(async {
            let iface = self
                .conn
                .object_server()
                .interface::<_, Session>(SESSION_PATH)
                .await
                .unwrap();
            iface
                .get()
                .await
                .locked_hint_changed(iface.signal_emitter())
                .await
                .unwrap();
        });
    }

    /// Sets the hint without a change signal (a signal lost).
    pub fn set_locked_quietly(&self, locked: bool) {
        self.state.lock().unwrap().locked = locked;
    }

    /// How many inhibitors are held: their pipes' write ends still open.
    pub fn held(&self) -> Vec<String> {
        let state = self.state.lock().unwrap();
        state
            .inhibits
            .iter()
            .filter(|(.., r)| {
                let mut fds = [rustix::event::PollFd::new(r, rustix::event::PollFlags::IN)];
                let _ = rustix::event::poll(
                    &mut fds,
                    Some(&rustix::time::Timespec {
                        tv_sec: 0,
                        tv_nsec: 0,
                    }),
                );
                // A closed write end makes the read end readable (EOF).
                fds[0].revents().is_empty()
            })
            .map(|(what, ..)| what.clone())
            .collect()
    }
}
