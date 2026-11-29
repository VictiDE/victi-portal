//! The Wayland client of limen: sources, capture sessions and frames.
//!
//! Only standard protocols are used:
//!
//! - `wl_output` (version 4, for names) and `ext-foreign-toplevel-list-v1`
//!   list what can be captured;
//! - `ext-image-capture-source-v1` turns an output or a toplevel into a
//!   capture source;
//! - `ext-image-copy-capture-v1` opens a session per source; its buffer
//!   constraints (size, shm formats, dmabuf device and formats with
//!   modifiers) drive the PipeWire negotiation, and frames are copied into
//!   buffers this process made: memfds through `wl_shm`, dmabufs through
//!   `zwp_linux_dmabuf_v1` (`create`, so a rejected dmabuf is a `failed`
//!   event and not a protocol error that would cost the connection);
//! - a pointer cursor session gives the pointer position (`PickColor`).
//!
//! The connection runs on its own thread. Other threads send commands
//! (non-blocking) and get answers through callbacks, which run on that
//! thread and must only hand the result on.

use std::{
    collections::{HashMap, VecDeque},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::Context;
use futures_channel::oneshot;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    backend::WaylandError,
    event_created_child,
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_output::{self, WlOutput},
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{self, WlShm},
        wl_shm_pool::{self, WlShmPool},
    },
};
use wayland_protocols::{
    ext::{
        foreign_toplevel_list::v1::client::{
            ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
            ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
        },
        image_capture_source::v1::client::{
            ext_foreign_toplevel_image_capture_source_manager_v1::{
                self, ExtForeignToplevelImageCaptureSourceManagerV1,
            },
            ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
            ext_output_image_capture_source_manager_v1::{
                self, ExtOutputImageCaptureSourceManagerV1,
            },
        },
        image_copy_capture::v1::client::{
            ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
            ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
            ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
            ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
        },
    },
    wp::linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
        zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
    },
};

use crate::{
    format::PixelFormat,
    image::RgbaImage,
    negotiate::Constraints,
    source::{SourceInfo, SourceKind},
};

pub type SessionId = u64;

/// What a capture session tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// A (new) set of buffer constraints.
    Constraints(Constraints),
    /// The source is gone, or the compositor stopped the session.
    Stopped,
}

/// What a pointer cursor session tells (`ext_image_copy_capture_cursor_session_v1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorEvent {
    /// The pointer's image came over the source.
    Enter,
    /// It left the source.
    Leave,
    /// Where the hotspot is, in the source's buffer pixels.
    Position(i32, i32),
    /// Where the hotspot is in the cursor's image.
    Hotspot(i32, i32),
    /// The cursor image's own capture session (its constraints, its end).
    Image(SessionEvent),
}

/// Metadata of a copied frame.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FrameInfo {
    /// When the frame was presented, `CLOCK_MONOTONIC` nanoseconds.
    pub presentation_ns: Option<u64>,
    /// Changed rectangles (x, y, width, height) since the previous frame.
    pub damage: Vec<[i32; 4]>,
    /// `wl_output.transform` the compositor applied.
    pub transform: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailReason {
    Unknown,
    /// The buffer does not fit the latest constraints.
    BufferConstraints,
    /// The session stopped.
    Stopped,
    /// The compositor could not take the buffer (dmabuf import failed).
    BufferRejected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameResult {
    Ready(FrameInfo),
    Failed(FailReason),
}

/// One memory plane of a dmabuf.
#[derive(Debug)]
pub struct Plane {
    pub fd: OwnedFd,
    pub offset: u32,
    pub stride: u32,
}

/// The memory of a buffer to capture into.
#[derive(Debug)]
pub enum BufferMemory {
    Shm {
        fd: OwnedFd,
        offset: u32,
        stride: u32,
        /// Size of the pool (the whole memfd).
        pool_size: u32,
    },
    Dmabuf {
        modifier: u64,
        planes: Vec<Plane>,
    },
}

#[derive(Debug)]
pub struct BufferSpec {
    pub size: (u32, u32),
    pub format: PixelFormat,
    pub memory: BufferMemory,
}

type EventSink = Box<dyn FnMut(SessionEvent) + Send>;
type CursorSink = Arc<Mutex<Box<dyn FnMut(CursorEvent) + Send>>>;
type FrameDone = Box<dyn FnOnce(FrameResult) + Send>;

enum Command {
    Sources(Box<dyn FnOnce(Vec<SourceInfo>) + Send>),
    OpenSession {
        id: SessionId,
        source: SourceInfo,
        paint_cursors: bool,
        events: EventSink,
    },
    CloseSession(SessionId),
    AddBuffer {
        session: SessionId,
        buffer: u64,
        spec: BufferSpec,
    },
    RemoveBuffer {
        session: SessionId,
        buffer: u64,
    },
    Capture {
        session: SessionId,
        buffer: u64,
        done: FrameDone,
    },
    PointerPosition {
        source: SourceInfo,
        timeout: Duration,
        done: PointerDone,
    },
    OpenCursor {
        id: u64,
        image: SessionId,
        source: SourceInfo,
        events: CursorSink,
    },
    CloseCursor(u64),
    Stop,
}

/// Called with the pointer's position over a source, if it is there.
type PointerDone = Box<dyn FnOnce(Option<(i32, i32)>) + Send>;

struct Inner {
    tx: Mutex<mpsc::Sender<Command>>,
    wake: OwnedFd,
    next_id: AtomicU64,
    /// False once the connection is lost (the compositor went away).
    alive: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let _ = self.tx.lock().unwrap().send(Command::Stop);
        let _ = rustix::io::write(&self.wake, &1u64.to_ne_bytes());
        if let Some(thread) = self.thread.lock().unwrap().take() {
            let _ = thread.join();
        }
    }
}

