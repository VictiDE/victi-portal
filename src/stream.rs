//! PipeWire streams: one producer stream per shared source.
//!
//! Each stream is a driver (`PW_STREAM_FLAG_DRIVER`): frames come when limen
//! has a new one, not on a clock. The stream allocates its own buffers
//! (`PW_STREAM_FLAG_ALLOC_BUFFERS`): dmabufs from GBM on the device the
//! capture session names, or memfds. Each buffer is also a `wl_buffer` of
//! the capture session, so limen copies the frame straight into the memory
//! the consumer reads: no copy in this process.
//!
//! The loop of a stream: while it is streaming, dequeue a free buffer, ask
//! limen to capture into it (the first frame comes at once, the next ones
//! when the source changed), and on `ready` fill in the chunk, the header
//! (presentation time, sequence) and damage metadata and queue it. The
//! next capture is asked for at once, so the frame after it is the
//! source's next changed frame: every frame a changing output renders is
//! captured. Whether a frame goes is decided on its presentation time
//! ([`Pacer`]: no more than the stream's frame rate); one that comes too
//! soon is held back, replaced by the next frame (which then carries both
//! damages), and sent all the same if no newer frame follows in two
//! intervals, so the consumer never keeps an old picture of a source that
//! stopped changing. The negotiation is `negotiate::Negotiator`; see there
//! for how formats and modifiers are agreed on.
//!
//! PipeWire objects live on their own thread with its main loop. Other
//! threads talk to it through a `pipewire::channel`.

