# victi-portal architecture

## Role

Applications ask `xdg-desktop-portal` for things Wayland does not give them directly. `victi-portal` answers the requests that touch the screen, the session and the theme, and asks the user when a request needs a person's decision. It is a separate process so that PipeWire and D-Bus stay out of the compositor, and a failure here costs a screen share, not the session.

## What it implements

| Portal interface | Served by | State |
|---|---|---|
| `org.freedesktop.impl.portal.ScreenCast` (version 5) | `victi-portal` | done: outputs and windows chosen in the picker, dmabuf and shared memory, hidden, embedded or metadata cursor, restore tokens backed by revocable grants |
| `org.freedesktop.impl.portal.Screenshot` (version 3) | `victi-portal` | done: non-interactive; interactive (a screen, a window, or an area dragged on a frozen frame; `target` 1, 2, 4); `PickColor` under a loupe |
| `org.freedesktop.impl.portal.Access` | `victi-portal` | done: the scene dialog (the frontend asks it before screenshots and wallpapers) |
| `org.freedesktop.impl.portal.Inhibit` | `victi-portal` | done: suspend and idle (logind, limen's idle inhibitor); logout and user switch have nothing to hold them; monitors hear the lock |
| `org.freedesktop.impl.portal.Wallpaper` | `victi-portal` | done: copied, previewed, handed to `victi-shell msg wallpaper set` (see Wallpaper below for the arguments) |
| `org.freedesktop.impl.portal.Settings` (version 2) | `victi-portal` | done: `ReadAll`, `Read`, `SettingChanged`; colour scheme, accent, contrast, reduced motion, and the `org.gnome.desktop.interface` keys that map (below) |
| `org.freedesktop.ScreenSaver`, `org.freedesktop.PowerManagement.Inhibit` (not portals: the session bus's older APIs) | `victi-portal` | done: `Inhibit`/`UnInhibit` for programs outside a sandbox, held as `Inhibit`'s idle and suspend (see Inhibit) |
| `org.freedesktop.impl.portal.Notification` | `xdg-desktop-portal-gtk` | it sends to `org.freedesktop.Notifications`: the shell's notifications (tested) |
| `org.freedesktop.impl.portal.RemoteDesktop` | nobody | designed below: needs a virtual pointer in limen |
| `org.freedesktop.impl.portal.GlobalShortcuts` | nobody | designed below: needs metator to bind keys for applications |
| `FileChooser` and the rest | `xdg-desktop-portal-gtk` | `data/victi-portals.conf` routes them |

The bus name is `org.freedesktop.impl.portal.desktop.victi`, the object `/org/freedesktop/portal/desktop`; the shell's interface (`org.victi.portal.Captures1`) is at `/org/victi/portal` on the same name. The same connection also asks for `org.freedesktop.ScreenSaver`, `org.freedesktop.PowerManagement` and `org.freedesktop.PowerManagement.Inhibit` (see Inhibit). xdg-desktop-portal finds the backend through `data/victi.portal` and chooses it through `data/victi-portals.conf` (`XDG_CURRENT_DESKTOP=victi`). The process is started by D-Bus activation through its systemd user unit (`data/victi-portal.service`).

## Connections, made when needed

Nothing is connected at start. The Wayland connection to limen (`CaptureClient`) is made on the first question about the screen, PipeWire on the first screen cast (`LimenBackend::capture`, `LimenBackend::pipewire`). So `Settings` answers whatever else is missing, and `Screenshot` works without PipeWire. While PipeWire is missing, `ScreenCast.Start` answers 2 (the frontend tells the application the request failed).

A connection that died is made again on the next use: the capture client and the PipeWire thread each keep an `alive` flag that their thread clears when the compositor or the daemon goes away. When that happens every stream it carried ends, and their sessions are closed (`Closed`). Each stream request carries the capture client it captures through, so a stream of the old connection never touches the new one, and stream ids are unique in the process, so stopping an old stream never stops a new one.

## How it talks to limen

The accepted design named an own protocol, `limen_capture_v1`. Capture is done with the standard protocols instead, which limen implements and which other tools (grim, wf-recorder) already speak:

- `wl_output` (version 4, for names) and `ext-foreign-toplevel-list-v1` list the outputs and windows;
- `ext-image-capture-source-v1` turns one into a capture source;
- `ext-image-copy-capture-v1` opens a session on it. The session's constraints (buffer size, shm formats, the dmabuf device and formats with modifiers) drive the PipeWire negotiation; each frame is copied by limen into a buffer this process made, after the GPU is done with it. The first frame of a session comes at once, later ones when the source changed (limen's damage);
- buffers are `wl_shm` pools on memfds or dmabufs through `zwp_linux_dmabuf_v1.create` (not `create_immed`: a rejected dmabuf is a `failed` event, not a protocol error that would end the connection);
- a pointer cursor session (`ext_image_copy_capture_cursor_session_v1`) gives the pointer's position and, through its own capture session, its image (cursor mode metadata; `PickColor` without dialogs).

The dialogs are a second connection (`picker::overlay`): `zwlr_layer_shell_v1` overlay surfaces, subsurfaces, `wp_viewporter`, `wp_cursor_shape_v1`, the seat, and `zwp_idle_inhibit_manager_v1` for `Inhibit`.

Nothing VictiDE-specific is needed, so the portal also works on any compositor with these protocols.

## Layout

```
victi-portal/
  Cargo.toml        feature `picker` (default): the dialogs, with scaena
  src/
    main.rs         start-up: settings, the services (dialogs, logind, inhibitor), the bus
    lib.rs
    dbus/
      mod.rs        Services, the shared Portal, serve(), sessions closing, the indicator
      screencast.rs CreateSession, SelectSources, Start; properties
      screenshot.rs Screenshot, PickColor
      access.rs     AccessDialog
      inhibit.rs    Inhibit, CreateMonitor, StateChanged
      screensaver.rs org.freedesktop.ScreenSaver, org.freedesktop.PowerManagement.Inhibit
      wallpaper.rs  SetWallpaperURI
      captures.rs   org.victi.portal.Captures1 (the shell's view)
      session.rs    Session and Request objects
      settings.rs   Settings
    picker/
      mod.rs        the Ui trait and its questions; Configured (no dialogs), Unavailable
      sources.rs    the source picker's logic: tabs, grid, focus, selection, options
      select.rs     an area or a point on the outputs' frozen frames
      access.rs     the Access dialog's logic
      loupe.rs      the loupe's magnified pixels
      theme.rs      victi.toml's appearance as the shell's theme facts
      look.rs       the look's style on a copy of the dialogs' scenes
      thumbs.rs     live miniatures through the capture client
      overlay.rs    the dialogs' Wayland connection: layers, input, pictures
      scene.rs      ScenePicker: the dialogs as scaena scenes
    backend.rs      the Backend trait (the screen as D-Bus needs it); LimenBackend, lazy
    capture.rs      the Wayland client of limen, on its own thread; cursor sessions
    stream.rs       PipeWire producer streams, on their own thread; the cursor meta
    pacing.rs       when a captured frame may go (the stream's frame rate)
    negotiate.rs    format and modifier negotiation (pure logic)
    pods.rs         SPA pods: EnumFormat, Format, Buffers, Meta (header, damage, cursor)
    alloc.rs        dmabufs from GBM on the device limen names
    chooser.rs      the configured choice (portal.toml's source)
    restore.rs      restore data for persist_mode (version 2: a grant)
    grants.rs       remembered choices, in $XDG_STATE_HOME/victi/portal/grants.toml
    lock.rs         whether the session is locked (logind's LockedHint)
    inhibit.rs      what Inhibit holds with (logind, limen's idle inhibitor)
    config.rs       ~/.config/victi/portal.toml and the environment
    format.rs       pixel formats under their DRM, wl_shm and SPA names
    image.rs        RGBA images: PNG, crop, smaller, wl_shm pixels
    source.rs       outputs and windows; portal type and cursor bits
    settings.rs     the Settings mapping and store
  data/
    victi.portal, victi-portals.conf, the D-Bus service, the systemd unit
    scenes/
      portal/picker.scn  the source picker
      portal/select.scn  an area, or a colour around the loupe
      portal/access.scn  the Access dialog (and the wallpaper's preview)
      portal/focusable.scn  the shell's Button and Switch, with zones the portal names
      lib -> ../../../victi-shell/lib   the shell's library, in a checkout
  tests/            see Tests
```

Threads: zbus runs the D-Bus objects on its executor; `capture` owns the Wayland connection (a poll loop over the connection and an eventfd for commands); `stream` owns the PipeWire main loop; each dialog runs on a thread of its own with its own Wayland connection (and scaena's render threads); each miniature has a thread. They talk through channels; callbacks from the Wayland thread only forward results.

## How a screen share goes

1. An application asks xdg-desktop-portal for a screen cast; the frontend calls `CreateSession`, which exports a `Session` object, then `SelectSources` with `types`, `multiple`, `cursor_mode`, `persist_mode` and perhaps `restore_data`.
2. `Start` chooses the sources: the restore data first, if its grant still exists and every source in it is found again; else it asks the `Ui` (the picker; only with `unattended`, the configured choice). `types` and `multiple` are honoured. While the session is locked `Start` fails, restored or not.
3. For each source, `stream` opens a capture session and, on its first constraints, a PipeWire stream (`Video/Source`, a driver, allocating its own buffers) that offers the formats limen can fill. `Start` answers with each stream's node id, size, source type and, for outputs, position; with "remember" also `persist_mode` and `restore_data`, without it `persist_mode` 0.
4. A consumer links (through the restricted PipeWire connection the frontend hands out with `OpenPipeWireRemote`) and picks a format; buffers are allocated and each is also registered with limen as a `wl_buffer` of the session.
5. While the stream is streaming: dequeue a free buffer, ask limen to capture into it, and on `ready` fill in the chunk, the header metadata (presentation time from limen, sequence number), video damage and, in cursor mode metadata, the cursor, and queue it. The next capture is asked for at once; limen answers when the source changes, so an unchanged screen sends no frames. `max_framerate` caps the rate (below).
6. When the application ends the session (`Session.Close`), its streams stop. When the source goes away (the window closes, the output is unplugged, limen stops the session or goes away, PipeWire goes away), the stream ends, the `Session` emits `Closed` and is removed. The shell can end it too (`Captures1.Stop`).

A consumer that links again or picks another format gets new buffers and a new capture session, so its first frame comes at once even if the screen does not change.

### Pacing

limen serves a capture request with the source's next changed frame after the request, and a session has one frame in flight. So the portal asks for the next frame the moment one is ready, and decides afterwards, on the frame's presentation time, whether it goes (`pacing.rs`): no more often than the stream's rate, `max_framerate` or the consumer's `maxFramerate` if lower. The rule is niri's: a frame goes when it is at least one interval after the last one that went, and the last one's time is kept on an ideal grid while frames come within an interval of it, so a 59.95 Hz output cast at 60 does not drift, and a 144 Hz one goes at 60 on average without bursts; the allowance is an eighth of an interval, as limen's presentation times are when it made the frame and wander by its loop. A frame that comes too soon is held: the next frame replaces it (and carries both damages), and if none comes within two intervals (the source stopped changing) it goes all the same, so the consumer is never left with an old picture. Nothing is sent while the source does not change: browsers and OBS keep the last frame.

Until 2026-11-30 the next capture was asked for only one interval after the last frame *arrived*; since the frame that serves a request is the one after it, a changing 60 Hz output went at about 25 to 30 frames a second (`tests/pacing.rs` on the RTX 4060: 24 to 29 of limen's 52 to 56; on lavapipe 20 to 23 of 57), and now at limen's rate (53 to 57 of 55 to 57, 97 % to 99 % of its frames, with 3 to 5 ms from limen's presentation time to the consumer). What remains is limen's: when copying a frame takes longer than a refresh (lavapipe on a busy machine: 30 to 200 ms), the frames rendered meanwhile cannot be captured, since `ext-image-copy-capture` allows one frame per session at a time.

The stream logs at debug level every 5 s its rate, the time from presentation to queueing (average and maximum), and how many frames were replaced or held back (`VICTI_PORTAL_LOG=victi_portal::stream=debug`; each frame at trace).

## Formats and modifiers

The part where consumers usually break. victi-portal follows what xdg-desktop-portal-wlr and xdg-desktop-portal-gnome do, since browsers, OBS and GStreamer are written against that (`negotiate.rs`):

1. One `EnumFormat` per pixel format limen can fill into a dmabuf (`BGRx`, `RGBx`, `BGRA`, `RGBA`: DRM `XRGB8888`, `XBGR8888`, `ARGB8888`, `ABGR8888`), with limen's modifiers as a choice marked `MANDATORY | DONT_FIXATE`, then one per format it can fill into shared memory, without a modifier. The implicit modifier (`DRM_FORMAT_MOD_INVALID`) is never offered. Size is fixed to the session's buffer size, the frame rate is variable (`0/1`) with `maxFramerate` up to the configured cap.
2. A consumer without dmabuf support drops the formats with the mandatory modifier and picks shared memory: memfd buffers (`SPA_DATA_MemFd`).
3. A consumer with dmabuf support keeps the modifier property; with `DONT_FIXATE` its pick still holds the list of modifiers both sides know. victi-portal fixates: it allocates a test buffer with GBM on the device limen named, with the whole list, and lets GBM choose. It then offers that format again with the chosen modifier alone (shared memory behind it); the consumer answers with the fixated format, and buffers are dmabufs with that modifier (`SPA_DATA_DmaBuf`, one data block per plane).
4. A modifier GBM cannot allocate, or limen rejects as a buffer, is never offered again; when none is left for a format, that format falls back to shared memory and the formats are offered again.
5. New constraints from limen (a window resized) renegotiate: the frame in flight fails with `buffer_constraints`, the new size is offered, the consumer picks again.

Without a DRM device in the constraints (limen on a software renderer) or with `dmabuf = false`, only shared memory is offered.

## The dialogs

The picker, the area and the loupe, and the Access dialog are scaena scenes embedded in the portal (`pleamar::embed`), the way victi-lock shows its scene: the portal makes the surfaces on a Wayland connection of its own and gives them their roles; scaena draws on them. They are asked for through the `Ui` trait (`picker/mod.rs`): `choose_sources`, `screenshot`, `pick_color`, `access`. `ScenePicker` shows them; `Configured` answers without asking (the configured `source`, the first output, the pixel under the pointer, the configured access), only with `unattended = true` (tests, kiosks; see Consent); `Unavailable` refuses everything that needs a person, which is what the portal runs with when the scenes cannot be found, so nothing is shared without being asked.

### Where the scenes are, and what they look like

`data/scenes/portal/{picker,select,access}.scn` import the shell's library (`../lib/tokens.scn`, `materials.scn`, `glass.scn`, `controls.scn`, and include `theme.scn`): the same tokens, glass (`PanelGlass`, `PopupGlass`), controls (`Plate`, `FocusRing`, `Button`, `Switch`) and theme facts as the bar and the launcher. They are installed next to the shell's scenes, `PREFIX/share/victi/scenes/portal/`, so that `../lib` is the shell's; in a checkout `data/scenes/lib` links to `../../../victi-shell/lib`. The portal looks for `portal/picker.scn` in `$VICTI_SCENES` (as the session launcher names the shell's scenes), `PREFIX/share/victi/scenes` next to the binary (`PREFIX/lib/victi-portal`), this checkout's `data/scenes` in a debug build only (`cargo run`, the tests), then `/usr/share/victi/scenes` (`scene::scene_dirs`). A release binary has no path of the build machine in it (packaging's `verify.sh` looks for such paths).

The theme is `victi.toml`'s appearance, read at each dialog from the settings directory the Settings portal reads, and given to the scene as the facts the shell's supervisor sends (`picker/theme.rs`; a test checks the names against `lib/theme.scn`): dark, light, high contrast (opaque panels, full-strength text and rings), the accent, the font and its size, reduced motion. limen's own high-contrast mode reaches the scenes as `contrast.high`.

The look (`[look] id` of the same `victi.toml`; victi-session's docs/looks.md) is worn as the shell's own dialogs wear it (`picker/look.rs`): at the first dialog after the look or its manifest changed, the dialogs' `portal/` and the `lib/` they import are copied into `$XDG_RUNTIME_DIR/victi-portal-look/` with the look's style written in (victi-config's `look::style::apply_to_tree`: its tokens, glass, colours and palette), and the dialogs load from the copy. A look never replaces a dialog. VictiDE's own look (no style), a look that cannot be found, a copy that cannot be made, or a restyled scene that does not start leave the dialog in its own style, said in the log. These are the portal's three dialogs; the file chooser is xdg-desktop-portal-gtk's (`data/victi-portals.conf`), a GTK dialog no look restyles.

### The picker

One overlay layer surface (overlay layer, every edge, exclusive keyboard) on the output limen chooses, with the scene on it: the desktop dimmed, a glass panel in the middle with who asks, tabs (Screens, Windows, and for a screenshot Area: only the types the application asked for), a grid of cards (three across, one or two rows as the fullest tab needs, scrolled by the keyboard, the wheel (a row a notch) or a touchpad's fingers (a row for every row they travel, `scene::finger_rows`)), the options, Cancel and Share.

- Screens show a picture of the output taken before the picker opened, the connector name, the size and the description. They are not live: a live capture of the output would show the picker itself. Windows show live miniatures: a capture session per window through the portal's capture client (`thumbs.rs`), at most two frames a second, made small in the portal (limen has no smaller captures) and handed to the scene as PNG files with a version (`path?N`, so scaena reads them again in place), in a private folder removed with the dialog: `victi-portal-UID-XXXXXX`, made as new and 0700 (as `mkdtemp`), in the runtime directory if that is the user's alone (0700), else in `/tmp`; never a fixed name another local user could have planted first. limen captures a window alone, so the picker never shows in a window's miniature. Windows that come or go while the picker is open come or go in the grid (the list is read again every second).
- Each window card has its app's icon (`pleamar::embed::icon` with `IconOf::AppId`), its title and its app id.
- With `multiple`, cards tick; without it, the card with the focus is the choice.
- "Show the pointer" is offered when the application asked for a visible pointer (embedded or metadata); turned off, the stream's cursor mode is hidden. "Remember this choice" is offered when the application asked to persist; it is off at first, and off means no restore data (`persist_mode` 0 in the answer).
- Keyboard: Tab and Shift+Tab move between the tab row, the grid, each option, Cancel and Share; Ctrl+Tab or Ctrl+PageDown switch tabs from anywhere; the arrows move in the tab row and the grid (Up from the first row to the tabs, Down from the last to the options), Home, End, PageUp, PageDown in the grid; Space picks (ticks) the focused card or toggles the focused option; Enter confirms; Escape cancels (response 1). The focus is always shown with the shell's focus ring. The keys are made by scaena from limen's keymap: the overlay hands its `wl_keyboard` on as it comes (`overlay::KeyboardEvent`: the keymap, modifiers and repeat to `Host::keymap`, `Host::modifiers`, `Host::repeat_info`; each key to `Sheet::key_event` on the dialog's sheet), and the dialogs act on the key's xkb name and modifiers that come back (`Typed`); the same for every dialog, whatever the layout (a dead key or a composed letter is no key of theirs). The moving keys (arrows, Tab) repeat while held, at the keyboard's rate. The dialogs have no text field, so nothing typed is used. The pointer works too: presses on tabs, cards, switches and buttons come back from the scene as `press_*` events.
- Every zone carries a role and a label for assistive technology (`role: tab`, `item`, `toggle`, `button`; `label:` the title), and the dialog is on the accessibility bus (below).
- The focus ring is the portal's own (`sources.rs`), not scaena's runtime focus (`focus.*`, scaena's `victi/focus.md`): the grid's arrows go by rows and columns and scroll it, Up from the grid goes to the tabs, Down to the options, Ctrl+Tab switches tabs from anywhere, Space ticks, and the focus starts on the chosen card; the runtime's arrows go to the nearest thing by centres and do not scroll, and the host cannot set where it starts. In Access the runtime could not put the first focus on Deny, which is what keeps Enter from granting. So the keys stay the portal's, and the portal tells assistive technologies where its focus is (`Instance::set_focus`, scaena 6d93896's embedding): as the ring moves, the zone that has it is named (`Stage::focus` in `scene.rs`: the shown tab `tabhit.K`, a card `card.I`, a switch or a button), and a screen reader hears it move; in Access, Deny first. The shell's `Button` and `Switch` name their zone `hit` in every copy (`hit#Button57`, a number that changes with the library), which no program can name, so the dialogs draw them with `portal/focusable.scn`: the same drawing, with zones named `pbutton.N` and `pswitch.N` (told as `pbutton.N#NamedButton57`; scaena finds a copy's zone by the name before `#`) (keep it in step with `lib/controls.scn`; see What other parts need).

The logic is `sources.rs` (pure, tested); `scene.rs` turns its view into facts each turn of the loop and only sends what changed.

### Screenshots

Screenshots are written as new files only (created exclusively, so never through a symbolic link planted in the folder; `name (2).png` and so on when taken), readable by the user only (0600), in `screenshot_dir`, else `$XDG_PICTURES_DIR/Screenshots`, else `~/Pictures/Screenshots`; without `HOME` there is no folder and the request fails, rather than writing to `/tmp`.

Interactive: the outputs' frames are taken first (before anything of the portal shows), then the picker with Screens, Windows and Area; `target` 1 or 2 leaves only that tab, 4 goes straight to the area. A screen gives its frozen frame, a window a capture of the window now, the area the dragged part of a frozen frame. The area: one overlay per output (up to four) showing the output's frozen frame (a `wl_shm` picture through a viewport, pixel for pixel), the scene on a subsurface over it: the rest dimmed, the area's edge and corner handles, its size in pixels, the hints. Dragging with the button makes the area (a release confirms it, an area of a few pixels is a click and selects nothing); the keyboard alone works too (arrows move a point, Shift ten times as far, Space starts and ends the area, Enter takes it, Escape cancels). The logic is `select.rs`.

`PickColor`: the same overlays in point mode with the loupe: 15 × 15 pixels around the point, each a square cell with a faint grid, the middle one outlined, in a round lens with the accent as its rim, drawn by the portal (`loupe.rs`) on a subsurface that follows the point (a picture made bigger by the card would be smoothed); the scene draws the plate under it with the colour's swatch and `#rrggbb`. A click or Enter picks the frozen frame's pixel; arrows move the point a pixel at a time. The colour is answered as sRGB fractions.

### Access

`AccessDialog`'s title, subtitle, body and icon (`IconOf::Name`), its boolean `choices` as switches (other choices are answered with their initial value), and Deny and Grant with the request's labels. Deny has the focus at first, so Enter alone never grants. Escape or Deny answers 1; a granted dialog answers the switches as left. `portal.toml`'s `access = "grant" | "deny"` (`VICTI_PORTAL_ACCESS`) answers without asking.

### One at a time, never while locked

Dialogs come one at a time: a request waits for the dialog before it (or for its own cancellation). A request closed by the application (`Request.Close`) takes its dialog away and answers 1.

No dialog opens while the session is locked: limen would not show it (only lock surfaces are drawn, input goes only to the lock), and it would wait behind the lock and appear after the unlock without anybody having asked for anything. A plain Wayland client cannot see the lock, so the portal reads logind's `LockedHint` of its session (`lock.rs`), which victi-lock sets once the compositor has confirmed the lock and clears after the unlock: while it is set, every capture request fails (response 2), see Consent. The session is `$XDG_SESSION_ID` when the portal runs inside it (the launcher starts it), else the one `/org/freedesktop/login1/session/auto` names (the caller's, or the user's display session: a portal activated by the user manager); the portal finds its own object path (`Manager.GetSession`), reads the hint afresh for every request there, and hears its change signal (`PropertiesChanged`, which logind sends from that path, not from the `auto` alias). Without a system bus or a logind that answers, the portal behaves as it did before the hint existed: as if unlocked (limen still shows nothing of the session while locked, and gives a dialog no input), and it says so once in its log. Streams already running go on, and show what limen allows while locked: outputs show the lock, windows are black (tested).

## Consent

Nothing of the screen leaves the portal unless the user agreed in a dialog VictiDE shows. A security review found that the portal at `main` shared the first output, answered interactive screenshots and colours without asking, and answered any caller; this section is what holds now, and `tests/consent.rs` and `tests/frontend_rules.rs` check it.

### What the frontend does, and what the backend must

Observed on the installed xdg-desktop-portal (1.22.1) with a stand-in backend that records every call (`tests/frontend_rules.rs`, which fails if a new version changes this):

| Request | The frontend, before the backend | So the backend |
|---|---|---|
| `Screenshot`, not interactive | asks `Access` ("Allow %s to Take a Screenshot?"; with our `victi-portals.conf` that is our Access dialog), unless the permission store already says yes for the app; if Access says no, the backend is never called (response 2) | takes the screenshot: the user agreed in our Access dialog, or once before and the permission store keeps it (the spec's "remember" for screenshots) |
| `Screenshot`, interactive | asks nothing | shows the picker: choosing a screen, a window or an area is the consent |
| `PickColor` | asks nothing | shows the loupe: clicking a pixel is the consent |
| `ScreenCast.Start` | asks nothing | shows the picker, unless a restore token's grant says the user already chose (and that grant can be forgotten) |
| `Wallpaper` | asks `Access` once ("Allow %s to Set Backgrounds?") | previews in the Access dialog if asked |

The frontend passes `permission_store_checked: true` to `Screenshot` both ways, interactive or not, so it does not mean the user was asked; the backend does not rely on it.

### Only the frontend may call

Every method of the impl interfaces that captures, asks or acts (`ScreenCast`, `Screenshot`, `Access`, `Inhibit`, `Wallpaper`, and `Close` on their `Session` and `Request` objects) first checks that the caller's unique name owns `org.freedesktop.portal.Desktop` (`dbus::from_frontend`, `GetNameOwner`), and answers `org.freedesktop.DBus.Error.AccessDenied` otherwise, without a dialog. Sandboxed applications cannot reach `org.freedesktop.impl.portal.*` anyway (Flatpak's D-Bus proxy); this keeps the session's other processes from skipping the frontend's checks, posing as another app id, or closing another application's session. Not checked: `Settings` (what it answers, every application gets through the frontend) and `org.victi.portal.Captures1` (the shell's; same-user processes can read it and stop casts, which they could also do by other means; sandboxed ones cannot reach it). `tests/dbus.rs` (`only_the_frontend_may_call`) and `tests/consent.rs` check a stranger is refused.

**Who the frontend is, across restarts.** The owner is asked of the bus for each call, when the call is handled, and never kept. Either process can go away and come back: the session launcher restarts a portal that died, D-Bus activation or the user manager restarts xdg-desktop-portal (with a new unique name), and either can start first. A remembered owner would be wrong after each of these (and one looked up at start, before the frontend runs, would be nobody for good); a `NameOwnerChanged`-fed copy would be right only if it was subscribed before the first lookup and never lagged, which is the same question asked in a more fragile way. Asking at the call costs one round trip to the bus on requests that are rare and then wait for a person. It is sound because the bus handles the frontend's `RequestName` before it routes anything the frontend sends after it, and a unique name is never given to a second connection, so a caller that once owned the name and lost it (or died) is a stranger from then on. A refusal is logged with the caller, the method and the name's owner at that moment (`frontend=nobody` while xdg-desktop-portal is not running). `tests/restart.rs` checks it on the binary: the portal killed and started again while the frontend lives, the frontend closed and another taking the name (and a third replacing that one, which then is refused), the frontend appearing after the portal (refused before it, answered after), and the real xdg-desktop-portal setting a wallpaper through our Access and Wallpaper before and after the portal's and its own restart, with nothing refused.

**What the name is worth.** Whoever owns `org.freedesktop.portal.Desktop` is answered: a process that takes the name while the frontend is down is the frontend as far as anything on the bus can tell, and it is answered until the name is someone else's (`tests/restart.rs`, `whoever_owns_the_name_is_the_frontend`). That is decided, not overlooked. Nothing reserves the name: the session bus's policy (`/usr/share/dbus-1/session.conf`, dbus-daemon and dbus-broker alike) lets any connection own any name, and xdg-desktop-portal asks for its name allowing replacement (its `--replace` takes it from a running one), so a process of the user can take it even while the frontend runs. Refusing a new owner would refuse every restarted frontend; pinning the frontend by its executable (`GetConnectionCredentials`, `/proc/PID/exe`) would not hold against a process of the same user either, which can start the real binary with its own environment or trace it. So the check is not a boundary against the user's own unsandboxed processes, and VictiDE does not use it as one: such a process can already capture the screen through limen's capture protocols (offered to unsandboxed clients) and write the permission store. What VictiDE relies on is Flatpak's D-Bus proxy: a sandboxed application can neither call `org.freedesktop.impl.portal.*` nor own `org.freedesktop.portal.Desktop` (it may own only names under its app id), so it goes through the frontend, whose checks and app id it cannot skip or forge. The check keeps the rest of the session from skipping the frontend by mistake or by design (a tool calling the impl interface directly, as the soak's `busctl` calls do), and keeps a request's app id the frontend's.

### Asking nobody is explicit

`Configured` (no dialogs: the configured `source` or the first output, the configured output for interactive screenshots, the pixel under the pointer, `access = "grant"`) runs only with `unattended = true` in `portal.toml` (`VICTI_PORTAL_UNATTENDED=1`), which the portal logs as a warning at start: any application can then capture the screen unseen, for kiosks and tests only. `source` alone no longer turns the picker off, and `access = "grant"` without `unattended` asks. Without the scenes the portal runs with `Unavailable`, which refuses everything that needs a person.

### Never while locked

While logind's `LockedHint` says the session is locked, every capture request fails at once with response 2 and no dialog opens: `ScreenCast.Start` (restored or not), `Screenshot` (interactive or not), `PickColor`, `AccessDialog`, `SetWallpaperURI`. Streams that are already running go on and show what limen allows (the lock on outputs, black windows).

### Assistive technologies

Each dialog is a dialog of the portal's on AT-SPI (`Instance::expose`, scaena's `victi/library.md`): "Share your screen" or "Take a screenshot" (the picker), "Select an area" or "Pick a colour" (the overlay on the frozen frames), the Access dialog by its title ("Allow access" without one). It is told at once, not lazily: the dialogs are few and short-lived, and a screen reader must find one the moment it shows; nothing is told while assistive technologies are off (`org.a11y.Status.IsEnabled`), and `PLEAMAR_NO_A11Y=1` turns it off. The tree is what the dialog shows: its texts, the tabs, the cards (a window's title and app id, a screen's name and size), the switches with their states, the buttons; the pictures (frozen frames, miniatures, icons) are only drawn, their files' paths are not told.

A program on the accessibility bus can read the dialog and press what a hand can press, Share and Allow included (the half-second arming holds for those presses too). That is the accessibility bus's model: any unsandboxed process of the user may, and such a process can already capture the screen through limen directly and write the permission store. Sandboxed applications reach the accessibility bus only through Flatpak's proxy, which lets them talk to AT-SPI's registry, not call into other applications, so a sandboxed application cannot press the portal's dialogs. Keeping the deciding buttons for a person's hand would need `agent: no` on them (`portal/focusable.scn` could say it now), and would leave a screen reader user only the keyboard; that is not done.

A press asked over AT-SPI acts on the node itself (scaena 6d93896: the press and release go to the zone, found again as they happen). Before, it was a hand moved to where the button was when it was asked, pressing there about 300 ms later, so a dialog laid out again meanwhile (its fonts load after its first frames: Cancel is first drawn where Share ends up) took the press on whatever was there then: `tests/atspi.rs` saw Cancel pressed over AT-SPI share the screen once in about a dozen runs on lavapipe. The test no longer waits for the layout to settle before it presses (15 runs of 15 on lavapipe after the change).

### What the dialogs do against tricks, and what they cannot

- They are overlay layer surfaces (`zwlr_layer_shell_v1` overlay layer) over every edge of the output, with the keyboard exclusively: the requesting application keeps no keyboard while one is up, and clicks on the dimmed desktop go to the dialog, not to the application.
- A confirmation (Enter, Share, Grant, a click on a card, picking a pixel or finishing an area) counts only once the dialog has been shown for half a second (`ARM` in `scene.rs`): a key or a click meant for the application cannot confirm a dialog that just appeared on top of it. Escape and Cancel count at once. `tests/consent.rs` presses Enter the moment the picker appears and checks the picker stays.
- Deny has the focus in Access, so Enter alone never grants.
- They say who asks (the app id the frontend gives, as plain text without control characters, at most 64 characters, "An application" for an unsandboxed program) and what would be shared (each screen's picture, each window's live miniature, title and app id; the area's size; the colour's value).
- Limits: limen offers `zwlr_layer_shell_v1` to sandboxed clients too, so an application can put an overlay of its own over the portal's (stacking among overlay surfaces is the compositor's) or draw a dialog that looks like it. A dialog that cannot be covered or imitated needs a layer only the portal may use, or limen hiding layer-shell from sandboxed clients (see What other parts need). The app id is what the frontend says: a sandbox's id, or nothing for an unsandboxed program, which could be anything.

## Remembered choices

xdg-desktop-portal keeps the restore tokens and the data behind them. victi-portal describes a remembered choice in `Start`'s `restore_data` as `("victi", 2, (s grant, a(usss) sources))`: the id of a grant it keeps, and per source its type, id (output name or toplevel identifier), app id and title. A grant of `persist_mode` 2 is written to `$XDG_STATE_HOME/victi/portal/grants.toml` (`~/.local/state/victi/portal/`), so the token restores after the portal restarts; one of mode 1 lives in memory only. A token restores only while its grant exists and belongs to the same application: the shell can forget an application's grants (`Captures1.Forget`), and its next request asks again. On restore, outputs are found by name, windows by identifier, else app id and title, else app id; if any source is missing, nothing is restored and the picker asks. Version 1 restore data (from before grants) still restores, without a grant to check.

## Cursor

`AvailableCursorModes` is 7: hidden, embedded and metadata. Embedded sets `paint_cursors` on the capture session, so limen draws the pointer into the frames. Metadata follows the pointer with a cursor session over the stream's source: `enter`, `leave`, `position` (the hotspot in the source's pixels) and `hotspot`, and the image through the cursor session's own capture session (one shm frame of limen's arrow, again on new constraints). Each buffer's `SPA_META_Cursor` (offered with the buffer params, up to a 64 × 64 image) carries the position, the hotspot and the image as premultiplied RGBA, or an empty bitmap while the pointer is away from the source. When only the pointer moves, a buffer with empty chunks (no picture, no damage) carries it, as mutter does, so OBS and browsers move their cursor without a new frame; these are paced by `max_framerate` too.

## The shell's view: `org.victi.portal.Captures1`

For the bar's capture indicator and "stop sharing", at `/org/victi/portal` on the portal's bus name (`org.freedesktop.impl.portal.desktop.victi`, on the session bus):

```text
interface org.victi.portal.Captures1
  property Sessions   a(oa{sv})     read  one entry per screen cast that streams:
      o            the session (the handle xdg-desktop-portal made)
      app_id       s      who asked ("" for an unsandboxed program)
      kind         s      "screencast"
      since        t      when its streams started, seconds since 1970
      cursor_mode  u      1 hidden, 2 embedded, 4 metadata
      sources      a(ussu) per stream: type (1 screen, 2 window), id (output
                          name or toplevel identifier), what to call it (the
                          output's name, the window's title), PipeWire node
  property Active     b             read  whether anything is captured now
  property Remembered a(ssta(uss))  read  per remembered choice: its id, the
                          app id, when last used, its sources (type, id, title)
  method   Stop(o session)                ends that session: its streams stop
                                          and the application hears Closed
  method   StopAll()                      ends every session
  method   Forget(s app_id) -> u          forgets the app's remembered choices
                                          ("" all): their tokens no longer
                                          restore; how many were forgotten
```

Each property sends `org.freedesktop.DBus.Properties.PropertiesChanged` (with its value) when it changes. A bar that wants the indicator watches `Active` and `Sessions` (the sources' names for a tooltip: "Firefox is sharing HDMI-A-1"), and calls `Stop` from its "Stop sharing" item. Besides, whenever `Active` changes, the portal runs the `indicator` command of `portal.toml` with `on` or `off` (default `victi-shell msg bar capture`, the bar's existing `capture.active` mark), so the mark lights before the shell speaks this interface. limen's own capture counts (`capture` in its debug state) cover every client, not only the portal's; the shell can read them through the window manager later (limen's capture.md).

## Inhibit

`Inhibit(flags)` holds, until the request is closed:

| Flag | Held with |
|---|---|
| 4 suspend | a logind inhibitor lock, `sleep`, mode `block` |
| 8 idle | a logind inhibitor lock, `idle`; and a `zwp_idle_inhibitor_v1` on a one-pixel transparent overlay surface of the portal's own (no input, no room): limen counts an inhibitor while its surface is drawn, and a layer surface is, so the session does not go idle: no lock for idleness (victi-lock listens to `ext-idle-notify-v1`), no blanking |
| 1 logout | nothing: ending the session is victi-session's, which has no inhibitor |
| 2 user switch | nothing: logind has none for it, and VictiDE has no switcher |

The logind bus is the system bus, or `VICTI_PORTAL_LOGIND_BUS`. A part that cannot be taken is logged and the rest is held.

### For programs outside a sandbox: `org.freedesktop.ScreenSaver`

Browsers and players that are not sandboxed (Chromium, Electron, Firefox, VLC, mpv, SDL) do not use the portal: they call `org.freedesktop.ScreenSaver.Inhibit(application, reason)` on the session bus, and some `org.freedesktop.PowerManagement.Inhibit.Inhibit`. The portal serves both (`dbus/screensaver.rs`, adapted from niri) on its own connection, under their own bus names:

| Interface, objects | Holds |
|---|---|
| `org.freedesktop.ScreenSaver` at `/org/freedesktop/ScreenSaver` and `/ScreenSaver` | idle: what `Inhibit`'s flag 8 holds (logind's `idle` lock, limen's idle inhibitor) |
| `org.freedesktop.PowerManagement.Inhibit` at `/org/freedesktop/PowerManagement/Inhibit` (names `org.freedesktop.PowerManagement` and `org.freedesktop.PowerManagement.Inhibit`) | suspend: logind's `sleep` lock; `HasInhibit` and `HasInhibitChanged` |

`Inhibit` answers a cookie (from 1) that holds until `UnInhibit(cookie)` from the same connection (another connection is refused) or until the caller leaves the bus (`NameOwnerChanged`). A connection holds at most 16 cookies per interface. logind's lock is taken in the application's name with its reason, so `loginctl` and the shell's session menu (which reads logind's inhibitors) say who holds it. victi-lock's idle lock listens to `ext-idle-notify-v1`, which limen holds back while the idle inhibitor's surface is drawn; turning monitors off for idleness, which VictiDE does not do yet, is to listen to the same notification and so will honour it.

The names are asked for without replacing an owner and without allowing replacement: if another program serves them (a screensaver daemon of the user's), the portal says so once in its log, serves the portal all the same, and gets the name from the bus's queue when that program lets go. They are served from the start of the session: victi-session's launcher starts the portal with the session (it is not only D-Bus activated), so there is no D-Bus service file for them; one would also start the portal in other desktops that leave the names free. `CreateMonitor` makes a session that hears `StateChanged` with `screensaver-active` (logind's `LockedHint`: on its change signal while a monitor is open, and looked at every 30 s all the same; every two seconds when no signal can be had) and `session-state` 1 (running: nothing in VictiDE asks applications whether the session may end, so `QueryEndResponse` has nothing to answer).

## Wallpaper

`SetWallpaperURI` takes a `file://` picture, copies it to `$XDG_DATA_HOME/victi/wallpapers/` (the application's file may go away, or be in its sandbox), shows it in the Access dialog when the application asks for a preview (`show-preview`), and runs the `wallpaper` command of `portal.toml` (`VICTI_PORTAL_WALLPAPER`) with the copy's path and `background`, `lockscreen` or `both` (`set-on`, default `both`); its exit status is the answer. The default is `victi-shell msg wallpaper set PATH TARGET`. victi-shell has that order (supervisor/src/control.rs): it takes `background` and `both` as the desktop's wallpaper and refuses `lockscreen`, as the lock screen has no wallpaper of its own, so a request for the lock screen alone fails (response 2; the shell's reason is in the portal's log). `tests/wallpaper.rs` runs the two together: the real supervisor with its wallpaper scene under scaena on headless limen, an application asking through xdg-desktop-portal, the portal running its default command; `background` and `both` change the picture on screen, `lockscreen` fails and leaves it. The frontend asks Access ("Allow Apps to Set Backgrounds?") before it calls the backend, the first time.

## Notification

Not ours: `victi-portals.conf`'s `default=gtk` gives it to xdg-desktop-portal-gtk, whose Notification sends `org.freedesktop.Notifications.Notify`, which the shell's notifications serve. `tests/notification.rs` checks the route with both real portals and a stand-in server.

## RemoteDesktop (designed, not served)

Input injection needs a way in for a pointer: limen has `zwp_virtual_keyboard_manager_v1` (not for sandboxed clients) but no virtual pointer protocol, so the portal does not offer `RemoteDesktop`. The design, for when limen has one:

- `CreateSession`, `SelectDevices` (`types`: keyboard 1, pointer 2; touchscreen 4 not offered), `Start`: a dialog like Access ("org.example.App wants to control this computer", the devices, "Remember this choice"), and, when the application also selects sources on the same session (a remote desktop with a screen cast), the picker for the screens; `persist_mode` and grants as for ScreenCast. `AvailableDeviceTypes` is 3.
- On `Start`, the portal makes one `zwp_virtual_keyboard_v1` (with the keymap limen sends on `wl_keyboard.keymap`, uploaded with `virtual_keyboard.keymap`) and one virtual pointer on its capture connection.
- `NotifyKeyboardKeycode` sends the evdev code (`key`, with `modifiers` kept from the keymap's state); `NotifyKeyboardKeysym` looks the keysym up in the keymap (xkbcommon) and sends its code with the modifiers it needs; `NotifyPointerMotion` is relative motion; `NotifyPointerMotionAbsolute(stream, x, y)` is absolute motion within the stream's output (the stream's `mapping_id` names it); `NotifyPointerButton`, `NotifyPointerAxis` and `NotifyPointerAxisDiscrete` map to the pointer's button and axis requests, each followed by `frame`.
- The shell sees remote control in `Captures1` (`kind` `"remotedesktop"`) and can stop it like a screen cast. `ConnectToEIS` (version 2) would need an EIS server in limen; not planned.

## GlobalShortcuts (designed, not served)

Global shortcuts are the window manager's: metator binds keys through limen (`limen_seat_v1.get_key_binding`), and a plain client cannot. The design: `CreateSession`, `BindShortcuts(shortcuts, parent_window)` shows a dialog listing each shortcut's description and preferred trigger (editable, refused when metator already uses it), and hands them to metator; `ListShortcuts` answers what metator bound; `ConfigureShortcuts` opens the same dialog; metator's activations become `Activated` and `Deactivated` (with the key's timestamp), and `ShortcutsChanged` follows any change. The portal needs from metator's socket (`docs/ipc.md`): see What other parts need.

## Robustness

- A window that closes or an output that is unplugged mid-cast: limen stops the capture session, the stream ends, the session is closed (`Closed`), the shell's `Sessions` loses it.
- limen restarting: every stream of the old connection ends and its session is closed; the next request connects again (tested: a cast after limen came back).
- PipeWire restarting: the same (tested).
- The session lock: no dialog opens (above); running streams show what limen allows (tested: a window stream is black while locked, and the window again after the unlock).
- Many sessions at once: each is independent (tested: four casts of an output and a window at once, eight streams with frames, limen counts them, `StopAll` ends them and limen counts none after).
- Restore tokens survive the portal's restart (grants in the state file; tested).

## Theme

`org.freedesktop.impl.portal.Settings` (version 2) at the same object path. `src/settings.rs` is the mapping and the store, `src/dbus/settings.rs` the interface.

- Sources: `victi.toml` (`SharedConfig`, `[appearance]`) and `limen.toml` (`LimenConfig`, `[cursor]`), both read with `victi-config`'s `load_dir` at start and followed with its `watch` (two watchers, one per file). The directory: `--config-dir`, else `VICTI_CONFIG_DIR`, else `victi-config`'s (`$XDG_CONFIG_HOME/victi`, `~/.config/victi`); the launcher of victi-session does not pass `--config-dir` to the portal yet, so the portal started by it follows `XDG_CONFIG_HOME`.
- A `Store` keeps the last good appearance and cursor. When a watcher delivers a new valid value it recomputes the table, compares it with the old one and sends each changed key to a task on the connection that emits `SettingChanged`: a rewrite that changes only the scheme sends the scheme's keys, not all of them. An invalid file is a warning and keeps the last value; a file that is invalid at start means the defaults.
- Keys (type, source): `org.freedesktop.appearance` `color-scheme` (u; dark 1, light 2; the file always has a scheme, so 0 is never sent), `accent-color` ((ddd), the accent over 255), `contrast` (u; `high_contrast`), `reduced-motion` (u). `org.gnome.desktop.interface`: `color-scheme` (s; `prefer-dark`, `prefer-light`), `font-name` (s; `font` and `font_size`, "Inter 11"), `enable-animations` (b; not `reduced_motion`), `cursor-theme` (s) and `cursor-size` (i) from `limen.toml`. `org.gnome.desktop.a11y.interface`: `high-contrast` (b).
- Left out on purpose: `gtk-theme` and `icon-theme` (the configuration has no theme name, and a made-up `Adwaita-dark` would be a claim), `text-scaling-factor` (GTK multiplies `font-name`'s size by it, and `font_size` is already absolute, so 1 is right and is the default when absent), GNOME's named `accent-color` (a closed list of names; an arbitrary colour has no honest name).
- `ReadAll` filters: no filter or an empty string select everything, a trailing `*` is a prefix, anything else is equal. `Read` of an unknown namespace or key is `org.freedesktop.portal.Error.NotFound`.
- `victi-portals.conf` names victi alone for `Settings`: with `gtk` too, xdg-desktop-portal-gtk's gsettings would answer next to ours.

## Tests

- Unit tests: formats, negotiation, SPA pods (the cursor meta too), the configured choice, restore data (versions 1 and 2), grants (persisted, forgotten, a broken file), settings, PNG, crop and smaller images, file names and URIs; the dialogs' logic: the picker (focus ring, tabs, grid scrolling, single and multiple choice, switches, presses, windows coming and going, the area tab), the area and the point (drag, keyboard, buffer pixels at scale 2), the loupe's pixels, Access (Deny first), the keys (also as scaena makes them from US international, with a dead key and the letter it composes, and from Russian); the scenes load; the theme's names are the shell's.
- `tests/dbus.rs`: the interfaces on a private `dbus-daemon` with a fake `Backend` and a fake `Ui` (the test's client owns `org.freedesktop.portal.Desktop`, as the frontend does): a stranger refused on every interface, properties, the picker's answer in `Start` (pointer off, remember or not), cancelling, closing the request while the picker is up, interactive screenshots and `PickColor` through the `Ui`, `target`, no dialog while locked, restore data across a portal restart (the same state file), a forgotten grant, version 1 tokens, `Captures1` (sessions, `Active`, `Stop`, `StopAll`, the indicator command), Settings.
- `tests/lazy.rs`: the binary with no compositor and no PipeWire answers Settings and fails casts and screenshots as requests; with limen, a screenshot works without PipeWire, a cast works once PipeWire starts, the session is closed when it stops, and a cast works when it is back.
- `tests/limen.rs`, `tests/frontend.rs`: as before (frames compared with limen's screenshots, through the impl interface and through the real frontend and GStreamer).
- `tests/picker.rs`: the dialogs on headless limen (1280 × 720) with the binary and its scenes, driven through limen's debug socket like a person: the picker (to the windows' tab, the second window, the pointer off, remember on, Enter shares it with restore data), Escape cancels (in light, high contrast dark and light), an interactive screenshot of a dragged area equal to the screen as it was, a window chosen with the keyboard, a colour picked under the loupe equal to limen's pixel. Pictures in `target/artifacts/`.
- `tests/atspi.rs`: the picker on headless limen with AT-SPI's bus launcher on the test's private bus: a dialog "Share your screen" with its tabs (`page tab`), cards and buttons, no picture's path told, the focused node following the portal's focus (the first card, Tab to Cancel and Share, Shift+Tab back), and Cancel pressed through AT-SPI (`tests/atspi.py`, scaena's assistive-technology side) cancelling the request; then the Access dialog with Deny focused, Tab to Allow, and Deny pressed through AT-SPI denying. Skipped without dbus-daemon, at-spi-bus-launcher or python3 with Atspi.
- `tests/access.rs`: through the real frontend, `org.freedesktop.portal.Screenshot` asks our Access: granted with the keyboard, denied with Escape and with Enter on Deny (dark, light, high contrast), refused while a fake logind says the session is locked.
- `tests/cursor.rs`: cursor mode metadata: the pointer's position and limen's 14 × 20 arrow in the cursor meta, and cursor-only buffers when only the pointer moves.
- `tests/inhibit.rs`: through the real frontend with a fake logind: `sleep:idle` held with the reason, no idleness for an `ext-idle-notify-v1` client while inhibited and idleness after the request is closed, a monitor hearing the lock. Then `org.freedesktop.ScreenSaver` from a program on the bus: logind's `idle` lock in its name, no idleness while held, both let go when the program leaves the bus; `PowerManagement` holding `sleep`.
- `tests/screensaver.rs`: the two APIs on a private bus with a fake inhibitor: cookies, two callers, `UnInhibit` refused to another connection, a caller leaving, the limit per caller, `HasInhibit`; the name already served by another program (the portal starts, says so once, and takes the name when it is let go).
- `tests/pacing.rs`: an animating window on headless limen at 60 Hz, cast as an output and as a window (shm; on the GPU dmabuf too): 90 % or more of the frames limen rendered, 55 a second when limen rendered 56 or more (when limen's copies take less than a frame; otherwise that the next frame is limen's next one), none while the window is still; the rates, intervals and latency are printed.
- `tests/wallpaper.rs`: through the real frontend: set (copied, handed to a stand-in command), previewed in the dialog and cancelled, and failing without the command; then with the real shell (`victi-shell` and scaena's release builds next to this checkout, or `VICTI_SHELL_BIN` and `VICTI_SCAENA_BIN`; skipped without them): `background` and `both` shown on screen (checked on limen's picture), `lockscreen` alone failing with the picture kept.
- `tests/notification.rs`: Notification through the frontend and xdg-desktop-portal-gtk to a stand-in `org.freedesktop.Notifications`.
- `tests/consent.rs`: through the real frontend with the scenes and `source` set (but not `unattended`): a cast, an interactive screenshot and `PickColor` each show the portal's dialog and Escape answers 1 with nothing captured or written; Enter pressed the moment the picker appears is ignored; a non-interactive screenshot shows our Access, and Escape denies it; a direct call from another process is refused; while locked every one of them fails and no dialog opens.
- `tests/frontend_rules.rs`: what the installed frontend asks before it calls a backend (above).
- `tests/robust.rs`: many sessions, a window closing and an output unplugged mid-cast, the session locked by a test lock client, limen restarting.
- `tests/restart.rs`: who may call across restarts (the binary, no compositor): the portal restarted, the frontend restarted or replaced, the frontend coming late, a stranger refused throughout, a process holding the frontend's name answered while it holds it; the real xdg-desktop-portal through both restarts.
- `tests/settings.rs`, `tests/toolkit.rs`, `tests/data.rs`: as before.

Every test runs its own `dbus-daemon`, PipeWire, WirePlumber, limen, frontend and portal under a private runtime directory, never the user's; logind is looked for on the private bus (`VICTI_PORTAL_LOGIND_BUS`) and the indicator command is off unless a test sets one. Every test stops what it started and removes its directory.

## What other parts need

From limen:

1. **A layer for consent that nothing else can cover or imitate**: `zwlr_layer_shell_v1` hidden from sandboxed clients (as the capture globals are), or a layer above the overlay layer that only a named client (the portal, by its socket or a security-context-like registration) may use. Until then an application can stack an overlay of its own over the portal's dialogs.
2. **A capture exclusion for the portal's own surfaces** (as `captures: hidden` in scaena's language says for pleamar-wm): a request on a surface, or a layer namespace rule, that leaves it out of output captures. Then the picker's screen cards could be live instead of a picture taken before it opened.
3. **Smaller captures**: a capture session at a chosen size (`ext-image-copy-capture-v1` has none; a limen option on the session or a downscaled source). Miniatures cost a full-size buffer per window today.
4. **A virtual pointer** for `RemoteDesktop`: `zwlr_virtual_pointer_manager_v1` (version 2, `create_virtual_pointer_with_output`), restricted from sandboxed clients like `zwp_virtual_keyboard_manager_v1`, its events injected as a real pointer's (through bindings, focus and idleness).
5. A focused-window hint outside the window manager (`ext-foreign-toplevel-list-v1` has no state), for Screenshot's `target` 8 (the active window); metator's socket has it (`focus`) and could be used instead.

From metator (its socket, `docs/ipc.md`), for `GlobalShortcuts`:

1. `action bind-shortcut APP_ID ID TRIGGER` binding a key chord for an application through limen's key bindings, refused (with the binding that has it) when taken; `action unbind-shortcuts APP_ID [ID]`.
2. Events on `subscribe`: `shortcut-activated` and `shortcut-deactivated` with the app id, the shortcut's id and the key's time.
3. The bound shortcuts in the state (`shortcuts`: app id, id, trigger, description) so the portal answers `ListShortcuts` and the shell can show and change them.

From scaena (the embedding, `victi/library.md`):

1. Done: the host's focus on AT-SPI (`Instance::set_focus`, used), and an AT-SPI press that acts on the node (6d93896).
2. **A name for a zone inside a component's copy**: `set_focus` takes a zone's name, and a zone written in a component is `hit#Button57` in each copy, numbered as the scene is compiled; so the portal cannot name the shell's `Button` and draws its own copy (`portal/focusable.scn`). A way to name a copy (`Button(…) as cancel`, its zones `cancel.hit`) would let it use the shell's again; or victi-shell's `Button`, `Switch` taking a name for their zone.
3. Images from memory (`Instance::image(name, width, height, rgba)`) instead of a PNG file with a version: miniatures and frozen frames are written to the runtime directory and read back today.
4. Models through the embedding (`Instance::model(name, records)`): lists are a `repeat` of 24 indexed facts and texts today.

From victi-shell:

1. **`victi-shell msg wallpaper set PATH background|lockscreen|both`**: the command the Wallpaper portal runs (exit status 0 when set). Done in victi-shell (`lockscreen` alone is refused), and tested together (`tests/wallpaper.rs`).
2. The bar reading `org.victi.portal.Captures1` for the indicator's tooltip and a "Stop sharing" item calling `Stop` (today the portal lights `capture.active` through `victi-shell msg bar capture on|off`).
3. The portal's scenes installed with the shell's (`PREFIX/share/victi/scenes/portal/`), or moved into victi-shell; they import `../lib/`.
4. In `lib/controls.scn`, the primary `Button` keeps white text on the accent in high contrast (about 3.3:1 on the default accent): a high-contrast primary button could be the text colour on the plate.

## Open

- Output cards that are live (limen's capture exclusion, above).
- `RemoteDesktop` and `GlobalShortcuts` (designed above).
- The picker opens on the output limen chooses for an overlay with no output; following the pointer's output would need the output under the pointer (limen's debug state has it; clients do not).
- A frozen frame of an output with a transform is shown untransformed (`wl_surface.set_buffer_transform` is not set from the capture's transform yet).
- A GTK 3 theme name (`gtk-theme`) and an icon theme: they need keys in `victi.toml` first.
- dmabuf frames are checked for their negotiation, not their pixels: the test consumer does not import them.
- Damage is whatever limen reports (the whole buffer today); finer damage passes through as soon as limen sends it.