/// A connection to the compositor, shared by everything that captures.
#[derive(Clone)]
pub struct CaptureClient {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for CaptureClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CaptureClient")
    }
}

impl CaptureClient {
    /// Connects to `$WAYLAND_DISPLAY`, or to `socket` if given.
    pub fn connect(socket: Option<&Path>) -> anyhow::Result<Self> {
        let conn = match socket {
            Some(path) => {
                let stream = UnixStream::connect(path)
                    .with_context(|| format!("connecting to {}", path.display()))?;
                Connection::from_socket(stream).context("wrapping the Wayland socket")?
            }
            None => Connection::connect_to_env().context("connecting to the compositor")?,
        };
        let (tx, rx) = mpsc::channel();
        let wake = rustix::event::eventfd(
            0,
            rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
        )
        .context("creating an eventfd")?;
        let thread_wake = wake.try_clone()?;
        let (ready_tx, ready_rx) = mpsc::channel();
        let alive = Arc::new(AtomicBool::new(true));
        let thread_alive = Arc::clone(&alive);
        let thread = std::thread::Builder::new()
            .name("wayland".into())
            .spawn(move || {
                run(conn, rx, thread_wake, ready_tx, &thread_alive);
                thread_alive.store(false, Ordering::Relaxed);
            })?;
        ready_rx
            .recv()
            .context("the Wayland thread died while starting")??;
        Ok(Self {
            inner: Arc::new(Inner {
                tx: Mutex::new(tx),
                wake,
                next_id: AtomicU64::new(1),
                alive,
                thread: Mutex::new(Some(thread)),
            }),
        })
    }

