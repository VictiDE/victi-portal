# victi-portal architecture

## Role

Applications ask `xdg-desktop-portal` for things Wayland does not give them directly. `victi-portal` answers the requests that touch the screen and the theme. It is a separate process so that PipeWire and D-Bus stay out of the compositor, and a failure here costs a screen share, not the session.

## What it implements

| Portal interface | Served by | State |
|---|---|---|
| `org.freedesktop.impl.portal.ScreenCast` (version 5) | `victi-portal` | done: outputs and windows, dmabuf and shared memory, hidden or embedded cursor, restore tokens |
| `org.freedesktop.impl.portal.Screenshot` (version 2) | `victi-portal` | done: `Screenshot` (non-interactive), `PickColor` (the pixel under the pointer) |
| `org.freedesktop.impl.portal.Settings` (version 2) | `victi-portal` | done: `ReadAll`, `Read`, `SettingChanged`; colour scheme, accent, contrast, reduced motion, and the `org.gnome.desktop.interface` keys that map (below) |
| `org.freedesktop.impl.portal.RemoteDesktop` | `victi-portal` | later: input injection needs a protocol in limen first |
| `FileChooser`, `Access` and the rest | `xdg-desktop-portal-gtk`, for now | `data/victi-portals.conf` routes them |

The bus name is `org.freedesktop.impl.portal.desktop.victi`, the object `/org/freedesktop/portal/desktop`. xdg-desktop-portal finds the backend through `data/victi.portal` and chooses it through `data/victi-portals.conf` (`XDG_CURRENT_DESKTOP=victi`). The process is started by D-Bus activation through its systemd user unit (`data/victi-portal.service`).

Note on `Screenshot` through the frontend: xdg-desktop-portal serves `org.freedesktop.portal.Screenshot` only when an `Access` implementation exists, and asks it before a non-interactive screenshot. That is xdg-desktop-portal-gtk's dialog for now.

## How it talks to limen

The accepted design named an own protocol, `limen_capture_v1`. Capture is done with the standard protocols instead, which limen implements and which other tools (grim, wf-recorder) already speak:

- `wl_output` (version 4, for names) and `ext-foreign-toplevel-list-v1` list the outputs and windows;
- `ext-image-capture-source-v1` turns one into a capture source;
- `ext-image-copy-capture-v1` opens a session on it. The session's constraints (buffer size, shm formats, the dmabuf device and formats with modifiers) drive the PipeWire negotiation; each frame is copied by limen into a buffer this process made, after the GPU is done with it. The first frame of a session comes at once, later ones when the source changed (limen's damage);
- buffers are `wl_shm` pools on memfds or dmabufs through `zwp_linux_dmabuf_v1.create` (not `create_immed`: a rejected dmabuf is a `failed` event, not a protocol error that would end the connection);
- a pointer cursor session gives the pointer position for `PickColor`.

Nothing VictiDE-specific is needed, so the portal also works on any compositor with these protocols. An own protocol stays an option if something is missing later (a picker that shows live thumbnails, per-window privacy flags).

## Layout

```
victi-portal/
  Cargo.toml
  src/
    main.rs          start-up: settings, the Wayland connection, PipeWire, the bus
    lib.rs
    dbus/
      mod.rs         the shared state, serve(), Session.Close and Closed
      screencast.rs  CreateSession, SelectSources, Start; properties
      screenshot.rs  Screenshot, PickColor
      session.rs     Session and Request objects
    backend.rs       the Backend trait (the screen as D-Bus needs it); LimenBackend
    capture.rs       the Wayland client of limen, on its own thread
    stream.rs        PipeWire producer streams, on their own thread
    negotiate.rs     format and modifier negotiation (pure logic)
    pods.rs          SPA pods: EnumFormat, Format, Buffers, Meta
    alloc.rs         dmabufs from GBM on the device limen names
    chooser.rs       which sources a cast gets (configured, or the first output)
    restore.rs       restore data for persist_mode
    config.rs        ~/.config/victi/portal.toml and the environment
    format.rs        pixel formats under their DRM, wl_shm and SPA names
    image.rs         RGBA images, PNG
    source.rs        outputs and windows; portal type and cursor bits
  data/
    victi.portal                                     tells xdg-desktop-portal which interfaces we serve
    victi-portals.conf                               routes each interface to victi or gtk
    org.freedesktop.impl.portal.desktop.victi.service  D-Bus activation
    victi-portal.service                             the systemd user unit
  tests/
    dbus.rs      the interfaces on a private bus with a fake Backend
    data.rs      the data files agree with the service
    limen.rs     end to end: headless limen, private PipeWire, a consumer in the test
    frontend.rs  end to end through the real xdg-desktop-portal and GStreamer
```

