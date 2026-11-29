//! The dialogs' Wayland side: a connection of their own to limen, overlay
//! layer surfaces (`zwlr_layer_shell_v1`, the overlay layer, over every
//! edge, the keyboard exclusively), subsurfaces, pictures in shared
//! memory, and the seat's keyboard (through xkbcommon) and pointer.
//!
//! One `Overlay` per dialog, on the dialog's own thread: closing it (or
//! dropping it) takes every surface away with the connection. scaena
//! draws on the surfaces made here (`pleamar::embed::Host` on the same
//! connection, with its own queue and thread); this module never sets
//! double-buffered state on a surface a scene is attached to.
//!
//! Handlers only record what happened; [`Overlay::pump`] hands it out as
//! [`Input`]s, in order.

use std::{
    os::fd::{AsFd, AsRawFd, OwnedFd},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Context;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    backend::WaylandError,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_compositor::WlCompositor,
        wl_keyboard::{self, WlKeyboard},
        wl_output::{self, WlOutput},
        wl_pointer::{self, WlPointer},
        wl_region::WlRegion,
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::{self, WlSurface},
    },
};
use wayland_protocols::wp::{
    cursor_shape::v1::client::{
        wp_cursor_shape_device_v1::{self, WpCursorShapeDeviceV1},
        wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
    },
    idle_inhibit::zv1::client::{
        zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
        zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};
use xkbcommon::xkb;

/// One output, as the overlay's connection sees it.
#[derive(Debug, Clone)]
pub struct OutputInfo {
    pub name: String,
    /// The current mode, in pixels.
    pub mode: Option<(i32, i32)>,
    pub scale: i32,
    wl: WlOutput,
    global: u32,
}

/// A pressed key, through the keymap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPress {
    /// The keysym (`xkb::keysyms`).
    pub sym: u32,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    Key(KeyPress),
    /// The pointer came over layer `layer` (its surface or one of its
    /// subsurfaces), at (x, y) in the layer's logical pixels.
    Enter {
        layer: usize,
        x: f64,
        y: f64,
    },
    Leave {
        layer: usize,
    },
    Motion {
        layer: usize,
        x: f64,
        y: f64,
    },
    /// A button (Linux code), pressed or released.
    Button {
        layer: usize,
        code: u32,
        pressed: bool,
    },
    /// The wheel: notches, positive downwards.
    Wheel {
        layer: usize,
        notches: f64,
    },
    /// The layer got a (new) size.
    Configured {
        layer: usize,
    },
    /// The compositor took the layer away (its output went).
    Closed {
        layer: usize,
    },
}

/// An overlay layer surface.
pub struct Layer {
    pub surface: WlSurface,
    role: ZwlrLayerSurfaceV1,
    /// Which output it is on (`None`: the compositor chose).
    pub output: Option<usize>,
    /// Its size in logical pixels, once configured.
    pub size: Option<(u32, u32)>,
    pub closed: bool,
    /// The outputs it is shown on (registry names).
    entered: Vec<u32>,
    /// `wl_surface.preferred_buffer_scale`, if the compositor says it.
    preferred_scale: Option<i32>,
    subsurfaces: Vec<(WlSurface, WlSubsurface)>,
}

/// An idle inhibitor and the picture its surface shows; dropping it (with
/// the overlay) lets the session go idle again.
pub struct IdleHold {
    inhibitor: ZwpIdleInhibitorV1,
    _picture: Picture,
}

impl Drop for IdleHold {
    fn drop(&mut self) {
        self.inhibitor.destroy();
    }
}

/// A picture in shared memory, for a surface that is not a scene's.
pub struct Picture {
    buffer: WlBuffer,
    busy: Arc<AtomicBool>,
    _fd: OwnedFd,
}