    /// Whether the connection to the compositor still works. A client
    /// whose compositor went away (restarted, crashed) stays dead: make a
    /// new one.
    pub fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::Relaxed)
    }

    fn send(&self, command: Command) {
        let _ = self.inner.tx.lock().unwrap().send(command);
        let _ = rustix::io::write(&self.inner.wake, &1u64.to_ne_bytes());
    }

    /// A fresh id for sessions and buffers.
    pub fn next_id(&self) -> u64 {
        self.inner.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Outputs and windows as limen lists them now.
    pub async fn sources(&self) -> anyhow::Result<Vec<SourceInfo>> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Sources(Box::new(move |s| {
            let _ = tx.send(s);
        })));
        rx.await.context("the Wayland connection is gone")
    }

    /// Opens a capture session of `source`. `events` gets its constraints
    /// (at least once, before any frame can be captured) and its end.
    pub fn open_session(
        &self,
        source: &SourceInfo,
        paint_cursors: bool,
        events: impl FnMut(SessionEvent) + Send + 'static,
    ) -> SessionId {
        let id = self.next_id();
        self.send(Command::OpenSession {
            id,
            source: source.clone(),
            paint_cursors,
            events: Box::new(events),
        });
        id
    }

    /// Like [`Self::open_session`], with the session's id passed to
    /// `events`, so that events of a session that was replaced can be told
    /// apart.
    pub fn open_session_tagged(
        &self,
        source: &SourceInfo,
        paint_cursors: bool,
        mut events: impl FnMut(SessionId, SessionEvent) + Send + 'static,
    ) -> SessionId {
        let id = self.next_id();
        self.send(Command::OpenSession {
            id,
            source: source.clone(),
            paint_cursors,
            events: Box::new(move |e| events(id, e)),
        });
        id
    }

    pub fn close_session(&self, session: SessionId) {
        self.send(Command::CloseSession(session));
    }

    /// Makes a `wl_buffer` for `spec`, known by `buffer` in this session.
    pub fn add_buffer(&self, session: SessionId, buffer: u64, spec: BufferSpec) {
        self.send(Command::AddBuffer {
            session,
            buffer,
            spec,
        });
    }

    pub fn remove_buffer(&self, session: SessionId, buffer: u64) {
        self.send(Command::RemoveBuffer { session, buffer });
    }

    /// Captures the next frame into `buffer`. limen answers at once for the
    /// first frame of a session and after that when the source changed.
    pub fn capture(
        &self,
        session: SessionId,
        buffer: u64,
        done: impl FnOnce(FrameResult) + Send + 'static,
    ) {
        self.send(Command::Capture {
            session,
            buffer,
            done: Box::new(done),
        });
    }

    /// Follows the pointer over `source`: a cursor session, whose image is
    /// captured through the session `.1` (constraints come to `events` as
    /// [`CursorEvent::Image`]; buffers and captures as for any session).
    /// Returns the cursor session's id (for [`Self::close_cursor`]) and the
    /// image session's.
    pub fn open_cursor(
        &self,
        source: &SourceInfo,
        events: impl FnMut(CursorEvent) + Send + 'static,
    ) -> (u64, SessionId) {
        let id = self.next_id();
        let image = self.next_id();
        self.send(Command::OpenCursor {
            id,
            image,
            source: source.clone(),
            events: Arc::new(Mutex::new(Box::new(events))),
        });
        (id, image)
    }

    /// Ends a cursor session and its image's session.
    pub fn close_cursor(&self, id: u64) {
        self.send(Command::CloseCursor(id));
    }

    /// Where the pointer's hot spot is in `source`'s buffer, if it is over
    /// it (a cursor session's `position`), waiting at most `timeout`.
    pub async fn pointer_position(
        &self,
        source: &SourceInfo,
        timeout: Duration,
    ) -> Option<(i32, i32)> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::PointerPosition {
            source: source.clone(),
            timeout,
            done: Box::new(move |p| {
                let _ = tx.send(p);
            }),
        });
        rx.await.ok().flatten()
    }

    /// One frame of `source` through shared memory, as an image.
    pub async fn screenshot(
        &self,
        source: &SourceInfo,
        paint_cursors: bool,
    ) -> anyhow::Result<RgbaImage> {
        let (events_tx, mut events_rx) = futures_channel::mpsc::unbounded();
        let session = self.open_session(source, paint_cursors, move |e| {
            let _ = events_tx.unbounded_send(e);
        });
        let result = self.screenshot_in(session, &mut events_rx).await;
        self.close_session(session);
        result
    }

    async fn screenshot_in(
        &self,
        session: SessionId,
        events: &mut futures_channel::mpsc::UnboundedReceiver<SessionEvent>,
    ) -> anyhow::Result<RgbaImage> {
        use futures_util_lite::next;
        let mut attempts = 0;
        loop {
            let constraints = match next(events).await {
                Some(SessionEvent::Constraints(c)) => c,
                Some(SessionEvent::Stopped) | None => anyhow::bail!("the capture session stopped"),
            };
            let format = PixelFormat::ALL
                .into_iter()
                .find(|f| constraints.shm.contains(f))
                .context("the compositor offers no shm format we know")?;
            let (w, h) = constraints.size;
            anyhow::ensure!(w > 0 && h > 0, "the source has no size");
            let stride = w * 4;
            let size = stride * h;
            let memfd = memfd(size as u64)?;
            let buffer = self.next_id();
            self.add_buffer(
                session,
                buffer,
                BufferSpec {
                    size: (w, h),
                    format,
                    memory: BufferMemory::Shm {
                        fd: memfd.try_clone()?,
                        offset: 0,
                        stride,
                        pool_size: size,
                    },
                },
            );
            let (tx, rx) = oneshot::channel();
            self.capture(session, buffer, move |r| {
                let _ = tx.send(r);
            });
            let result = rx.await.context("the Wayland connection is gone")?;
            self.remove_buffer(session, buffer);
            match result {
                FrameResult::Ready(_) => {
                    let mut data = vec![0u8; size as usize];
                    rustix::io::pread(&memfd, &mut data, 0).context("reading the frame")?;
                    return RgbaImage::from_rows(format, &data, stride as usize, (w, h));
                }
                FrameResult::Failed(FailReason::BufferConstraints) if attempts < 3 => {
                    attempts += 1;
                }
                FrameResult::Failed(reason) => anyhow::bail!("the capture failed: {reason:?}"),
            }
        }
    }
}

/// `StreamExt::next` without futures-util.
mod futures_util_lite {
    use std::{future::poll_fn, pin::Pin};

    use futures_channel::mpsc::UnboundedReceiver;
    use futures_core::Stream;

    pub async fn next<T>(rx: &mut UnboundedReceiver<T>) -> Option<T> {
        poll_fn(|cx| Pin::new(&mut *rx).poll_next(cx)).await
    }
}

pub use futures_util_lite::next;

/// An anonymous file of `size` bytes, for shared memory.
pub fn memfd(size: u64) -> anyhow::Result<OwnedFd> {
    let fd = rustix::fs::memfd_create(
        "victi-portal",
        rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::ALLOW_SEALING,
    )
    .context("memfd_create")?;
    rustix::fs::ftruncate(&fd, size).context("sizing the memfd")?;
    Ok(fd)
}

// The connection's thread.

struct OutputInfo {
    global: u32,
    output: WlOutput,
    name: String,
    position: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
}

struct ToplevelInfo {
    handle: ExtForeignToplevelHandleV1,
    identifier: String,
    title: String,
    app_id: String,
    pending_title: Option<String>,
    pending_app_id: Option<String>,
    closed: bool,
}

enum BufferState {
    /// The dmabuf `create` is under way.
    Pending,
    Ready(WlBuffer),
    Failed,
}

