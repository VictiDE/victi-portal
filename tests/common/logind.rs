//! A fake logind on the test's private bus: the session's `LockedHint`
//! (`/org/freedesktop/login1/session/auto`) and the manager's `Inhibit`,
//! which hands out a pipe's end and records what was asked. The portal is
//! pointed at it with `VICTI_PORTAL_LOGIND_BUS`.

use std::{
    os::fd::OwnedFd,
    sync::{Arc, Mutex},
};

use zbus::{interface, zvariant};

#[derive(Default)]
pub struct State {
    pub locked: bool,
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
}

struct Manager(Arc<Mutex<State>>);

#[interface(name = "org.freedesktop.login1.Manager")]
impl Manager {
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
    _conn: zbus::Connection,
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
            .serve_at("/org/freedesktop/login1", Manager(Arc::clone(&state)))
            .unwrap()
            .build()
            .await
            .unwrap();
        Self { state, _conn: conn }
    }

    pub fn set_locked(&self, locked: bool) {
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
