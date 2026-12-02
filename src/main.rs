//! `victi-portal`: serves `org.freedesktop.impl.portal.desktop.victi` on
//! the session bus. Started by D-Bus activation (or its systemd user unit)
//! when xdg-desktop-portal needs it, inside a VictiDE session
//! (`WAYLAND_DISPLAY` names limen).

// The same file in every VictiDE program: never reformatted here (see its head).
#[rustfmt::skip]
mod victi_version;

use std::sync::Arc;

use anyhow::Context;
use victi_portal::{
    backend::LimenBackend,
    config::Config,
    dbus::{self, Services},
    stream::StreamSettings,
};

/// The dialogs, unless `source` is configured (then the configured choice
/// answers, as in kiosks and tests) or the scenes cannot be found.
fn services(backend: Arc<LimenBackend>, config: &Config) -> Services {
    let configured = Services {
        lock: Arc::new(victi_portal::lock::Logind::from_env()),
        inhibitor: Arc::new(victi_portal::inhibit::Session::from_env()),
        ..Services::configured(backend.clone(), config)
    };
    if config.unattended() {
        tracing::warn!(
            "unattended: nobody is asked, any application can capture the screen unseen"
        );
        return configured;
    }
    if config.source.is_some() {
        tracing::warn!("source is set but unattended is not: the picker asks all the same");
    }
    #[cfg(feature = "picker")]
    {
        use victi_portal::picker::scene::{PickerSettings, ScenePicker, find_scenes};
        match find_scenes() {
            Some(scenes) => {
                tracing::info!(scenes = %scenes.display(), "the dialogs are scenes");
                let picker = ScenePicker::new(
                    Arc::clone(&backend),
                    PickerSettings {
                        scenes,
                        config_dir: config.victi_config_dir(),
                        socket: None,
                    },
                );
                return Services {
                    ui: Arc::new(picker),
                    ..configured
                };
            }
            None => {
                tracing::error!(
                    "the portal's scenes (portal/picker.scn) are nowhere: set VICTI_SCENES; \
                     until then nothing is shared, since the user cannot be asked"
                );
            }
        }
    }
    Services {
        ui: Arc::new(victi_portal::picker::Unavailable(
            "the picker's scenes are not installed".into(),
        )),
        ..configured
    }
}

fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_env("VICTI_PORTAL_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    let mut config_dir = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "usage: victi-portal [--config-dir DIR] | --version\n\nServes {} on the session bus for xdg-desktop-portal.\n\
                     DIR holds victi.toml and limen.toml (the theme), and portal.toml; default\n\
                     $VICTI_CONFIG_DIR, else ~/.config/victi.\n\
                     The dialogs' scenes: $VICTI_SCENES/portal/, else PREFIX/share/victi/scenes/portal/,\n\
                     else /usr/share/victi/scenes/portal/.\n\
                     Environment: VICTI_PORTAL_UNATTENDED=1 and VICTI_PORTAL_SOURCE (no dialogs), VICTI_PORTAL_ACCESS,\n\
                     VICTI_PORTAL_INDICATOR, VICTI_PORTAL_WALLPAPER, VICTI_PORTAL_LOGIND_BUS (logind's LockedHint,\n\
                     with XDG_SESSION_ID),\n\
                     VICTI_PORTAL_SCREENSHOT_DIR, VICTI_PORTAL_MAX_FRAMERATE, VICTI_PORTAL_NO_DMABUF,\n\
                     VICTI_PORTAL_LOG.",
                    dbus::BUS_NAME
                );
                return Ok(());
            }
            "--version" => {
                println!("{}", victi_version::line("victi-portal"));
                return Ok(());
            }
            "--config-dir" => {
                config_dir = Some(
                    args.next()
                        .context("--config-dir needs a directory")?
                        .into(),
                );
            }
            other => anyhow::bail!("unknown argument {other:?} (see --help)"),
        }
    }
    let config = Config::load(config_dir)?;
    // Nothing is connected yet: limen on the first question about the
    // screen, PipeWire on the first screen cast. Settings answers either way.
    let backend = Arc::new(LimenBackend::new(
        None,
        StreamSettings {
            max_fps: config.max_framerate(),
            dmabuf: config.dmabuf(),
        },
    ));
    let services = services(Arc::clone(&backend), &config);
    async_io::block_on(async move {
        let builder = zbus::connection::Builder::session()?;
        let (_conn, _portal) = dbus::serve_with(builder, services, config).await?;
        tracing::info!("serving {}", dbus::BUS_NAME);
        std::future::pending::<()>().await;
        Ok(())
    })
}