struct Buffer {
    size: (u32, u32),
    state: BufferState,
}

struct Session {
    /// The source, unless the session is a cursor's image (the source is
    /// the cursor session's).
    source: Option<ExtImageCaptureSourceV1>,
    session: ExtImageCopyCaptureSessionV1,
    events: EventSink,
    pending: Constraints,
    buffers: HashMap<u64, Buffer>,
    /// The frame in flight (a key of `State::frames`).
    frame: Option<u64>,
    /// Captures waiting for the frame in flight.
    queued: VecDeque<(u64, FrameDone)>,
    stopped: bool,
}

struct PendingFrame {
    session: SessionId,
    frame: ExtImageCopyCaptureFrameV1,
    info: FrameInfo,
    done: Option<FrameDone>,
}

/// A cursor session followed for a stream (metadata cursor mode).
struct CursorFollow {
    source: ExtImageCaptureSourceV1,
    cursor: ExtImageCopyCaptureCursorSessionV1,
    image: SessionId,
    events: CursorSink,
}

struct CursorWait {
    source: ExtImageCaptureSourceV1,
    cursor: ExtImageCopyCaptureCursorSessionV1,
    deadline: Instant,
    done: Option<PointerDone>,
}

#[derive(Default)]
struct Globals {
    shm: Option<WlShm>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    toplevel_list: Option<ExtForeignToplevelListV1>,
    output_sources: Option<ExtOutputImageCaptureSourceManagerV1>,
    toplevel_sources: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    capture: Option<ExtImageCopyCaptureManagerV1>,
}

struct State {
    qh: QueueHandle<State>,
    _registry: WlRegistry,
    globals: Globals,
    outputs: Vec<OutputInfo>,
    toplevels: Vec<ToplevelInfo>,
    sessions: HashMap<SessionId, Session>,
    frames: HashMap<u64, PendingFrame>,
    cursor_waits: HashMap<u64, CursorWait>,
    cursors: HashMap<u64, CursorFollow>,
    next_key: u64,
}

fn run(
    conn: Connection,
    rx: mpsc::Receiver<Command>,
    wake: OwnedFd,
    ready: mpsc::Sender<anyhow::Result<()>>,
    alive: &AtomicBool,
) {
    let mut queue: EventQueue<State> = conn.new_event_queue();
    let qh = queue.handle();
    let registry = conn.display().get_registry(&qh, ());
    let mut state = State {
        qh,
        _registry: registry,
        globals: Globals::default(),
        outputs: Vec::new(),
        toplevels: Vec::new(),
        sessions: HashMap::new(),
        frames: HashMap::new(),
        cursor_waits: HashMap::new(),
        cursors: HashMap::new(),
        next_key: 1,
    };
    // Globals, then their first events (output names, the toplevels).
    let started = (|| -> anyhow::Result<()> {
        queue.roundtrip(&mut state).context("the first roundtrip")?;
        queue
            .roundtrip(&mut state)
            .context("the second roundtrip")?;
        tracing::debug!(
            outputs = state.outputs.len(),
            toplevels = state.toplevels.len(),
            toplevel_list = state.globals.toplevel_list.is_some(),
            toplevel_sources = state.globals.toplevel_sources.is_some(),
            dmabuf = state.globals.dmabuf.is_some(),
            "connected to the compositor"
        );
        anyhow::ensure!(
            state.globals.capture.is_some(),
            "the compositor has no ext_image_copy_capture_manager_v1"
        );
        anyhow::ensure!(
            state.globals.output_sources.is_some(),
            "the compositor has no ext_output_image_capture_source_manager_v1"
        );
        anyhow::ensure!(state.globals.shm.is_some(), "the compositor has no wl_shm");
        Ok(())
    })();
    let ok = started.is_ok();
    let _ = ready.send(started);
    if !ok {
        return;
    }

    loop {
        while let Ok(command) = rx.try_recv() {
            if matches!(command, Command::Stop) {
                return;
            }
            state.handle(command);
        }
        if let Err(err) = queue.dispatch_pending(&mut state) {
            tracing::error!("Wayland dispatch: {err}");
            break;
        }
        match conn.flush() {
            Ok(()) => {}
            Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(err) => {
                tracing::error!("Wayland connection lost: {err}");
                break;
            }
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let timeout = state.next_deadline().map(|d| {
            let left = d.saturating_duration_since(Instant::now());
            rustix::time::Timespec {
                tv_sec: left.as_secs() as _,
                tv_nsec: left.subsec_nanos() as _,
            }
        });
        let (conn_ready, wake_ready) = {
            let conn_fd = guard.connection_fd();
            let mut fds = [
                rustix::event::PollFd::new(&conn_fd, rustix::event::PollFlags::IN),
                rustix::event::PollFd::new(&wake, rustix::event::PollFlags::IN),
            ];
            match rustix::event::poll(&mut fds, timeout.as_ref()) {
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => {}
                Err(err) => {
                    tracing::error!("poll: {err}");
                    break;
                }
            }
            (!fds[0].revents().is_empty(), !fds[1].revents().is_empty())
        };
        if conn_ready {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => {
                    tracing::error!("Wayland connection lost: {err}");
                    break;
                }
            }
        } else {
            drop(guard);
        }
        if wake_ready {
            let mut buf = [0u8; 8];
            let _ = rustix::io::read(&wake, &mut buf);
        }
        state.expire_waits();
    }
    // The compositor is gone: every session ends.
    alive.store(false, Ordering::Relaxed);
    for (_, mut session) in state.sessions.drain() {
        (session.events)(SessionEvent::Stopped);
        for (_, done) in session.queued.drain(..) {
            done(FrameResult::Failed(FailReason::Stopped));
        }
    }
    for (_, mut frame) in state.frames.drain() {
        if let Some(done) = frame.done.take() {
            done(FrameResult::Failed(FailReason::Stopped));
        }
    }
    for (_, mut wait) in state.cursor_waits.drain() {
        if let Some(done) = wait.done.take() {
            done(None);
        }
    }
    for (_, c) in state.cursors.drain() {
        (c.events.lock().unwrap())(CursorEvent::Leave);
    }
    // Commands sent from now on are dropped with their callbacks, which
    // the senders see as a closed channel.
    while let Ok(command) = rx.recv() {
        if matches!(command, Command::Stop) {
            return;
        }
        match command {
            Command::OpenSession { mut events, .. } => events(SessionEvent::Stopped),
            Command::OpenCursor { events, .. } => {
                (events.lock().unwrap())(CursorEvent::Image(SessionEvent::Stopped))
            }
            _ => {}
        }
    }
}

