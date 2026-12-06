//! The dialogs as scaena scenes on an overlay of the portal's own
//! (`overlay`), the way victi-lock shows its scene: `pleamar::embed` on
//! surfaces this process made and gave their roles.
//!
//! - `portal/picker.scn`: the source picker of a screen cast and of an
//!   interactive screenshot ([`super::sources`]);
//! - `portal/select.scn`: an area, or a colour under the loupe, on the
//!   outputs' frames as they were when the request came ([`super::select`],
//!   [`super::loupe`]);
//! - `portal/access.scn`: the Access dialog ([`super::access`]).
//!
//! Each dialog runs on a thread of its own with a Wayland connection of its
//! own, and dialogs come one at a time: a second request waits for the
//! first to be answered (or for its own cancellation). The theme is
//! `victi.toml`'s, read at each dialog, as the Settings portal serves it,
//! and so is the look whose style the dialogs wear ([`super::look`]).
//!
//! The scenes are found in `$VICTI_SCENES/portal/` (the shell's scenes, as
//! the session launcher names them; the scenes import the shell's `lib/`),
//! then `PREFIX/share/victi/scenes/portal/` next to the binary,
//! `/usr/share/victi/scenes/portal/`, and this checkout's `data/scenes/`.

use std::{
    collections::HashMap,
    os::fd::{AsRawFd, OwnedFd},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use anyhow::Context;
use futures_channel::oneshot;
use pleamar::embed::{
    Accessible, AccessibleRole, Event, Events, Host, IconOf, Instance, KeyState, Options, Scene,
    Sheet, Typed, View,
};
use victi_config::Appearance;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::wp::{
    cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape,
    viewporter::client::wp_viewport::WpViewport,
};

use super::{
    AccessAnswer, AccessQuestion, Cancel, CastAnswer, CastQuestion, ShotQuestion, Ui, access,
    loupe,
    overlay::{Input, KeyboardEvent, Overlay, Picture},
    select::{self, Frame, Mode, Select},
    sources::{self, Dialog, Entry, Press, Setup, Tab},
    srgb, theme,
    thumbs::{self, Thumbs},
};
use crate::{
    backend::{BoxFuture, LimenBackend},
    capture::CaptureClient,
    image::RgbaImage,
    source::{SourceInfo, SourceKind, cursor_modes, types},
};

/// Where the dialogs' scenes are, and what they read.
#[derive(Debug, Clone)]
pub struct PickerSettings {
    /// The folder holding `portal/picker.scn` (and the shell's `lib/`).
    pub scenes: PathBuf,
    /// Where `victi.toml` is.
    pub config_dir: Option<PathBuf>,
    /// The Wayland socket; `None` is `$WAYLAND_DISPLAY`.
    pub socket: Option<PathBuf>,
}

/// Where a package puts the scenes (`just install /usr`), and the last
/// place looked.
pub const INSTALLED_SCENES: &str = "/usr/share/victi/scenes";

/// The folders the scenes may be in, in order: `$VICTI_SCENES`,
/// `PREFIX/share/victi/scenes` next to the binary (`PREFIX/lib/victi-portal`),
/// this checkout's `data/scenes` in a debug build only (`cargo run`, the
/// tests: a release binary carries no path of the machine it was built
/// on), then [`INSTALLED_SCENES`].
pub fn scene_dirs(env: Option<std::ffi::OsString>, exe: Option<PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(dir) = env.filter(|d| !d.is_empty()) {
        out.push(PathBuf::from(dir));
    }
    if let Some(prefix) = exe
        .as_deref()
        .and_then(|e| e.parent())
        .and_then(|b| b.parent())
    {
        out.push(prefix.join("share/victi/scenes"));
    }
    #[cfg(debug_assertions)]
    out.push(PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/scenes"
    )));
    let installed = PathBuf::from(INSTALLED_SCENES);
    if !out.contains(&installed) {
        out.push(installed);
    }
    out
}

/// The first folder with the portal's scenes.
pub fn find_scenes() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    scene_dirs(std::env::var_os("VICTI_SCENES"), exe)
        .into_iter()
        .find(|d| d.join("portal/picker.scn").is_file())
}