Threads: zbus runs the D-Bus objects on its executor; `capture` owns the Wayland connection (a poll loop over the connection and an eventfd for commands); `stream` owns the PipeWire main loop. They talk through channels; callbacks from the Wayland thread only forward results.

## How a screen share goes

1. An application asks xdg-desktop-portal for a screen cast; the frontend calls `CreateSession`, which exports a `Session` object, then `SelectSources` with `types`, `multiple`, `cursor_mode`, `persist_mode` and perhaps `restore_data`.
2. `Start` chooses the sources: the restore data first, if every source in it is found again; else the configured choice (`chooser`); else the first output. `types` and `multiple` are honoured.
3. For each source, `stream` opens a capture session and, on its first constraints, a PipeWire stream (`Video/Source`, a driver, allocating its own buffers) that offers the formats limen can fill. `Start` answers with each stream's node id, size, source type and, for outputs, position; with `persist_mode` also `restore_data`.
4. A consumer links (through the restricted PipeWire connection the frontend hands out with `OpenPipeWireRemote`) and picks a format; buffers are allocated and each is also registered with limen as a `wl_buffer` of the session.
5. While the stream is streaming: dequeue a free buffer, ask limen to capture into it, and on `ready` fill in the chunk, the header metadata (presentation time from limen, sequence number) and video damage, and queue it. The next capture is asked for at once; limen answers when the source changes, so an unchanged screen sends no frames. `max_framerate` caps the rate.
6. When the application ends the session (`Session.Close`), its streams stop. When the source goes away (the window closes, limen stops the session), the stream ends, the `Session` emits `Closed` and is removed.

A consumer that links again or picks another format gets new buffers and a new capture session, so its first frame comes at once even if the screen does not change.

## Formats and modifiers

The part where consumers usually break. victi-portal follows what xdg-desktop-portal-wlr and xdg-desktop-portal-gnome do, since browsers, OBS and GStreamer are written against that (`negotiate.rs`):

1. One `EnumFormat` per pixel format limen can fill into a dmabuf (`BGRx`, `RGBx`, `BGRA`, `RGBA`: DRM `XRGB8888`, `XBGR8888`, `ARGB8888`, `ABGR8888`), with limen's modifiers as a choice marked `MANDATORY | DONT_FIXATE`, then one per format it can fill into shared memory, without a modifier. The implicit modifier (`DRM_FORMAT_MOD_INVALID`) is never offered. Size is fixed to the session's buffer size, the frame rate is variable (`0/1`) with `maxFramerate` up to the configured cap.
2. A consumer without dmabuf support drops the formats with the mandatory modifier and picks shared memory: memfd buffers (`SPA_DATA_MemFd`).
3. A consumer with dmabuf support keeps the modifier property; with `DONT_FIXATE` its pick still holds the list of modifiers both sides know. victi-portal fixates: it allocates a test buffer with GBM on the device limen named, with the whole list, and lets GBM choose. It then offers that format again with the chosen modifier alone (shared memory behind it); the consumer answers with the fixated format, and buffers are dmabufs with that modifier (`SPA_DATA_DmaBuf`, one data block per plane).
4. A modifier GBM cannot allocate, or limen rejects as a buffer, is never offered again; when none is left for a format, that format falls back to shared memory and the formats are offered again.
5. New constraints from limen (a window resized) renegotiate: the frame in flight fails with `buffer_constraints`, the new size is offered, the consumer picks again.

