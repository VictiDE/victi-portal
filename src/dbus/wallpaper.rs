//! `org.freedesktop.impl.portal.Wallpaper`: an application asks to set a
//! picture as the wallpaper.
//!
//! The picture (a `file://` URI) is copied to
//! `$XDG_DATA_HOME/victi/wallpapers/` (the application's file may be gone,
//! or in its sandbox, later), shown for confirmation when the application
//! asks for a preview (`show-preview`: the Access dialog with the picture),
//! and handed to the shell, which draws the wallpaper: the `wallpaper`
//! command of `portal.toml` runs with the copy's path and where to set it
//! (`background`, `lockscreen` or `both`, from `set-on`). Its default,
//! `victi-shell msg wallpaper set`, is the command the shell is asked to
//! provide (see `docs/architecture.md`): until it exists, the request fails
//! (response 2) and says so in the log.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use zbus::{
    interface,
    zvariant::{OwnedObjectPath, OwnedValue},
};

use super::{
    Portal, option,
    response::{CANCELLED, OTHER, SUCCESS},
    session::RequestGuard,
};
use crate::picker::{AccessQuestion, Cancel};

pub struct Wallpaper {
    portal: Arc<Portal>,
}

impl Wallpaper {
    pub fn new(portal: Arc<Portal>) -> Self {
        Self { portal }
    }
}

/// The path of a `file://` URI (percent-decoded); `None` for other URIs.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // `file://host/path`: only the local host.
    let rest = if rest.starts_with('/') {
        rest
    } else {
        rest.strip_prefix("localhost")?
    };
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

/// Where wallpapers are kept: `$XDG_DATA_HOME/victi/wallpapers`.
fn wallpaper_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(base.join("victi/wallpapers"))
}

/// Copies `from` into `dir` under its own name (another if taken by a
/// different file).
fn keep(from: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(from.is_file(), "{} is not a file", from.display());
    std::fs::create_dir_all(dir)?;
    let name = from
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "wallpaper".into());
    let data = std::fs::read(from)?;
    let mut to = dir.join(&name);
    let mut n = 2;
    while to.exists() && std::fs::read(&to).ok().as_deref() != Some(&data[..]) {
        to = dir.join(format!("{n}-{name}"));
        n += 1;
    }
    std::fs::write(&to, &data)?;
    Ok(to)
}

/// Runs `command PATH TARGET` and waits for it (a few seconds at most).
async fn hand_over(command: &str, path: &Path, target: &str) -> anyhow::Result<()> {
    let mut words = command.split_whitespace();
    let program = words
        .next()
        .ok_or_else(|| anyhow::anyhow!("no wallpaper command is configured"))?;
    let mut child = std::process::Command::new(program)
        .args(words)
        .arg(path)
        .arg(target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| anyhow::anyhow!("{program}: {e}"))?;
    for _ in 0..100 {
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(());
            }
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                use std::io::Read;
                let _ = e.read_to_string(&mut err);
            }
            anyhow::bail!("{command} failed ({status}): {}", err.trim());
        }
        async_io::Timer::after(std::time::Duration::from_millis(50)).await;
    }
    let _ = child.kill();
    anyhow::bail!("{command} did not answer")
}

impl Wallpaper {
    async fn set(
        &self,
        app_id: String,
        uri: &str,
        preview: bool,
        target: &str,
        cancel: Cancel,
    ) -> anyhow::Result<bool> {
        anyhow::ensure!(!self.portal.locked().await, "the session is locked");
        let from = uri_to_path(uri).ok_or_else(|| anyhow::anyhow!("not a local file: {uri}"))?;
        let dir = self
            .portal
            .config
            .data_dir
            .clone()
            .or_else(wallpaper_dir)
            .ok_or_else(|| anyhow::anyhow!("no data directory"))?;
        let kept = keep(&from, &dir)?;
        if preview {
            let granted = match self.portal.config.access_answer() {
                Some(g) => g,
                None => {
                    let question = AccessQuestion {
                        app_id: app_id.clone(),
                        title: "Set as the wallpaper?".into(),
                        subtitle: format!(
                            "{} asks to set this picture as the {}.",
                            if app_id.is_empty() {
                                "An application"
                            } else {
                                &app_id
                            },
                            match target {
                                "lockscreen" => "lock screen's picture",
                                "both" => "wallpaper and the lock screen's picture",
                                _ => "wallpaper",
                            }
                        ),
                        picture: Some(kept.clone()),
                        grant_label: "Set".into(),
                        deny_label: "Cancel".into(),
                        icon: "preferences-desktop-wallpaper-symbolic".into(),
                        ..AccessQuestion::default()
                    };
                    self.portal.ui.access(question, cancel).await?.granted
                }
            };
            if !granted {
                let _ = std::fs::remove_file(&kept);
                return Ok(false);
            }
        }
        let command = self.portal.config.wallpaper_command();
        hand_over(&command, &kept, target).await?;
        tracing::info!(path = %kept.display(), target, "wallpaper handed to the shell");
        Ok(true)
    }
}

#[interface(name = "org.freedesktop.impl.portal.Wallpaper")]
impl Wallpaper {
    #[allow(clippy::too_many_arguments)]
    #[zbus(name = "SetWallpaperURI")]
    async fn set_wallpaper_uri(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        uri: String,
        options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<u32> {
        super::from_frontend(conn, &header).await?;
        Ok(async {
            let preview: bool = option(&options, "show-preview").unwrap_or(false);
            let target: String = option(&options, "set-on").unwrap_or_else(|| "both".to_string());
            let target = match target.as_str() {
                "background" | "lockscreen" | "both" => target,
                _ => "both".to_string(),
            };
            tracing::info!(app_id, uri, preview, target, "SetWallpaperURI");
            let request = RequestGuard::new(conn, &handle).await;
            let cancel = Cancel(Arc::clone(&request.cancelled));
            let result = self.set(app_id, &uri, preview, &target, cancel).await;
            let cancelled = request.is_cancelled();
            request.finish().await;
            match result {
                Ok(_) if cancelled => CANCELLED,
                Ok(true) => SUCCESS,
                Ok(false) => CANCELLED,
                Err(err) => {
                    tracing::warn!("SetWallpaperURI failed: {err:#}");
                    OTHER
                }
            }
        }
        .await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris_only() {
        assert_eq!(
            uri_to_path("file:///home/a%20b/x.png"),
            Some(PathBuf::from("/home/a b/x.png"))
        );
        assert_eq!(
            uri_to_path("file://localhost/x.png"),
            Some(PathBuf::from("/x.png"))
        );
        assert_eq!(uri_to_path("https://example.org/x.png"), None);
        assert_eq!(uri_to_path("file://other/x.png"), None);
        assert_eq!(uri_to_path("file:///bad%zz"), None);
    }

    #[test]
    fn a_kept_copy_is_not_overwritten_by_another_picture() {
        let d = std::env::temp_dir().join(format!("victi-portal-wallpaper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let src = d.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.png"), b"one").unwrap();
        let kept = d.join("kept");
        let first = keep(&src.join("a.png"), &kept).unwrap();
        assert_eq!(first, kept.join("a.png"));
        // The same picture again: the same copy.
        assert_eq!(keep(&src.join("a.png"), &kept).unwrap(), first);
        std::fs::write(src.join("a.png"), b"two").unwrap();
        let second = keep(&src.join("a.png"), &kept).unwrap();
        assert_eq!(second, kept.join("2-a.png"));
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
