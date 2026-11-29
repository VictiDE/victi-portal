//! `victi-portal`: serves `org.freedesktop.impl.portal.desktop.victi` on
//! the session bus. Started by D-Bus activation (or its systemd user unit)
//! when xdg-desktop-portal needs it, inside a VictiDE session
//! (`WAYLAND_DISPLAY` names limen).

use std::sync::Arc;

use anyhow::Context;
use victi_portal::{
    backend::LimenBackend,
    capture::CaptureClient,
    config::Config,
    dbus,
    stream::{PipeWire, StreamSettings},
};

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
                    "usage: victi-portal [--config-dir DIR]\n\nServes {} on the session bus for xdg-desktop-portal.\n\
                     DIR holds victi.toml and limen.toml (the theme), and portal.toml; default\n\
                     $VICTI_CONFIG_DIR, else ~/.config/victi.\n\
                     Environment: VICTI_PORTAL_SOURCE, VICTI_PORTAL_LOG.",
                    dbus::BUS_NAME
                );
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
    let capture = CaptureClient::connect(None).context("connecting to limen")?;
    let pipewire = PipeWire::start(
        capture.clone(),
        StreamSettings {
            max_fps: config.max_framerate(),
            dmabuf: config.dmabuf(),
        },
    )?;
    let backend = Arc::new(LimenBackend { capture, pipewire });
    async_io::block_on(async move {
        let builder = zbus::connection::Builder::session()?;
        let (_conn, _portal) = dbus::serve(builder, backend, config).await?;
        tracing::info!("serving {}", dbus::BUS_NAME);
        std::future::pending::<()>().await;
        Ok(())
    })
}