Without a DRM device in the constraints (limen on a software renderer) or with `dmabuf = false`, only shared memory is offered.

## Source choice

There is no dialog yet. The picker is to be a `scaena` scene from `victi-shell`, listing outputs and windows (from the same Wayland lists), started by victi-portal, with the choice read back. Until then `source` in `~/.config/victi/portal.toml` (or `VICTI_PORTAL_SOURCE`) lists what to share, `output[:NAME]` and `window[:APP_ID]`, comma-separated; specs of a type the application did not ask for are skipped; without a match the first output (or, for windows only, the first window) is shared. This is an honest stand-in: an application cannot get a window the user did not configure, but the user is not asked either.

## Restore tokens

xdg-desktop-portal keeps the tokens and the data behind them. victi-portal describes its choice in `Start`'s `restore_data` as `("victi", 1, a(usss))`: per source its type, id (output name or toplevel identifier), app id and title. On restore, outputs are found by name, windows by identifier, else app id and title, else app id; if any source is missing, nothing is restored and the normal choice applies. `persist_mode` is returned as asked.

## Cursor

`AvailableCursorModes` is hidden and embedded: embedded sets `paint_cursors` on the capture session, so limen draws the cursor into the frames. Metadata mode (the cursor image and position as `SPA_META_Cursor`, from an `ext_image_copy_capture_cursor_session_v1`) is not done yet.

## Screenshots

`Screenshot` captures the configured output (else the first) once through shared memory and writes `Screenshot from YYYY-MM-DD HH-MM-SS.png` (UTC) into `screenshot_dir` (default `$XDG_PICTURES_DIR/Screenshots`, else `~/Pictures/Screenshots`), answering its `file://` URI. `interactive` is not supported and answered like a plain screenshot. `PickColor` reads the pixel under the pointer when the call arrives (the position from a cursor session); there is no picking UI, and if the pointer is not over the output the request fails.

## Theme

`org.freedesktop.impl.portal.Settings` (version 2) at the same object path. `src/settings.rs` is the mapping and the store, `src/dbus/settings.rs` the interface.

