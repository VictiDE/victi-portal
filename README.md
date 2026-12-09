<p align="center">
  <img src="docs/pictures/victide-logo.svg" alt="VictiDE logo" height="112">
</p>

<h1 align="center">victi-portal</h1>

<p align="center">The VictiDE backend for xdg-desktop-portal: screen sharing, screenshots, appearance settings.</p>

victi-portal is the backend of `xdg-desktop-portal` for VictiDE, a Wayland desktop environment written in Rust. Applications, sandboxed or not, ask the portal for a screenshot, a screen cast or the colour scheme; victi-portal answers for VictiDE: it takes frames from the compositor, [limen](https://github.com/VictiDE/limen), hands them to PipeWire, shows the dialogs that ask you first, and reads the appearance from the settings files.

```mermaid
flowchart TD
    victi_session["victi-session<br/>launcher: starts the parts, keeps them running"]
    apps["applications<br/>X11 programs through xwayland-satellite"]
    limen["limen<br/>compositor"]
    limen_protocols["limen-protocols<br/>the limen_* protocol XML that limen and its clients share"]
    metator["metator<br/>window manager"]
    victi_shell["victi-shell<br/>bar, dock, lock, ..."]
    victi_portal["victi-portal<br/>screenshots, screen casts"]
    xdp["xdg-desktop-portal"]
    scaena["scaena<br/>scene runtime: draws their frames, panels and dialogs"]
    victi_settings["victi-settings<br/>the Settings window"]
    victi_config["victi-config<br/>settings schema and defaults"]
    files[("~/.config/victi/*.toml")]

    victi_session -->|"starts"| limen
    victi_session -.->|"starts"| metator
    victi_session -.->|"starts"| victi_shell
    victi_session -.->|"starts"| victi_portal
    apps -->|"Wayland"| limen
    metator -->|"window management, one client only"| limen
    victi_shell -->|"layer shell, glass"| limen
    victi_portal -->|"screen capture"| limen
    victi_portal <-->|"D-Bus"| xdp
    limen --- limen_protocols
    metator -->|"drawn with"| scaena
    victi_shell -->|"drawn with"| scaena
    victi_portal -->|"drawn with"| scaena
    victi_settings -->|"drawn with"| scaena
    victi_settings -->|"writes"| files
    files -->|"read by every part through"| victi_config

    classDef here stroke:#888,stroke-width:4px
    class victi_portal here
```

You are here: **victi-portal** (the node with the thick border). Solid arrows point from a client to what it uses; the launcher starts every part.

## Status

Version 0.3.0 (all nine VictiDE repositories carry the same version and are released together). Linux on Wayland, x86_64. Tested by the project's own suites on software Vulkan (lavapipe) and on one desktop computer: an NVIDIA GeForce RTX 4060 with NVIDIA's proprietary driver, one monitor, an Arch-based system. **Not tested:** AMD and Intel graphics (Mesa's drivers), laptops, more than one real monitor, sleep and resume, and a real screen reader. The portal's end-to-end tests run against headless limen with a private D-Bus, PipeWire and xdg-desktop-portal.

## What it does

- `ScreenCast`: a monitor or a window chosen in a picker, as dmabufs or shared memory, the pointer hidden, embedded or as metadata, and remembered choices you can take back.
- `Screenshot`: a screen, a window or an area chosen interactively, and `PickColor` under a loupe.
- `Access`: the "may this application…?" dialog.
- `Inhibit`: holds suspend and idleness; `org.freedesktop.ScreenSaver` and `org.freedesktop.PowerManagement.Inhibit` are served too.
- `Wallpaper`: hands the picture to the shell.
- `Settings`: colour scheme, accent colour, contrast, reduced motion, font and cursor, from `victi.toml` and `limen.toml`, live, so GTK 4 and Qt programs follow light or dark without a restart.
- Nothing of the screen is shared without your agreement in one of VictiDE's dialogs, and nothing while the session is locked.

Everything else (the file chooser first) is left to `xdg-desktop-portal-gtk`.

## Install

victi-portal is installed as one of VictiDE's packages, together with the others and at the same version. On Arch Linux, from the AUR:

```
yay -S victi          # the meta package: builds and installs every part
```

This repository becomes the package `victi-portal`. Without an AUR helper, building from source and the build dependencies: [victi-session, "Install"](https://github.com/VictiDE/victi-session#install).

From source, the repositories build against each other by relative path, so they sit side by side:

```
git clone https://github.com/VictiDE/victi-session.git
sh victi-session/dev/setup.sh       # clones the other eight repositories next to it
cd victi-portal && cargo build --release
```

## Use

There is nothing to run: the session, or D-Bus, starts `/usr/lib/victi-portal` when an application asks. The session sets `XDG_CURRENT_DESKTOP=victi:X-victi`, so xdg-desktop-portal reads `victi-portals.conf` and routes the interfaces above here.

Optional settings are in `~/.config/victi/portal.toml`, for example:

```toml
screenshot_dir = "~/Pictures/Screenshots"
max_framerate = 60
```

## Documentation

| | |
|---|---|
| [docs/architecture.md](docs/architecture.md) | the design: each interface, the dialogs, consent, what is designed but not served |
| [docs/reference.md](docs/reference.md) | details kept out of this page: installed files, the dialogs, the Settings keys, every option and environment variable, the tests |

## Tests

```
cargo test                                # unit tests, D-Bus tests, the data files
LIMEN_BIN=/path/to/limen cargo test       # also end to end with headless limen
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

The dialogs' tests need victi-shell's `lib/` next to this checkout (`../victi-shell`).

## Known limits

- `RemoteDesktop` and `GlobalShortcuts` are designed, not served.
- The file chooser is xdg-desktop-portal-gtk's, not VictiDE's.
- The dialogs describe themselves over AT-SPI, but have not been tried with a real screen reader.

## Contributing and security

Report a problem in the issue tracker of the repository it belongs to; when it is not clear which part is at fault, use [victi-session's](https://github.com/VictiDE/victi-session/issues) and attach the output of `victi-session --version --all`. Changes come as pull requests against `main`. `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` should pass.

Do not open a public issue for a vulnerability. Use GitHub's private vulnerability reporting on this repository: the Security tab, "Report a vulnerability".

## Licence

GPL-3.0-only: [LICENSE](LICENSE) is the text of the GNU General Public License, version 3. Parts adapted from other projects are named in [THIRD-PARTY.md](THIRD-PARTY.md).

Logo: the VictiDE logo (`docs/pictures/victide-logo.svg`) is VictiDE's own artwork, Copyright (C) 2026 The VictiDE authors, under the GNU General Public License, version 3, as victi-settings (where it ships) records it.