impl Drop for Picture {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

#[derive(Default)]
struct Inbox {
    inputs: Vec<Input>,
}

struct Repeat {
    code: u32,
    next: Instant,
}

pub struct Wl {
    outputs: Vec<OutputInfo>,
    layers: Vec<Layer>,
    inbox: Inbox,
    xkb_context: xkb::Context,
    xkb: Option<xkb::State>,
    /// Keys per second and the delay before they repeat (ms).
    repeat_info: (i32, i32),
    repeat: Option<Repeat>,
    pointer_layer: Option<usize>,
    pointer_serial: u32,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,
}

struct Globals {
    compositor: WlCompositor,
    subcompositor: WlSubcompositor,
    shm: WlShm,
    layer_shell: ZwlrLayerShellV1,
    /// Kept bound: its keyboard and pointer are the dialogs' input.
    _seat: Option<WlSeat>,
    viewporter: Option<WpViewporter>,
    cursor_shape: Option<WpCursorShapeManagerV1>,
    cursor_device: Option<WpCursorShapeDeviceV1>,
    idle_inhibit: Option<ZwpIdleInhibitManagerV1>,
}

pub struct Overlay {
    pub connection: Connection,
    queue: EventQueue<Wl>,
    qh: QueueHandle<Wl>,
    g: Globals,
    wl: Wl,
}

impl Overlay {
    /// Connects to `socket`, or `$WAYLAND_DISPLAY`.
    pub fn connect(socket: Option<&Path>) -> anyhow::Result<Self> {
        let connection = match socket {
            Some(path) => {
                let stream = std::os::unix::net::UnixStream::connect(path)
                    .with_context(|| format!("connecting to {}", path.display()))?;
                Connection::from_socket(stream)?
            }
            None => Connection::connect_to_env().context("no compositor")?,
        };
        let (list, mut queue) =
            registry_queue_init::<Wl>(&connection).context("reading the compositor's globals")?;
        let qh = queue.handle();
        let mut wl = Wl {
            outputs: Vec::new(),
            layers: Vec::new(),
            inbox: Inbox::default(),
            xkb_context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            xkb: None,
            repeat_info: (25, 600),
            repeat: None,
            pointer_layer: None,
            pointer_serial: 0,
            pointer: None,
            keyboard: None,
        };
        let g = bind(&list, &qh)?;
        for global in list.contents().clone_list() {
            if global.interface == "wl_output" && global.version >= 4 {
                let output: WlOutput = list.registry().bind(global.name, 4, &qh, global.name);
                wl.outputs.push(OutputInfo {
                    name: String::new(),
                    mode: None,
                    scale: 1,
                    wl: output,
                    global: global.name,
                });
            }
        }
        // Output names and modes, the seat's capabilities and keymap.
        queue
            .roundtrip(&mut wl)
            .context("talking to the compositor")?;
        queue
            .roundtrip(&mut wl)
            .context("talking to the compositor")?;
        let mut this = Self {
            connection,
            queue,
            qh,
            g,
            wl,
        };
        if let (Some(manager), Some(pointer)) = (&this.g.cursor_shape, &this.wl.pointer) {
            this.g.cursor_device = Some(manager.get_pointer(pointer, &this.qh, ()));
        }
        Ok(this)
    }

    pub fn outputs(&self) -> &[OutputInfo] {
        &self.wl.outputs
    }

    pub fn output_named(&self, name: &str) -> Option<usize> {
        self.wl.outputs.iter().position(|o| o.name == name)
    }

    pub fn layer(&self, i: usize) -> &Layer {
        &self.wl.layers[i]
    }

    pub fn layers(&self) -> &[Layer] {
        &self.wl.layers
    }

    /// A new overlay over every edge of `output` (or of the output the
    /// compositor chooses), taking the keyboard if `keyboard`. Not shown
    /// until it is configured and has something on it.
    pub fn add_layer(&mut self, output: Option<usize>, keyboard: bool) -> usize {
        let surface = self.g.compositor.create_surface(&self.qh, ());
        let wl_output = output
            .and_then(|o| self.wl.outputs.get(o))
            .map(|o| o.wl.clone());
        let index = self.wl.layers.len();
        let role = self.g.layer_shell.get_layer_surface(
            &surface,
            wl_output.as_ref(),
            zwlr_layer_shell_v1::Layer::Overlay,
            "victi-portal".into(),
            &self.qh,
            index,
        );
        use zwlr_layer_surface_v1::Anchor;
        role.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
        role.set_exclusive_zone(-1);
        role.set_size(0, 0);
        role.set_keyboard_interactivity(if keyboard {
            zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive
        } else {
            zwlr_layer_surface_v1::KeyboardInteractivity::None
        });
        surface.commit();
        self.wl.layers.push(Layer {
            surface,
            role,
            output,
            size: None,
            closed: false,
            entered: Vec::new(),
            preferred_scale: None,
            subsurfaces: Vec::new(),
        });
        index
    }