use std::{
    cell::RefCell,
    collections::HashMap,
    os::fd::{AsRawFd, OwnedFd},
    rc::Rc,
    sync::{Arc, Condvar, Mutex, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::Context;
use futures_channel::oneshot;
use libspa_sys as spa_sys;
use pipewire::{
    self as pw,
    context::ContextRc,
    core::CoreRc,
    main_loop::MainLoopRc,
    properties::properties,
    spa::utils::Direction,
    stream::{Stream, StreamFlags, StreamListener, StreamRc, StreamState},
};
use pipewire_sys as pw_sys;

use crate::{
    alloc::{Allocated, DmabufAllocator},
    capture::{
        BufferMemory, BufferSpec, CaptureClient, CursorEvent, FailReason, FrameInfo, FrameResult,
        SessionEvent, SessionId, memfd,
    },
    negotiate::{Constraints, Negotiator, Step, dmabuf_plan, shm_plan},
    pacing::Pacer,
    pods,
    source::SourceInfo,
};

/// How long to wait for new constraints after a frame failed with
/// `buffer_constraints` before opening a new session.
const CONSTRAINTS_WAIT: Duration = Duration::from_millis(500);

/// How often a stream's pacing is logged (at debug level).
const STATS_EVERY: Duration = Duration::from_secs(5);

/// What `Start` reports for a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamStarted {
    pub node_id: u32,
    pub size: (u32, u32),
}

/// Settings every stream shares.
#[derive(Debug, Clone, Copy)]
pub struct StreamSettings {
    pub max_fps: u32,
    /// Offer dmabufs where the compositor and GBM can.
    pub dmabuf: bool,
}

/// Asks for a stream of `source`.
pub struct StreamRequest {
    /// The compositor connection the stream captures through.
    pub capture: CaptureClient,
    pub source: SourceInfo,
    pub paint_cursors: bool,
    /// The pointer as metadata (`SPA_META_Cursor`): cursor mode 4.
    pub cursor_meta: bool,
    /// Answered once the stream has a node id (or failed).
    pub started: oneshot::Sender<Result<StreamStarted, String>>,
    /// Called when the stream ends without being asked to (the source went
    /// away, PipeWire failed).
    pub closed: Box<dyn FnOnce() + Send>,
}

enum Command {
    Start(u64, StreamRequest),
    Stop(u64),
    Session {
        stream: u64,
        session: SessionId,
        event: SessionEvent,
    },
    Frame {
        stream: u64,
        session: SessionId,
        buffer: u64,
        result: FrameResult,
    },
    Cursor {
        stream: u64,
        event: CursorEvent,
    },
    CursorFrame {
        stream: u64,
        result: FrameResult,
    },
    Kick,
    Quit,
}

struct ThreadGuard {
    tx: pw::channel::Sender<Command>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for ThreadGuard {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Quit);
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

/// The PipeWire side; cheap to clone.
#[derive(Clone)]
pub struct PipeWire {
    tx: pw::channel::Sender<Command>,
    /// False once the daemon is gone (it stopped or restarted): every
    /// stream has ended then, and a new `PipeWire` must be started.
    alive: Arc<std::sync::atomic::AtomicBool>,
    _guard: Arc<ThreadGuard>,
}

impl std::fmt::Debug for PipeWire {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PipeWire")
    }
}

impl PipeWire {
    /// Connects to the PipeWire daemon (`PIPEWIRE_REMOTE`, else the
    /// default socket in `PIPEWIRE_RUNTIME_DIR` or `XDG_RUNTIME_DIR`).
    pub fn start(settings: StreamSettings) -> anyhow::Result<Self> {
        let (tx, rx) = pw::channel::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread_tx = tx.clone();
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let thread_alive = Arc::clone(&alive);
        let thread = std::thread::Builder::new()
            .name("pipewire".into())
            .spawn(move || run(rx, thread_tx, settings, ready_tx, thread_alive))?;
        ready_rx
            .recv()
            .context("the PipeWire thread died while starting")?
            .map_err(|e| anyhow::anyhow!("connecting to PipeWire: {e}"))?;
        Ok(Self {
            tx: tx.clone(),
            alive,
            _guard: Arc::new(ThreadGuard {
                tx,
                thread: Mutex::new(Some(thread)),
            }),
        })
    }

    /// Whether the daemon is still there.
    pub fn is_alive(&self) -> bool {
        self.alive.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Starts a stream; returns its id for [`Self::stop_stream`].
    pub fn start_stream(&self, request: StreamRequest) -> u64 {
        // Unique in the process, so that an id of a connection that died is
        // never one of the next connection's streams.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = self.tx.send(Command::Start(id, request));
        id
    }

    pub fn stop_stream(&self, id: u64) {
        let _ = self.tx.send(Command::Stop(id));
    }
}

/// The time to wake at and whether to stop, with the condition to wait on.
type TickerState = Arc<(Mutex<(Option<Instant>, bool)>, Condvar)>;

/// Wakes the PipeWire loop at a time: frame pacing and retries.
struct Ticker {
    shared: TickerState,
    thread: Option<JoinHandle<()>>,
}

impl Ticker {
    fn new(tx: pw::channel::Sender<Command>) -> Self {
        let shared = Arc::new((Mutex::new((None::<Instant>, false)), Condvar::new()));
        let s = Arc::clone(&shared);
        let thread = std::thread::spawn(move || {
            let (lock, cvar) = &*s;
            let mut guard = lock.lock().unwrap();
            loop {
                if guard.1 {
                    return;
                }
                match guard.0 {
                    None => guard = cvar.wait(guard).unwrap(),
                    Some(at) => {
                        let now = Instant::now();
                        if at <= now {
                            guard.0 = None;
                            let _ = tx.send(Command::Kick);
                        } else {
                            guard = cvar.wait_timeout(guard, at - now).unwrap().0;
                        }
                    }
                }
            }
        });
        Self {
            shared,
            thread: Some(thread),
        }
    }

    fn at(&self, when: Instant) {
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap();
        if guard.0.is_none_or(|t| when < t) {
            guard.0 = Some(when);
            cvar.notify_one();
        }
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        lock.lock().unwrap().1 = true;
        cvar.notify_one();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// One PipeWire buffer, which is also a `wl_buffer` of the session.
struct Slot {
    fds: Vec<OwnedFd>,
    bo: Option<Allocated>,
    size: (u32, u32),
    format: crate::format::PixelFormat,
    /// Shared memory: row stride and size.
    shm: Option<(u32, u32)>,
}

impl Slot {
    /// The buffer again, for a new capture session.
    fn spec(&self) -> std::io::Result<BufferSpec> {
        let memory = match (&self.bo, self.shm) {
            (Some(bo), _) => BufferMemory::Dmabuf {
                modifier: bo.modifier,
                planes: bo
                    .planes
                    .iter()
                    .map(|p| {
                        Ok(crate::capture::Plane {
                            fd: p.fd.try_clone()?,
                            offset: p.offset,
                            stride: p.stride,
                        })
                    })
                    .collect::<std::io::Result<_>>()?,
            },
            (None, Some((stride, size))) => BufferMemory::Shm {
                fd: self.fds[0].try_clone()?,
                offset: 0,
                stride,
                pool_size: size,
            },
            (None, None) => return Err(std::io::Error::other("an empty slot")),
        };
        Ok(BufferSpec {
            size: self.size,
            format: self.format,
            memory,
        })
    }
}

/// The pointer, for the cursor meta.
struct CursorMeta {
    /// The cursor session and its image's session.
    id: u64,
    image: SessionId,
    visible: bool,
    /// The hotspot in the source's pixels, and in the image.
    position: (i32, i32),
    hotspot: (i32, i32),
    /// The image: size and premultiplied RGBA.
    bitmap: Option<((u32, u32), Vec<u8>)>,
    /// The image's shared memory: buffer id, memfd, size, stride, format.
    buffer: Option<CursorBuffer>,
    capturing: bool,
    /// Changed since a buffer last carried it.
    dirty: bool,
    last_sent: Option<Instant>,
}

/// A captured frame that came too soon after the last one that went.
struct HeldFrame {
    slot: u64,
    raw: *mut pw_sys::pw_buffer,
    info: FrameInfo,
    pts: u64,
    /// When it goes if no newer frame came (monotonic nanoseconds).
    rescue_at: u64,
}

/// What a stream did since its pacing was last logged.
struct Stats {
    since: Instant,
    sent: u32,
    latency_sum: u64,
    latency_max: u64,
    /// Frames that came too soon and were replaced by a newer one.
    replaced: u32,
    /// Frames that came too soon and went late, no newer one following.
    rescued: u32,
}

impl Stats {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            sent: 0,
            latency_sum: 0,
            latency_max: 0,
            replaced: 0,
            rescued: 0,
        }
    }

    /// A frame went `latency` nanoseconds after it was presented; logs and
    /// starts again every [`STATS_EVERY`].
    fn sent(&mut self, stream: u64, latency: u64) {
        self.sent += 1;
        self.latency_sum += latency;
        self.latency_max = self.latency_max.max(latency);
        let elapsed = self.since.elapsed();
        if elapsed >= STATS_EVERY {
            tracing::debug!(
                stream,
                fps = format_args!("{:.1}", f64::from(self.sent) / elapsed.as_secs_f64()),
                latency_ms = format_args!(
                    "{:.1}",
                    self.latency_sum as f64 / f64::from(self.sent) / 1e6
                ),
                latency_max_ms = format_args!("{:.1}", self.latency_max as f64 / 1e6),
                replaced = self.replaced,
                rescued = self.rescued,
                "pacing (latency: presented to queued)"
            );
            *self = Self::new();
        }
    }
}

struct CursorBuffer {
    id: u64,
    fd: OwnedFd,
    size: (u32, u32),
    stride: u32,
    format: crate::format::PixelFormat,
}

struct StreamData {
    capture: CaptureClient,
    cursor: Option<CursorMeta>,
    session: SessionId,
    paint_cursors: bool,
    /// A format was agreed on before (the next one needs a new session).
    negotiated: bool,
    /// limen failed a frame with `buffer_constraints` at this time and
    /// new constraints have not come yet.
    awaiting_constraints: Option<Instant>,
    source: SourceInfo,
    negotiator: Option<Negotiator>,
    allocator: Option<Rc<DmabufAllocator>>,
    step: Option<Step>,
    slots: HashMap<u64, Slot>,
    next_slot: u64,
    /// The buffer limen is copying into.
    in_flight: Option<(u64, *mut pw_sys::pw_buffer)>,
    /// A frame that came too soon, waiting to be replaced or rescued.
    held: Option<HeldFrame>,
    /// A dequeued buffer for the next capture (a replaced frame's).
    spare: Option<(u64, *mut pw_sys::pw_buffer)>,
    streaming: bool,
    seq: u64,
    /// When frames may go: the stream's rate.
    pacer: Pacer,
    stats: Stats,
    started: Option<oneshot::Sender<Result<StreamStarted, String>>>,
    closed: Option<Box<dyn FnOnce() + Send>>,
}

type UserData = (Rc<Ctx>, u64);

struct Entry {
    data: RefCell<StreamData>,
    stream: RefCell<Option<StreamRc>>,
    listener: RefCell<Option<StreamListener<UserData>>>,
}

struct Ctx {
    core: CoreRc,
    tx: pw::channel::Sender<Command>,
    ticker: Ticker,
    settings: StreamSettings,
    allocators: RefCell<HashMap<u64, Option<Rc<DmabufAllocator>>>>,
    streams: RefCell<HashMap<u64, Rc<Entry>>>,
}

fn run(
    rx: pw::channel::Receiver<Command>,
    tx: pw::channel::Sender<Command>,
    settings: StreamSettings,
    ready: mpsc::Sender<Result<(), String>>,
    alive: Arc<std::sync::atomic::AtomicBool>,
) {
    pw::init();
    let started = (|| -> Result<(MainLoopRc, ContextRc, CoreRc), pw::Error> {
        let mainloop = MainLoopRc::new(None)?;
        let context = ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(None)?;
        Ok((mainloop, context, core))
    })();
    let (mainloop, _context, core) = match started {
        Ok(parts) => parts,
        Err(err) => {
            alive.store(false, std::sync::atomic::Ordering::Relaxed);
            let _ = ready.send(Err(err.to_string()));
            return;
        }
    };
    let ml = mainloop.downgrade();
    let _core_listener = core
        .add_listener_local()
        .error(move |id, seq, res, message| {
            tracing::error!(id, seq, res, "PipeWire error: {message}");
            if id == pw::core::PW_ID_CORE
                && res == -libc::EPIPE
                && let Some(ml) = ml.upgrade()
            {
                ml.quit();
            }
        })
        .register();
    let ctx = Rc::new(Ctx {
        core,
        tx: tx.clone(),
        ticker: Ticker::new(tx),
        settings,
        allocators: RefCell::new(HashMap::new()),
        streams: RefCell::new(HashMap::new()),
    });
    let _ = ready.send(Ok(()));
    let ml = mainloop.downgrade();
    let handler = Rc::clone(&ctx);
    let _attached = rx.attach(mainloop.loop_(), move |command| {
        if matches!(command, Command::Quit) {
            if let Some(ml) = ml.upgrade() {
                ml.quit();
            }
            return;
        }
        handler.handle(command);
    });
    mainloop.run();
    // Asked to quit, or the daemon went away: either way every stream ends,
    // and the sessions hear of it.
    alive.store(false, std::sync::atomic::Ordering::Relaxed);
    let ids: Vec<u64> = ctx.streams.borrow().keys().copied().collect();
    for id in ids {
        ctx.close(id, true);
    }
}

impl Ctx {
    fn entry(&self, id: u64) -> Option<Rc<Entry>> {
        self.streams.borrow().get(&id).cloned()
    }

    fn handle(self: &Rc<Self>, command: Command) {
        match command {
            Command::Quit => {}
            Command::Start(id, request) => {
                let session = Self::open_session(
                    &self.tx,
                    &request.capture,
                    id,
                    &request.source,
                    request.paint_cursors,
                );
                let cursor = request.cursor_meta.then(|| {
                    let tx = self.tx.clone();
                    let (cursor_id, image) =
                        request.capture.open_cursor(&request.source, move |event| {
                            let _ = tx.send(Command::Cursor { stream: id, event });
                        });
                    CursorMeta {
                        id: cursor_id,
                        image,
                        visible: false,
                        position: (0, 0),
                        hotspot: (0, 0),
                        bitmap: None,
                        buffer: None,
                        capturing: false,
                        dirty: true,
                        last_sent: None,
                    }
                });
                let entry = Entry {
                    data: RefCell::new(StreamData {
                        capture: request.capture,
                        cursor,
                        session,
                        paint_cursors: request.paint_cursors,
                        negotiated: false,
                        awaiting_constraints: None,
                        source: request.source,
                        negotiator: None,
                        allocator: None,
                        step: None,
                        slots: HashMap::new(),
                        next_slot: 1,
                        in_flight: None,
                        held: None,
                        spare: None,
                        streaming: false,
                        seq: 0,
                        pacer: Pacer::new(f64::from(self.settings.max_fps)),
                        stats: Stats::new(),
                        started: Some(request.started),
                        closed: Some(request.closed),
                    }),
                    stream: RefCell::new(None),
                    listener: RefCell::new(None),
                };
                self.streams.borrow_mut().insert(id, Rc::new(entry));
            }
            Command::Stop(id) => self.close(id, false),
            Command::Session {
                stream,
                session,
                event,
            } => {
                let current = self
                    .entry(stream)
                    .is_some_and(|e| e.data.borrow().session == session);
                if !current {
                    // A session this stream replaced.
                    return;
                }
                match event {
                    SessionEvent::Stopped => {
                        tracing::info!(stream, "the capture session stopped");
                        self.close(stream, true);
                    }
                    SessionEvent::Constraints(constraints) => self.constraints(stream, constraints),
                }
            }
            Command::Frame {
                stream,
                session,
                buffer,
                result,
            } => self.frame(stream, session, buffer, result),
            Command::Cursor { stream, event } => self.cursor_event(stream, event),
            Command::CursorFrame { stream, result } => self.cursor_frame(stream, result),
            Command::Kick => {
                let ids: Vec<u64> = self.streams.borrow().keys().copied().collect();
                for id in ids {
                    self.kick(id);
                    self.kick_cursor(id);
                }
            }
        }
    }

    /// Opens a capture session whose events come back as commands.
    fn open_session(
        tx: &pw::channel::Sender<Command>,
        capture: &CaptureClient,
        stream: u64,
        source: &SourceInfo,
        paint_cursors: bool,
    ) -> SessionId {
        let tx = tx.clone();
        capture.open_session_tagged(source, paint_cursors, move |session, event| {
            let _ = tx.send(Command::Session {
                stream,
                session,
                event,
            });
        })
    }

    fn allocator(&self, dev: u64) -> Option<Rc<DmabufAllocator>> {
        self.allocators
            .borrow_mut()
            .entry(dev)
            .or_insert_with(|| match DmabufAllocator::open(dev) {
                Ok(a) => {
                    tracing::info!(path = %a.path.display(), "allocating dmabufs with GBM");
                    Some(Rc::new(a))
                }
                Err(err) => {
                    tracing::warn!("no dmabufs, shared memory only: {err:#}");
                    None
                }
            })
            .clone()
    }

    fn constraints(self: &Rc<Self>, id: u64, constraints: Constraints) {
        let Some(entry) = self.entry(id) else {
            return;
        };
        if entry.stream.borrow().is_none() {
            if let Err(err) = self.create_stream(id, &entry, constraints) {
                tracing::error!("creating a PipeWire stream: {err:#}");
                self.close(id, true);
            }
            return;
        }
        let changed = {
            let mut d = entry.data.borrow_mut();
            d.awaiting_constraints = None;
            let allocator = if self.settings.dmabuf {
                constraints
                    .dmabuf_device
                    .and_then(|dev| self.allocator(dev))
            } else {
                None
            };
            d.allocator = allocator;
            match d.negotiator.as_mut() {
                Some(n) => n.set_constraints(constraints),
                None => false,
            }
        };
        if changed {
            tracing::info!(stream = id, "new buffer constraints: renegotiating");
            self.announce_formats(&entry);
        }
    }

    fn create_stream(
        self: &Rc<Self>,
        id: u64,
        entry: &Rc<Entry>,
        constraints: Constraints,
    ) -> anyhow::Result<()> {
        let allocator = if self.settings.dmabuf {
            constraints
                .dmabuf_device
                .and_then(|dev| self.allocator(dev))
        } else {
            None
        };
        let negotiator = Negotiator::new(constraints, allocator.is_some());
        let description = entry.data.borrow().source.describe();
        let stream = StreamRc::new(
            self.core.clone(),
            "victi-portal",
            properties! {
                *pw::keys::MEDIA_CLASS => "Video/Source",
                *pw::keys::MEDIA_TYPE => "Video",
                *pw::keys::MEDIA_CATEGORY => "Capture",
                *pw::keys::MEDIA_ROLE => "Screen",
                *pw::keys::NODE_NAME => "victi-portal",
                *pw::keys::NODE_DESCRIPTION => description.as_str(),
            },
        )
        .context("creating the stream")?;
        let listener = stream
            .add_local_listener_with_user_data((Rc::clone(self), id))
            .state_changed(|stream, (ctx, id), _old, new| ctx.state_changed(*id, stream, new))
            .param_changed(|stream, (ctx, id), param, pod| {
                ctx.param_changed(*id, stream, param, pod)
            })
            .add_buffer(|_, (ctx, id), buffer| ctx.add_buffer(*id, buffer))
            .remove_buffer(|_, (ctx, id), buffer| ctx.remove_buffer(*id, buffer))
            .process(|_, (ctx, id)| ctx.kick(*id))
            .register()
            .context("registering the stream listener")?;
        let offers = negotiator.offers();
        let size = negotiator.size();
        {
            let mut d = entry.data.borrow_mut();
            d.negotiator = Some(negotiator);
            d.allocator = allocator;
        }
        let bytes: Vec<Vec<u8>> = offers
            .iter()
            .map(|o| pods::enum_format(o, size, self.settings.max_fps))
            .collect();
        let mut params: Vec<&libspa::pod::Pod> = bytes.iter().map(|b| pods::as_pod(b)).collect();
        tracing::info!(stream = id, ?offers, ?size, "offering formats");
        *entry.listener.borrow_mut() = Some(listener);
        *entry.stream.borrow_mut() = Some(stream.clone());
        stream
            .connect(
                Direction::Output,
                None,
                StreamFlags::DRIVER | StreamFlags::ALLOC_BUFFERS,
                &mut params,
            )
            .context("connecting the stream")?;
        Ok(())
    }

    /// Offers the negotiator's formats (again).
    fn announce_formats(&self, entry: &Entry) {
        let (offers, size) = {
            let d = entry.data.borrow();
            let Some(n) = d.negotiator.as_ref() else {
                return;
            };
            (n.offers(), n.size())
        };
        let bytes: Vec<Vec<u8>> = offers
            .iter()
            .map(|o| pods::enum_format(o, size, self.settings.max_fps))
            .collect();
        let mut params: Vec<&libspa::pod::Pod> = bytes.iter().map(|b| pods::as_pod(b)).collect();
        let stream = entry.stream.borrow().clone();
        if let Some(stream) = stream
            && let Err(err) = stream.update_params(&mut params)
        {
            tracing::error!("updating the stream's formats: {err}");
        }
    }

    fn state_changed(&self, id: u64, stream: &Stream, new: StreamState) {
        let Some(entry) = self.entry(id) else {
            return;
        };
        tracing::debug!(stream = id, ?new, "stream state");
        match new {
            StreamState::Paused => {
                let mut d = entry.data.borrow_mut();
                d.streaming = false;
                if let Some(started) = d.started.take() {
                    let size = d.negotiator.as_ref().map(|n| n.size()).unwrap_or_default();
                    let node_id = stream.node_id();
                    tracing::info!(stream = id, node_id, "stream ready");
                    let _ = started.send(Ok(StreamStarted { node_id, size }));
                }
            }
            StreamState::Streaming => {
                entry.data.borrow_mut().streaming = true;
                self.kick(id);
            }
            StreamState::Error(message) => {
                tracing::error!(stream = id, "stream error: {message}");
                let started = entry.data.borrow_mut().started.take();
                if let Some(started) = started {
                    let _ = started.send(Err(message));
                }
                let _ = self.tx.send(Command::Stop(id));
                // Tell the session; `Stop` does not.
                if let Some(closed) = entry.data.borrow_mut().closed.take() {
                    closed();
                }
            }
            StreamState::Unconnected | StreamState::Connecting => {
                entry.data.borrow_mut().streaming = false;
            }
        }
    }

    fn param_changed(&self, id: u64, stream: &Stream, param: u32, pod: Option<&libspa::pod::Pod>) {
        if param != spa_sys::SPA_PARAM_Format {
            return;
        }
        let Some(entry) = self.entry(id) else {
            return;
        };
        let Some(pod) = pod else {
            entry.data.borrow_mut().step = None;
            return;
        };
        let chosen = match pods::parse_format(pod) {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(stream = id, "cannot read the format: {err}");
                return;
            }
        };
        // The consumer may want fewer frames than the portal's cap.
        let max_fps = f64::from(self.settings.max_fps);
        let fps = pods::max_framerate(pod).map_or(max_fps, |f| f.min(max_fps));
        tracing::info!(stream = id, ?chosen, fps, "the consumer picked a format");
        entry.data.borrow_mut().pacer.set_rate(fps);
        let (step, size) = {
            let mut d = entry.data.borrow_mut();
            let allocator = d.allocator.clone();
            let Some(n) = d.negotiator.as_mut() else {
                return;
            };
            let mut test = |f, s, m: &[u64]| allocator.as_ref()?.test_allocate(f, s, m);
            let step = n.choose(&chosen, &mut test);
            let size = n.size();
            (step, size)
        };
        tracing::info!(stream = id, ?step, "negotiation");
        let plan = match step {
            Step::Renegotiate => return self.announce_formats(&entry),
            Step::Fail(message) => {
                tracing::warn!(stream = id, "{message}; offering again");
                return self.announce_formats(&entry);
            }
            Step::Shm(format) => shm_plan(format, size),
            Step::Dmabuf(format, modifier) => {
                let planes = entry
                    .data
                    .borrow()
                    .allocator
                    .as_ref()
                    .and_then(|a| a.plane_count(format, size, modifier));
                match planes {
                    Some(planes) => dmabuf_plan(planes),
                    None => {
                        if let Some(n) = entry.data.borrow_mut().negotiator.as_mut() {
                            n.allocation_failed(format, modifier);
                        }
                        return self.announce_formats(&entry);
                    }
                }
            }
        };
        {
            let mut d = entry.data.borrow_mut();
            if d.negotiated {
                // New buffers for a (re)linked consumer. limen sends the
                // first frame of a session at once and later ones only on a
                // change, so a new consumer of an unchanged screen would
                // wait for a change: start a new session.
                let old = d.session;
                let source = d.source.clone();
                let paint = d.paint_cursors;
                d.capture.close_session(old);
                d.session = Self::open_session(&self.tx, &d.capture, id, &source, paint);
                d.in_flight = None;
                // Buffers of the old format; PipeWire removes them.
                d.held = None;
                d.spare = None;
                d.pacer.reset();
                tracing::info!(stream = id, "renegotiated: new capture session");
            }
            d.negotiated = true;
            d.step = Some(step);
        }
        let mut bytes = vec![pods::buffers(&plan)];
        bytes.extend(pods::metas());
        if entry.data.borrow().cursor.is_some() {
            bytes.push(pods::cursor_meta());
        }
        let mut params: Vec<&libspa::pod::Pod> = bytes.iter().map(|b| pods::as_pod(b)).collect();
        if let Err(err) = stream.update_params(&mut params) {
            tracing::error!("setting the buffer params: {err}");
        }
    }

    fn add_buffer(&self, id: u64, buffer: *mut pw_sys::pw_buffer) {
        let Some(entry) = self.entry(id) else {
            return;
        };
        let mut renegotiate = false;
        {
            let mut d = entry.data.borrow_mut();
            let Some(step) = d.step.clone() else {
                return;
            };
            let size = d.negotiator.as_ref().map(|n| n.size()).unwrap_or_default();
            let slot_id = d.next_slot;
            d.next_slot += 1;
            // SAFETY: PipeWire hands a valid buffer with `n_datas` datas for
            // the duration of the callback; we fill them in as the producer.
            let spa = unsafe { &mut *(*buffer).buffer };
            tracing::debug!(
                stream = id,
                metas = spa.n_metas,
                datas = spa.n_datas,
                "add_buffer"
            );
            let datas = unsafe { std::slice::from_raw_parts_mut(spa.datas, spa.n_datas as usize) };
            let result: anyhow::Result<(Slot, BufferSpec)> = (|| match step {
                Step::Shm(format) => {
                    let plan = shm_plan(format, size);
                    let fd = memfd(u64::from(plan.size))?;
                    let data = &mut datas[0];
                    data.type_ = spa_sys::SPA_DATA_MemFd;
                    data.flags = spa_sys::SPA_DATA_FLAG_READWRITE;
                    data.fd = fd.as_raw_fd() as i64;
                    data.mapoffset = 0;
                    data.maxsize = plan.size;
                    data.data = std::ptr::null_mut();
                    // SAFETY: the chunk belongs to the data.
                    let chunk = unsafe { &mut *data.chunk };
                    chunk.offset = 0;
                    chunk.size = plan.size;
                    chunk.stride = plan.stride as i32;
                    let spec = BufferSpec {
                        size,
                        format,
                        memory: BufferMemory::Shm {
                            fd: fd.try_clone()?,
                            offset: 0,
                            stride: plan.stride,
                            pool_size: plan.size,
                        },
                    };
                    Ok((
                        Slot {
                            fds: vec![fd],
                            bo: None,
                            size,
                            format,
                            shm: Some((plan.stride, plan.size)),
                        },
                        spec,
                    ))
                }
                Step::Dmabuf(format, modifier) => {
                    let allocator = d.allocator.clone().context("no allocator")?;
                    let allocated = allocator.allocate(format, size, &[modifier])?;
                    anyhow::ensure!(
                        allocated.planes.len() <= datas.len(),
                        "{} planes but {} datas",
                        allocated.planes.len(),
                        datas.len()
                    );
                    let mut planes = Vec::new();
                    for (plane, data) in allocated.planes.iter().zip(datas.iter_mut()) {
                        data.type_ = spa_sys::SPA_DATA_DmaBuf;
                        data.flags = spa_sys::SPA_DATA_FLAG_READABLE;
                        data.fd = plane.fd.as_raw_fd() as i64;
                        data.mapoffset = 0;
                        data.maxsize = plane.stride * size.1 + plane.offset;
                        data.data = std::ptr::null_mut();
                        // SAFETY: the chunk belongs to the data.
                        let chunk = unsafe { &mut *data.chunk };
                        chunk.offset = plane.offset;
                        chunk.size = plane.stride * size.1;
                        chunk.stride = plane.stride as i32;
                        planes.push(crate::capture::Plane {
                            fd: plane.fd.try_clone()?,
                            offset: plane.offset,
                            stride: plane.stride,
                        });
                    }
                    let spec = BufferSpec {
                        size,
                        format,
                        memory: BufferMemory::Dmabuf {
                            modifier: allocated.modifier,
                            planes,
                        },
                    };
                    Ok((
                        Slot {
                            fds: Vec::new(),
                            bo: Some(allocated),
                            size,
                            format,
                            shm: None,
                        },
                        spec,
                    ))
                }
                Step::Renegotiate | Step::Fail(_) => anyhow::bail!("no format agreed"),
            })();
            match result {
                Ok((slot, spec)) => {
                    // SAFETY: as above.
                    unsafe { (*buffer).user_data = slot_id as usize as *mut _ };
                    d.capture.add_buffer(d.session, slot_id, spec);
                    d.slots.insert(slot_id, slot);
                }
                Err(err) => {
                    tracing::warn!(stream = id, "cannot allocate a buffer: {err:#}");
                    // SAFETY: as above.
                    unsafe { (*buffer).user_data = std::ptr::null_mut() };
                    if let Some(Step::Dmabuf(format, modifier)) = d.step.clone()
                        && let Some(n) = d.negotiator.as_mut()
                    {
                        n.allocation_failed(format, modifier);
                        renegotiate = true;
                    }
                }
            }
        }
        if renegotiate {
            self.announce_formats(&entry);
        }
    }

    fn remove_buffer(&self, id: u64, buffer: *mut pw_sys::pw_buffer) {
        let Some(entry) = self.entry(id) else {
            return;
        };
        // SAFETY: the buffer is valid during the callback.
        let slot_id = unsafe { (*buffer).user_data } as usize as u64;
        let mut d = entry.data.borrow_mut();
        if slot_id != 0 {
            d.capture.remove_buffer(d.session, slot_id);
            d.slots.remove(&slot_id);
        }
        if d.in_flight.is_some_and(|(s, _)| s == slot_id) {
            d.in_flight = None;
        }
        if d.held.as_ref().is_some_and(|h| h.slot == slot_id) {
            d.held = None;
        }
        if d.spare.is_some_and(|(s, _)| s == slot_id) {
            d.spare = None;
        }
    }

    /// Starts the next capture if the stream wants one and can take it.
    fn kick(&self, id: u64) {
        let Some(entry) = self.entry(id) else {
            return;
        };
        let session = {
            let mut d = entry.data.borrow_mut();
            if let Some(since) = d.awaiting_constraints {
                if since.elapsed() < CONSTRAINTS_WAIT {
                    self.ticker.at(since + CONSTRAINTS_WAIT);
                    return;
                }
                // No new constraints came: a fresh session reports the
                // current ones.
                tracing::info!(
                    stream = id,
                    "no new constraints after a failed frame; new session"
                );
                d.awaiting_constraints = None;
                let (old, source, paint) = (d.session, d.source.clone(), d.paint_cursors);
                d.capture.close_session(old);
                d.session = Self::open_session(&self.tx, &d.capture, id, &source, paint);
                // The buffers stay; the new session needs them too.
                for (slot_id, slot) in &d.slots {
                    match slot.spec() {
                        Ok(spec) => d.capture.add_buffer(d.session, *slot_id, spec),
                        Err(err) => tracing::warn!("cannot register a buffer again: {err}"),
                    }
                }
            }
            if !d.streaming || d.step.is_none() || d.slots.is_empty() {
                return;
            }
            // A frame held back for which no newer one came: it goes now.
            match d.held.as_ref().map(|h| h.rescue_at) {
                Some(at) if monotonic_ns() >= at => {
                    let held = d.held.take().expect("a held frame");
                    if let Some(stream) = entry.stream.borrow().clone() {
                        d.stats.rescued += 1;
                        Self::send(id, &mut d, &stream, held.raw, &held.info, held.pts);
                    }
                }
                Some(at) => self.ticker.at(instant_at(at)),
                None => {}
            }
            if d.in_flight.is_some() {
                return;
            }
            (d.session, d.capture.clone(), d.spare.take())
        };
        let (session, capture, spare) = session;
        let Some(stream) = entry.stream.borrow().clone() else {
            return;
        };
        let raw = match spare {
            Some((_, raw)) => raw,
            // SAFETY: the stream is connected; a dequeued buffer stays ours
            // until queued again.
            None => unsafe { stream.dequeue_raw_buffer() },
        };
        if raw.is_null() {
            self.ticker.at(Instant::now() + Duration::from_millis(4));
            return;
        }
        // SAFETY: as above.
        let slot_id = unsafe { (*raw).user_data } as usize as u64;
        if slot_id == 0 {
            // A buffer we could not allocate: hand it back empty.
            unsafe { mark_corrupted(raw) };
            unsafe { stream.queue_raw_buffer(raw) };
            return;
        }
        entry.data.borrow_mut().in_flight = Some((slot_id, raw));
        let tx = self.tx.clone();
        capture.capture(session, slot_id, move |result| {
            let _ = tx.send(Command::Frame {
                stream: id,
                session,
                buffer: slot_id,
                result,
            });
        });
    }

    fn frame(&self, id: u64, session: SessionId, slot_id: u64, result: FrameResult) {
        let Some(entry) = self.entry(id) else {
            return;
        };
        let raw = {
            let mut d = entry.data.borrow_mut();
            if d.session != session {
                // From a replaced session; its buffer was given up.
                return;
            }
            match d.in_flight {
                Some((s, raw)) if s == slot_id => {
                    d.in_flight = None;
                    raw
                }
                // The buffer was removed meanwhile.
                _ => return,
            }
        };
        let Some(stream) = entry.stream.borrow().clone() else {
            return;
        };
        let retry = match result {
            FrameResult::Ready(mut info) => {
                {
                    let mut d = entry.data.borrow_mut();
                    let now = monotonic_ns();
                    let pts = info.presentation_ns.unwrap_or(now);
                    if let Some(old) = d.held.take() {
                        // Replaced before it went: the consumer saw
                        // neither, so this frame carries both damages.
                        info.damage = merge_damage(&old.info.damage, &info.damage);
                        d.spare = Some((old.slot, old.raw));
                        d.stats.replaced += 1;
                    }
                    if d.pacer.due(pts) {
                        Self::send(id, &mut d, &stream, raw, &info, pts);
                    } else {
                        let rescue_at = now + 2 * d.pacer.interval().as_nanos() as u64;
                        self.ticker.at(instant_at(rescue_at));
                        d.held = Some(HeldFrame {
                            slot: slot_id,
                            raw,
                            info,
                            pts,
                            rescue_at,
                        });
                    }
                }
                // The next frame at once: limen serves it with the source's
                // next changed frame.
                self.kick(id);
                return;
            }
            FrameResult::Failed(reason) => {
                tracing::debug!(stream = id, ?reason, "capture failed");
                // SAFETY: as above.
                unsafe { mark_corrupted(raw) };
                match reason {
                    FailReason::Stopped => {
                        unsafe { stream.queue_raw_buffer(raw) };
                        let _ = self.tx.send(Command::Session {
                            stream: id,
                            session,
                            event: SessionEvent::Stopped,
                        });
                        return;
                    }
                    FailReason::BufferRejected => {
                        let mut renegotiate = false;
                        {
                            let mut d = entry.data.borrow_mut();
                            if let Some(Step::Dmabuf(format, modifier)) = d.step.clone()
                                && let Some(n) = d.negotiator.as_mut()
                            {
                                tracing::warn!(
                                    stream = id,
                                    modifier = format_args!("{modifier:#x}"),
                                    "limen rejected the dmabuf; falling back"
                                );
                                n.allocation_failed(format, modifier);
                                renegotiate = true;
                            }
                        }
                        unsafe { stream.queue_raw_buffer(raw) };
                        if renegotiate {
                            self.announce_formats(&entry);
                        }
                        return;
                    }
                    // New constraints follow; they renegotiate. Wait for
                    // them instead of failing again.
                    FailReason::BufferConstraints => {
                        let now = Instant::now();
                        entry.data.borrow_mut().awaiting_constraints = Some(now);
                        now + CONSTRAINTS_WAIT
                    }
                    FailReason::Unknown => Instant::now() + Duration::from_millis(16),
                }
            }
        };
        // SAFETY: the buffer is ours and goes back to the stream once.
        unsafe { stream.queue_raw_buffer(raw) };
        self.ticker.at(retry);
    }

    /// Fills in a captured frame (chunk, header, damage, cursor) and queues
    /// it.
    fn send(
        id: u64,
        d: &mut StreamData,
        stream: &Stream,
        raw: *mut pw_sys::pw_buffer,
        info: &FrameInfo,
        pts: u64,
    ) {
        d.seq += 1;
        let size = d.negotiator.as_ref().map(|n| n.size()).unwrap_or_default();
        // SAFETY: the buffer was dequeued by us and is not queued.
        unsafe { fill(raw, info, d.seq, size) };
        if let Some(c) = d.cursor.as_mut() {
            // SAFETY: as above.
            unsafe { fill_cursor(raw, c) };
            c.dirty = false;
            c.last_sent = Some(Instant::now());
        }
        d.pacer.record(pts);
        // SAFETY: the buffer is ours and goes back to the stream once.
        unsafe { stream.queue_raw_buffer(raw) };
        let latency = monotonic_ns().saturating_sub(pts);
        tracing::trace!(
            stream = id,
            seq = d.seq,
            latency_us = latency / 1000,
            "frame queued"
        );
        d.stats.sent(id, latency);
    }

    /// What the cursor session said.
    fn cursor_event(&self, id: u64, event: CursorEvent) {
        let Some(entry) = self.entry(id) else {
            return;
        };
        {
            let mut d = entry.data.borrow_mut();
            let capture = d.capture.clone();
            let Some(c) = d.cursor.as_mut() else {
                return;
            };
            match event {
                CursorEvent::Enter => c.visible = true,
                CursorEvent::Leave => c.visible = false,
                CursorEvent::Position(x, y) => c.position = (x, y),
                CursorEvent::Hotspot(x, y) => c.hotspot = (x, y),
                CursorEvent::Image(SessionEvent::Constraints(k)) => {
                    // A buffer for the image, then one frame of it.
                    let Some(format) = crate::format::PixelFormat::ALL
                        .into_iter()
                        .find(|f| k.shm.contains(f))
                    else {
                        return;
                    };
                    let (w, h) = k.size;
                    if w == 0 || h == 0 || c.capturing {
                        return;
                    }
                    if let Some(old) = c.buffer.take() {
                        capture.remove_buffer(c.image, old.id);
                    }
                    let stride = w * 4;
                    let Ok(fd) = memfd(u64::from(stride * h)) else {
                        return;
                    };
                    let Ok(copy) = fd.try_clone() else { return };
                    let buffer = capture.next_id();
                    capture.add_buffer(
                        c.image,
                        buffer,
                        BufferSpec {
                            size: (w, h),
                            format,
                            memory: BufferMemory::Shm {
                                fd: copy,
                                offset: 0,
                                stride,
                                pool_size: stride * h,
                            },
                        },
                    );
                    c.buffer = Some(CursorBuffer {
                        id: buffer,
                        fd,
                        size: (w, h),
                        stride,
                        format,
                    });
                    c.capturing = true;
                    let tx = self.tx.clone();
                    capture.capture(c.image, buffer, move |result| {
                        let _ = tx.send(Command::CursorFrame { stream: id, result });
                    });
                    return;
                }
                CursorEvent::Image(SessionEvent::Stopped) => return,
            }
            c.dirty = true;
        }
        self.kick_cursor(id);
    }

    /// The cursor's image came.
    fn cursor_frame(&self, id: u64, result: FrameResult) {
        let Some(entry) = self.entry(id) else {
            return;
        };
        {
            let mut d = entry.data.borrow_mut();
            let Some(c) = d.cursor.as_mut() else {
                return;
            };
            c.capturing = false;
            let FrameResult::Ready(_) = result else {
                return;
            };
            let Some(b) = &c.buffer else {
                return;
            };
            let mut data = vec![0u8; (b.stride * b.size.1) as usize];
            if rustix::io::pread(&b.fd, &mut data, 0).is_err() {
                return;
            }
            // ARGB8888 is premultiplied: kept so, in RGBA order.
            let Ok(image) =
                crate::image::RgbaImage::from_rows(b.format, &data, b.stride as usize, b.size)
            else {
                return;
            };
            tracing::debug!(stream = id, size = ?b.size, "the cursor's image");
            c.bitmap = Some((b.size, image.pixels));
            c.dirty = true;
        }
        self.kick_cursor(id);
    }

    /// Sends the pointer alone, in a buffer with no picture (its chunks are
    /// empty), when it changed and no frame carried it: what browsers and
    /// OBS read as "the cursor moved".
    fn kick_cursor(&self, id: u64) {
        let Some(entry) = self.entry(id) else {
            return;
        };
        {
            let d = entry.data.borrow();
            let interval = d.pacer.interval();
            let Some(c) = d.cursor.as_ref() else {
                return;
            };
            if !d.streaming || !c.dirty || d.step.is_none() {
                return;
            }
            if let Some(last) = c.last_sent
                && last.elapsed() < interval
            {
                self.ticker.at(last + interval);
                return;
            }
        }
        let Some(stream) = entry.stream.borrow().clone() else {
            return;
        };
        // SAFETY: the stream is connected; a dequeued buffer stays ours
        // until queued again.
        let raw = unsafe { stream.dequeue_raw_buffer() };
        if raw.is_null() {
            self.ticker.at(Instant::now() + Duration::from_millis(4));
            return;
        }
        let mut d = entry.data.borrow_mut();
        d.seq += 1;
        let seq = d.seq;
        let Some(c) = d.cursor.as_mut() else {
            // SAFETY: as above.
            unsafe { stream.queue_raw_buffer(raw) };
            return;
        };
        // SAFETY: the buffer was dequeued by us and is not queued.
        unsafe {
            cursor_only(raw, seq);
            fill_cursor(raw, c);
        }
        c.dirty = false;
        c.last_sent = Some(Instant::now());
        // SAFETY: the buffer is ours and goes back to the stream once.
        unsafe { stream.queue_raw_buffer(raw) };
    }

    fn close(&self, id: u64, notify: bool) {
        let Some(entry) = self.streams.borrow_mut().remove(&id) else {
            return;
        };
        let (session, capture, started, closed, cursor) = {
            let mut d = entry.data.borrow_mut();
            (
                d.session,
                d.capture.clone(),
                d.started.take(),
                d.closed.take(),
                d.cursor.as_ref().map(|c| c.id),
            )
        };
        capture.close_session(session);
        if let Some(c) = cursor {
            capture.close_cursor(c);
        }
        if let Some(stream) = entry.stream.borrow_mut().take() {
            let _ = stream.disconnect();
        }
        entry.listener.borrow_mut().take();
        if let Some(started) = started {
            let _ = started.send(Err("the stream stopped before it started".into()));
        }
        if notify && let Some(closed) = closed {
            closed();
        }
        tracing::info!(stream = id, "stream closed");
    }
}

/// Finds a meta of `type_` with at least `size` bytes.
unsafe fn find_meta(buffer: *mut spa_sys::spa_buffer, type_: u32, size: usize) -> *mut u8 {
    // SAFETY: the caller passes a valid buffer.
    let b = unsafe { &*buffer };
    for i in 0..b.n_metas as usize {
        // SAFETY: `metas` has `n_metas` entries.
        let meta = unsafe { &*b.metas.add(i) };
        if meta.type_ == type_ && meta.size as usize >= size {
            return meta.data.cast();
        }
    }
    std::ptr::null_mut()
}

unsafe fn mark_corrupted(raw: *mut pw_sys::pw_buffer) {
    // SAFETY: the caller owns a dequeued buffer.
    let spa = unsafe { &mut *(*raw).buffer };
    for i in 0..spa.n_datas as usize {
        let data = unsafe { &mut *spa.datas.add(i) };
        if !data.chunk.is_null() {
            let chunk = unsafe { &mut *data.chunk };
            chunk.size = 0;
            chunk.flags = spa_sys::SPA_CHUNK_FLAG_CORRUPTED as i32;
        }
    }
    let header = unsafe {
        find_meta(
            spa,
            spa_sys::SPA_META_Header,
            std::mem::size_of::<spa_sys::spa_meta_header>(),
        )
    } as *mut spa_sys::spa_meta_header;
    if !header.is_null() {
        unsafe { (*header).flags = spa_sys::SPA_META_HEADER_FLAG_CORRUPTED };
    }
}

/// Fills in a captured buffer before it is queued.
unsafe fn fill(raw: *mut pw_sys::pw_buffer, info: &FrameInfo, seq: u64, size: (u32, u32)) {
    // SAFETY: the caller owns a dequeued buffer.
    let spa = unsafe { &mut *(*raw).buffer };
    for i in 0..spa.n_datas as usize {
        let data = unsafe { &mut *spa.datas.add(i) };
        if data.chunk.is_null() {
            continue;
        }
        let chunk = unsafe { &mut *data.chunk };
        chunk.flags = 0;
        chunk.size = (chunk.stride.max(0) as u32) * size.1;
    }
    let header = unsafe {
        find_meta(
            spa,
            spa_sys::SPA_META_Header,
            std::mem::size_of::<spa_sys::spa_meta_header>(),
        )
    } as *mut spa_sys::spa_meta_header;
    if !header.is_null() {
        let pts = info.presentation_ns.unwrap_or_else(monotonic_ns);
        unsafe {
            (*header).flags = 0;
            (*header).offset = 0;
            (*header).pts = pts as i64;
            (*header).dts_offset = 0;
            (*header).seq = seq;
        }
    }
    let region = std::mem::size_of::<spa_sys::spa_meta_region>();
    let damage = unsafe { find_meta(spa, spa_sys::SPA_META_VideoDamage, region) };
    if !damage.is_null() {
        // How many regions fit.
        let capacity = {
            let b = &*spa;
            (0..b.n_metas as usize)
                .map(|i| unsafe { &*b.metas.add(i) })
                .find(|m| m.type_ == spa_sys::SPA_META_VideoDamage)
                .map(|m| m.size as usize / region)
                .unwrap_or(0)
        };
        let regions = damage as *mut spa_sys::spa_meta_region;
        let full = [[0, 0, size.0 as i32, size.1 as i32]];
        let rects: &[[i32; 4]] = if info.damage.is_empty() || info.damage.len() >= capacity {
            &full
        } else {
            &info.damage
        };
        for (i, r) in rects.iter().enumerate().take(capacity) {
            unsafe {
                (*regions.add(i)).region = spa_sys::spa_region {
                    position: spa_sys::spa_point { x: r[0], y: r[1] },
                    size: spa_sys::spa_rectangle {
                        width: r[2].max(0) as u32,
                        height: r[3].max(0) as u32,
                    },
                };
            }
        }
        if rects.len() < capacity {
            // An empty region ends the list.
            unsafe {
                (*regions.add(rects.len())).region = std::mem::zeroed();
            }
        }
    }
}

/// A buffer with no picture: every chunk empty, the header's time now.
unsafe fn cursor_only(raw: *mut pw_sys::pw_buffer, seq: u64) {
    // SAFETY: the caller owns a dequeued buffer.
    let spa = unsafe { &mut *(*raw).buffer };
    for i in 0..spa.n_datas as usize {
        let data = unsafe { &mut *spa.datas.add(i) };
        if !data.chunk.is_null() {
            let chunk = unsafe { &mut *data.chunk };
            chunk.size = 0;
            chunk.flags = 0;
        }
    }
    let header = unsafe {
        find_meta(
            spa,
            spa_sys::SPA_META_Header,
            std::mem::size_of::<spa_sys::spa_meta_header>(),
        )
    } as *mut spa_sys::spa_meta_header;
    if !header.is_null() {
        unsafe {
            (*header).flags = 0;
            (*header).offset = 0;
            (*header).pts = monotonic_ns() as i64;
            (*header).dts_offset = 0;
            (*header).seq = seq;
        }
    }
    // No damage: nothing of the picture changed.
    let region = std::mem::size_of::<spa_sys::spa_meta_region>();
    let damage = unsafe { find_meta(spa, spa_sys::SPA_META_VideoDamage, region) };
    if !damage.is_null() {
        unsafe { (*(damage as *mut spa_sys::spa_meta_region)).region = std::mem::zeroed() };
    }
}

/// Writes the pointer into the buffer's cursor meta, if it has one: its
/// position, and its image (or an empty one while it is away from the
/// source).
unsafe fn fill_cursor(raw: *mut pw_sys::pw_buffer, c: &CursorMeta) {
    // SAFETY: the caller owns a dequeued buffer.
    let spa = unsafe { &mut *(*raw).buffer };
    let head = std::mem::size_of::<spa_sys::spa_meta_cursor>();
    let bitmap_head = std::mem::size_of::<spa_sys::spa_meta_bitmap>();
    let found = (0..spa.n_metas as usize)
        .map(|i| unsafe { &*spa.metas.add(i) })
        .find(|m| m.type_ == spa_sys::SPA_META_Cursor && m.size as usize >= head + bitmap_head);
    let Some(m) = found else {
        return;
    };
    let (meta, capacity) = (m.data.cast::<u8>(), m.size as usize);
    let cursor = meta as *mut spa_sys::spa_meta_cursor;
    // SAFETY: the meta has room for both headers (checked above).
    let bitmap = unsafe { meta.add(head) } as *mut spa_sys::spa_meta_bitmap;
    unsafe {
        (*cursor).id = 1;
        (*cursor).flags = 0;
        (*cursor).position = spa_sys::spa_point {
            x: c.position.0,
            y: c.position.1,
        };
        (*cursor).hotspot = spa_sys::spa_point {
            x: c.hotspot.0,
            y: c.hotspot.1,
        };
        (*cursor).bitmap_offset = head as u32;
    }
    let image = c
        .bitmap
        .as_ref()
        .filter(|((w, h), _)| c.visible && head + bitmap_head + (*w * *h * 4) as usize <= capacity);
    unsafe {
        (*bitmap).format = spa_sys::SPA_VIDEO_FORMAT_RGBA;
        match image {
            Some(((w, h), pixels)) => {
                (*bitmap).size = spa_sys::spa_rectangle {
                    width: *w,
                    height: *h,
                };
                (*bitmap).stride = (*w * 4) as i32;
                (*bitmap).offset = bitmap_head as u32;
                std::ptr::copy_nonoverlapping(
                    pixels.as_ptr(),
                    meta.add(head + bitmap_head),
                    pixels.len(),
                );
            }
            // Away from the source (or no image yet): no image, so none is drawn.
            None => {
                (*bitmap).size = spa_sys::spa_rectangle {
                    width: 0,
                    height: 0,
                };
                (*bitmap).stride = 0;
                (*bitmap).offset = 0;
            }
        }
    }
}

/// The damage of two frames, the second replacing the first before it went
/// (empty means the whole buffer).
fn merge_damage(first: &[[i32; 4]], second: &[[i32; 4]]) -> Vec<[i32; 4]> {
    if first.is_empty() || second.is_empty() {
        return Vec::new();
    }
    first.iter().chain(second).copied().collect()
}

/// The `Instant` of a monotonic time in nanoseconds.
fn instant_at(ns: u64) -> Instant {
    let now = monotonic_ns();
    if ns >= now {
        Instant::now() + Duration::from_nanos(ns - now)
    } else {
        Instant::now()
    }
}

fn monotonic_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}
