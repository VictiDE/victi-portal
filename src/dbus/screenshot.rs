//! `org.freedesktop.impl.portal.Screenshot`, version 3.
//!
//! `Screenshot` writes a PNG into the screenshot directory (`config`) and
//! answers its `file://` URI. Not interactive: the configured output (else
//! the first one). Interactive: the user chooses a screen, a window or an
//! area (`picker`), on the screens as they were when the request came;
//! `target` (1 screen, 2 window, 4 area) narrows the choice. `PickColor`
//! asks the user to point at a pixel under a loupe (`picker`); with a
//! configured `source` (no dialogs), it is the pixel under the pointer.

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
    Portal, Results, option,
    response::{CANCELLED, OTHER, SUCCESS},
    session::RequestGuard,
    value,
};
use crate::{
    chooser::{self, SourceSpec},
    image::RgbaImage,
    picker::{Cancel, Configured, ShotQuestion},
};

pub struct Screenshot {
    portal: Arc<Portal>,
}

/// `AvailableTargets`: the screen, a window, an area (not the active
/// window: the toplevel list does not say which one is).
pub const TARGETS: u32 = 1 | 2 | 4;

impl Screenshot {
    pub fn new(portal: Arc<Portal>) -> Self {
        Self { portal }
    }

    fn specs(&self) -> Vec<SourceSpec> {
        self.portal
            .config
            .source
            .as_deref()
            .and_then(|s| chooser::parse_specs(s).ok())
            .unwrap_or_default()
    }

    /// The picture: asked of the user when `interactive`, else the
    /// configured output (else the first). `None` if the user cancelled.
    async fn take(
        &self,
        app_id: String,
        interactive: bool,
        target: Option<u32>,
        cancel: Cancel,
    ) -> anyhow::Result<Option<RgbaImage>> {
        // Nothing is taken while the session is locked.
        anyhow::ensure!(!self.portal.locked().await, "the session is locked");
        if interactive {
            return self
                .portal
                .ui
                .screenshot(ShotQuestion { app_id, target }, cancel)
                .await;
        }
        let output = Configured::output(&*self.portal.backend, &self.specs()).await?;
        Ok(Some(self.portal.backend.screenshot(output).await?))
    }

    async fn screenshot_inner(
        &self,
        app_id: String,
        interactive: bool,
        target: Option<u32>,
        cancel: Cancel,
    ) -> anyhow::Result<Option<PathBuf>> {
        let Some(image) = self.take(app_id, interactive, target, cancel).await? else {
            return Ok(None);
        };
        let dir = self.portal.config.screenshot_dir()?;
        let path = save_new(&image, &dir, &screenshot_name(now_unix()))?;
        Ok(Some(path))
    }
}

#[interface(name = "org.freedesktop.impl.portal.Screenshot")]
impl Screenshot {
    async fn screenshot(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<(u32, Results)> {
        super::from_frontend(conn, &header).await?;
        Ok(async {
            let interactive: bool = option(&options, "interactive").unwrap_or(false);
            let target: Option<u32> = option(&options, "target");
            tracing::info!(app_id, interactive, ?target, "Screenshot");
            if let Some(t) = target
                && t & TARGETS == 0
            {
                tracing::warn!(target = t, "a screenshot target this portal does not offer");
                return (OTHER, Results::new());
            }
            let request = RequestGuard::new(conn, &handle).await;
            let cancel = Cancel(Arc::clone(&request.cancelled));
            let result = self
                .screenshot_inner(app_id, interactive, target, cancel)
                .await;
            let cancelled = request.is_cancelled();
            request.finish().await;
            match result {
                Ok(Some(_)) | Ok(None) if cancelled => (CANCELLED, Results::new()),
                Ok(None) => (CANCELLED, Results::new()),
                Ok(Some(path)) => {
                    tracing::info!(path = %path.display(), "screenshot written");
                    let mut results = Results::new();
                    results.insert("uri".into(), value(file_uri(&path)));
                    (SUCCESS, results)
                }
                Err(err) => {
                    tracing::warn!("Screenshot failed: {err:#}");
                    (OTHER, Results::new())
                }
            }
        }
        .await)
    }

    async fn pick_color(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<(u32, Results)> {
        super::from_frontend(conn, &header).await?;
        Ok(async {
            tracing::info!(app_id, "PickColor");
            let request = RequestGuard::new(conn, &handle).await;
            let cancel = Cancel(Arc::clone(&request.cancelled));
            let result = if self.portal.locked().await {
                Err(anyhow::anyhow!("the session is locked"))
            } else {
                self.portal.ui.pick_color(app_id, cancel).await
            };
            let cancelled = request.is_cancelled();
            request.finish().await;
            match result {
                Ok(Some(_)) if cancelled => (CANCELLED, Results::new()),
                Ok(Some([r, g, b])) => {
                    let mut results = Results::new();
                    results.insert("color".into(), value((r, g, b)));
                    (SUCCESS, results)
                }
                Ok(None) => (CANCELLED, Results::new()),
                Err(err) => {
                    tracing::warn!("PickColor failed: {err:#}");
                    (OTHER, Results::new())
                }
            }
        }
        .await)
    }

    #[zbus(property)]
    async fn available_targets(&self) -> u32 {
        TARGETS
    }

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        3
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `Screenshot from YYYY-MM-DD HH-MM-SS.png` in UTC.
pub fn screenshot_name(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "Screenshot from {year:04}-{month:02}-{day:02} {:02}-{:02}-{:02}.png",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// Writes `image` as `dir/name`, or `dir/name (2)`, ... if taken: always a
/// new file (created exclusively, so never through a symbolic link planted
/// there), readable by the user only.
fn save_new(image: &RgbaImage, dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
    let stem = name.trim_end_matches(".png");
    for n in 1..10_000 {
        let path = if n == 1 {
            dir.join(name)
        } else {
            dir.join(format!("{stem} ({n}).png"))
        };
        if image.save_png_new(&path)? {
            return Ok(path);
        }
    }
    anyhow::bail!("no free name for a screenshot in {}", dir.display())
}

/// A `file://` URI with the path percent-encoded.
pub fn file_uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for byte in path.as_os_str().as_encoded_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_planted_link_is_not_written_through() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("victi-portal-shots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "keep me").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("shot.png")).unwrap();
        let image = RgbaImage {
            width: 1,
            height: 1,
            pixels: vec![1, 2, 3, 255],
        };
        let path = save_new(&image, &dir, "shot.png").unwrap();
        assert_eq!(path, dir.join("shot (2).png"));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(RgbaImage::load_png(&path).unwrap(), image);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_and_uris() {
        assert_eq!(
            screenshot_name(0),
            "Screenshot from 1970-01-01 00-00-00.png"
        );
        // 2026-11-29 12:34:56 UTC.
        assert_eq!(
            screenshot_name(1_795_955_696),
            "Screenshot from 2026-11-29 12-34-56.png"
        );
        assert_eq!(
            file_uri(Path::new("/home/a b/Screenshot from x.png")),
            "file:///home/a%20b/Screenshot%20from%20x.png"
        );
    }
}