impl State {
    fn key(&mut self) -> u64 {
        self.next_key += 1;
        self.next_key
    }

    fn sources(&self) -> Vec<SourceInfo> {
        let mut out: Vec<SourceInfo> = self
            .outputs
            .iter()
            .filter(|o| !o.name.is_empty())
            .map(|o| SourceInfo {
                position: o.position,
                size: o.size,
                ..SourceInfo::output(&o.name)
            })
            .collect();
        out.extend(
            self.toplevels
                .iter()
                .filter(|t| !t.closed && !t.identifier.is_empty())
                .map(|t| SourceInfo::window(&t.identifier, &t.app_id, &t.title)),
        );
        out
    }

    fn create_source(&self, source: &SourceInfo) -> Option<ExtImageCaptureSourceV1> {
        match source.kind {
            SourceKind::Output => {
                let output = self.outputs.iter().find(|o| o.name == source.id)?;
                let manager = self.globals.output_sources.as_ref()?;
                Some(manager.create_source(&output.output, &self.qh, ()))
            }
            SourceKind::Window => {
                let toplevel = self
                    .toplevels
                    .iter()
                    .find(|t| !t.closed && t.identifier == source.id)?;
                let manager = self.globals.toplevel_sources.as_ref()?;
                Some(manager.create_source(&toplevel.handle, &self.qh, ()))
            }
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Stop => {}
            Command::Sources(done) => done(self.sources()),
            Command::OpenSession {
                id,
                source,
                paint_cursors,
                mut events,
            } => {
                let Some(capture_source) = self.create_source(&source) else {
                    tracing::warn!("{} cannot be captured (gone?)", source.describe());
                    events(SessionEvent::Stopped);
                    return;
                };
                let options = if paint_cursors {
                    ext_image_copy_capture_manager_v1::Options::PaintCursors
                } else {
                    ext_image_copy_capture_manager_v1::Options::empty()
                };
                let capture = self.globals.capture.as_ref().expect("checked at start");
                let session = capture.create_session(&capture_source, options, &self.qh, id);
                self.sessions.insert(
                    id,
                    Session {
                        source: Some(capture_source),
                        session,
                        events,
                        pending: Constraints::default(),
                        buffers: HashMap::new(),
                        frame: None,
                        queued: VecDeque::new(),
                        stopped: false,
                    },
                );
            }
            Command::CloseSession(id) => {
                if let Some(mut session) = self.sessions.remove(&id) {
                    for (_, done) in session.queued.drain(..) {
                        done(FrameResult::Failed(FailReason::Stopped));
                    }
                    if let Some(key) = session.frame.take()
                        && let Some(mut frame) = self.frames.remove(&key)
                    {
                        frame.frame.destroy();
                        if let Some(done) = frame.done.take() {
                            done(FrameResult::Failed(FailReason::Stopped));
                        }
                    }
                    for (_, buffer) in session.buffers.drain() {
                        if let BufferState::Ready(b) = buffer.state {
                            b.destroy();
                        }
                    }
                    session.session.destroy();
                    if let Some(source) = session.source {
                        source.destroy();
                    }
                }
            }
            Command::AddBuffer {
                session,
                buffer,
                spec,
            } => self.add_buffer(session, buffer, spec),
            Command::RemoveBuffer { session, buffer } => {
                if let Some(s) = self.sessions.get_mut(&session)
                    && let Some(b) = s.buffers.remove(&buffer)
                    && let BufferState::Ready(b) = b.state
                {
                    b.destroy();
                }
            }
            Command::Capture {
                session,
                buffer,
                done,
            } => {
                let Some(s) = self.sessions.get_mut(&session) else {
                    done(FrameResult::Failed(FailReason::Stopped));
                    return;
                };
                if s.stopped {
                    done(FrameResult::Failed(FailReason::Stopped));
                    return;
                }
                s.queued.push_back((buffer, done));
                self.start_frame(session);
            }
            Command::OpenCursor {
                id,
                image,
                source,
                events,
            } => {
                let (Some(capture), Some(pointer)) =
                    (self.globals.capture.clone(), self.globals.pointer.clone())
                else {
                    (events.lock().unwrap())(CursorEvent::Image(SessionEvent::Stopped));
                    return;
                };
                let Some(capture_source) = self.create_source(&source) else {
                    (events.lock().unwrap())(CursorEvent::Image(SessionEvent::Stopped));
                    return;
                };
                let cursor =
                    capture.create_pointer_cursor_session(&capture_source, &pointer, &self.qh, id);
                let session = cursor.get_capture_session(&self.qh, image);
                let image_events = Arc::clone(&events);
                self.sessions.insert(
                    image,
                    Session {
                        source: None,
                        session,
                        events: Box::new(move |e| {
                            (image_events.lock().unwrap())(CursorEvent::Image(e))
                        }),
                        pending: Constraints::default(),
                        buffers: HashMap::new(),
                        frame: None,
                        queued: VecDeque::new(),
                        stopped: false,
                    },
                );
                self.cursors.insert(
                    id,
                    CursorFollow {
                        source: capture_source,
                        cursor,
                        image,
                        events,
                    },
                );
            }
            Command::CloseCursor(id) => {
                if let Some(c) = self.cursors.remove(&id) {
                    self.handle(Command::CloseSession(c.image));
                    c.cursor.destroy();
                    c.source.destroy();
                }
            }
            Command::PointerPosition {
                source,
                timeout,
                done,
            } => {
                let (Some(capture), Some(pointer)) =
                    (self.globals.capture.clone(), self.globals.pointer.clone())
                else {
                    done(None);
                    return;
                };
                let Some(capture_source) = self.create_source(&source) else {
                    done(None);
                    return;
                };
                let key = self.key();
                let cursor =
                    capture.create_pointer_cursor_session(&capture_source, &pointer, &self.qh, key);
                self.cursor_waits.insert(
                    key,
                    CursorWait {
                        source: capture_source,
                        cursor,
                        deadline: Instant::now() + timeout,
                        done: Some(done),
                    },
                );
            }
        }
    }

