//! `org.freedesktop.impl.portal.ScreenCast`, version 5.
//!
//! `CreateSession` exports a `Session`; `SelectSources` records what the
//! application asks for (types, multiple, cursor mode, persist mode,
//! restore data); `Start` chooses the sources (restore data first, then the
//! configured choice, see `chooser`), starts one PipeWire stream per source
//! and returns their node ids, with `restore_data` when the application
//! asked to persist.

use std::{collections::HashMap, sync::Arc};

use zbus::{
    interface,
    object_server::ObjectServer,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

use super::{
    CastSession, Portal, Results, option,
    response::{CANCELLED, OTHER, SUCCESS},
    session::{RequestGuard, SessionObject},
    value,
};
use crate::{
    chooser::Selection,
    grants::Source,
    picker::{Cancel, CastQuestion},
    restore::{self, Restore, persist},
    source::{SourceKind, cursor_modes},
};

pub struct ScreenCast {
    portal: Arc<Portal>,
}

impl ScreenCast {
    pub fn new(portal: Arc<Portal>) -> Self {
        Self { portal }
    }
}

#[interface(name = "org.freedesktop.impl.portal.ScreenCast")]
impl ScreenCast {
    #[allow(clippy::too_many_arguments)]
    async fn create_session(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _options: HashMap<String, OwnedValue>,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<(u32, Results)> {
        super::from_frontend(conn, &header).await?;
        Ok(async {
            tracing::info!(app_id, session = %session_handle.as_str(), "CreateSession");
            let _ = handle;
            let exported = server
                .at(
                    session_handle.as_ref(),
                    SessionObject {
                        portal: Arc::clone(&self.portal),
                        path: session_handle.clone(),
                    },
                )
                .await;
            match exported {
                Ok(true) => {}
                Ok(false) => return (OTHER, Results::new()),
                Err(err) => {
                    tracing::warn!("exporting the session: {err}");
                    return (OTHER, Results::new());
                }
            }
            self.portal.sessions.lock().unwrap().insert(
                session_handle.clone(),
                CastSession {
                    app_id,
                    cursor_mode: cursor_modes::HIDDEN,
                    ..CastSession::default()
                },
            );
            let mut results = Results::new();
            results.insert("session_id".into(), value(session_handle.as_str()));
            (SUCCESS, results)
        }
        .await)
    }

    async fn select_sources(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<(u32, Results)> {
        super::from_frontend(conn, &header).await?;
        Ok(async {
            let types: u32 = option(&options, "types").unwrap_or(0);
            let multiple: bool = option(&options, "multiple").unwrap_or(false);
            let cursor_mode: u32 = option(&options, "cursor_mode").unwrap_or(cursor_modes::HIDDEN);
            let persist_mode: u32 = option(&options, "persist_mode").unwrap_or(persist::NONE);
            let restore = options
                .get("restore_data")
                .and_then(|v| restore::decode(&Value::from(v.try_clone().ok()?)));
            tracing::info!(
                app_id,
                types,
                multiple,
                cursor_mode,
                persist_mode,
                restoring = restore.is_some(),
                "SelectSources"
            );
            let available_types = self.portal.backend.source_types();
            let available_cursors = self.portal.backend.cursor_modes();
            if types & !available_types != 0 && types & available_types == 0 {
                return (OTHER, Results::new());
            }
            if cursor_mode.count_ones() > 1 || cursor_mode & !available_cursors != 0 {
                tracing::warn!(cursor_mode, "unsupported cursor mode");
                return (OTHER, Results::new());
            }
            let mut sessions = self.portal.sessions.lock().unwrap();
            let Some(session) = sessions.get_mut(&session_handle) else {
                return (OTHER, Results::new());
            };
            if session.started {
                return (OTHER, Results::new());
            }
            session.types = types & available_types;
            session.multiple = multiple;
            session.cursor_mode = if cursor_mode == 0 {
                cursor_modes::HIDDEN
            } else {
                cursor_mode
            };
            session.persist_mode = persist_mode.min(persist::PERSISTENT);
            session.restore = restore;
            session.selected = true;
            (SUCCESS, Results::new())
        }
        .await)
    }

    #[allow(clippy::too_many_arguments)]
    async fn start(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<(u32, Results)> {
        super::from_frontend(conn, &header).await?;
        Ok(async {
            tracing::info!(app_id, session = %session_handle.as_str(), "Start");
            let request = RequestGuard::new(conn, &handle).await;
            let cancel = Cancel(Arc::clone(&request.cancelled));
            let answer = self.start_inner(&session_handle, cancel).await;
            let cancelled = request.is_cancelled();
            request.finish().await;
            match answer {
                Ok(Some(results)) if !cancelled => (SUCCESS, results),
                Ok(_) => {
                    self.portal.close_session(&session_handle, false).await;
                    (CANCELLED, Results::new())
                }
                Err(err) => {
                    tracing::warn!("Start failed: {err:#}");
                    (OTHER, Results::new())
                }
            }
        }
        .await)
    }

    #[zbus(property)]
    async fn available_source_types(&self) -> u32 {
        self.portal.backend.source_types()
    }

    #[zbus(property)]
    async fn available_cursor_modes(&self) -> u32 {
        self.portal.backend.cursor_modes()
    }

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        5
    }
}

impl ScreenCast {
    /// The streams, or `None` if the user cancelled.
    async fn start_inner(
        &self,
        path: &OwnedObjectPath,
        cancel: Cancel,
    ) -> anyhow::Result<Option<Results>> {
        // Nothing is shared while the session is locked, restored or not.
        anyhow::ensure!(!self.portal.locked().await, "the session is locked");
        let (app_id, selection, cursor_mode, persist_mode, restore) = {
            let mut sessions = self.portal.sessions.lock().unwrap();
            let session = sessions
                .get_mut(path)
                .ok_or_else(|| anyhow::anyhow!("no such session"))?;
            anyhow::ensure!(!session.started, "the session was started already");
            session.started = true;
            (
                session.app_id.clone(),
                Selection {
                    types: session.types,
                    multiple: session.multiple,
                },
                session.cursor_mode,
                session.persist_mode,
                session.restore.clone(),
            )
        };
        let sources = self.portal.backend.sources().await?;
        // A token restores while its grant exists (version 1 tokens, from
        // before grants, have none to check).
        let (grant, remembered) = match restore {
            Some(Restore::Grant(id, sources)) => match self.portal.grants.take(&id, &app_id) {
                Some(g) => (Some(g.id), Some(sources)),
                None => {
                    tracing::info!("the remembered choice was forgotten: asking again");
                    (None, None)
                }
            },
            Some(Restore::Sources(sources)) => (None, Some(sources)),
            None => (None, None),
        };
        let restored = remembered
            .as_deref()
            .and_then(|r| restore::resolve(r, &sources, selection));
        let mut grant = if restored.is_some() { grant } else { None };
        let (chosen, cursor_mode, persist_mode) = match restored {
            Some(chosen) => {
                tracing::info!("restored the previous choice");
                (chosen, cursor_mode, persist_mode)
            }
            None => {
                let question = CastQuestion {
                    app_id: app_id.clone(),
                    types: selection.types,
                    multiple: selection.multiple,
                    cursor_mode,
                    persist_mode,
                    sources,
                };
                let Some(answer) = self.portal.ui.choose_sources(question, cancel).await? else {
                    return Ok(None);
                };
                anyhow::ensure!(!answer.sources.is_empty(), "nothing was chosen");
                let persist = if answer.remember {
                    persist_mode
                } else {
                    persist::NONE
                };
                (answer.sources, answer.cursor_mode, persist)
            }
        };

        let mut streams = Vec::new();
        let mut ids = Vec::new();
        let mut shared = Vec::new();
        for (index, source) in chosen.iter().enumerate() {
            let portal = Arc::clone(&self.portal);
            let closed_path = path.clone();
            let closed = Box::new(move || {
                if let Some(conn) = portal.connection.get() {
                    let portal = Arc::clone(&portal);
                    conn.executor()
                        .spawn(
                            async move { portal.close_session(&closed_path, true).await },
                            "stream closed",
                        )
                        .detach();
                }
            });
            match self
                .portal
                .backend
                .start_stream(source.clone(), cursor_mode, closed)
                .await
            {
                Ok((id, started)) => {
                    tracing::info!(node_id = started.node_id, "streaming {}", source.describe());
                    ids.push(id);
                    shared.push((source.clone(), started.node_id));
                    let mut props: HashMap<String, OwnedValue> = HashMap::new();
                    props.insert("id".into(), value(index.to_string()));
                    props.insert("source_type".into(), value(source.kind.type_bit()));
                    props.insert(
                        "size".into(),
                        value((started.size.0 as i32, started.size.1 as i32)),
                    );
                    if source.kind == SourceKind::Output
                        && let Some(position) = source.position
                    {
                        props.insert("position".into(), value(position));
                    }
                    streams.push((started.node_id, props));
                }
                Err(err) => {
                    for id in ids {
                        self.portal.backend.stop_stream(id);
                    }
                    return Err(err.context(format!("streaming {}", source.describe())));
                }
            }
        }
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let leftover = match self.portal.sessions.lock().unwrap().get_mut(path) {
            Some(session) => {
                session.streams = ids;
                session.shared = shared;
                session.since = since;
                None
            }
            None => Some(ids),
        };
        if let Some(ids) = leftover {
            // Closed while starting.
            for id in ids {
                self.portal.backend.stop_stream(id);
            }
            anyhow::bail!("the session was closed");
        }
        self.portal.captures_changed().await;

        let mut results = Results::new();
        results.insert("streams".into(), value(streams));
        if persist_mode != persist::NONE {
            let id = match grant.take() {
                Some(id) => id,
                None => self.portal.grants.add(
                    &app_id,
                    chosen.iter().map(Source::of).collect(),
                    persist_mode == persist::PERSISTENT,
                ),
            };
            results.insert("persist_mode".into(), value(persist_mode));
            results.insert("restore_data".into(), restore::encode(&id, &chosen));
        } else {
            // Not remembered: say so, or the frontend keeps the asked mode.
            results.insert("persist_mode".into(), value(persist::NONE));
        }
        Ok(Some(results))
    }
}
