//! Settings: `~/.config/victi/portal.toml` (`$XDG_CONFIG_HOME/victi/`),
//! overridden by environment variables.
//!
//! ```toml
//! # Which sources a screen cast shares (see `chooser`), comma-separated.
//! source = "output:HDMI-A-1"
//! # Where screenshots are written (default: $XDG_PICTURES_DIR/Screenshots,
//! # else ~/Pictures/Screenshots).
//! screenshot_dir = "/home/me/Pictures/Screenshots"
//! # Highest frame rate a stream offers.
//! max_framerate = 60
//! # Offer dmabufs to PipeWire consumers (default true).
//! dmabuf = true
//! # Answer Access dialogs without asking: "deny", or "grant" (only with
//! # unattended) (default: ask).
//! access = "ask"
//! # Ask nobody: any application can capture the screen unseen. Kiosks
//! # and tests only (default false).
//! unattended = false
//! # Run with "on" or "off" when capturing starts or stops ("" for nothing).
//! indicator = "victi-shell msg bar capture"
//! # Run with a picture's path and background|lockscreen|both.
//! wallpaper = "victi-shell msg wallpaper set"
//! ```
//!
//! Only with `unattended = true` do screen casts (the configured `source`,
//! else the first output), interactive screenshots and colour picks not
//! ask; `source` alone does not turn the picker off.
//!
//! Environment: `VICTI_PORTAL_SOURCE`, `VICTI_PORTAL_SCREENSHOT_DIR`,
//! `VICTI_PORTAL_MAX_FRAMERATE`, `VICTI_PORTAL_NO_DMABUF=1`,
//! `VICTI_PORTAL_ACCESS`, `VICTI_PORTAL_UNATTENDED=1`, `VICTI_PORTAL_INDICATOR`,
//! `VICTI_PORTAL_WALLPAPER`.
//!
//! The file sits in the shared settings directory of `victi-config` (the
//! same one the Settings portal reads `victi.toml` and `limen.toml` from):
//! `--config-dir DIR`, else `VICTI_CONFIG_DIR`, else `$XDG_CONFIG_HOME/victi`
//! or `~/.config/victi`. Its schema is not part of `victi-config` yet.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The wallpaper command when `portal.toml` names none: what the shell is
/// asked to provide (`victi-shell msg wallpaper set PATH TARGET`).
pub const DEFAULT_WALLPAPER: &str = "victi-shell msg wallpaper set";

/// The indicator command when `portal.toml` names none: the shell's bar
/// shows its capture mark (`victi-shell msg bar capture on|off`).
pub const DEFAULT_INDICATOR: &str = "victi-shell msg bar capture";

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub source: Option<String>,
    pub screenshot_dir: Option<PathBuf>,
    pub max_framerate: Option<u32>,
    pub dmabuf: Option<bool>,
    /// `Access` without asking: `"grant"` or `"deny"` (tests, kiosks);
    /// unset (or `"ask"`) shows the dialog.
    pub access: Option<String>,
    /// Nobody is asked: casts share `source` (else the first output),
    /// interactive screenshots take the configured output, colours are the
    /// pixel under the pointer, and `access = "grant"` grants. Any
    /// application can then capture the screen without the user knowing:
    /// for kiosks and tests only. Default false.
    pub unattended: Option<bool>,
    /// Run with `on` or `off` when something starts or stops being
    /// captured; `""` runs nothing. [`Config::load`]'s default is
    /// `victi-shell msg bar capture` (the bar's capture mark).
    pub indicator: Option<String>,
    /// Run with a picture's path and `background`, `lockscreen` or `both`
    /// to set the wallpaper (the Wallpaper portal). Default
    /// [`DEFAULT_WALLPAPER`].
    pub wallpaper: Option<String>,
    /// The settings directory asked for (`--config-dir`); not a file key.
    #[serde(skip)]
    pub config_dir: Option<PathBuf>,
    /// Where remembered choices are kept (`grants`); `None` keeps them in
    /// memory only. [`Config::load`] sets `$XDG_STATE_HOME/victi/portal`.
    #[serde(skip)]
    pub state_dir: Option<PathBuf>,
    /// Where wallpapers are copied; `None` is
    /// `$XDG_DATA_HOME/victi/wallpapers`.
    #[serde(skip)]
    pub data_dir: Option<PathBuf>,
}

impl Config {
    /// The file (if it exists) in `config_dir` (else the usual one), then
    /// the environment.
    pub fn load(config_dir: Option<PathBuf>) -> anyhow::Result<Self> {
        let dir = crate::settings::config_dir(
            config_dir.as_deref(),
            std::env::var_os("VICTI_CONFIG_DIR"),
        );
        let mut config = match dir.as_ref().map(|d| d.join("portal.toml")) {
            Some(path) if path.exists() => Self::read(&path)?,
            _ => Self::default(),
        };
        config.config_dir = dir;
        config.state_dir = crate::grants::state_dir();
        if config.indicator.is_none() {
            config.indicator = Some(DEFAULT_INDICATOR.to_string());
        }
        config.apply_env(|name| std::env::var(name).ok());
        Ok(config)
    }