    /// A one-pixel, fully transparent surface in a corner of the overlay
    /// layer, taking no input and no room, holding an idle inhibitor: limen
    /// counts an inhibitor while its surface is drawn, and a layer surface
    /// is. `None` if the compositor has no `zwp_idle_inhibit_manager_v1`.
    pub fn hold_idle(&mut self) -> anyhow::Result<Option<IdleHold>> {
        let Some(manager) = self.g.idle_inhibit.clone() else {
            return Ok(None);
        };
        let surface = self.g.compositor.create_surface(&self.qh, ());
        let index = self.wl.layers.len();
        let role = self.g.layer_shell.get_layer_surface(
            &surface,
            None,
            zwlr_layer_shell_v1::Layer::Overlay,
            "victi-portal-inhibit".into(),
            &self.qh,
            index,
        );
        use zwlr_layer_surface_v1::Anchor;
        role.set_anchor(Anchor::Top | Anchor::Left);
        role.set_size(1, 1);
        role.set_exclusive_zone(0);
        role.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
        let region: WlRegion = self.g.compositor.create_region(&self.qh, ());
        surface.set_input_region(Some(&region));
        region.destroy();
        surface.commit();
        self.wl.layers.push(Layer {
            surface: surface.clone(),
            role,
            output: None,
            size: None,
            closed: false,
            entered: Vec::new(),
            preferred_scale: None,
            subsurfaces: Vec::new(),
        });
        self.wait_configured(Duration::from_secs(5))?;
        let picture = self.picture(1, 1, &[0, 0, 0, 0])?;
        self.show_picture(&surface, &mut None, &picture, (1, 1), (1, 1));
        let inhibitor = manager.create_inhibitor(&surface, &self.qh, ());
        self.flush();
        Ok(Some(IdleHold {
            inhibitor,
            _picture: picture,
        }))
    }

    /// Waits until every layer has its size (or is closed).
    pub fn wait_configured(&mut self, timeout: Duration) -> anyhow::Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.wl.layers.iter().all(|l| l.size.is_some() || l.closed) {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            anyhow::ensure!(
                !left.is_zero(),
                "the compositor never configured the overlay"
            );
            self.read(left, &[])?;
        }
    }

    /// The real pixels per logical pixel of layer `i`: its output's mode
    /// over its size, else the scale the compositor prefers, else 1.
    pub fn scale(&self, i: usize) -> f64 {
        let layer = &self.wl.layers[i];
        let output = layer
            .output
            .or_else(|| {
                let first = *layer.entered.first()?;
                self.wl.outputs.iter().position(|o| o.global == first)
            })
            .and_then(|o| self.wl.outputs.get(o));
        if let (Some(o), Some((w, _))) = (output, layer.size)
            && let Some((mw, _)) = o.mode
            && w > 0
        {
            let s = f64::from(mw) / f64::from(w);
            // In 120ths, as wp_fractional_scale_v1 says them.
            return ((s * 120.0).round() / 120.0).max(1.0);
        }
        layer
            .preferred_scale
            .or(output.map(|o| o.scale))
            .map(f64::from)
            .unwrap_or(1.0)
            .max(1.0)
    }

    /// A subsurface of layer `i`, over it, at (0, 0), not synchronized
    /// (its commits show at once). With `input` false it takes no pointer.
    pub fn add_subsurface(&mut self, i: usize, input: bool) -> WlSurface {
        let surface = self.g.compositor.create_surface(&self.qh, ());
        let parent = self.wl.layers[i].surface.clone();
        let sub = self
            .g
            .subcompositor
            .get_subsurface(&surface, &parent, &self.qh, ());
        sub.set_desync();
        sub.set_position(0, 0);
        if !input {
            let region: WlRegion = self.g.compositor.create_region(&self.qh, ());
            surface.set_input_region(Some(&region));
            region.destroy();
        }
        self.wl.layers[i].subsurfaces.push((surface.clone(), sub));
        surface
    }

    /// Moves a subsurface of layer `i` (shown with the layer's next commit).
    pub fn move_subsurface(&self, i: usize, surface: &WlSurface, x: i32, y: i32) {
        if let Some((_, sub)) = self.wl.layers[i]
            .subsurfaces
            .iter()
            .find(|(s, _)| s == surface)
        {
            sub.set_position(x, y);
        }
    }

    /// Puts `above` over `below` (both subsurfaces of layer `i`).
    pub fn raise_subsurface(&self, i: usize, above: &WlSurface, below: &WlSurface) {
        if let Some((_, sub)) = self.wl.layers[i]
            .subsurfaces
            .iter()
            .find(|(s, _)| s == above)
        {
            sub.place_above(below);
        }
    }