    fn add_buffer(&mut self, session: SessionId, id: u64, spec: BufferSpec) {
        let qh = self.qh.clone();
        let Some(s) = self.sessions.get_mut(&session) else {
            return;
        };
        let (w, h) = spec.size;
        let state = match spec.memory {
            BufferMemory::Shm {
                fd,
                offset,
                stride,
                pool_size,
            } => {
                let shm = self.globals.shm.as_ref().expect("checked at start");
                let pool = shm.create_pool(fd.as_fd(), pool_size as i32, &qh, ());
                let format = match wl_shm::Format::try_from(spec.format.wl_shm()) {
                    Ok(f) => f,
                    Err(()) => {
                        pool.destroy();
                        s.buffers.insert(
                            id,
                            Buffer {
                                size: spec.size,
                                state: BufferState::Failed,
                            },
                        );
                        return;
                    }
                };
                let buffer = pool.create_buffer(
                    offset as i32,
                    w as i32,
                    h as i32,
                    stride as i32,
                    format,
                    &qh,
                    (),
                );
                pool.destroy();
                BufferState::Ready(buffer)
            }
            BufferMemory::Dmabuf { modifier, planes } => match &self.globals.dmabuf {
                None => BufferState::Failed,
                Some(dmabuf) => {
                    let params = dmabuf.create_params(&qh, (session, id));
                    for (i, plane) in planes.iter().enumerate() {
                        params.add(
                            plane.fd.as_fd(),
                            i as u32,
                            plane.offset,
                            plane.stride,
                            (modifier >> 32) as u32,
                            (modifier & 0xffff_ffff) as u32,
                        );
                    }
                    params.create(
                        w as i32,
                        h as i32,
                        spec.format.drm(),
                        zwp_linux_buffer_params_v1::Flags::empty(),
                    );
                    BufferState::Pending
                }
            },
        };
        s.buffers.insert(
            id,
            Buffer {
                size: spec.size,
                state,
            },
        );
    }

