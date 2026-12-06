//! The dialogs in the look's style, as the shell's own dialogs (its polkit
//! dialog) and victi-lock wear it (victi-session's docs/looks.md): the look
//! `victi.toml` names restyles a private copy of the dialogs' scenes (their
//! `portal/` and the shell's `lib/` they import) through its style alone,
//! its tokens, glass, colours and palette. A look never replaces a dialog;
//! a look with no style (VictiDE's own), one that cannot be found or read,
//! or a copy that cannot be made leaves the dialogs' own scenes, said in the
//! log.
//!
//! These are the portal's dialogs only: the screen cast's and the
//! screenshot's source picker (`portal/picker.scn`), the area and colour
//! picker (`portal/select.scn`) and the Access dialog (`portal/access.scn`).
//! The file chooser is xdg-desktop-portal-gtk's (`victi-portals.conf`), a
//! GTK dialog that no look restyles.
//!
//! The copy is made at the first dialog after the look (or its manifest)
//! changed, in `$XDG_RUNTIME_DIR/victi-portal-look/`, and kept for the
//! dialogs after it.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use victi_config::look;

/// The last copy: what it was made of, and where it is.
static MADE: Mutex<Option<(String, PathBuf)>> = Mutex::new(None);

/// The folder the dialogs' scenes come from for the look `id`: `scenes`
/// itself, or the copy restyled by the look.
pub fn scenes_for(scenes: &Path, id: &str) -> PathBuf {
    let Some(base) = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
    else {
        return scenes.to_owned();
    };
    scenes_for_in(scenes, id, &base.join("victi-portal-look"))
}

fn scenes_for_in(scenes: &Path, id: &str, dest: &Path) -> PathBuf {
    let l = match look::find(id) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("the look {id}: {e}; the dialogs' own style");
            return scenes.to_owned();
        }
    };
    let (Some(dir), false) = (&l.dir, l.manifest.style.is_empty()) else {
        return scenes.to_owned();
    };
    // What the copy is made of: the scenes' folder, the look, its manifest.
    let stamp = std::fs::metadata(dir.join("look.toml"))
        .map(|m| format!("{} {:?}", m.len(), m.modified().ok()))
        .unwrap_or_default();
    let key = format!("{} {id} {} {stamp}", scenes.display(), dir.display());
    let mut made = MADE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((k, d)) = made.as_ref()
        && *k == key
        && d.join("portal/picker.scn").is_file()
    {
        return d.clone();
    }
    *made = None;
    match prepare(scenes, dest, &l.manifest.style) {
        Ok(()) => {
            tracing::info!("the dialogs wear the look {id}");
            *made = Some((key, dest.to_owned()));
            dest.to_owned()
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(dest);
            tracing::warn!("the look {id} cannot restyle the dialogs ({e}); their own style");
            scenes.to_owned()
        }
    }
}

/// `scenes`' `portal/` and `lib/` copied into `dest`, the style written in.
fn prepare(scenes: &Path, dest: &Path, style: &look::manifest::Style) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(dest);
    for part in ["portal", "lib"] {
        copy_dir(&scenes.join(part), &dest.join(part)).map_err(|e| format!("{part}/: {e}"))?;
    }
    look::style::apply_to_tree(dest, style)
}

/// A folder's files and folders, links followed (the checkout's `lib` is one).
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        let meta = std::fs::metadata(&path)?;
        if meta.is_dir() {
            copy_dir(&path, &to.join(entry.file_name()))?;
        } else if meta.is_file() {
            std::fs::copy(&path, to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Victi Classic (the shell's) restyles a copy of the dialogs: its
    /// tokens in the copy's `lib/`, the dialogs' scenes unchanged and
    /// compiling; VictiDE's own look, or one not found, leaves them as they
    /// are.
    #[test]
    fn a_look_restyles_a_copy_of_the_dialogs_and_only_their_style() {
        let scenes = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/scenes");
        let looks = Path::new(env!("CARGO_MANIFEST_DIR")).join("../victi-shell/looks");
        if !looks.join("victi-classic/look.toml").is_file()
            || !scenes.join("lib/tokens.scn").is_file()
        {
            eprintln!("skipping: no ../victi-shell/looks");
            return;
        }
        let t = std::env::temp_dir().join(format!("victi-portal-look-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        // SAFETY: this test alone reads these in this process.
        unsafe {
            std::env::set_var("VICTI_LOOKS_SYSTEM", &looks);
            std::env::set_var("XDG_DATA_HOME", t.join("data"));
        }
        let dest = t.join("copy");
        assert_eq!(scenes_for_in(&scenes, "victi", &dest), scenes);
        assert_eq!(scenes_for_in(&scenes, "no-such-look", &dest), scenes);
        let got = scenes_for_in(&scenes, "victi-classic", &dest);
        assert_eq!(got, dest);
        let tokens = std::fs::read_to_string(dest.join("lib/tokens.scn")).unwrap();
        assert!(
            tokens.contains("let radius_island = 4"),
            "Classic's tokens are not in the copy"
        );
        for name in ["picker.scn", "select.scn", "access.scn"] {
            assert_eq!(
                std::fs::read_to_string(dest.join("portal").join(name)).unwrap(),
                std::fs::read_to_string(scenes.join("portal").join(name)).unwrap(),
                "{name} is the dialog's own"
            );
            let scene = pleamar::embed::Scene::load(
                dest.join("portal").join(name),
                pleamar::embed::Options {
                    reduced_motion: true,
                    hot_reload: false,
                },
            );
            assert!(
                scene.is_ok(),
                "{name}: {:?}",
                scene.err().map(|e| e.to_string())
            );
        }
        // Asked again, the same copy.
        assert_eq!(scenes_for_in(&scenes, "victi-classic", &dest), dest);
        let _ = std::fs::remove_dir_all(&t);
    }
}
