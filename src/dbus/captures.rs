//! `org.victi.portal.Captures1` at `/org/victi/portal`, on the portal's
//! bus name: who is capturing what, for the shell's bar (an indicator and
//! "stop sharing"), and the remembered choices (to take them back).
//!
//! ```text
//! property Sessions   a(oa{sv})  read   one per screen cast that streams:
//!     o            the session (the handle xdg-desktop-portal made)
//!     app_id       s     who asked ("" for an unsandboxed program)
//!     kind         s     "screencast"
//!     since        t     when the streams started, seconds since 1970
//!     cursor_mode  u     1 hidden, 2 embedded, 4 metadata
//!     sources      a(ussu)  per stream: type (1 screen, 2 window), id
//!                        (output name or toplevel identifier), what to
//!                        call it (output name, window title), PipeWire node
//! property Active     b          read   whether anything is captured now
//! property Remembered a(ssta(uss)) read  per remembered choice: its id, the
//!                        app id, when last used, its sources (type, id, title)
//! method   Stop(o session)              ends that session: its streams stop
//!                                       and the application is told (Closed)
//! method   StopAll()                    ends every session
//! method   Forget(s app_id) -> u        forgets the app's remembered choices
//!                                       ("" all of them): their tokens no
//!                                       longer restore; how many
//! ```
//!
//! Every property sends `org.freedesktop.DBus.Properties.PropertiesChanged`
//! when it changes. Besides, when `Active` changes the portal runs the
//! `indicator` command of `portal.toml` (default `victi-shell msg bar
//! capture`) with `on` or `off`, which lights the bar's existing capture
//! mark without the shell knowing this interface.

use std::{collections::HashMap, sync::Arc};

use zbus::{
    fdo, interface,
    zvariant::{OwnedObjectPath, OwnedValue},
};

use super::{Portal, value};

pub const PATH: &str = "/org/victi/portal";
pub const INTERFACE: &str = "org.victi.portal.Captures1";

type SessionEntry = (OwnedObjectPath, HashMap<String, OwnedValue>);
type RememberedEntry = (String, String, u64, Vec<(u32, String, String)>);

pub struct Captures {
    portal: Arc<Portal>,
}

impl Captures {
    pub fn new(portal: Arc<Portal>) -> Self {
        Self { portal }
    }
}

/// What the `Sessions` property says.
pub fn sessions(portal: &Portal) -> Vec<SessionEntry> {
    let sessions = portal.sessions.lock().unwrap();
    let mut out: Vec<SessionEntry> = sessions
        .iter()
        .filter(|(_, s)| !s.shared.is_empty())
        .map(|(path, s)| {
            let sources: Vec<(u32, String, String, u32)> = s
                .shared
                .iter()
                .map(|(src, node)| {
                    let name = match src.kind {
                        crate::source::SourceKind::Output => src.id.clone(),
                        crate::source::SourceKind::Window => src.title.clone(),
                    };
                    (src.kind.type_bit(), src.id.clone(), name, *node)
                })
                .collect();
            let mut props = HashMap::new();
            props.insert("app_id".to_string(), value(s.app_id.as_str()));
            props.insert("kind".to_string(), value("screencast"));
            props.insert("since".to_string(), value(s.since));
            props.insert("cursor_mode".to_string(), value(s.cursor_mode));
            props.insert("sources".to_string(), value(sources));
            (path.clone(), props)
        })
        .collect();
    out.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    out
}

#[interface(name = "org.victi.portal.Captures1")]
impl Captures {
    #[zbus(property)]
    async fn sessions(&self) -> Vec<SessionEntry> {
        sessions(&self.portal)
    }

    #[zbus(property)]
    async fn active(&self) -> bool {
        !sessions(&self.portal).is_empty()
    }

    #[zbus(property)]
    async fn remembered(&self) -> Vec<RememberedEntry> {
        self.portal
            .grants
            .list()
            .into_iter()
            .map(|g| {
                let sources = g
                    .sources
                    .iter()
                    .map(|s| {
                        let name = if s.title.is_empty() {
                            s.id.clone()
                        } else {
                            s.title.clone()
                        };
                        (s.kind, s.id.clone(), name)
                    })
                    .collect();
                (g.id, g.app_id, g.used, sources)
            })
            .collect()
    }

    async fn stop(&self, session: OwnedObjectPath) -> fdo::Result<()> {
        let known = self.portal.sessions.lock().unwrap().contains_key(&session);
        if !known {
            return Err(fdo::Error::InvalidArgs(format!(
                "no session {}",
                session.as_str()
            )));
        }
        tracing::info!(session = %session.as_str(), "stopped from the shell");
        self.portal.close_session(&session, true).await;
        Ok(())
    }

    async fn stop_all(&self) {
        let all: Vec<OwnedObjectPath> = self
            .portal
            .sessions
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        for session in all {
            self.portal.close_session(&session, true).await;
        }
    }

    async fn forget(&self, app_id: String) -> u32 {
        let n = self.portal.grants.forget(&app_id);
        tracing::info!(app_id, forgotten = n, "remembered choices forgotten");
        self.portal.remembered_changed().await;
        n as u32
    }
}