    /// Where `victi.toml` and `limen.toml` are: [`Config::load`]'s choice, else
    /// `victi-config`'s usual one.
    pub fn victi_config_dir(&self) -> Option<PathBuf> {
        self.config_dir.clone().or_else(victi_config::config_dir)
    }

    pub fn read(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?;
        toml::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
    }

    pub fn apply_env(&mut self, var: impl Fn(&str) -> Option<String>) {
        if let Some(v) = var("VICTI_PORTAL_SOURCE") {
            self.source = Some(v);
        }
        if let Some(v) = var("VICTI_PORTAL_SCREENSHOT_DIR") {
            self.screenshot_dir = Some(PathBuf::from(v));
        }
        if let Some(v) = var("VICTI_PORTAL_MAX_FRAMERATE").and_then(|v| v.parse().ok()) {
            self.max_framerate = Some(v);
        }
        if var("VICTI_PORTAL_NO_DMABUF").is_some_and(|v| v == "1") {
            self.dmabuf = Some(false);
        }
        if let Some(v) = var("VICTI_PORTAL_ACCESS") {
            self.access = Some(v);
        }
        if var("VICTI_PORTAL_UNATTENDED").is_some_and(|v| v == "1") {
            self.unattended = Some(true);
        }
        if let Some(v) = var("VICTI_PORTAL_INDICATOR") {
            self.indicator = Some(v);
        }
        if let Some(v) = var("VICTI_PORTAL_WALLPAPER") {
            self.wallpaper = Some(v);
        }
    }

    pub fn max_framerate(&self) -> u32 {
        self.max_framerate.unwrap_or(60).clamp(1, 1000)
    }

    pub fn dmabuf(&self) -> bool {
        self.dmabuf.unwrap_or(true)
    }

    /// The command that sets the wallpaper.
    pub fn wallpaper_command(&self) -> String {
        self.wallpaper
            .clone()
            .unwrap_or_else(|| DEFAULT_WALLPAPER.to_string())
    }

    /// Whether nobody is asked (kiosks, tests): see `unattended`.
    pub fn unattended(&self) -> bool {
        self.unattended.unwrap_or(false)
    }

    /// The configured `Access` answer: `Some(true)` grant (only when
    /// unattended), `Some(false)` deny, `None` ask.
    pub fn access_answer(&self) -> Option<bool> {
        match self.access.as_deref() {
            Some("grant") if self.unattended() => Some(true),
            Some("grant") => {
                tracing::warn!("access = grant needs unattended = true: asking");
                None
            }
            Some("deny") => Some(false),
            Some("ask") | None => None,
            Some(other) => {
                tracing::warn!("access = {other:?} is not grant, deny or ask: asking");
                None
            }
        }
    }

    /// Where screenshots go.
    /// Never a shared place: without `HOME` (and no configured or
    /// `XDG_PICTURES_DIR` folder) there is none, rather than `/tmp`.
    pub fn screenshot_dir(&self) -> anyhow::Result<PathBuf> {
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from);
        if let Some(dir) = &self.screenshot_dir {
            if let Ok(rest) = dir.strip_prefix("~") {
                let home = home.ok_or_else(|| anyhow::anyhow!("no HOME for {}", dir.display()))?;
                return Ok(home.join(rest));
            }
            return Ok(dir.clone());
        }
        if let Some(dir) = std::env::var_os("XDG_PICTURES_DIR").filter(|d| !d.is_empty()) {
            return Ok(PathBuf::from(dir).join("Screenshots"));
        }
        let home = home.ok_or_else(|| anyhow::anyhow!("no HOME: nowhere to keep screenshots"))?;
        Ok(home.join("Pictures").join("Screenshots"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_then_environment() {
        let mut config: Config =
            toml::from_str("source = \"window:foot\"\nmax_framerate = 30\n").unwrap();
        assert_eq!(config.source.as_deref(), Some("window:foot"));
        assert_eq!(config.max_framerate(), 30);
        assert!(config.dmabuf());
        config.apply_env(|name| match name {
            "VICTI_PORTAL_SOURCE" => Some("output:DP-1".into()),
            "VICTI_PORTAL_NO_DMABUF" => Some("1".into()),
            _ => None,
        });
        assert_eq!(config.source.as_deref(), Some("output:DP-1"));
        assert!(!config.dmabuf());
        assert!(toml::from_str::<Config>("colour = 1").is_err());
    }
}