    /// A picture of `w` × `h` premultiplied `ARGB8888` pixels (B, G, R, A in
    /// memory).
    pub fn picture(&self, w: u32, h: u32, bgra: &[u8]) -> anyhow::Result<Picture> {
        anyhow::ensure!(
            w > 0 && h > 0 && bgra.len() == (w * h * 4) as usize,
            "a picture of {w} × {h} needs {} bytes",
            w * h * 4
        );
        let fd = crate::capture::memfd(bgra.len() as u64)?;
        rustix::io::pwrite(&fd, bgra, 0).context("writing a picture")?;
        let pool: WlShmPool = self
            .g
            .shm
            .create_pool(fd.as_fd(), bgra.len() as i32, &self.qh, ());
        let busy = Arc::new(AtomicBool::new(false));
        let buffer = pool.create_buffer(
            0,
            w as i32,
            h as i32,
            (w * 4) as i32,
            wl_shm::Format::Argb8888,
            &self.qh,
            Arc::clone(&busy),
        );
        pool.destroy();
        Ok(Picture {
            buffer,
            busy,
            _fd: fd,
        })
    }

    /// Shows `picture` on `surface` at `logical` size (through a viewport
    /// when there is one, else the buffer scale `scale`) and commits it.
    pub fn show_picture(
        &self,
        surface: &WlSurface,
        viewport: &mut Option<WpViewport>,
        picture: &Picture,
        size: (u32, u32),
        logical: (u32, u32),
    ) {
        picture.busy.store(true, Ordering::Relaxed);
        surface.attach(Some(&picture.buffer), 0, 0);
        surface.damage_buffer(0, 0, size.0 as i32, size.1 as i32);
        match (&self.g.viewporter, viewport.as_ref()) {
            (Some(_), Some(v)) => v.set_destination(logical.0 as i32, logical.1 as i32),
            (Some(vp), None) => {
                let v = vp.get_viewport(surface, &self.qh, ());
                v.set_destination(logical.0 as i32, logical.1 as i32);
                *viewport = Some(v);
            }
            (None, _) => {
                let scale = (size.0 / logical.0.max(1)).max(1);
                surface.set_buffer_scale(scale as i32);
            }
        }
        surface.commit();
    }

    /// Whether the compositor still reads `picture`.
    pub fn busy(picture: &Picture) -> bool {
        picture.busy.load(Ordering::Relaxed)
    }

    /// Commits layer `i`'s surface again (subsurface positions take effect).
    pub fn commit(&self, i: usize) {
        self.wl.layers[i].surface.commit();
    }

    /// The pointer's look over our surfaces (a `wp_cursor_shape_device_v1`
    /// shape).
    pub fn set_cursor(&self, shape: u32) {
        if let Some(device) = &self.g.cursor_device
            && let Ok(shape) = wp_cursor_shape_device_v1::Shape::try_from(shape)
        {
            device.set_shape(self.wl.pointer_serial, shape);
        }
    }

    /// Sends what is queued.
    pub fn flush(&self) {
        let _ = self.connection.flush();
    }

