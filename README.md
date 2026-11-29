# victi-portal

The VictiDE backend for `xdg-desktop-portal`: screen sharing and screenshots through PipeWire, the "what to share" picker, and theme information for applications.

- License: GPL-3.0
- Design: [docs/architecture.md](docs/architecture.md)

Status: `ScreenCast` (outputs and windows, dmabuf or shared memory, restore tokens) and `Screenshot` work against limen; the picker is a configured choice until the scene-based one exists; `Settings` (theme) and `RemoteDesktop` are not done.

## Install

| File | Goes to |
|---|---|
| `target/release/victi-portal` | `/usr/lib/victi-portal` |
| `data/victi.portal` | `/usr/share/xdg-desktop-portal/portals/victi.portal` |
| `data/victi-portals.conf` | `/usr/share/xdg-desktop-portal/victi-portals.conf` |
| `data/org.freedesktop.impl.portal.desktop.victi.service` | `/usr/share/dbus-1/services/` |
| `data/victi-portal.service` | `/usr/lib/systemd/user/` |

The session sets `XDG_CURRENT_DESKTOP=victi`, so xdg-desktop-portal reads `victi-portals.conf`: `ScreenCast` and `Screenshot` from victi-portal, everything else (the file chooser first) from xdg-desktop-portal-gtk.

## Settings

`~/.config/victi/portal.toml`, or the environment:

```toml
source = "output:HDMI-A-1"      # what a screen cast shares: output[:NAME], window[:APP_ID], comma-separated
screenshot_dir = "~/Pictures/Screenshots"
max_framerate = 60
dmabuf = true
```

`VICTI_PORTAL_SOURCE`, `VICTI_PORTAL_SCREENSHOT_DIR`, `VICTI_PORTAL_MAX_FRAMERATE`, `VICTI_PORTAL_NO_DMABUF=1`; `VICTI_PORTAL_LOG` sets the log filter (default `info`).

## Tests

```sh
cargo test                                    # unit tests, D-Bus tests, data files
LIMEN_BIN=/path/to/limen cargo test           # also end to end with headless limen
LIMEN_TEST_GPU=hardware LIMEN_BIN=... cargo test   # limen on the GPU: dmabuf streams too
```

The end-to-end tests start their own `dbus-daemon`, `pipewire`, `wireplumber` (device monitors off), limen, `xdg-desktop-portal` and `gst-launch-1.0` under a private runtime directory in `/tmp`, and stop them all. `stub-client` is looked for next to `LIMEN_BIN` (or `LIMEN_STUB_CLIENT`). Pictures go to `target/artifacts/` (`VICTI_PORTAL_ARTIFACTS`).