/// Dialogs come one at a time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Waits for the dialog before this one, or for `cancel`.
fn wait_turn(cancel: &Cancel) -> Option<std::sync::MutexGuard<'static, ()>> {
    loop {
        match ONE_AT_A_TIME.try_lock() {
            Ok(g) => return Some(g),
            Err(std::sync::TryLockError::Poisoned(p)) => return Some(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        if cancel.is_cancelled() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// The interactive dialogs.
pub struct ScenePicker {
    backend: Arc<LimenBackend>,
    settings: PickerSettings,
}

impl ScenePicker {
    pub fn new(backend: Arc<LimenBackend>, settings: PickerSettings) -> Self {
        Self { backend, settings }
    }

    /// Runs `f` on a thread of its own, its turn once the dialog before it
    /// is done; `Ok(None)` if cancelled while waiting.
    fn spawn<T: Send + 'static>(
        &self,
        cancel: Cancel,
        f: impl FnOnce(Ctx) -> anyhow::Result<Option<T>> + Send + 'static,
    ) -> BoxFuture<anyhow::Result<Option<T>>> {
        let (tx, rx) = oneshot::channel();
        let ctx = Ctx {
            backend: Arc::clone(&self.backend),
            settings: self.settings.clone(),
            cancel: cancel.clone(),
        };
        std::thread::Builder::new()
            .name("dialog".into())
            .spawn(move || {
                let result = match wait_turn(&cancel) {
                    Some(_turn) => f(ctx),
                    None => Ok(None),
                };
                let _ = tx.send(result);
            })
            .expect("starting a thread");
        Box::pin(async move {
            rx.await
                .map_err(|_| anyhow::anyhow!("the dialog's thread died"))?
        })
    }
}

/// What a dialog's thread has.
struct Ctx {
    backend: Arc<LimenBackend>,
    settings: PickerSettings,
    cancel: Cancel,
}

impl Ctx {
    fn appearance(&self) -> Appearance {
        let Some(dir) = &self.settings.config_dir else {
            return Appearance::default();
        };
        match victi_config::load_dir::<victi_config::SharedConfig>(dir) {
            Ok(c) => c.appearance,
            Err(e) => {
                tracing::warn!("{e}; the dialog has the default appearance");
                Appearance::default()
            }
        }
    }

    /// The dialog `name` on `overlay`, in the look's style (`super::look`);
    /// in its own if the restyled one does not start.
    fn open_stage(
        &self,
        overlay: &Overlay,
        name: &str,
        appearance: &Appearance,
    ) -> anyhow::Result<Stage> {
        let own = &self.settings.scenes;
        let id = self
            .settings
            .config_dir
            .as_deref()
            .and_then(|d| victi_config::load_dir::<victi_config::SharedConfig>(d).ok())
            .map(|c| c.look.id)
            .unwrap_or_default();
        let styled = if id.is_empty() {
            own.clone()
        } else {
            super::look::scenes_for(own, &id)
        };
        if styled != *own {
            match Stage::open(overlay, &styled.join("portal").join(name), appearance) {
                Ok(stage) => return Ok(stage),
                Err(e) => tracing::warn!("{e:#}; the dialog in its own style"),
            }
        }
        Stage::open(overlay, &own.join("portal").join(name), appearance)
    }

    /// Each output's frame now, before anything of ours is shown.
    fn freeze(
        &self,
        capture: &CaptureClient,
        outputs: &[SourceInfo],
    ) -> Vec<(SourceInfo, RgbaImage)> {
        outputs
            .iter()
            .filter_map(|o| {
                let shot = async_io::block_on(crate::backend::with_timeout(
                    Duration::from_secs(10),
                    capture.screenshot(o, false),
                ));
                match shot {
                    Ok(image) => Some((o.clone(), image)),
                    Err(err) => {
                        tracing::warn!("no picture of {}: {err:#}", o.describe());
                        None
                    }
                }
            })
            .collect()
    }
}

/// A scene's instance on the overlay's connection, with the facts it was
/// sent (each is sent again only when it changes).
struct Stage {
    // Dropped in this order: sheets first (by the caller), the instance,
    // then the host.
    instance: Instance,
    events: Events,
    host: Host,
    sent: HashMap<String, String>,
}

impl Stage {
    fn open(overlay: &Overlay, path: &Path, appearance: &Appearance) -> anyhow::Result<Self> {
        let host = Host::new(&overlay.connection).map_err(|e| anyhow::anyhow!("{e}"))?;
        let events = Events::new().map_err(|e| anyhow::anyhow!("{e}"))?;
        let scene = Scene::load(
            path,
            Options {
                reduced_motion: appearance.reduced_motion,
                hot_reload: false,
            },
        )
        .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        let instance = scene.start(&events).map_err(|e| anyhow::anyhow!("{e}"))?;
        let mut stage = Self {
            instance,
            events,
            host,
            sent: HashMap::new(),
        };
        for line in theme::lines(appearance) {
            match line {
                theme::Line::Fact(n, v) => stage.fact(&n, v),
                theme::Line::Text(n, v) => stage.text(&n, &v),
            }
        }
        Ok(stage)
    }

    fn fact(&mut self, name: &str, value: impl ToString) {
        let value = value.to_string();
        let key = format!("f {name}");
        if self.sent.get(&key) != Some(&value) {
            self.instance.fact(name, &value);
            self.sent.insert(key, value);
        }
    }

    /// Where the dialog's own focus is, for assistive technologies: the
    /// zone of that name (`Instance::set_focus`), told when it changes.
    /// The dialogs keep the keyboard focus themselves (the scenes only draw
    /// the ring), so without this a screen reader would hear none move.
    fn focus(&mut self, zone: &str) {
        if self.sent.get("focus").map(String::as_str) != Some(zone) {
            self.instance.set_focus(Some(zone));
            self.sent.insert("focus".into(), zone.to_string());
        }
    }

    fn text(&mut self, name: &str, value: &str) {
        let key = format!("t {name}");
        if self.sent.get(&key).map(String::as_str) != Some(value) {
            self.instance.text(name, value);
            self.sent.insert(key, value.to_string());
        }
    }

    fn attach(
        &self,
        surface: &WlSurface,
        origin: (f32, f32),
        size: (u32, u32),
        scale: f64,
    ) -> anyhow::Result<Sheet> {
        self.instance
            .attach(
                &self.host,
                surface,
                View {
                    origin,
                    size,
                    scale: scale as f32,
                    // The whole overlay takes the pointer, not only the
                    // scene's zones: nothing behind it may be clicked.
                    input_region: false,
                    ..View::default()
                },
            )
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    fn events_fd(&self) -> i32 {
        self.events.as_raw_fd()
    }

    /// The dialog on the accessibility bus (AT-SPI): a dialog of the
    /// portal's named `name`, for screen readers. Told at once (not lazily):
    /// the dialogs are few and short, and a screen reader must find one the
    /// moment it shows. What it tells is what the dialog shows (its texts,
    /// buttons, tabs, cards and switches); the pictures are only drawn.
    fn expose(&self, name: &str) {
        self.instance.expose(Accessible {
            name: name.to_string(),
            role: AccessibleRole::Dialog,
            lazy: false,
            secret: Vec::new(),
        });
    }

    /// The scene's events; an error if it stopped.
    fn drain(&self) -> anyhow::Result<Vec<Event>> {
        let mut out = Vec::new();
        for (_, event) in self.events.drain() {
            match event {
                Event::Failed { error } => anyhow::bail!("the dialog's scene stopped: {error}"),
                Event::ConnectionLost { error } => {
                    anyhow::bail!("the compositor went away: {error}")
                }
                other => out.push(other),
            }
        }
        Ok(out)
    }
}

/// A pressed key, as scaena made it from the seat's keymap: its xkb name
/// (`Tab`, `ISO_Left_Tab`, `Return`, `a`) and the modifiers in effect.
#[derive(Debug, Clone, PartialEq, Eq)]
struct KeyPress {
    name: String,
    shift: bool,
    ctrl: bool,
    alt: bool,
}

impl KeyPress {
    fn of(t: &Typed) -> Self {
        Self {
            name: t.name.clone(),
            shift: t.mods.shift,
            ctrl: t.mods.ctrl,
            alt: t.mods.alt,
        }
    }
}

/// Keys that repeat while held: moving, not deciding.
fn repeats(name: &str) -> bool {
    matches!(
        name,
        "Left" | "Right" | "Up" | "Down" | "Tab" | "ISO_Left_Tab"
    )
}

/// The seat's keyboard for one dialog: the overlay's `wl_keyboard` events
/// handed to the scene's host (its keymap, modifiers and repeat), each key
/// given to the sheet with the keyboard (`Sheet::key_event`), which makes
/// its keysym and composed text and passes it to the scene; what it was
/// comes back here as a [`KeyPress`]. Moving keys repeat while held.
#[derive(Default)]
struct Keyboard {
    /// Keys a second and the delay before they repeat (ms), as said.
    repeat_info: Option<(i32, i32)>,
    /// The key held, and when it repeats next.
    held: Option<(u32, Instant)>,
}

impl Keyboard {
    /// When a held key repeats next.
    fn next(&self) -> Option<Instant> {
        self.held.map(|(_, at)| at)
    }

    /// The overlay's keyboard events since the last call, and a held key's
    /// repeats: the keys pressed, in order.
    fn take(
        &mut self,
        overlay: &mut Overlay,
        stage: &Stage,
        sheet: Option<&Sheet>,
    ) -> Vec<KeyPress> {
        let mut out = Vec::new();
        let translate = |code, state| match sheet {
            Some(s) => s.key_event(code, state),
            None => stage.host.keys().translate(code, state),
        };
        for event in overlay.take_keyboard() {
            match event {
                KeyboardEvent::Keymap(fd, size) => {
                    if let Err(e) = stage.host.keymap(fd, size) {
                        tracing::warn!("the compositor's keymap cannot be read: {e}");
                    }
                }
                KeyboardEvent::Modifiers([d, l, k, g]) => stage.host.modifiers(d, l, k, g),
                KeyboardEvent::Repeat(rate, delay) => {
                    stage.host.repeat_info(rate, delay);
                    self.repeat_info = Some((rate, delay));
                }
                KeyboardEvent::Focus(has) => {
                    if let Some(s) = sheet {
                        stage.instance.keyboard_focus(s, has);
                    }
                    if !has {
                        // `wl_keyboard.leave`: the modifiers held are let go
                        // in scaena's keys until the compositor says them
                        // again after the next enter, so a Shift held as the
                        // picker lost the keyboard is not held when it comes
                        // back (scaena's victi/library.md, "Input").
                        stage.host.keyboard_left();
                        self.held = None;
                    }
                }
                KeyboardEvent::Key(code, true) => {
                    let Some(t) = translate(code, KeyState::Pressed) else {
                        continue;
                    };
                    let key = KeyPress::of(&t);
                    let (rate, delay) = self.repeat_info.unwrap_or((25, 600));
                    self.held = (repeats(&key.name) && rate > 0).then(|| {
                        (
                            code,
                            Instant::now() + Duration::from_millis(delay.max(0) as u64),
                        )
                    });
                    out.push(key);
                }
                KeyboardEvent::Key(code, false) => {
                    let _ = translate(code, KeyState::Released);
                    if self.held.is_some_and(|(c, _)| c == code) {
                        self.held = None;
                    }
                }
            }
        }
        let now = Instant::now();
        if let Some((code, at)) = &mut self.held
            && *at <= now
        {
            let rate = self.repeat_info.map_or(25, |r| r.0).max(1);
            *at = now + Duration::from_millis((1000 / rate) as u64);
            // Only translated: the scene repeats a key it was given itself.
            if let Some(t) = translate(*code, KeyState::Repeated) {
                out.push(KeyPress::of(&t));
            }
        }
        out
    }

    /// How long a dialog's loop may wait: at most `timeout`, less when a
    /// held key repeats sooner.
    fn wait(&self, timeout: Duration) -> Duration {
        match self.next() {
            Some(at) => timeout.min(at.saturating_duration_since(Instant::now())),
            None => timeout,
        }
    }
}

/// Hands pointer input over to the scene and the cursor it asks for back.
fn forward_pointer(stage: &Stage, sheet: &Sheet, input: &Input) {
    match *input {
        Input::Enter { x, y, .. } => stage.instance.pointer_enter(sheet, x, y),
        Input::Motion { x, y, .. } => stage.instance.pointer_motion(sheet, x, y),
        Input::Leave { .. } => stage.instance.pointer_leave(sheet),
        Input::Button { code, pressed, .. } => stage.instance.button(sheet, code, pressed),
        _ => {}
    }
}

/// A pipe whose read end wakes a dialog's loop.
fn wake_pipe() -> anyhow::Result<(OwnedFd, Arc<OwnedFd>)> {
    let (r, w) = rustix::pipe::pipe_with(
        rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
    )
    .context("a pipe")?;
    Ok((r, Arc::new(w)))
}

fn empty_pipe(fd: &OwnedFd) {
    let mut buf = [0u8; 64];
    while matches!(rustix::io::read(fd, &mut buf), Ok(n) if n > 0) {}
}

/// A private folder for the dialog's pictures (frames of the screen),
/// removed with it.
struct PictureDir(PathBuf);

impl PictureDir {
    /// A new folder `victi-portal-UID-XXXXXX`, made as new and 0700 (as
    /// `mkdtemp`), in the runtime directory if that is the user's alone,
    /// else in `/tmp`. Never a name made before by someone else: a folder or
    /// a link another local user planted under a guessable name would get
    /// the pictures.
    fn new() -> anyhow::Result<Self> {
        let base = private_runtime_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
        let prefix = format!("victi-portal-{}", euid());
        Ok(Self(new_private_dir(&base, &prefix)?))
    }

    /// Writes `image` as `name.png` (a new file then renamed into place, so
    /// the scene never reads half of one) and gives the scene's path for it:
    /// the path with `?version`, which makes scaena read it again.
    fn write(&self, name: &str, image: &RgbaImage, version: u64) -> anyhow::Result<String> {
        let path = self.0.join(format!("{name}.png"));
        let tmp = self.0.join(format!("{name}.tmp.png"));
        image.save_png(&tmp)?;
        std::fs::rename(&tmp, &path)?;
        Ok(format!("{}?{version}", path.display()))
    }
}

fn euid() -> u32 {
    // SAFETY: geteuid cannot fail and touches nothing.
    unsafe { libc::geteuid() }
}

/// `$XDG_RUNTIME_DIR` if it is a folder of this user's that nobody else may enter.
fn private_runtime_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty())?);
    let m = std::fs::metadata(&dir).ok()?;
    (dir.is_absolute() && is_private(&m)).then_some(dir)
}