    fn read(&mut self, timeout: Duration, extra: &[i32]) -> anyhow::Result<()> {
        self.queue
            .dispatch_pending(&mut self.wl)
            .context("the compositor")?;
        let _ = self.connection.flush();
        if let Some(guard) = self.queue.prepare_read() {
            let fd = guard.connection_fd().as_raw_fd();
            let mut fds = vec![libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            }];
            for e in extra {
                fds.push(libc::pollfd {
                    fd: *e,
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
            // SAFETY: an array of pollfds of the given length.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
            if n > 0 && fds[0].revents != 0 {
                match guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => anyhow::bail!("the compositor: {e}"),
                }
            } else {
                drop(guard);
            }
        }
        self.queue
            .dispatch_pending(&mut self.wl)
            .context("the compositor")?;
        Ok(())
    }

    /// Sends everything, waits at most `timeout` for the compositor or one
    /// of `extra` (descriptors that wake the dialog), and hands out what
    /// came in, held keys repeating included.
    pub fn pump(&mut self, timeout: Duration, extra: &[i32]) -> anyhow::Result<Vec<Input>> {
        let timeout = match &self.wl.repeat {
            Some(r) => timeout.min(r.next.saturating_duration_since(Instant::now())),
            None => timeout,
        };
        self.read(timeout, extra)?;
        let now = Instant::now();
        if let Some(r) = &mut self.wl.repeat
            && r.next <= now
        {
            let code = r.code;
            let every = Duration::from_millis((1000 / self.wl.repeat_info.0.max(1)) as u64);
            r.next = now + every;
            if let Some(key) = self.wl.translate(code) {
                self.wl.inbox.inputs.push(Input::Key(key));
            }
        }
        Ok(std::mem::take(&mut self.wl.inbox.inputs))
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        for layer in self.wl.layers.drain(..) {
            for (surface, sub) in layer.subsurfaces {
                sub.destroy();
                surface.destroy();
            }
            layer.role.destroy();
            layer.surface.destroy();
        }
        if let Some(d) = self.g.cursor_device.take() {
            d.destroy();
        }
        let _ = self.connection.flush();
    }
}

fn bind(list: &GlobalList, qh: &QueueHandle<Wl>) -> anyhow::Result<Globals> {
    let compositor: WlCompositor = list
        .bind(qh, 4..=6, ())
        .context("the compositor has no wl_compositor")?;
    let subcompositor = list
        .bind(qh, 1..=1, ())
        .context("the compositor has no wl_subcompositor")?;
    let shm = list
        .bind(qh, 1..=1, ())
        .context("the compositor has no wl_shm")?;
    let layer_shell = list
        .bind(qh, 1..=4, ())
        .context("the compositor has no zwlr_layer_shell_v1")?;
    let seat = list.bind(qh, 1..=7, ()).ok();
    let viewporter = list.bind(qh, 1..=1, ()).ok();
    let cursor_shape = list.bind(qh, 1..=1, ()).ok();
    let idle_inhibit = list.bind(qh, 1..=1, ()).ok();
    Ok(Globals {
        compositor,
        subcompositor,
        shm,
        layer_shell,
        _seat: seat,
        viewporter,
        cursor_shape,
        cursor_device: None,
        idle_inhibit,
    })
}

impl Wl {
    fn layer_of(&self, surface: &WlSurface) -> Option<usize> {
        self.layers
            .iter()
            .position(|l| &l.surface == surface || l.subsurfaces.iter().any(|(s, _)| s == surface))
    }

    fn translate(&self, code: u32) -> Option<KeyPress> {
        let state = self.xkb.as_ref()?;
        let keycode = xkb::Keycode::new(code + 8);
        let sym = state.key_get_one_sym(keycode).raw();
        let active = |m| state.mod_name_is_active(m, xkb::STATE_MODS_EFFECTIVE);
        Some(KeyPress {
            sym,
            shift: active(xkb::MOD_NAME_SHIFT),
            ctrl: active(xkb::MOD_NAME_CTRL),
            alt: active(xkb::MOD_NAME_ALT),
        })
    }
}

/// Keys that repeat while held: moving, not deciding.
fn repeats(sym: u32) -> bool {
    use xkb::keysyms as k;
    matches!(
        sym,
        k::KEY_Left | k::KEY_Right | k::KEY_Up | k::KEY_Down | k::KEY_Tab | k::KEY_ISO_Left_Tab
    )
}

impl Dispatch<WlRegistry, GlobalListContents> for Wl {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::GlobalRemove { name } = event
            && let Some(i) = state.outputs.iter().position(|o| o.global == name)
        {
            state.outputs.remove(i);
        }
    }
}