- Sources: `victi.toml` (`SharedConfig`, `[appearance]`) and `limen.toml` (`LimenConfig`, `[cursor]`), both read with `victi-config`'s `load_dir` at start and followed with its `watch` (two watchers, one per file). The directory: `--config-dir`, else `VICTI_CONFIG_DIR`, else `victi-config`'s (`$XDG_CONFIG_HOME/victi`, `~/.config/victi`); the launcher of victi-session does not pass `--config-dir` to the portal yet, so the portal started by it follows `XDG_CONFIG_HOME`.
- A `Store` keeps the last good appearance and cursor. When a watcher delivers a new valid value it recomputes the table, compares it with the old one and sends each changed key to a task on the connection that emits `SettingChanged`: a rewrite that changes only the scheme sends the scheme's keys, not all of them. An invalid file is a warning and keeps the last value; a file that is invalid at start means the defaults.
- Keys (type, source): `org.freedesktop.appearance` `color-scheme` (u; dark 1, light 2; the file always has a scheme, so 0 is never sent), `accent-color` ((ddd), the accent over 255), `contrast` (u; `high_contrast`), `reduced-motion` (u). `org.gnome.desktop.interface`: `color-scheme` (s; `prefer-dark`, `prefer-light`), `font-name` (s; `font` and `font_size`, "Inter 11"), `enable-animations` (b; not `reduced_motion`), `cursor-theme` (s) and `cursor-size` (i) from `limen.toml`. `org.gnome.desktop.a11y.interface`: `high-contrast` (b).
- Left out on purpose: `gtk-theme` and `icon-theme` (the configuration has no theme name, and a made-up `Adwaita-dark` would be a claim), `text-scaling-factor` (GTK multiplies `font-name`'s size by it, and `font_size` is already absolute, so 1 is right and is the default when absent), GNOME's named `accent-color` (a closed list of names; an arbitrary colour has no honest name).
- `ReadAll` filters: no filter or an empty string select everything, a trailing `*` is a prefix, anything else is equal. `Read` of an unknown namespace or key is `org.freedesktop.portal.Error.NotFound`.
- `victi-portals.conf` names victi alone for `Settings`: with `gtk` too, xdg-desktop-portal-gtk's gsettings would answer next to ours.

## Tests

- Unit tests: formats, negotiation (offers, fixation, failed allocations, renegotiation), SPA pods read back, the chooser, restore data, settings (the mapping, the store, the filters, the config directory), PNG, file names and URIs.
- `tests/dbus.rs`: the interfaces on a private `dbus-daemon` (own address, no service directories, so nothing is activated) with a fake `Backend`: properties, choices, cursor modes, `Session.Close`, `Closed` when a stream ends, restore data across sessions, `Screenshot` and `PickColor`, and `Settings`: `ReadAll`, `Read` (and its errors), `SettingChanged` after the file is rewritten (and not after an invalid one), the cursor from `limen.toml`.
- `tests/limen.rs` (with `LIMEN_BIN`): a private runtime directory with its own `dbus-daemon`, `pipewire` and `wireplumber` (its ALSA, Bluetooth, V4L2 and libcamera monitors off, so it opens no hardware), headless limen and stub clients. The Wayland side alone (a capture equals limen's screenshot); then a screen cast through the impl interface, frames pulled from the PipeWire node by a consumer in the test (one per change, none while nothing changes, increasing timestamps), the last frame compared with limen's screenshot; a window stream; on a GPU (`LIMEN_TEST_GPU=hardware`) a consumer that asks for dmabufs, which must get a fixated modifier from limen's list.
- `tests/frontend.rs` (with `LIMEN_BIN`): the same with the real `/usr/lib/xdg-desktop-portal` on the private bus (our `victi.portal` and `victi-portals.conf`, the `victi-portal` binary): the application's calls on `org.freedesktop.portal.ScreenCast`, `OpenPipeWireRemote`, frames read through the restricted connection by the test's consumer and by `gst-launch-1.0 pipewiresrc`, both compared with limen's screenshot.
- `tests/settings.rs`: the real `/usr/lib/xdg-desktop-portal` on a private bus with `victi.portal` and `victi-portals.conf`, this crate's service in the test process (no screen behind it): `org.freedesktop.portal.Settings.ReadOne org.freedesktop.appearance color-scheme` is 1 for a dark `victi.toml`, `ReadAll`, and after a rewrite the frontend forwards `SettingChanged` and `ReadOne` says 2, then 1 again.
- `tests/toolkit.rs` (with `LIMEN_BIN`, `zenity`): headless limen, private PipeWire, the frontend and the `victi-portal` binary (`--config-dir`). zenity (GTK 4, libadwaita) comes up light without the portal and dark with it, goes light when `victi.toml` is rewritten to light and dark again; the window's brightness is measured on limen's screenshots, which are kept in `target/artifacts/settings-*.png`.

Every test stops what it started and removes its directory.

## Open

- The scene-based picker (above), and the source choice as a real user decision.
- Metadata cursor mode.
- `RemoteDesktop`.
- A GTK 3 theme name (`gtk-theme`) and an icon theme: they need keys in `victi.toml` first.
- dmabuf frames are checked for their negotiation, not their pixels: the test consumer does not import them.
- Interactive screenshots (a region or window chooser) belong to the same picker.
- Damage is whatever limen reports (the whole buffer today); finer damage passes through as soon as limen sends it.