/// A folder, not a link, of this user's, closed to everyone else.
fn is_private(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    m.is_dir() && !m.file_type().is_symlink() && m.uid() == euid() && m.mode() & 0o077 == 0
}

/// `BASE/PREFIX-XXXXXX`, created here (a name already taken is never
/// used), 0700, and checked to be what was made.
fn new_private_dir(base: &Path, prefix: &str) -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    for _ in 0..64 {
        let mut bytes = [0u8; 6];
        rustix::rand::getrandom(&mut bytes, rustix::rand::GetRandomFlags::empty())?;
        let suffix: String = bytes
            .iter()
            .map(|b| char::from(b"abcdefghijklmnopqrstuvwxyz0123456789"[usize::from(*b) % 36]))
            .collect();
        let dir = base.join(format!("{prefix}-{suffix}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {
                let m = std::fs::symlink_metadata(&dir)?;
                anyhow::ensure!(
                    is_private(&m),
                    "{} is not a folder of ours alone",
                    dir.display()
                );
                return Ok(dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {}", dir.display())),
        }
    }
    anyhow::bail!(
        "no new folder {prefix}-XXXXXX could be made in {}",
        base.display()
    )
}

impl Drop for PictureDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Who asks, for the dialogs' words: the app id (as xdg-desktop-portal
/// gives it: the sandbox's, or empty for an unsandboxed program) as plain
/// text, without control characters and at most 64 characters long, or
/// "An application".
pub fn who(app_id: &str) -> String {
    let clean: String = app_id
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    if clean.trim().is_empty() {
        "An application".into()
    } else {
        clean
    }
}

/// How long a dialog is on screen before it takes a confirmation: keys or
/// clicks meant for the application that asked cannot confirm it.
const ARM: Duration = Duration::from_millis(500);

/// When the dialog's first frame was shown, to arm it [`ARM`] after.
struct Arming(Option<Instant>);

impl Arming {
    fn new() -> Self {
        Self(None)
    }

    /// Whether a confirmation counts now; `shown` is whether the dialog's
    /// frame has been handed to the compositor.
    fn armed(&mut self, shown: bool) -> bool {
        if self.0.is_none() && shown {
            self.0 = Some(Instant::now());
        }
        self.0.is_some_and(|t| t.elapsed() >= ARM)
    }
}

// ── the source picker ────────────────────────────────────────────────

/// What the picker is for.
enum Purpose {
    Cast,
    Shot,
}

/// The picker's answer.
struct Picked {
    choice: sources::Choice,
}

fn sources_key(k: &KeyPress) -> Option<sources::Key> {
    use sources::Key;
    Some(match k.name.as_str() {
        "Escape" => Key::Escape,
        "Return" | "KP_Enter" | "ISO_Enter" => Key::Enter,
        "space" => Key::Space,
        "Tab" if k.ctrl && k.shift => Key::PrevTab,
        "ISO_Left_Tab" if k.ctrl => Key::PrevTab,
        "Tab" if k.ctrl => Key::NextTab,
        "Tab" if k.shift => Key::BackTab,
        "ISO_Left_Tab" => Key::BackTab,
        "Tab" => Key::Tab,
        "Page_Up" | "KP_Page_Up" | "Prior" | "KP_Prior" if k.ctrl => Key::PrevTab,
        "Page_Down" | "KP_Page_Down" | "Next" | "KP_Next" if k.ctrl => Key::NextTab,
        "Page_Up" | "KP_Page_Up" | "Prior" | "KP_Prior" => Key::PageUp,
        "Page_Down" | "KP_Page_Down" | "Next" | "KP_Next" => Key::PageDown,
        "Left" | "KP_Left" => Key::Left,
        "Right" | "KP_Right" => Key::Right,
        "Up" | "KP_Up" => Key::Up,
        "Down" | "KP_Down" => Key::Down,
        "Home" | "KP_Home" => Key::Home,
        "End" | "KP_End" => Key::End,
        _ => return None,
    })
}

/// The select overlay's keys.
fn select_key(k: &KeyPress) -> Option<select::Key> {
    Some(match k.name.as_str() {
        "Escape" => select::Key::Escape,
        "Return" | "KP_Enter" => select::Key::Enter,
        "space" => select::Key::Space,
        "Left" | "KP_Left" => select::Key::Left,
        "Right" | "KP_Right" => select::Key::Right,
        "Up" | "KP_Up" => select::Key::Up,
        "Down" | "KP_Down" => select::Key::Down,
        _ => return None,
    })
}

/// The Access dialog's keys.
fn access_key(k: &KeyPress) -> Option<access::Key> {
    Some(match k.name.as_str() {
        "Escape" => access::Key::Escape,
        "Return" | "KP_Enter" => access::Key::Enter,
        "space" => access::Key::Space,
        "Tab" if k.shift => access::Key::BackTab,
        "ISO_Left_Tab" => access::Key::BackTab,
        "Tab" => access::Key::Tab,
        "Left" => access::Key::Left,
        "Right" => access::Key::Right,
        "Up" => access::Key::Up,
        "Down" => access::Key::Down,
        _ => return None,
    })
}

/// The pictures of the entries: path for the scene, by source id.
#[derive(Default)]
struct Pictures {
    paths: HashMap<String, String>,
    versions: u64,
    icons: HashMap<String, Option<String>>,
}

impl Pictures {
    fn icon(&mut self, app_id: &str, scale: f64) -> Option<String> {
        if app_id.is_empty() {
            return None;
        }
        self.icons
            .entry(app_id.to_string())
            .or_insert_with(|| {
                pleamar::embed::icon(IconOf::AppId(app_id), 20, scale as f32)
                    .map(|p| p.display().to_string())
            })
            .clone()
    }
}

/// The dialog's facts for the scene.
fn show_sources(stage: &mut Stage, dialog: &Dialog, pictures: &mut Pictures, scale: f64) {
    let view = dialog.view();
    stage.fact("tabs", view.tabs.len());
    for (k, t) in view.tabs.iter().enumerate() {
        stage.fact(&format!("tab.{k}.kind"), t.index());
    }
    stage.fact("tab", view.tab);
    let n = view.entries.len().min(24);
    stage.fact("n", n);
    for (i, entry) in view.entries.iter().take(24).enumerate() {
        let kind = match &entry.source {
            None => 2,
            Some(s) if s.kind == SourceKind::Output => 0,
            Some(_) => 1,
        };
        stage.fact(&format!("it.{i}.kind"), kind);
        stage.fact(&format!("it.{i}.chosen"), view.chosen[i]);
        stage.text(&format!("it.{i}.title"), &entry.title);
        stage.text(&format!("it.{i}.detail"), &entry.detail);
        let pic = entry
            .source
            .as_ref()
            .and_then(|s| pictures.paths.get(&s.id).cloned());
        stage.fact(&format!("it.{i}.has_pic"), pic.is_some());
        stage.text(&format!("it.{i}.pic"), pic.as_deref().unwrap_or(""));
        let icon = entry
            .source
            .as_ref()
            .filter(|s| s.kind == SourceKind::Window)
            .and_then(|s| pictures.icon(&s.app_id, scale));
        stage.fact(&format!("it.{i}.has_icon"), icon.is_some());
        stage.text(&format!("it.{i}.icon"), icon.as_deref().unwrap_or(""));
    }
    stage.fact("first_row", view.first_row);
    stage.fact("rows", view.rows);
    stage.fact("focus_kind", view.focus.kind());
    stage.fact(
        "focus_item",
        match view.focus {
            sources::Focus::Item(i) => i,
            _ => 0,
        },
    );
    stage.focus(&sources_zone(view.focus, view.tab));
    stage.fact("multiple", view.multiple);
    stage.fact("offer_pointer", view.pointer.is_some());
    stage.fact("pointer_on", view.pointer.unwrap_or(false));
    stage.fact("offer_remember", view.remember.is_some());
    stage.fact("remember_on", view.remember.unwrap_or(false));
    stage.fact("can_confirm", view.can_confirm);
}

/// The picker's zone (`picker.scn`) that has the focus: the shown tab,
/// a card, a switch (`portal/focusable.scn`'s `pswitch.N`, which the
/// library's name prefixes) or a button (`Focusable.pbutton.N`).
fn sources_zone(focus: sources::Focus, tab: usize) -> String {
    match focus {
        sources::Focus::Tabs => format!("tabhit.{tab}"),
        sources::Focus::Item(i) => format!("card.{i}"),
        sources::Focus::Pointer => "Focusable.pswitch.0".into(),
        sources::Focus::Remember => "Focusable.pswitch.1".into(),
        sources::Focus::Cancel => "Focusable.pbutton.0".into(),
        sources::Focus::Confirm => "Focusable.pbutton.1".into(),
    }
}

/// The Access dialog's zone (`access.scn`) that has the focus.
fn access_zone(focus: access::Focus) -> String {
    match focus {
        access::Focus::Toggle(j) => format!("Focusable.pswitch.{j}"),
        access::Focus::Deny => "Focusable.pbutton.0".into(),
        access::Focus::Grant => "Focusable.pbutton.1".into(),
    }
}

/// Grid rows shown: as many as the fullest tab needs, one or two.
fn rows_for(lists: &[Vec<Entry>]) -> usize {
    lists
        .iter()
        .map(|l| l.len().div_ceil(3))
        .max()
        .unwrap_or(1)
        .clamp(1, 2)
}

fn entries(sources: &[SourceInfo], kind: SourceKind) -> Vec<Entry> {
    sources
        .iter()
        .filter(|s| s.kind == kind)
        .map(Entry::of)
        .collect()
}

/// Shows the picker until the user decides.
#[allow(clippy::too_many_arguments)]
fn run_sources(
    ctx: &Ctx,
    capture: &CaptureClient,
    setup: Setup,
    tabs_entries: Vec<Vec<Entry>>,
    frozen: &[(SourceInfo, RgbaImage)],
    purpose: Purpose,
    words: (&str, &str, &str),
) -> anyhow::Result<Option<Picked>> {
    let appearance = ctx.appearance();
    let pictures_dir = PictureDir::new()?;
    let mut pictures = Pictures::default();
    for (source, image) in frozen {
        pictures.versions += 1;
        let path = pictures_dir.write(
            &format!("frozen-{}", pictures.versions),
            &image.fit_within((384, 216)),
            pictures.versions,
        )?;
        pictures.paths.insert(source.id.clone(), path);
    }
    let live_windows = setup.tabs.contains(&Tab::Windows);
    let mut dialog = Dialog::new(setup, tabs_entries);

    let mut overlay = Overlay::connect(ctx.settings.socket.as_deref())?;
    let layer = overlay.add_layer(None, true);
    overlay.wait_configured(Duration::from_secs(5))?;
    let size = overlay
        .layer(layer)
        .size
        .context("the overlay was closed at once")?;
    let mut stage = ctx.open_stage(&overlay, "picker.scn", &appearance)?;
    let scale = overlay.scale(layer);
    stage.fact("sw", size.0);
    stage.fact("sh", size.1);
    stage.text("title", words.0);
    stage.text("subtitle", words.1);
    stage.text("confirm_label", words.2);
    stage.text(
        "empty_text",
        match purpose {
            Purpose::Cast => "Nothing of this kind to share",
            Purpose::Shot => "Nothing of this kind to take",
        },
    );
    show_sources(&mut stage, &dialog, &mut pictures, scale);
    let mut sheet = Some(stage.attach(
        &overlay.layer(layer).surface.clone(),
        (0.0, 0.0),
        size,
        scale,
    )?);

    // Live miniatures of the windows.
    let (wake_r, wake_w) = wake_pipe()?;
    let (pic_tx, pic_rx) = mpsc::channel::<thumbs::Picture>();
    let mut thumbs = Thumbs::new();
    let follow_windows = |thumbs: &mut Thumbs, list: &[SourceInfo]| {
        for s in list.iter().filter(|s| s.kind == SourceKind::Window) {
            if !thumbs.has(&s.id) {
                thumbs.follow(
                    capture,
                    s.clone(),
                    (384, 216),
                    Duration::from_millis(500),
                    pic_tx.clone(),
                    Arc::clone(&wake_w),
                );
            }
        }
    };
    let mut known: Vec<SourceInfo> = Vec::new();
    if live_windows && let Ok(list) = async_io::block_on(capture.sources()) {
        follow_windows(&mut thumbs, &list);
        known = list;
    }
    let mut next_refresh = Instant::now() + Duration::from_secs(1);

    stage.expose(words.0);
    let mut keyboard = Keyboard::default();
    let mut arming = Arming::new();
    // A touchpad's finger travel short of a whole row of the grid.
    let mut finger_travel = 0.0;
    let outcome = loop {
        if ctx.cancel.is_cancelled() {
            break None;
        }
        let inputs = overlay.pump(
            keyboard.wait(Duration::from_millis(100)),
            &[stage.events_fd(), wake_r.as_raw_fd()],
        )?;
        let mut decided = None;
        for k in keyboard.take(&mut overlay, &stage, sheet.as_ref()) {
            if let Some(key) = sources_key(&k) {
                match dialog.key(key) {
                    sources::Outcome::Continue => {}
                    other => decided = Some(other),
                }
            }
        }
        for input in &inputs {
            match input {
                Input::Wheel { notches, .. } => dialog.scroll(notches.signum() as i32),
                Input::Fingers { dy, stop, .. } => {
                    let pitch = card_pitch(appearance.font_size);
                    let (rows, rest) = finger_rows(finger_travel, *dy, pitch);
                    finger_travel = rest;
                    if rows != 0 {
                        dialog.scroll(rows);
                    }
                    if *stop {
                        finger_travel = 0.0;
                    }
                }
                Input::Closed { .. } => anyhow::bail!("the compositor closed the picker"),
                Input::Configured { layer: l } if *l == layer => {
                    if let (Some(new), Some(s)) = (overlay.layer(layer).size, sheet.as_ref()) {
                        stage.fact("sw", new.0);
                        stage.fact("sh", new.1);
                        let _ = stage
                            .instance
                            .change()
                            .size(s, new, overlay.scale(layer) as f32)
                            .send();
                    }
                }
                other => {
                    if let Some(s) = &sheet {
                        forward_pointer(&stage, s, other);
                    }
                }
            }
        }
        for event in stage.drain()? {
            match event {
                Event::Emitted { name, value, .. } => {
                    let v = value.unwrap_or(0.0).max(0.0) as usize;
                    let press = match name.as_str() {
                        "press_tab" => Some(Press::Tab(v)),
                        "press_item" => Some(Press::Item(v)),
                        "press_pointer" => Some(Press::Pointer),
                        "press_remember" => Some(Press::Remember),
                        "press_cancel" => Some(Press::Cancel),
                        "press_confirm" => Some(Press::Confirm),
                        _ => None,
                    };
                    if let Some(p) = press {
                        match dialog.press(p) {
                            sources::Outcome::Continue => {}
                            other => decided = Some(other),
                        }
                    }
                }
                Event::Cursor { cursor, .. } => overlay.set_cursor(cursor.shape()),
                _ => {}
            }
        }
        // New miniatures.
        empty_pipe(&wake_r);
        while let Ok(p) = pic_rx.try_recv() {
            pictures.versions += 1;
            let name = format!("thumb-{}", p.id.replace(['/', '.'], "_"));
            match pictures_dir.write(&name, &p.image, pictures.versions) {
                Ok(path) => {
                    pictures.paths.insert(p.id, path);
                }
                Err(err) => tracing::debug!("a miniature: {err:#}"),
            }
        }
        // Windows that came or went.
        if live_windows && Instant::now() >= next_refresh {
            next_refresh = Instant::now() + Duration::from_secs(1);
            if let Ok(list) = async_io::block_on(capture.sources()) {
                let ids = |l: &[SourceInfo]| {
                    l.iter()
                        .filter(|s| s.kind == SourceKind::Window)
                        .map(|s| (s.id.clone(), s.title.clone()))
                        .collect::<Vec<_>>()
                };
                if ids(&list) != ids(&known) {
                    dialog.set_entries(Tab::Windows, entries(&list, SourceKind::Window));
                    follow_windows(&mut thumbs, &list);
                    known = list;
                }
            }
        }
        let shown = sheet.as_ref().is_some_and(|s| s.presented().is_some());
        let armed = arming.armed(shown);
        match decided {
            Some(sources::Outcome::Cancel) => break None,
            Some(sources::Outcome::Confirm(choice)) if armed => break Some(Picked { choice }),
            Some(sources::Outcome::Confirm(_)) => {
                tracing::info!("a confirmation before the picker was shown long enough: ignored")
            }
            _ => {}
        }
        show_sources(&mut stage, &dialog, &mut pictures, scale);
    };
    drop(thumbs);
    if let Some(s) = sheet.take() {
        stage.instance.detach(s);
    }
    drop(stage);
    drop(overlay);
    Ok(outcome)
}

// ── an area or a colour on the frozen frames ─────────────────────────

/// The outcome of [`run_select`]: the output's index in `frozen`, and the
/// area or the point in its pixels.
fn run_select(
    ctx: &Ctx,
    frozen: &[(SourceInfo, RgbaImage)],
    mode: Mode,
    app_id: &str,
) -> anyhow::Result<Option<select::Outcome>> {
    anyhow::ensure!(!frozen.is_empty(), "there is no output to choose on");
    let appearance = ctx.appearance();
    let rim = theme::accent(&appearance);
    let mut overlay = Overlay::connect(ctx.settings.socket.as_deref())?;
    // One overlay per output, in `frozen`'s order (at most four drawn).
    let mut placed: Vec<(usize, usize)> = Vec::new(); // (frozen index, layer)
    for (i, (source, _)) in frozen.iter().enumerate().take(4) {
        let Some(o) = overlay.output_named(&source.id) else {
            continue;
        };
        let layer = overlay.add_layer(Some(o), placed.is_empty());
        placed.push((i, layer));
    }
    anyhow::ensure!(
        !placed.is_empty(),
        "the overlay's connection sees none of the outputs"
    );
    overlay.wait_configured(Duration::from_secs(5))?;

    let mut stage = ctx.open_stage(&overlay, "select.scn", &appearance)?;
    stage.fact(
        "mode",
        match mode {
            Mode::Area => "area",
            Mode::Point => "colour",
        },
    );
    let mut frames = Vec::new();
    let mut viewports: Vec<Option<WpViewport>> = Vec::new();
    let mut frozen_pictures: Vec<Picture> = Vec::new();
    let mut sheets: Vec<Sheet> = Vec::new();
    let mut scene_surfaces = Vec::new();
    let mut loupes: Vec<WlSurface> = Vec::new();
    for (slot, (i, layer)) in placed.iter().enumerate() {
        let image = &frozen[*i].1;
        let size = overlay
            .layer(*layer)
            .size
            .unwrap_or((image.width, image.height));
        frames.push(Frame {
            logical: (f64::from(size.0), f64::from(size.1)),
            buffer: (image.width, image.height),
        });
        // The frozen frame on the overlay itself.
        let picture = overlay.picture(image.width, image.height, &image.to_argb8888())?;
        let mut viewport = None;
        overlay.show_picture(
            &overlay.layer(*layer).surface.clone(),
            &mut viewport,
            &picture,
            (image.width, image.height),
            size,
        );
        frozen_pictures.push(picture);
        viewports.push(viewport);
        // The scene over it, taking no pointer of its own.
        let surface = overlay.add_subsurface(*layer, false);
        let scale = f64::from(image.width) / f64::from(size.0.max(1));
        stage.fact(&format!("ow.{slot}"), size.0);
        stage.fact(&format!("oh.{slot}"), size.1);
        sheets.push(stage.attach(&surface, (slot as f32 * 16384.0, 0.0), size, scale)?);
        scene_surfaces.push(surface);
        // The loupe's pixels, above the scene.
        if mode == Mode::Point {
            let loupe = overlay.add_subsurface(*layer, false);
            overlay.raise_subsurface(*layer, &loupe, &scene_surfaces[slot]);
            loupes.push(loupe);
        }
    }
    stage.fact("hint.0", true);
    stage.text("asker", &who(app_id));
    let mut arming = Arming::new();
    let mut sel = Select::new(mode, frames.clone());
    overlay.set_cursor(Shape::Crosshair as u32);
    let mut loupe_pics: Vec<Picture> = Vec::new();
    let mut loupe_viewports: Vec<Option<WpViewport>> = loupes.iter().map(|_| None).collect();
    let mut loupe_shown: Vec<bool> = loupes.iter().map(|_| false).collect();
    let mut last_point = None;

    let slot_of = |layer: usize| placed.iter().position(|(_, l)| *l == layer);
    stage.expose(match mode {
        Mode::Area => "Select an area",
        Mode::Point => "Pick a colour",
    });
    // The first overlay has the keyboard: its scene's sheet hears the keys.
    let mut keyboard = Keyboard::default();
    let outcome = loop {
        if ctx.cancel.is_cancelled() {
            break None;
        }
        let inputs = overlay.pump(
            keyboard.wait(Duration::from_millis(100)),
            &[stage.events_fd()],
        )?;
        let mut decided = None;
        for k in keyboard.take(&mut overlay, &stage, sheets.first()) {
            match select_key(&k).map(|key| sel.key(key, k.shift)) {
                Some(select::Outcome::Continue) | None => {}
                Some(other) => decided = Some(other),
            }
        }
        for input in &inputs {
            let o = match input {
                Input::Enter { layer, x, y } | Input::Motion { layer, x, y } => {
                    if let Some(s) = slot_of(*layer) {
                        sel.motion(s, (*x, *y));
                        overlay.set_cursor(Shape::Crosshair as u32);
                    }
                    None
                }
                Input::Leave { layer } => {
                    if let Some(s) = slot_of(*layer) {
                        sel.leave(s);
                    }
                    None
                }
                Input::Button {
                    layer,
                    code: 0x110,
                    pressed,
                } => {
                    let at = sel.point().map(|(_, p)| p).unwrap_or((0.0, 0.0));
                    slot_of(*layer).map(|s| sel.button(s, at, *pressed))
                }
                Input::Closed { .. } => anyhow::bail!("the compositor closed the overlay"),
                _ => None,
            };
            match o {
                Some(select::Outcome::Continue) | None => {}
                Some(other) => decided = Some(other),
            }
        }
        let _ = stage.drain()?;
        let shown = sheets.first().is_some_and(|s| s.presented().is_some());
        let armed = arming.armed(shown);
        if let Some(d) = decided {
            match d {
                select::Outcome::Cancel => break None,
                select::Outcome::Area(..) | select::Outcome::Point(..) if !armed => {
                    tracing::info!("a choice before the overlay was shown long enough: ignored")
                }
                select::Outcome::Area(slot, rect) => {
                    break Some(select::Outcome::Area(placed[slot].0, rect));
                }
                select::Outcome::Point(slot, p) => {
                    break Some(select::Outcome::Point(placed[slot].0, p));
                }
                select::Outcome::Continue => {}
            }
        }
        // What each output shows.
        let point_slot = sel.point().map(|(s, _)| s);
        for (slot, (i, layer)) in placed.iter().enumerate() {
            let v = sel.view(slot);
            stage.fact(
                &format!("hint.{slot}"),
                point_slot.map_or(slot == 0, |p| p == slot),
            );
            match v.area {
                Some(r) => {
                    stage.fact(&format!("area.{slot}"), true);
                    stage.fact(&format!("ax.{slot}"), format!("{:.1}", r.x));
                    stage.fact(&format!("ay.{slot}"), format!("{:.1}", r.y));
                    stage.fact(&format!("aw.{slot}"), format!("{:.1}", r.w));
                    stage.fact(&format!("ah.{slot}"), format!("{:.1}", r.h));
                    let (_, _, bw, bh) = frames[slot].rect_to_buffer(r);
                    stage.text(&format!("size.{slot}"), &format!("{bw} × {bh}"));
                }
                None => stage.fact(&format!("area.{slot}"), false),
            }
            stage.fact("making", v.making);
            stage.fact(&format!("point.{slot}"), v.point.is_some());
            if let Some((x, y)) = v.point {
                stage.fact(&format!("px.{slot}"), format!("{x:.1}"));
                stage.fact(&format!("py.{slot}"), format!("{y:.1}"));
            }
            if mode != Mode::Point {
                continue;
            }
            // The loupe: drawn again when the point moved, hidden elsewhere.
            let image = &frozen[*i].1;
            let scale = f64::from(image.width) / frames[slot].logical.0.max(1.0);
            let style = loupe::Style::at_scale(scale, rim);
            let side = style.side();
            let logical_side = (f64::from(side) / scale).round() as u32;
            stage.fact("loupe", logical_side);
            match v.point {
                Some((x, y)) => {
                    let (bx, by) = frames[slot].to_buffer((x, y));
                    if last_point != Some((slot, bx, by)) {
                        last_point = Some((slot, bx, by));
                        let p = image.pixel(bx.min(image.width - 1), by.min(image.height - 1));
                        stage.fact("swatch_r", format!("{:.4}", f64::from(p[0]) / 255.0));
                        stage.fact("swatch_g", format!("{:.4}", f64::from(p[1]) / 255.0));
                        stage.fact("swatch_b", format!("{:.4}", f64::from(p[2]) / 255.0));
                        stage.text("hex", &loupe::hex([p[0], p[1], p[2]]));
                        let pixels = loupe::render(image, (bx, by), style);
                        // A picture the compositor is done with, or a new one.
                        loupe_pics.retain(Overlay::busy);
                        let pic = overlay.picture(side, side, &pixels)?;
                        let (lw, lh) = (frames[slot].logical.0, frames[slot].logical.1);
                        let ls = f64::from(logical_side);
                        let lx = if x + 24.0 + ls > lw {
                            x - 24.0 - ls
                        } else {
                            x + 24.0
                        };
                        let ly = if y - 24.0 - ls < 0.0 {
                            y + 24.0
                        } else {
                            y - 24.0 - ls
                        };
                        let _ = lh;
                        overlay.move_subsurface(
                            *layer,
                            &loupes[slot],
                            lx.round() as i32,
                            ly.round() as i32,
                        );
                        overlay.show_picture(
                            &loupes[slot],
                            &mut loupe_viewports[slot],
                            &pic,
                            (side, side),
                            (logical_side, logical_side),
                        );
                        overlay.commit(*layer);
                        loupe_pics.push(pic);
                        loupe_shown[slot] = true;
                    }
                }
                None if loupe_shown[slot] => {
                    loupes[slot].attach(None, 0, 0);
                    loupes[slot].commit();
                    loupe_shown[slot] = false;
                    if last_point.is_some_and(|(s, _, _)| s == slot) {
                        last_point = None;
                    }
                }
                None => {}
            }
        }
    };
    for sheet in sheets {
        stage.instance.detach(sheet);
    }
    drop(stage);
    drop(loupe_pics);
    drop(frozen_pictures);
    for v in viewports.into_iter().chain(loupe_viewports).flatten() {
        v.destroy();
    }
    drop(overlay);
    Ok(outcome)
}

// ── the Access dialog ────────────────────────────────────────────────

fn run_access(ctx: &Ctx, q: &AccessQuestion) -> anyhow::Result<Option<access::Outcome>> {
    let appearance = ctx.appearance();
    let mut overlay = Overlay::connect(ctx.settings.socket.as_deref())?;
    let layer = overlay.add_layer(None, true);
    overlay.wait_configured(Duration::from_secs(5))?;
    let size = overlay
        .layer(layer)
        .size
        .context("the overlay was closed at once")?;
    let scale = overlay.scale(layer);
    let mut stage = ctx.open_stage(&overlay, "access.scn", &appearance)?;
    let mut dialog = access::Dialog::new(q.toggles.iter().map(|(_, _, on)| *on).collect());
    stage.fact("sw", size.0);
    stage.fact("sh", size.1);
    let icon = if q.icon.is_empty() {
        None
    } else {
        pleamar::embed::icon(IconOf::Name(&q.icon), 48, scale as f32)
            .map(|p| p.display().to_string())
    };
    stage.fact("has_icon", icon.is_some());
    stage.text("icon", icon.as_deref().unwrap_or(""));
    stage.text("title", &q.title);
    stage.text("subtitle", &q.subtitle);
    stage.text("body", &q.body);
    stage.fact("has_picture", q.picture.is_some());
    stage.text(
        "picture",
        &q.picture
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
    );
    stage.text(
        "deny_label",
        if q.deny_label.is_empty() {
            "Deny"
        } else {
            &q.deny_label
        },
    );
    stage.text(
        "grant_label",
        if q.grant_label.is_empty() {
            "Allow"
        } else {
            &q.grant_label
        },
    );
    let shown = q.toggles.len().min(4);
    stage.fact("nt", shown);
    for (j, (_, label, _)) in q.toggles.iter().take(4).enumerate() {
        stage.text(&format!("tg.{j}.label"), label);
    }
    let show = |stage: &mut Stage, d: &access::Dialog| {
        for (j, on) in d.toggles().iter().take(4).enumerate() {
            stage.fact(&format!("tg.{j}.on"), *on);
        }
        stage.fact("focus_kind", d.focus().kind());
        stage.fact(
            "focus_item",
            match d.focus() {
                access::Focus::Toggle(j) => j,
                _ => 0,
            },
        );
        stage.focus(&access_zone(d.focus()));
    };
    show(&mut stage, &dialog);
    let sheet = stage.attach(
        &overlay.layer(layer).surface.clone(),
        (0.0, 0.0),
        size,
        scale,
    )?;
    stage.expose(if q.title.is_empty() {
        "Allow access"
    } else {
        &q.title
    });
    let mut keyboard = Keyboard::default();
    let mut arming = Arming::new();
    let outcome = loop {
        if ctx.cancel.is_cancelled() {
            break None;
        }
        let inputs = overlay.pump(
            keyboard.wait(Duration::from_millis(100)),
            &[stage.events_fd()],
        )?;
        let mut decided = None;
        for k in keyboard.take(&mut overlay, &stage, Some(&sheet)) {
            if let Some(key) = access_key(&k) {
                match dialog.key(key) {
                    access::Outcome::Continue => {}
                    other => decided = Some(other),
                }
            }
        }
        for input in &inputs {
            match input {
                Input::Closed { .. } => anyhow::bail!("the compositor closed the dialog"),
                other => forward_pointer(&stage, &sheet, other),
            }
        }
        for event in stage.drain()? {
            match event {
                Event::Emitted { name, value, .. } => {
                    let press = match name.as_str() {
                        "press_toggle" => {
                            Some(access::Press::Toggle(value.unwrap_or(0.0).max(0.0) as usize))
                        }
                        "press_deny" => Some(access::Press::Deny),
                        "press_grant" => Some(access::Press::Grant),
                        _ => None,
                    };
                    if let Some(p) = press {
                        match dialog.press(p) {
                            access::Outcome::Continue => {}
                            other => decided = Some(other),
                        }
                    }
                }
                Event::Cursor { cursor, .. } => overlay.set_cursor(cursor.shape()),
                _ => {}
            }
        }
        let armed = arming.armed(sheet.presented().is_some());
        match decided {
            Some(access::Outcome::Grant(_)) if !armed => {
                tracing::info!("a grant before the dialog was shown long enough: ignored")
            }
            Some(d) => break Some(d),
            None => {}
        }
        show(&mut stage, &dialog);
    };
    stage.instance.detach(sheet);
    drop(stage);
    drop(overlay);
    Ok(outcome)
}

// ── the questions ────────────────────────────────────────────────────

impl Ui for ScenePicker {
    fn choose_sources(
        &self,
        q: CastQuestion,
        cancel: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<CastAnswer>>> {
        self.spawn(cancel, move |ctx| {
            let capture = ctx.backend.capture()?;
            let allowed = if q.types == 0 {
                types::MONITOR
            } else {
                q.types
            };
            let mut tabs = Vec::new();
            let mut lists = Vec::new();
            if allowed & types::MONITOR != 0 {
                tabs.push(Tab::Screens);
                lists.push(entries(&q.sources, SourceKind::Output));
            }
            if allowed & types::WINDOW != 0 {
                tabs.push(Tab::Windows);
                lists.push(entries(&q.sources, SourceKind::Window));
            }
            anyhow::ensure!(
                !tabs.is_empty(),
                "the application asked for nothing that can be shared"
            );
            let outputs: Vec<SourceInfo> = if allowed & types::MONITOR != 0 {
                q.sources
                    .iter()
                    .filter(|s| s.kind == SourceKind::Output)
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
            // A picture of each screen before the picker covers them.
            let frozen = ctx.freeze(&capture, &outputs);
            let visible_cursor =
                q.cursor_mode == cursor_modes::EMBEDDED || q.cursor_mode == cursor_modes::METADATA;
            let setup = Setup {
                tabs,
                multiple: q.multiple,
                pointer: visible_cursor.then_some(true),
                remember: (q.persist_mode != 0).then_some(false),
                columns: 3,
                rows: rows_for(&lists),
            };
            let what = match (
                allowed & types::MONITOR != 0,
                allowed & types::WINDOW != 0,
                q.multiple,
            ) {
                (true, true, true) => "screens or windows",
                (true, true, false) => "a screen or a window",
                (true, false, true) => "screens",
                (true, false, false) => "a screen",
                (false, _, true) => "windows",
                (false, _, false) => "a window",
            };
            let subtitle = format!(
                "{} wants to see {what}. Choose what to share.",
                who(&q.app_id)
            );
            let picked = run_sources(
                &ctx,
                &capture,
                setup,
                lists,
                &frozen,
                Purpose::Cast,
                ("Share your screen", &subtitle, "Share"),
            )?;
            Ok(picked.map(|p| CastAnswer {
                sources: p.choice.sources,
                cursor_mode: match p.choice.pointer {
                    Some(false) => cursor_modes::HIDDEN,
                    _ => q.cursor_mode,
                },
                remember: p.choice.remember,
            }))
        })
    }

    fn screenshot(
        &self,
        q: ShotQuestion,
        cancel: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<RgbaImage>>> {
        self.spawn(cancel, move |ctx| {
            let capture = ctx.backend.capture()?;
            let sources = async_io::block_on(capture.sources())?;
            let outputs: Vec<SourceInfo> = sources
                .iter()
                .filter(|s| s.kind == SourceKind::Output)
                .cloned()
                .collect();
            // The screens as they were when the request came: what a
            // screen or an area is taken from.
            let frozen = ctx.freeze(&capture, &outputs);
            anyhow::ensure!(!frozen.is_empty(), "no picture of any screen");
            let region_entry = vec![Entry {
                source: None,
                title: "Select an area".into(),
                detail: "Drag over the screen".into(),
            }];
            let (tabs, lists): (Vec<Tab>, Vec<Vec<Entry>>) = match q.target {
                Some(4) => (Vec::new(), Vec::new()),
                Some(1) => (
                    vec![Tab::Screens],
                    vec![entries(&sources, SourceKind::Output)],
                ),
                Some(2) => (
                    vec![Tab::Windows],
                    vec![entries(&sources, SourceKind::Window)],
                ),
                _ => (
                    vec![Tab::Screens, Tab::Windows, Tab::Region],
                    vec![
                        entries(&sources, SourceKind::Output),
                        entries(&sources, SourceKind::Window),
                        region_entry,
                    ],
                ),
            };
            let region = if tabs.is_empty() {
                true
            } else {
                let setup = Setup {
                    tabs,
                    multiple: false,
                    pointer: None,
                    remember: None,
                    columns: 3,
                    rows: rows_for(&lists),
                };
                let subtitle = format!(
                    "{} asks for a screenshot. Choose what it shows.",
                    who(&q.app_id)
                );
                let Some(picked) = run_sources(
                    &ctx,
                    &capture,
                    setup,
                    lists,
                    &frozen,
                    Purpose::Shot,
                    ("Take a screenshot", &subtitle, "Take screenshot"),
                )?
                else {
                    return Ok(None);
                };
                if !picked.choice.region {
                    let source = picked
                        .choice
                        .sources
                        .into_iter()
                        .next()
                        .context("nothing chosen")?;
                    return match source.kind {
                        SourceKind::Output => Ok(frozen
                            .iter()
                            .find(|(s, _)| s.id == source.id)
                            .map(|(_, image)| image.clone())),
                        SourceKind::Window => {
                            let image = async_io::block_on(crate::backend::with_timeout(
                                Duration::from_secs(10),
                                capture.screenshot(&source, false),
                            ))?;
                            Ok(Some(image))
                        }
                    };
                }
                true
            };
            debug_assert!(region);
            match run_select(&ctx, &frozen, Mode::Area, &q.app_id)? {
                Some(select::Outcome::Area(i, (x, y, w, h))) => {
                    Ok(Some(frozen[i].1.crop(x, y, w, h)))
                }
                _ => Ok(None),
            }
        })
    }

    fn pick_color(
        &self,
        app_id: String,
        cancel: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<[f64; 3]>>> {
        self.spawn(cancel, move |ctx| {
            let capture = ctx.backend.capture()?;
            let sources = async_io::block_on(capture.sources())?;
            let outputs: Vec<SourceInfo> = sources
                .into_iter()
                .filter(|s| s.kind == SourceKind::Output)
                .collect();
            let frozen = ctx.freeze(&capture, &outputs);
            match run_select(&ctx, &frozen, Mode::Point, &app_id)? {
                Some(select::Outcome::Point(i, (x, y))) => Ok(Some(srgb(frozen[i].1.pixel(x, y)))),
                _ => Ok(None),
            }
        })
    }

    fn access(&self, q: AccessQuestion, cancel: Cancel) -> BoxFuture<anyhow::Result<AccessAnswer>> {
        let fallback: Vec<(String, String)> = q
            .toggles
            .iter()
            .map(|(id, _, on)| (id.clone(), on.to_string()))
            .collect();
        let ids: Vec<String> = q.toggles.iter().map(|(id, _, _)| id.clone()).collect();
        let asked = self.spawn(cancel, move |ctx| run_access(&ctx, &q));
        Box::pin(async move {
            Ok(match asked.await? {
                Some(access::Outcome::Grant(on)) => AccessAnswer {
                    granted: true,
                    toggles: ids
                        .into_iter()
                        .zip(on)
                        .map(|(id, v)| (id, v.to_string()))
                        .collect(),
                },
                _ => AccessAnswer {
                    granted: false,
                    toggles: fallback,
                },
            })
        })
    }
}

/// The height of a row of the picker's grid in logical pixels: a card and
/// the gap under it, as picker.scn lays them out (`card_h + gap`: a 108 px
/// thumbnail, 44 px for its name, `space_2` above and below, `space_3`
/// between rows, all growing with the font size, `ui = font_size / 11`).
fn card_pitch(font_size: f64) -> f64 {
    (108.0 + 44.0 + 2.0 * 8.0 + 12.0) * (font_size / 11.0)
}

/// A touchpad's fingers move the grid a row for every row they travel: what
/// came (`dy`, pixels, down positive) added to what was short of a row
/// before, as whole rows and what is left. A turn the other way starts again
/// from nothing.
fn finger_rows(travel: f64, dy: f64, pitch: f64) -> (i32, f64) {
    let sum = if travel * dy < 0.0 { dy } else { travel + dy };
    let rows = (sum / pitch).trunc();
    (rows as i32, sum - rows * pitch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingers_move_the_grid_a_row_for_every_row_they_travel() {
        let pitch = card_pitch(11.0);
        assert_eq!(pitch, 180.0);
        assert_eq!(card_pitch(16.5), 270.0);
        // Twenty parts of 10 px: one row at the eighteenth, 20 px left.
        let (mut travel, mut rows) = (0.0, 0);
        for _ in 0..20 {
            let (r, rest) = finger_rows(travel, 10.0, pitch);
            rows += r;
            travel = rest;
        }
        assert_eq!((rows, travel), (1, 20.0));
        // A whole fling at once: as many rows as it is worth.
        assert_eq!(finger_rows(0.0, 400.0, pitch), (2, 40.0));
        // The other way starts again from nothing.
        assert_eq!(finger_rows(20.0, -190.0, pitch), (-1, -10.0));
    }

    #[test]
    fn the_pictures_folder_is_new_and_ours_alone() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let base =
            std::env::temp_dir().join(format!("victi-portal-pictures-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir(&base).unwrap();
        let a = new_private_dir(&base, "victi-portal-1").unwrap();
        let b = new_private_dir(&base, "victi-portal-1").unwrap();
        assert_ne!(a, b);
        for d in [&a, &b] {
            let m = std::fs::symlink_metadata(d).unwrap();
            assert!(m.is_dir() && m.mode() & 0o777 == 0o700, "{:o}", m.mode());
            assert!(
                d.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("victi-portal-1-")
            );
        }
        // A folder that others may enter, or a link, is not private.
        let open = base.join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!is_private(&std::fs::metadata(&open).unwrap()));
        std::os::unix::fs::symlink(&a, base.join("link")).unwrap();
        assert!(!is_private(
            &std::fs::symlink_metadata(base.join("link")).unwrap()
        ));
        assert!(is_private(&std::fs::metadata(&a).unwrap()));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn the_scenes_are_looked_for_in_order() {
        let dirs = scene_dirs(
            Some("/x/scenes".into()),
            Some("/opt/victi/bin/victi-portal".into()),
        );
        assert_eq!(dirs[0], PathBuf::from("/x/scenes"));
        assert_eq!(dirs[1], PathBuf::from("/opt/victi/share/victi/scenes"));
        // The installed location last; the sources' only in a debug build.
        assert_eq!(dirs.last(), Some(&PathBuf::from(INSTALLED_SCENES)));
        let sources = dirs
            .iter()
            .any(|p| p.starts_with(env!("CARGO_MANIFEST_DIR")));
        assert_eq!(sources, cfg!(debug_assertions));
        assert_eq!(dirs.len(), if cfg!(debug_assertions) { 4 } else { 3 });
        // Installed in /usr: looked for once.
        let usr = scene_dirs(None, Some("/usr/lib/victi-portal".into()));
        assert_eq!(usr[0], PathBuf::from(INSTALLED_SCENES));
        assert_eq!(
            usr.iter()
                .filter(|p| *p == &PathBuf::from(INSTALLED_SCENES))
                .count(),
            1
        );
        assert_eq!(
            scene_dirs(Some("".into()), None).last(),
            Some(&PathBuf::from(INSTALLED_SCENES))
        );
    }

    /// The zones the focus is told on are the ones the scenes write (a
    /// renamed zone would leave a screen reader hearing nothing; the names
    /// on screen are checked over AT-SPI by tests/atspi.rs).
    #[test]
    fn the_focus_is_told_on_zones_the_scenes_have() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/scenes/portal");
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
        let (picker, access_scn, focusable) = (
            read("picker.scn"),
            read("access.scn"),
            read("focusable.scn"),
        );
        assert!(focusable.contains("library Focusable {"));
        assert!(focusable.contains("zone box pbutton.$id {"));
        assert!(focusable.contains("zone box pswitch.$id {"));
        assert!(picker.contains("zone box tabhit.$k {"));
        assert!(picker.contains("zone box card.$i {"));
        for (focus, zone, call) in [
            (sources::Focus::Tabs, "tabhit.1", None),
            (sources::Focus::Item(4), "card.4", None),
            (
                sources::Focus::Pointer,
                "Focusable.pswitch.0",
                Some("NamedSwitch(0, pointer_on"),
            ),
            (
                sources::Focus::Remember,
                "Focusable.pswitch.1",
                Some("NamedSwitch(1, remember_on"),
            ),
            (
                sources::Focus::Cancel,
                "Focusable.pbutton.0",
                Some("NamedButton(0, \"Cancel\""),
            ),
            (
                sources::Focus::Confirm,
                "Focusable.pbutton.1",
                Some("NamedButton(1, confirm_label"),
            ),
        ] {
            assert_eq!(sources_zone(focus, 1), zone);
            if let Some(call) = call {
                assert!(picker.contains(call), "{call}");
            }
        }
        for (focus, zone, call) in [
            (
                access::Focus::Toggle(2),
                "Focusable.pswitch.2",
                "NamedSwitch(j, tg[j].on",
            ),
            (
                access::Focus::Deny,
                "Focusable.pbutton.0",
                "NamedButton(0, deny_label",
            ),
            (
                access::Focus::Grant,
                "Focusable.pbutton.1",
                "NamedButton(1, grant_label",
            ),
        ] {
            assert_eq!(access_zone(focus), zone);
            assert!(access_scn.contains(call), "{call}");
        }
    }

    /// The scenes this checkout ships load (with the shell's library next
    /// to it, as `data/scenes/lib` links to).
    #[test]
    fn the_portal_s_scenes_load() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/scenes");
        if !dir.join("lib/tokens.scn").exists() {
            eprintln!("skipping: no victi-shell/lib next to this checkout");
            return;
        }
        for name in ["picker.scn", "select.scn", "access.scn"] {
            let scene = Scene::load(dir.join("portal").join(name), Options::default());
            assert!(scene.is_ok(), "{name}: {:?}", scene.err());
        }
    }

    #[test]
    fn keys_for_the_picker() {
        let k = |name: &str, shift, ctrl| KeyPress {
            name: name.into(),
            shift,
            ctrl,
            alt: false,
        };
        assert_eq!(
            sources_key(&k("Tab", false, false)),
            Some(sources::Key::Tab)
        );
        assert_eq!(
            sources_key(&k("ISO_Left_Tab", true, false)),
            Some(sources::Key::BackTab)
        );
        assert_eq!(
            sources_key(&k("Tab", false, true)),
            Some(sources::Key::NextTab)
        );
        assert_eq!(
            sources_key(&k("ISO_Left_Tab", true, true)),
            Some(sources::Key::PrevTab)
        );
        assert_eq!(
            sources_key(&k("Next", false, true)),
            Some(sources::Key::NextTab)
        );
        assert_eq!(
            sources_key(&k("Escape", false, false)),
            Some(sources::Key::Escape)
        );
        assert_eq!(sources_key(&k("a", false, false)), None);
    }

    /// The keys as scaena makes them from a keymap (here US international,
    /// with dead keys, and Russian): the dialogs' keys are the same keys
    /// whatever the layout; a dead key and what it composes are no key of
    /// theirs, and Shift+Tab is Shift+Tab.
    #[test]
    fn keys_through_scaena_whatever_the_layout() {
        use pleamar::embed::Keys;
        // Linux key codes.
        const ESC: u32 = 1;
        const TAB: u32 = 15;
        const APOSTROPHE: u32 = 40;
        const E: u32 = 18;
        const ENTER: u32 = 28;
        const LEFT: u32 = 105;
        let press = |keys: &Keys, code| {
            let t = keys.translate(code, KeyState::Pressed).expect("a keymap");
            keys.translate(code, KeyState::Released);
            t
        };
        for (layout, variant) in [("us", "intl"), ("ru", "")] {
            let keys = Keys::default();
            if let Err(e) = keys.keymap_names(layout, variant, None) {
                eprintln!("skipping {layout}: {e}");
                continue;
            }
            for (code, want) in [
                (ESC, sources::Key::Escape),
                (TAB, sources::Key::Tab),
                (ENTER, sources::Key::Enter),
                (LEFT, sources::Key::Left),
            ] {
                let t = press(&keys, code);
                assert_eq!(
                    sources_key(&KeyPress::of(&t)),
                    Some(want),
                    "{layout}: {t:?}"
                );
            }
            // Shift held, as wl_keyboard.modifiers says it (Shift is mod bit 0).
            keys.modifiers(1, 0, 0, 0);
            let t = press(&keys, TAB);
            assert_eq!(
                sources_key(&KeyPress::of(&t)),
                Some(sources::Key::BackTab),
                "{layout}: {t:?}"
            );
            keys.modifiers(0, 0, 0, 0);
        }
        // A dead key waits, and what it composes types é: neither moves.
        let keys = Keys::default();
        if keys.keymap_names("us", "intl", None).is_ok() {
            let dead = press(&keys, APOSTROPHE);
            assert!(dead.composing, "{dead:?}");
            assert_eq!(sources_key(&KeyPress::of(&dead)), None);
            let e = press(&keys, E);
            assert_eq!(e.text.as_deref(), Some("é"), "{e:?}");
            assert_eq!(sources_key(&KeyPress::of(&e)), None);
            assert_eq!(access_key(&KeyPress::of(&e)), None);
            assert_eq!(select_key(&KeyPress::of(&e)), None);
        }
    }
}
