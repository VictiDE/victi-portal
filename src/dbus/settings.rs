//! `org.freedesktop.impl.portal.Settings`, version 2: `ReadAll`, `Read` and
//! the `SettingChanged` signal, from `victi-config` (see [`crate::settings`]
//! for what is answered). Toolkits ask xdg-desktop-portal, which asks this.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use futures_channel::mpsc::UnboundedReceiver;
use futures_lite::StreamExt;
use zbus::{
    DBusError, interface,
    object_server::SignalEmitter,
    zvariant::{OwnedValue, Value},
};

use super::OBJECT_PATH;
use crate::settings::{self, Change, Store};

#[derive(Debug, DBusError)]
#[zbus(prefix = "org.freedesktop.portal.Error")]
pub enum PortalError {
    #[zbus(error)]
    ZBus(zbus::Error),
    /// An unknown namespace or key.
    NotFound(String),
}

pub struct Settings {
    store: Arc<Store>,
    /// Stops the file watchers with the object.
    _watchers: Mutex<Vec<victi_config::WatchHandle>>,
}

impl Settings {
    /// Reads the files in `dir` and starts following them. The receiver
    /// delivers what [`Settings::emit`] turns into signals.
    pub fn start(dir: &std::path::Path) -> (Self, UnboundedReceiver<Change>) {
        let (tx, rx) = futures_channel::mpsc::unbounded();
        let (store, watchers) = settings::start(dir, tx);
        (
            Self {
                store,
                _watchers: Mutex::new(watchers),
            },
            rx,
        )
    }

    /// Sends `SettingChanged` for every change that arrives, until the
    /// settings object is gone.
    pub async fn emit(conn: zbus::Connection, mut changes: UnboundedReceiver<Change>) {
        while let Some(change) = changes.next().await {
            tracing::info!(
                namespace = change.namespace,
                key = change.key,
                value = ?change.value,
                "setting changed"
            );
            let Ok(emitter) = SignalEmitter::new(&conn, OBJECT_PATH) else {
                continue;
            };
            let value = change.value.to_value();
            if let Err(e) = Settings::setting_changed(
                &emitter,
                change.namespace,
                change.key,
                Value::from(value),
            )
            .await
            {
                tracing::warn!("SettingChanged: {e}");
            }
        }
    }
}

#[interface(name = "org.freedesktop.impl.portal.Settings")]
impl Settings {
    async fn read_all(
        &self,
        namespaces: Vec<String>,
    ) -> HashMap<String, HashMap<String, OwnedValue>> {
        settings::read_all(&self.store.table(), &namespaces)
            .into_iter()
            .map(|(ns, keys)| {
                (
                    ns,
                    keys.into_iter().map(|(k, v)| (k, v.to_value())).collect(),
                )
            })
            .collect()
    }

    async fn read(&self, namespace: &str, key: &str) -> Result<OwnedValue, PortalError> {
        self.store
            .read(namespace, key)
            .map(|v| v.to_value())
            .ok_or_else(|| PortalError::NotFound(format!("no setting {namespace} {key}")))
    }

    #[zbus(signal)]
    async fn setting_changed(
        emitter: &SignalEmitter<'_>,
        namespace: &str,
        key: &str,
        value: Value<'_>,
    ) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        2
    }
}