    /// Starts the next queued capture of `session` if none is in flight.
    fn start_frame(&mut self, id: SessionId) {
        let key = self.key();
        let qh = self.qh.clone();
        let Some(s) = self.sessions.get_mut(&id) else {
            return;
        };
        if s.frame.is_some() {
            return;
        }
        while let Some((buffer, done)) = s.queued.pop_front() {
            let Some(b) = s.buffers.get(&buffer) else {
                done(FrameResult::Failed(FailReason::BufferRejected));
                continue;
            };
            match &b.state {
                BufferState::Pending => {
                    // Wait for `created`.
                    s.queued.push_front((buffer, done));
                    return;
                }
                BufferState::Failed => {
                    done(FrameResult::Failed(FailReason::BufferRejected));
                    continue;
                }
                BufferState::Ready(wl) => {
                    let frame = s.session.create_frame(&qh, key);
                    frame.attach_buffer(wl);
                    frame.damage_buffer(0, 0, b.size.0 as i32, b.size.1 as i32);
                    frame.capture();
                    s.frame = Some(key);
                    self.frames.insert(
                        key,
                        PendingFrame {
                            session: id,
                            frame,
                            info: FrameInfo::default(),
                            done: Some(done),
                        },
                    );
                    return;
                }
            }
        }
    }

    fn finish_frame(&mut self, key: u64, result: FrameResult) {
        let Some(mut frame) = self.frames.remove(&key) else {
            return;
        };
        frame.frame.destroy();
        if let Some(done) = frame.done.take() {
            done(result);
        }
        if let Some(s) = self.sessions.get_mut(&frame.session) {
            if s.frame == Some(key) {
                s.frame = None;
            }
            self.start_frame(frame.session);
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.cursor_waits.values().map(|w| w.deadline).min()
    }

    fn expire_waits(&mut self) {
        let now = Instant::now();
        let expired: Vec<u64> = self
            .cursor_waits
            .iter()
            .filter(|(_, w)| w.deadline <= now)
            .map(|(k, _)| *k)
            .collect();
        for key in expired {
            self.finish_cursor(key, None);
        }
    }

    fn finish_cursor(&mut self, key: u64, position: Option<(i32, i32)>) {
        if let Some(mut wait) = self.cursor_waits.remove(&key) {
            wait.cursor.destroy();
            wait.source.destroy();
            if let Some(done) = wait.done.take() {
                done(position);
            }
        }
    }
}

// Dispatch.

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                let g = &mut state.globals;
                tracing::trace!(interface, version, "global");
                match interface.as_str() {
                    "wl_shm" => g.shm = Some(registry.bind(name, 1, qh, ())),
                    "zwp_linux_dmabuf_v1" if version >= 3 => {
                        g.dmabuf = Some(registry.bind(name, 3, qh, ()))
                    }
                    "wl_seat" if g.seat.is_none() => {
                        g.seat = Some(registry.bind(name, version.min(5), qh, ()))
                    }
                    "wl_output" if version >= 4 => {
                        let output = registry.bind(name, 4, qh, name);
                        state.outputs.push(OutputInfo {
                            global: name,
                            output,
                            name: String::new(),
                            position: None,
                            size: None,
                        });
                    }
                    "ext_foreign_toplevel_list_v1" => {
                        g.toplevel_list = Some(registry.bind(name, 1, qh, ()))
                    }
                    "ext_output_image_capture_source_manager_v1" => {
                        g.output_sources = Some(registry.bind(name, 1, qh, ()))
                    }
                    "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                        g.toplevel_sources = Some(registry.bind(name, 1, qh, ()))
                    }
                    "ext_image_copy_capture_manager_v1" => {
                        g.capture = Some(registry.bind(name, 1, qh, ()))
                    }
                    _ => {}
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(i) = state.outputs.iter().position(|o| o.global == name) {
                    let output = state.outputs.remove(i);
                    output.output.release();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = state.outputs.iter_mut().find(|o| o.global == *global) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => output.name = name,
            wl_output::Event::Geometry { x, y, .. } => output.position = Some((x, y)),
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => output.size = Some((width, height)),
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
            && caps.contains(wl_seat::Capability::Pointer)
            && state.globals.pointer.is_none()
        {
            state.globals.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            state.toplevels.push(ToplevelInfo {
                handle: toplevel,
                identifier: String::new(),
                title: String::new(),
                app_id: String::new(),
                pending_title: None,
                pending_app_id: None,
                closed: false,
            });
        }
    }

