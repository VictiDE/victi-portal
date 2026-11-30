//! An animating window for the pacing tests: an xdg toplevel that draws a
//! new colour at each frame callback while it runs, so the output it is on
//! has a changed frame at every refresh; paused, it commits nothing and the
//! screen is still.

use std::{
    os::fd::{AsFd, AsRawFd, OwnedFd},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::JoinHandle,
};

use wayland_client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_callback::{self, WlCallback},
        wl_compositor::WlCompositor,
        wl_registry::WlRegistry,
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

const BUFFERS: usize = 3;

pub struct Animation {
    running: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    drawn: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl Animation {
    /// A window with `app_id` on `socket`; it draws its first frame and
    /// then waits for [`Animation::run`].
    pub fn start(socket: &Path, app_id: &str) -> Self {
        let running = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let drawn = Arc::new(AtomicU64::new(0));
        let (r, s, d) = (Arc::clone(&running), Arc::clone(&stop), Arc::clone(&drawn));
        let socket = socket.to_path_buf();
        let app_id = app_id.to_string();
        let thread = std::thread::spawn(move || client(&socket, &app_id, &r, &s, &d));
        Self {
            running,
            stop,
            drawn,
            thread: Some(thread),
        }
    }

    /// Draws at every frame callback (`true`) or stops drawing.
    pub fn run(&self, on: bool) {
        self.running.store(on, Ordering::Relaxed);
    }

    /// Frames committed so far.
    pub fn drawn(&self) -> u64 {
        self.drawn.load(Ordering::Relaxed)
    }
}

impl Drop for Animation {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct App {
    configured: bool,
    /// The size the compositor asked for (0: ours).
    asked: (i32, i32),
    /// Buffers in use by the compositor.
    busy: [bool; BUFFERS],
    frame_pending: bool,
    closed: bool,
}

struct Pool {
    size: (i32, i32),
    _fd: OwnedFd,
    map: *mut u8,
    len: usize,
    buffers: Vec<WlBuffer>,
    pool: WlShmPool,
}

impl Pool {
    fn new(shm: &WlShm, size: (i32, i32), qh: &QueueHandle<App>) -> Self {
        let one = (size.0 * size.1 * 4) as usize;
        let len = one * BUFFERS;
        let fd =
            rustix::fs::memfd_create("victi-portal-animation", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap();
        rustix::fs::ftruncate(&fd, len as u64).unwrap();
        // SAFETY: a fresh shared mapping of the whole memfd.
        let map = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                len,
                rustix::mm::ProtFlags::READ | rustix::mm::ProtFlags::WRITE,
                rustix::mm::MapFlags::SHARED,
                &fd,
                0,
            )
            .unwrap()
        } as *mut u8;
        let pool = shm.create_pool(fd.as_fd(), len as i32, qh, ());
        let buffers = (0..BUFFERS)
            .map(|i| {
                pool.create_buffer(
                    (one * i) as i32,
                    size.0,
                    size.1,
                    size.0 * 4,
                    wl_shm::Format::Xrgb8888,
                    qh,
                    i,
                )
            })
            .collect();
        Self {
            size,
            _fd: fd,
            map,
            len,
            buffers,
            pool,
        }
    }

    fn fill(&mut self, index: usize, colour: u32) {
        let one = self.len / BUFFERS;
        // SAFETY: the mapping is `len` bytes; each buffer is its own part.
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(self.map.add(one * index) as *mut u32, one / 4)
        };
        pixels.fill(colour);
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        for b in &self.buffers {
            b.destroy();
        }
        self.pool.destroy();
        // SAFETY: mapped in `new` with this length.
        unsafe {
            let _ = rustix::mm::munmap(self.map.cast(), self.len);
        }
    }
}

fn client(socket: &Path, app_id: &str, running: &AtomicBool, stop: &AtomicBool, drawn: &AtomicU64) {
    let stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
    let conn = Connection::from_socket(stream).unwrap();
    let (list, mut queue) = registry_queue_init::<App>(&conn).unwrap();
    let qh = queue.handle();
    let compositor: WlCompositor = list.bind(&qh, 4..=6, ()).unwrap();
    let shm: WlShm = list.bind(&qh, 1..=1, ()).unwrap();
    let wm: XdgWmBase = list.bind(&qh, 1..=1, ()).unwrap();
    let surface = compositor.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_app_id(app_id.to_string());
    toplevel.set_title(format!("{app_id} (animating)"));
    surface.commit();
    let mut app = App {
        configured: false,
        asked: (0, 0),
        busy: [false; BUFFERS],
        frame_pending: false,
        closed: false,
    };
    let mut pool: Option<Pool> = None;
    let mut counter: u32 = 0;
    let mut first = true;
    while !stop.load(Ordering::Relaxed) && !app.closed {
        queue.dispatch_pending(&mut app).unwrap();
        if app.configured && !app.frame_pending && (first || running.load(Ordering::Relaxed)) {
            let size = (
                if app.asked.0 > 0 { app.asked.0 } else { 320 },
                if app.asked.1 > 0 { app.asked.1 } else { 240 },
            );
            if pool.as_ref().is_none_or(|p| p.size != size) {
                pool = Some(Pool::new(&shm, size, &qh));
                app.busy = [false; BUFFERS];
            }
            let p = pool.as_mut().unwrap();
            if let Some(i) = (0..BUFFERS).find(|i| !app.busy[*i]) {
                counter = counter.wrapping_add(1);
                // A colour that differs from the last one in every channel.
                let c = counter.wrapping_mul(0x0011_3b57) | 0xff00_0000;
                p.fill(i, c);
                surface.attach(Some(&p.buffers[i]), 0, 0);
                surface.damage_buffer(0, 0, size.0, size.1);
                surface.frame(&qh, ());
                surface.commit();
                app.busy[i] = true;
                app.frame_pending = true;
                first = false;
                drawn.fetch_add(1, Ordering::Relaxed);
            }
        }
        conn.flush().unwrap();
        if let Some(guard) = queue.prepare_read() {
            let fd = guard.connection_fd().as_raw_fd();
            let mut fds = [libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            }];
            // Short, so that `run` is noticed soon.
            if unsafe { libc::poll(fds.as_mut_ptr(), 1, 2) } > 0 {
                let _ = guard.read();
            }
        }
    }
    drop(pool);
    toplevel.destroy();
    xdg.destroy();
    surface.destroy();
    let _ = conn.flush();
}

impl Dispatch<WlRegistry, GlobalListContents> for App {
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

macro_rules! ignore {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for App {
            fn event(
                _: &mut Self,
                _: &$t,
                _: <$t as wayland_client::Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )*};
}
ignore!(WlCompositor, WlShm, WlShmPool, WlSurface);

impl Dispatch<WlBuffer, usize> for App {
    fn event(
        app: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            app.busy[*index] = false;
        }
    }
}

impl Dispatch<WlCallback, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            app.frame_pending = false;
        }
    }
}

impl Dispatch<XdgWmBase, ()> for App {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for App {
    fn event(
        app: &mut Self,
        xdg: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            app.configured = true;
            // A new size is drawn at once.
            app.frame_pending = false;
        }
    }
}

impl Dispatch<XdgToplevel, ()> for App {
    fn event(
        app: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => app.asked = (width, height),
            xdg_toplevel::Event::Close => app.closed = true,
            _ => {}
        }
    }
}