impl Dispatch<WlOutput, u32> for Wl {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(o) = state.outputs.iter_mut().find(|o| o.global == *global) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => o.name = name,
            wl_output::Event::Scale { factor } => o.scale = factor,
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => o.mode = Some((width, height)),
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for Wl {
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
        {
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Wl {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                // SAFETY: the compositor's keymap, mapped read-only by xkbcommon.
                let keymap = unsafe {
                    xkb::Keymap::new_from_fd(
                        &state.xkb_context,
                        fd,
                        size as usize,
                        xkb::KEYMAP_FORMAT_TEXT_V1,
                        xkb::COMPILE_NO_FLAGS,
                    )
                };
                match keymap {
                    Ok(Some(keymap)) => state.xkb = Some(xkb::State::new(&keymap)),
                    _ => tracing::warn!("the compositor's keymap cannot be read"),
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(s),
                ..
            } => {
                let pressed = s == wl_keyboard::KeyState::Pressed;
                if pressed {
                    if let Some(k) = state.translate(key) {
                        if repeats(k.sym) && state.repeat_info.0 > 0 {
                            state.repeat = Some(Repeat {
                                code: key,
                                next: Instant::now()
                                    + Duration::from_millis(state.repeat_info.1.max(0) as u64),
                            });
                        } else {
                            state.repeat = None;
                        }
                        state.inbox.inputs.push(Input::Key(k));
                    }
                } else if state.repeat.as_ref().is_some_and(|r| r.code == key) {
                    state.repeat = None;
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(x) = &mut state.xkb {
                    x.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
            }
            wl_keyboard::Event::Leave { .. } => state.repeat = None,
            wl_keyboard::Event::RepeatInfo { rate, delay } => state.repeat_info = (rate, delay),
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for Wl {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                state.pointer_serial = serial;
                state.pointer_layer = state.layer_of(&surface);
                if let Some(layer) = state.pointer_layer {
                    state.inbox.inputs.push(Input::Enter {
                        layer,
                        x: surface_x,
                        y: surface_y,
                    });
                }
            }
            wl_pointer::Event::Leave { surface, .. } => {
                if let Some(layer) = state.layer_of(&surface) {
                    state.inbox.inputs.push(Input::Leave { layer });
                }
                state.pointer_layer = None;
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                if let Some(layer) = state.pointer_layer {
                    state.inbox.inputs.push(Input::Motion {
                        layer,
                        x: surface_x,
                        y: surface_y,
                    });
                }
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(s),
                ..
            } => {
                if let Some(layer) = state.pointer_layer {
                    state.inbox.inputs.push(Input::Button {
                        layer,
                        code: button,
                        pressed: s == wl_pointer::ButtonState::Pressed,
                    });
                }
            }
            wl_pointer::Event::AxisDiscrete {
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                discrete,
            } => {
                if let Some(layer) = state.pointer_layer {
                    state.inbox.inputs.push(Input::Wheel {
                        layer,
                        notches: f64::from(discrete),
                    });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSurface, ()> for Wl {
    fn event(
        state: &mut Self,
        surface: &WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(i) = state.layers.iter().position(|l| &l.surface == surface) else {
            return;
        };
        match event {
            wl_surface::Event::Enter { output } => {
                if let Some(o) = state.outputs.iter().find(|o| o.wl == output) {
                    state.layers[i].entered.push(o.global);
                }
            }
            wl_surface::Event::Leave { output } => {
                if let Some(o) = state.outputs.iter().find(|o| o.wl == output) {
                    let g = o.global;
                    state.layers[i].entered.retain(|e| *e != g);
                }
            }
            wl_surface::Event::PreferredBufferScale { factor } => {
                state.layers[i].preferred_scale = Some(factor);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, usize> for Wl {
    fn event(
        state: &mut Self,
        role: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                role.ack_configure(serial);
                if let Some(layer) = state.layers.get_mut(*index) {
                    let size = (width.max(1), height.max(1));
                    if layer.size != Some(size) {
                        layer.size = Some(size);
                        state.inbox.inputs.push(Input::Configured { layer: *index });
                    }
                }
            }
            zwlr_layer_surface_v1::Event::Closed => {
                if let Some(layer) = state.layers.get_mut(*index) {
                    layer.closed = true;
                }
                state.inbox.inputs.push(Input::Closed { layer: *index });
            }
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, Arc<AtomicBool>> for Wl {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        busy: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            busy.store(false, Ordering::Relaxed);
        }
    }
}

/// Requests only, or events we do not need.
macro_rules! ignore_events {
    ($($ty:ty => $event:ty),* $(,)?) => {
        $(
            impl Dispatch<$ty, ()> for Wl {
                fn event(_: &mut Self, _: &$ty, _: $event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
            }
        )*
    };
}

ignore_events!(
    WlCompositor => wayland_client::protocol::wl_compositor::Event,
    WlSubcompositor => wayland_client::protocol::wl_subcompositor::Event,
    WlSubsurface => wayland_client::protocol::wl_subsurface::Event,
    WlRegion => wayland_client::protocol::wl_region::Event,
    WlShm => wl_shm::Event,
    WlShmPool => wayland_client::protocol::wl_shm_pool::Event,
    ZwlrLayerShellV1 => zwlr_layer_shell_v1::Event,
    WpViewporter => wayland_protocols::wp::viewporter::client::wp_viewporter::Event,
    WpViewport => wayland_protocols::wp::viewporter::client::wp_viewport::Event,
    WpCursorShapeManagerV1 => wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::Event,
    WpCursorShapeDeviceV1 => wp_cursor_shape_device_v1::Event,
    ZwpIdleInhibitManagerV1 => wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibit_manager_v1::Event,
    ZwpIdleInhibitorV1 => wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::Event,
);
