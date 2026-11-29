//! A small screen lock for tests (`ext-session-lock-v1`): locks the
//! session with a black lock surface on every output, says when the
//! compositor confirmed it, and unlocks when dropped.

use std::{
    os::fd::{AsFd, AsRawFd},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

use wayland_client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_output::WlOutput,
        wl_registry::WlRegistry, wl_shm::WlShm, wl_shm_pool::WlShmPool, wl_surface::WlSurface,
    },
};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};

pub struct LockClient {
    pub locked: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

struct State {
    shm: WlShm,
    locked: Arc<AtomicBool>,
    buffers: Vec<WlBuffer>,
}

impl LockClient {
    pub fn lock(socket: &Path) -> Self {
        let locked = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (l, s) = (Arc::clone(&locked), Arc::clone(&stop));
        let socket = socket.to_path_buf();
        let thread = std::thread::spawn(move || {
            let stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
            let conn = Connection::from_socket(stream).unwrap();
            let (list, mut queue) = registry_queue_init::<State>(&conn).unwrap();
            let qh = queue.handle();
            let compositor: WlCompositor = list.bind(&qh, 4..=6, ()).unwrap();
            let shm: WlShm = list.bind(&qh, 1..=1, ()).unwrap();
            let manager: ExtSessionLockManagerV1 = list.bind(&qh, 1..=1, ()).unwrap();
            let outputs: Vec<WlOutput> = list
                .contents()
                .clone_list()
                .into_iter()
                .filter(|g| g.interface == "wl_output")
                .map(|g| list.registry().bind(g.name, 4, &qh, ()))
                .collect();
            let mut state = State {
                shm,
                locked: l,
                buffers: Vec::new(),
            };
            let lock = manager.lock(&qh, ());
            let mut surfaces = Vec::new();
            for output in &outputs {
                let surface = compositor.create_surface(&qh, ());
                let role = lock.get_lock_surface(&surface, output, &qh, surface.clone());
                surfaces.push((surface, role));
            }
            while !s.load(Ordering::Relaxed) {
                queue.dispatch_pending(&mut state).unwrap();
                conn.flush().unwrap();
                if let Some(guard) = queue.prepare_read() {
                    let fd = guard.connection_fd().as_raw_fd();
                    let mut fds = [libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    }];
                    if unsafe { libc::poll(fds.as_mut_ptr(), 1, 50) } > 0 {
                        let _ = guard.read();
                    }
                }
            }
            lock.unlock_and_destroy();
            for (surface, role) in surfaces {
                role.destroy();
                surface.destroy();
            }
            let _ = queue.roundtrip(&mut state);
        });
        Self {
            locked,
            stop,
            thread: Some(thread),
        }
    }

    pub fn is_locked(&self) -> bool {
        self.locked.load(Ordering::Relaxed)
    }
}

impl Drop for LockClient {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, WlSurface> for State {
    fn event(
        state: &mut Self,
        role: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        surface: &WlSurface,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            role.ack_configure(serial);
            // A black picture of the size asked for.
            let size = (width * height * 4) as usize;
            let fd = rustix::fs::memfd_create("lock", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
            rustix::fs::ftruncate(&fd, size as u64).unwrap();
            let black: Vec<u8> = [0, 0, 0, 255].repeat((width * height) as usize);
            rustix::io::pwrite(&fd, &black, 0).unwrap();
            let pool = state.shm.create_pool(fd.as_fd(), size as i32, qh, ());
            let buffer = pool.create_buffer(
                0,
                width as i32,
                height as i32,
                (width * 4) as i32,
                wayland_client::protocol::wl_shm::Format::Argb8888,
                qh,
                (),
            );
            pool.destroy();
            surface.attach(Some(&buffer), 0, 0);
            surface.damage_buffer(0, 0, width as i32, height as i32);
            surface.commit();
            state.buffers.push(buffer);
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_v1::Event::Locked = event {
            state.locked.store(true, Ordering::Relaxed);
        }
    }
}

macro_rules! ignore {
    ($($ty:ty => $ev:ty),* $(,)?) => {
        $(impl Dispatch<$ty, ()> for State {
            fn event(_: &mut Self, _: &$ty, _: $ev, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        })*
    };
}

ignore!(
    WlCompositor => wayland_client::protocol::wl_compositor::Event,
    WlShm => wayland_client::protocol::wl_shm::Event,
    WlShmPool => wayland_client::protocol::wl_shm_pool::Event,
    WlBuffer => wayland_client::protocol::wl_buffer::Event,
    WlOutput => wayland_client::protocol::wl_output::Event,
    WlSurface => wayland_client::protocol::wl_surface::Event,
    ExtSessionLockManagerV1 => wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::Event,
);

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
