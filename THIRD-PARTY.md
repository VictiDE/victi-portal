# Third-party code in victi-portal

victi-portal is GPL-3.0-only. Some of its files contain code adapted from
other projects, under licences that allow it; each such file says so in a
header.

## niri

- Project: niri, https://github.com/YaLTeR/niri
- Revision: commit 0e0d706c3bb7efec978ae4d16190a1c85755dbea (niri 26.4.0)
- Copyright: the niri authors
- Licence: GPL-3.0-or-later (used here under GPL version 3)

| Our file | Adapted from | What |
|---|---|---|
| `src/pacing.rs` | `src/screencasting/pw_utils.rs` (`record_frame_time`, `compute_extra_delay`) | when a cast frame may go: the ideal-time grid that absorbs small refresh differences and restarts after a gap; the allowance differs (an eighth of an interval) and the decision is made on frames already captured |
| `src/dbus/screensaver.rs` | `src/dbus/freedesktop_screensaver.rs` | `org.freedesktop.ScreenSaver` `Inhibit`/`UnInhibit` with cookies from 1, kept per caller and let go on `NameOwnerChanged`; extended with `org.freedesktop.PowerManagement.Inhibit`, what each cookie holds, a check of the caller on `UnInhibit`, a limit per caller, and asking for the names without taking them from another owner |
