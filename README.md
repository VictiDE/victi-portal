# victi-portal

The VictiDE backend for `xdg-desktop-portal`: screen sharing and screenshots through PipeWire, the "what to share" picker, and theme information for applications.

- License: GPL-3.0
- Design: [docs/architecture.md](docs/architecture.md)

Status: `ScreenCast` (outputs and windows, dmabuf or shared memory, restore tokens) and `Screenshot` work against limen; the picker is a configured choice until the scene-based one exists; `Settings` (colour scheme, accent colour, contrast, reduced motion, fonts and cursor from `victi.toml` and `limen.toml`, live) works; `RemoteDesktop` is not done.

## Install

| File | Goes to |
|---|---|
| `target/release/victi-portal` | `/usr/lib/victi-portal` |
| `data/victi.portal` | `/usr/share/xdg-desktop-portal/portals/victi.portal` |
| `data/victi-portals.conf` | `/usr/share/xdg-desktop-portal/victi-portals.conf` |
| `data/org.freedesktop.impl.portal.desktop.victi.service` | `/usr/share/dbus-1/services/` |
| `data/victi-portal.service` | `/usr/lib/systemd/user/` |

The session sets `XDG_CURRENT_DESKTOP=victi`, so xdg-desktop-portal reads `victi-portals.conf`: `ScreenCast`, `Screenshot` and `Settings` from victi-portal, `Settings` from victi-portal alone (so gtk's gsettings do not answer over it), everything else (the file chooser first) from xdg-desktop-portal-gtk.

## Theme

`org.freedesktop.impl.portal.Settings` (version 2: `ReadAll`, `Read`, `SettingChanged`) answers from `victi.toml` `[appearance]` and `limen.toml` `[cursor]`, read through `victi-config` and watched, so GTK 4 / libadwaita and Qt programs follow light or dark, the accent, contrast and reduced motion without a restart:

| Namespace | Key | From |
|---|---|---|
| `org.freedesktop.appearance` | `color-scheme` (u: 1 dark, 2 light), `accent-color` ((ddd), sRGB 0 to 1), `contrast` (u: 1 with `high_contrast`), `reduced-motion` (u: 1 with `reduced_motion`) | `scheme`, `accent`, `high_contrast`, `reduced_motion` |
| `org.gnome.desktop.interface` | `color-scheme` (`prefer-dark`, `prefer-light`), `font-name` ("Inter 11"), `enable-animations`, `cursor-theme`, `cursor-size` | `scheme`, `font` and `font_size`, `reduced_motion`, `[cursor]` of `limen.toml` |
| `org.gnome.desktop.a11y.interface` | `high-contrast` | `high_contrast` |

Not answered, because the configuration does not say it: a GTK or icon theme, `text-scaling-factor` (`font_size` is an absolute size, already in `font-name`), GNOME's named accent colours. An unknown key is `org.freedesktop.portal.Error.NotFound`.

The directory is `--config-dir DIR`, else `VICTI_CONFIG_DIR`, else `~/.config/victi` (`$XDG_CONFIG_HOME/victi`); `portal.toml` is read from it too. A missing or invalid file means the defaults (dark) and a warning; after a change to an invalid file the last good values stay.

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
cargo test                                    # unit tests, D-Bus tests (also Settings), data files, Settings through the real xdg-desktop-portal
LIMEN_BIN=/path/to/limen cargo test           # also end to end with headless limen (and zenity, dark through the portal)
LIMEN_TEST_GPU=hardware LIMEN_BIN=... cargo test   # limen on the GPU: dmabuf streams too
```

The end-to-end tests start their own `dbus-daemon`, `pipewire`, `wireplumber` (device monitors off), limen, `xdg-desktop-portal` and `gst-launch-1.0` under a private runtime directory in `/tmp`, and stop them all. `stub-client` is looked for next to `LIMEN_BIN` (or `LIMEN_STUB_CLIENT`). Pictures go to `target/artifacts/` (`VICTI_PORTAL_ARTIFACTS`).
