//! `org.freedesktop.impl.portal.Screenshot`, version 2.
//!
//! `Screenshot` captures the configured output (else the first one) and
//! writes it as PNG into the screenshot directory (`config`); the answer is
//! its `file://` URI. There is no interactive mode yet: `interactive` is
//! answered like a plain screenshot. `PickColor` answers the colour of the
//! pixel under the pointer when the call arrives (there is no picking UI);
//! if the pointer is not over an output, the request fails.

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
    chooser::{self, Selection, SourceSpec},
    source::{SourceInfo, types},
};

pub struct Screenshot {
    portal: Arc<Portal>,
}

impl Screenshot {
    pub fn new(portal: Arc<Portal>) -> Self {
        Self { portal }
    }

    /// The output a screenshot shows.
    async fn output(&self) -> anyhow::Result<SourceInfo> {
        let sources = self.portal.backend.sources().await?;
        let specs: Vec<SourceSpec> = self
            .portal
            .config
            .source
            .as_deref()
            .and_then(|s| chooser::parse_specs(s).ok())
            .unwrap_or_default();
        let selection = Selection {
            types: types::MONITOR,
            multiple: false,
        };
        Ok(chooser::choose(&sources, selection, &specs)?.remove(0))
    }

    async fn screenshot_inner(&self) -> anyhow::Result<PathBuf> {
        let output = self.output().await?;
        let image = self.portal.backend.screenshot(output).await?;
        let dir = self.portal.config.screenshot_dir();
        let path = unique_path(&dir, &screenshot_name(now_unix()));
        image.save_png(&path)?;
        Ok(path)
    }

    async fn pick_inner(&self) -> anyhow::Result<(f64, f64, f64)> {
        let output = self.output().await?;
        let (x, y) = self
            .portal
            .backend
            .pointer_position(output.clone())
            .await
            .ok_or_else(|| anyhow::anyhow!("the pointer is not over {}", output.describe()))?;
        let image = self.portal.backend.screenshot(output).await?;
        anyhow::ensure!(
            x >= 0 && y >= 0 && (x as u32) < image.width && (y as u32) < image.height,
            "the pointer ({x}, {y}) is outside the image"
        );
        let [r, g, b, _] = image.pixel(x as u32, y as u32);
        Ok((
            f64::from(r) / 255.0,
            f64::from(g) / 255.0,
            f64::from(b) / 255.0,
        ))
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
    ) -> (u32, Results) {
        let interactive: bool = option(&options, "interactive").unwrap_or(false);
        tracing::info!(app_id, interactive, "Screenshot");
        let request = RequestGuard::new(conn, &handle).await;
        let result = self.screenshot_inner().await;
        let cancelled = request.is_cancelled();
        request.finish().await;
        match result {
            Ok(_) if cancelled => (CANCELLED, Results::new()),
            Ok(path) => {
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

    async fn pick_color(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> (u32, Results) {
        tracing::info!(app_id, "PickColor");
        let request = RequestGuard::new(conn, &handle).await;
        let result = self.pick_inner().await;
        request.finish().await;
        match result {
            Ok(colour) => {
                let mut results = Results::new();
                results.insert("color".into(), value(colour));
                (SUCCESS, results)
            }
            Err(err) => {
                tracing::warn!("PickColor failed: {err:#}");
                (OTHER, Results::new())
            }
        }
    }

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        2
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

/// `dir/name`, or `dir/name (2)`, ... if taken.
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let stem = name.trim_end_matches(".png");
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}).png")))
        .find(|p| !p.exists())
        .unwrap()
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
