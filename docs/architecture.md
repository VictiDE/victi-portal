# victi-portal architecture

## Role

Applications ask `xdg-desktop-portal` for things Wayland does not give them directly. `victi-portal` answers the requests that touch the screen and the theme. It is a separate process so that PipeWire and D-Bus stay out of the compositor, and a failure here costs a screen share, not the session.

## What it implements

| Portal interface | Served by |
|---|---|
| `org.freedesktop.impl.portal.ScreenCast` | `victi-portal` |
| `org.freedesktop.impl.portal.Screenshot` | `victi-portal` |
| `org.freedesktop.impl.portal.Settings` (colour scheme, accent colour, contrast) | `victi-portal` |
| `FileChooser` and the rest | `xdg-desktop-portal-gtk`, for now |

## Layout

```
victi-portal/
  Cargo.toml
  src/
    main.rs
    dbus/
      screencast.rs  screenshot.rs  settings.rs
      session.rs       portal sessions and their lifetime
    capture.rs         Wayland client for limen_capture_v1: sources, frames
    stream.rs          PipeWire streams: dmabuf frames in, with damage
    picker.rs          starts the picker scene and reads the choice
    theme.rs           reads victi-config, emits change signals
  data/
    victi.portal       tells xdg-desktop-portal which interfaces we serve
    victi-portals.conf routes each interface to victi or gtk
  tests/
```

## How a screen share goes

1. An application asks the portal for a screen cast.
2. `picker` starts a `scaena` scene from `victi-shell` listing outputs and windows, taken from `limen_capture_v1`. The user picks one, or cancels.
3. `capture` asks `limen` for frames of that source.
4. `stream` passes each frame to PipeWire as a dmabuf, without copying pixels through memory, and only when something changed.
5. When the application's session ends, or the source goes away, the stream stops and the bar's sharing indicator clears.

## Theme

`theme` watches the shared settings and answers `Settings.Read`. On a change it emits `SettingChanged`, so GTK and Qt applications follow light or dark and the accent colour without a restart.

## Tests

- D-Bus calls against a private bus with a fake compositor source.
- One end-to-end scenario with headless `limen`: start a cast, read frames from PipeWire, compare with what was shown.

## First milestone

Not part of it. The first milestone has no portal.

## Open

- Restoring a previous choice (the portal's `persist_mode`).
- Whether the cursor is embedded in frames or sent as metadata.
- Remote desktop (input injection) is out of scope until asked for.