    event_created_child!(State, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(i) = state.toplevels.iter().position(|t| &t.handle == handle) else {
            return;
        };
        let t = &mut state.toplevels[i];
        match event {
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                t.identifier = identifier
            }
            ext_foreign_toplevel_handle_v1::Event::Title { title } => t.pending_title = Some(title),
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                t.pending_app_id = Some(app_id)
            }
            ext_foreign_toplevel_handle_v1::Event::Done => {
                if let Some(title) = t.pending_title.take() {
                    t.title = title;
                }
                if let Some(app_id) = t.pending_app_id.take() {
                    t.app_id = app_id;
                }
            }
            ext_foreign_toplevel_handle_v1::Event::Closed => {
                t.closed = true;
                let t = state.toplevels.remove(i);
                t.handle.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, SessionId> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        id: &SessionId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(s) = state.sessions.get_mut(id) else {
            return;
        };
        use ext_image_copy_capture_session_v1::Event;
        match event {
            Event::BufferSize { width, height } => s.pending.size = (width, height),
            Event::ShmFormat {
                format: WEnum::Value(format),
            } => {
                if let Some(f) = PixelFormat::from_wl_shm(format as u32)
                    && !s.pending.shm.contains(&f)
                {
                    s.pending.shm.push(f);
                }
            }
            Event::ShmFormat {
                format: WEnum::Unknown(value),
            } => {
                if let Some(f) = PixelFormat::from_wl_shm(value)
                    && !s.pending.shm.contains(&f)
                {
                    s.pending.shm.push(f);
                }
            }
            Event::DmabufDevice { device } => {
                if device.len() >= 8 {
                    s.pending.dmabuf_device =
                        Some(u64::from_ne_bytes(device[..8].try_into().unwrap()));
                }
            }
            Event::DmabufFormat { format, modifiers } => {
                if let Some(f) = PixelFormat::from_drm(format) {
                    let list: Vec<u64> = modifiers
                        .as_chunks::<8>()
                        .0
                        .iter()
                        .map(|c| u64::from_ne_bytes(*c))
                        .collect();
                    s.pending.dmabuf.push((f, list));
                }
            }
            Event::Done => {
                let constraints = std::mem::take(&mut s.pending);
                tracing::debug!(session = id, ?constraints, "buffer constraints");
                (s.events)(SessionEvent::Constraints(constraints));
            }
            Event::Stopped => {
                s.stopped = true;
                (s.events)(SessionEvent::Stopped);
                for (_, done) in s.queued.drain(..) {
                    done(FrameResult::Failed(FailReason::Stopped));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, u64> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        key: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_frame_v1::Event;
        let Some(frame) = state.frames.get_mut(key) else {
            return;
        };
        match event {
            Event::Transform { transform } => {
                frame.info.transform = match transform {
                    WEnum::Value(t) => t as u32,
                    WEnum::Unknown(v) => v,
                }
            }
            Event::Damage {
                x,
                y,
                width,
                height,
            } => frame.info.damage.push([x, y, width, height]),
            Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                let secs = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                frame.info.presentation_ns = Some(secs * 1_000_000_000 + u64::from(tv_nsec));
            }
            Event::Ready => {
                let info = std::mem::take(&mut frame.info);
                state.finish_frame(*key, FrameResult::Ready(info));
            }
            Event::Failed { reason } => {
                use ext_image_copy_capture_frame_v1::FailureReason;
                let reason = match reason {
                    WEnum::Value(FailureReason::BufferConstraints) => FailReason::BufferConstraints,
                    WEnum::Value(FailureReason::Stopped) => FailReason::Stopped,
                    _ => FailReason::Unknown,
                };
                state.finish_frame(*key, FrameResult::Failed(reason));
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, u64> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureCursorSessionV1,
        event: ext_image_copy_capture_cursor_session_v1::Event,
        key: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_cursor_session_v1::Event;
        if state.cursor_waits.contains_key(key) {
            if let Event::Position { x, y } = event {
                state.finish_cursor(*key, Some((x, y)));
            }
            return;
        }
        let Some(c) = state.cursors.get(key) else {
            return;
        };
        let e = match event {
            Event::Enter => CursorEvent::Enter,
            Event::Leave => CursorEvent::Leave,
            Event::Position { x, y } => CursorEvent::Position(x, y),
            Event::Hotspot { x, y } => CursorEvent::Hotspot(x, y),
            _ => return,
        };
        (c.events.lock().unwrap())(e);
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, (SessionId, u64)> for State {
    fn event(
        state: &mut Self,
        params: &ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        (session, id): &(SessionId, u64),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let new_state = match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => BufferState::Ready(buffer),
            zwp_linux_buffer_params_v1::Event::Failed => {
                tracing::warn!(session, buffer = id, "the compositor rejected a dmabuf");
                BufferState::Failed
            }
            _ => return,
        };
        params.destroy();
        match state
            .sessions
            .get_mut(session)
            .and_then(|s| s.buffers.get_mut(id))
        {
            Some(b) => b.state = new_state,
            None => {
                if let BufferState::Ready(b) = new_state {
                    b.destroy();
                }
            }
        }
        state.start_frame(*session);
    }

    event_created_child!(State, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, ()),
    ]);
}

/// Requests only, or events we do not need.
macro_rules! ignore_events {
    ($($ty:ty => $event:ty),* $(,)?) => {
        $(
            impl Dispatch<$ty, ()> for State {
                fn event(
                    _: &mut Self,
                    _: &$ty,
                    _: $event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                }
            }
        )*
    };
}

ignore_events!(
    WlShm => wl_shm::Event,
    WlShmPool => wl_shm_pool::Event,
    WlBuffer => wl_buffer::Event,
    WlPointer => wl_pointer::Event,
    ZwpLinuxDmabufV1 => zwp_linux_dmabuf_v1::Event,
    ExtImageCaptureSourceV1 => ext_image_capture_source_v1::Event,
    ExtOutputImageCaptureSourceManagerV1 => ext_output_image_capture_source_manager_v1::Event,
    ExtForeignToplevelImageCaptureSourceManagerV1 =>
        ext_foreign_toplevel_image_capture_source_manager_v1::Event,
    ExtImageCopyCaptureManagerV1 => ext_image_copy_capture_manager_v1::Event,
);
