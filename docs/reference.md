# victi-portal: reference

The detail that the [README](../README.md) leaves out, as it stood in the README before 0.3.0: every feature at length, options, and how the tests are run. Where this page and the code disagree, the code is right.

The VictiDE backend for `xdg-desktop-portal`: screen sharing and screenshots through PipeWire, the "what to share" picker, the Access dialog, inhibiting suspend and idleness, the wallpaper, and theme information for applications.

- License: GPL-3.0-only; parts adapted from niri, see [THIRD-PARTY.md](../THIRD-PARTY.md)
- Design: [docs/architecture.md](architecture.md)

Status: `ScreenCast` (outputs and windows chosen in a picker, dmabuf or shared memory, the cursor hidden, embedded or as metadata, restore tokens the user can take back) and `Screenshot` (a screen, a window or an area chosen interactively; `PickColor` under a loupe) work against limen; `Access` is a dialog of the portal's; `Inhibit` holds suspend and idleness, and so do `org.freedesktop.ScreenSaver` and `org.freedesktop.PowerManagement.Inhibit` for programs outside a sandbox (browsers, players), served on the same connection; `Wallpaper` hands the picture to the shell (`victi-shell msg wallpaper set`; tested with the real shell); `Settings` (colour scheme, accent colour, contrast, reduced motion, fonts and cursor from `victi.toml` and `limen.toml`, live) works. The dialogs are scaena scenes in the shell's design. `RemoteDesktop` and `GlobalShortcuts` are designed, not served: they need limen and metator first. A cast carries every frame of a changing source up to `max_framerate` (`tests/pacing.rs`: 97 % or more of the frames headless limen rendered at 60 Hz, as long as its copies take less than a frame), and nothing while it is still. PipeWire and limen are connected when needed and again after they restart. The shell sees and stops captures through `org.victi.portal.Captures1`.

## Install

| File | Goes to |
|---|---|
| `target/release/victi-portal` | `/usr/lib/victi-portal` |
| `data/victi.portal` | `/usr/share/xdg-desktop-portal/portals/victi.portal` |
| `data/victi-portals.conf` | `/usr/share/xdg-desktop-portal/victi-portals.conf` |
| `data/org.freedesktop.impl.portal.desktop.victi.service` | `/usr/share/dbus-1/services/` |
| `data/victi-portal.service` | `/usr/lib/systemd/user/` |
| `data/scenes/portal/` | `/usr/share/victi/scenes/portal/`, next to the shell's scenes (they import its `lib/`) |

The session sets `XDG_CURRENT_DESKTOP=victi`, so xdg-desktop-portal reads `victi-portals.conf`: `Access`, `Inhibit`, `ScreenCast`, `Screenshot`, `Settings` and `Wallpaper` from victi-portal, `Settings` from victi-portal alone (so gtk's gsettings do not answer over it), everything else (the file chooser first, and `Notification`, which xdg-desktop-portal-gtk sends to the shell's `org.freedesktop.Notifications`) from xdg-desktop-portal-gtk.

The dialogs' scenes are found in `$VICTI_SCENES/portal/` (as the session launcher names the shell's scenes), `PREFIX/share/victi/scenes/portal/` next to the binary (`PREFIX/lib/victi-portal`), in a debug build this checkout's `data/scenes/` (whose `lib` links to `../../../victi-shell/lib`), then `/usr/share/victi/scenes/portal/`. A release binary carries no path of the machine it was built on. Without them nothing that needs the user is answered: the portal never shares without asking.

## The dialogs

- **The picker** (screen casts, interactive screenshots): tabs for screens (a picture taken as it opened), windows (live miniatures, the app's icon, title and app id) and, for screenshots, an area; "Show the pointer" and "Remember this choice" when the application allows them. Tab, the arrows, Space and Enter drive it, Ctrl+Tab switches tabs, Escape cancels; the focus ring always shows.
- **An area**: dragged (or made with the arrows and Space) over the screens as they were when asked.
- **A colour**: the pixel under a loupe of 15 × 15 magnified pixels, picked with a click or Enter.
- **Access**: the frontend's "may this application…?" (before screenshots and wallpapers); Deny has the focus first.

They follow `victi.toml` (dark, light, high contrast, accent, font, reduced motion) and the shell's design system (`victi-shell/lib`). They are dialogs on AT-SPI: a screen reader reads them, hears the keyboard focus move (Deny first in Access) and can press their buttons. See [docs/architecture.md](architecture.md#the-dialogs).

## Consent

Nothing of the screen is shared without the user agreeing in a VictiDE dialog: the picker (casts, interactive screenshots), the loupe (colours), our Access dialog (which xdg-desktop-portal asks before a non-interactive screenshot; the test `frontend_rules` pins what the frontend does). The impl interfaces answer only the owner of `org.freedesktop.portal.Desktop` (others get `AccessDenied`). While logind's `LockedHint` says the session is locked (victi-lock sets it once the lock is confirmed) every capture request fails and no dialog opens. A dialog takes no confirmation in its first half second on screen. Asking nobody takes `unattended = true`, said in the log; `source` alone no longer does it. Limits (limen offers layer-shell to sandboxed clients, so a dialog can be covered or imitated) and the details: [docs/architecture.md](architecture.md#consent).

## For the shell

`org.victi.portal.Captures1` at `/org/victi/portal` (on `org.freedesktop.impl.portal.desktop.victi`) lists the screen casts (application, sources, PipeWire nodes, since when), says whether anything is captured, stops one or all (`Stop`, `StopAll`), and lists and forgets remembered choices (`Remembered`, `Forget`). When capturing starts or stops the portal also runs `victi-shell msg bar capture on|off`, the bar's capture mark. The interface is described in [docs/architecture.md](architecture.md#the-shells-view-orgvictiportalcaptures1).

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
# unattended = true             # ask nobody: any application can capture the screen unseen (kiosks, tests only)
# source = "output:HDMI-A-1"    # with unattended: what a cast shares, output[:NAME], window[:APP_ID], comma-separated
screenshot_dir = "~/Pictures/Screenshots"
max_framerate = 60              # at most this many frames a second per cast (fewer if the consumer asks)
dmabuf = true
access = "ask"                  # or "deny"; "grant" only with unattended
indicator = "victi-shell msg bar capture"   # run with on|off when capturing starts or stops ("" for nothing)
wallpaper = "victi-shell msg wallpaper set" # run with PATH background|lockscreen|both
```

`VICTI_PORTAL_UNATTENDED=1`, `VICTI_PORTAL_SOURCE`, `VICTI_PORTAL_SCREENSHOT_DIR`, `VICTI_PORTAL_MAX_FRAMERATE`, `VICTI_PORTAL_NO_DMABUF=1`, `VICTI_PORTAL_ACCESS`, `VICTI_PORTAL_INDICATOR`, `VICTI_PORTAL_WALLPAPER`; `VICTI_SCENES` (where the scenes are), `VICTI_PORTAL_LOGIND_BUS` (logind's bus, default the system bus); `VICTI_PORTAL_LOG` sets the log filter (default `info`). Remembered choices are kept in `$XDG_STATE_HOME/victi/portal/grants.toml`, wallpapers in `$XDG_DATA_HOME/victi/wallpapers/`.

## Tests

```sh
cargo test                                    # unit tests, D-Bus tests (also Settings), data files, Settings through the real xdg-desktop-portal
LIMEN_BIN=/path/to/limen cargo test           # also end to end with headless limen: the dialogs, Access, Inhibit and ScreenSaver, Wallpaper,
                                              # the cursor meta, cast pacing, robustness, Notification through xdg-desktop-portal-gtk, zenity
VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json LIMEN_BIN=... cargo test   # the dialogs' scenes on software Vulkan
LIMEN_TEST_GPU=hardware LIMEN_BIN=... cargo test   # limen and the scenes on the GPU: dmabuf streams too
```

The end-to-end tests start their own `dbus-daemon`, `pipewire`, `wireplumber` (device monitors off), limen, `xdg-desktop-portal`, `xdg-desktop-portal-gtk`, a fake logind and `gst-launch-1.0` under a private runtime directory in `/tmp`, and stop them all. `stub-client` is looked for next to `LIMEN_BIN` (or `LIMEN_STUB_CLIENT`). The dialogs' tests need the shell's `lib/` next to this checkout (`../victi-shell`); the wallpaper with the real shell needs its and scaena's release builds there too (`../victi-shell/supervisor/target/release/victi-shell`, `../scaena/target/release/scaena`, or `VICTI_SHELL_BIN`, `VICTI_SCAENA_BIN`), and is skipped with a message without them. Pictures go to `target/artifacts/` (`VICTI_PORTAL_ARTIFACTS`): the picker, the area, the loupe, Access and the wallpaper preview in dark, light and high contrast.
