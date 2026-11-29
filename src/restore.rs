//! Restoring a previous choice (`persist_mode`, `restore_data`).
//!
//! xdg-desktop-portal keeps the restore tokens and the data behind them;
//! a backend only describes its choice in `Start`'s results as
//! `restore_data` (`(suv)`: vendor, version, data) and gets that back in a
//! later `SelectSources`. Ours is vendor `"victi"`, version 2: `(s grant,
//! a(usss) sources)`, the grant that remembers it (`grants`: only a grant
//! that still exists restores) and per source `(u kind, s id, s app_id,
//! s title)`. Version 1, the sources alone, is still read (tokens given
//! before grants existed).
//!
//! Restoring: an output is found again by its name; a window by its app id
//! and title, else by its app id alone (window identifiers do not survive
//! the window). If any source cannot be found, nothing is restored and the
//! normal choice applies, as the other portal backends do.

use zbus::zvariant::{OwnedValue, Value};

use crate::{
    chooser::Selection,
    source::{SourceInfo, SourceKind},
};

pub const VENDOR: &str = "victi";
pub const VERSION: u32 = 2;

/// What a `restore_data` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restore {
    /// Version 1: the sources, with no grant.
    Sources(Vec<Remembered>),
    /// Version 2: the grant, and the sources it remembers.
    Grant(String, Vec<Remembered>),
}

/// `persist_mode` values.
pub mod persist {
    /// Do not persist (the default).
    pub const NONE: u32 = 0;
    /// While the application runs.
    pub const TRANSIENT: u32 = 1;
    /// Until revoked.
    pub const PERSISTENT: u32 = 2;
}

/// One remembered source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remembered {
    pub kind: SourceKind,
    pub id: String,
    pub app_id: String,
    pub title: String,
}

type Record = (u32, String, String, String);

/// The records of `sources`.
fn records(sources: &[SourceInfo]) -> Vec<Record> {
    sources
        .iter()
        .map(|s| {
            (
                s.kind.type_bit(),
                s.id.clone(),
                s.app_id.clone(),
                s.title.clone(),
            )
        })
        .collect()
}

/// The `restore_data` for `sources`, remembered by `grant`.
pub fn encode(grant: &str, sources: &[SourceInfo]) -> OwnedValue {
    let data = Value::new((grant.to_string(), records(sources)));
    let value = Value::from((VENDOR.to_string(), VERSION, data));
    OwnedValue::try_from(value).expect("restore data has no file descriptors")
}

/// Version 1's `restore_data` (for tests of old tokens).
pub fn encode_v1(sources: &[SourceInfo]) -> OwnedValue {
    let data = Value::new(records(sources));
    let value = Value::from((VENDOR.to_string(), 1u32, data));
    OwnedValue::try_from(value).expect("restore data has no file descriptors")
}

/// Reads `restore_data`; `None` if it is not ours or not understood.
pub fn decode(value: &Value<'_>) -> Option<Restore> {
    let (vendor, version, data): (String, u32, OwnedValue) =
        value.try_clone().ok()?.try_into().ok()?;
    if vendor != VENDOR {
        return None;
    }
    let inner: Value<'_> = (*data).try_clone().ok()?;
    // The data travels as a variant; unwrap one level if it is nested.
    let inner = match inner {
        Value::Value(boxed) => *boxed,
        other => other,
    };
    match version {
        1 => {
            let records: Vec<Record> = inner.try_into().ok()?;
            Some(Restore::Sources(remembered(records)?))
        }
        2 => {
            let (grant, records): (String, Vec<Record>) = inner.try_into().ok()?;
            Some(Restore::Grant(grant, remembered(records)?))
        }
        _ => None,
    }
}

fn remembered(records: Vec<Record>) -> Option<Vec<Remembered>> {
    records
        .into_iter()
        .map(|(kind, id, app_id, title)| {
            Some(Remembered {
                kind: SourceKind::from_type_bit(kind)?,
                id,
                app_id,
                title,
            })
        })
        .collect()
}

/// Finds the remembered sources among the current ones.
pub fn resolve(
    remembered: &[Remembered],
    sources: &[SourceInfo],
    selection: Selection,
) -> Option<Vec<SourceInfo>> {
    if remembered.is_empty() || (!selection.multiple && remembered.len() > 1) {
        return None;
    }
    let mut out: Vec<SourceInfo> = Vec::new();
    for r in remembered {
        if !selection.allows(r.kind) {
            return None;
        }
        let candidates = || {
            sources
                .iter()
                .filter(|s| s.kind == r.kind && !out.contains(s))
        };
        let found = match r.kind {
            SourceKind::Output => candidates().find(|s| s.id == r.id),
            SourceKind::Window => candidates()
                .find(|s| s.id == r.id)
                .or_else(|| candidates().find(|s| s.app_id == r.app_id && s.title == r.title))
                .or_else(|| candidates().find(|s| s.app_id == r.app_id)),
        };
        out.push(found?.clone());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::types;

    fn any() -> Selection {
        Selection {
            types: types::MONITOR | types::WINDOW,
            multiple: true,
        }
    }

    #[test]
    fn encode_then_decode() {
        let sources = vec![
            SourceInfo::output("HDMI-A-1"),
            SourceInfo::window("limen-window-3", "foot", "~"),
        ];
        let value = encode("g1", &sources);
        let Restore::Grant(grant, remembered) = decode(&value).unwrap() else {
            panic!("not version 2")
        };
        assert_eq!(grant, "g1");
        // Version 1 still reads.
        assert_eq!(
            decode(&encode_v1(&sources)),
            Some(Restore::Sources(remembered.clone()))
        );
        assert_eq!(
            remembered,
            vec![
                Remembered {
                    kind: SourceKind::Output,
                    id: "HDMI-A-1".into(),
                    app_id: String::new(),
                    title: String::new(),
                },
                Remembered {
                    kind: SourceKind::Window,
                    id: "limen-window-3".into(),
                    app_id: "foot".into(),
                    title: "~".into(),
                },
            ]
        );
    }

    #[test]
    fn foreign_data_is_ignored() {
        let value = OwnedValue::try_from(Value::from((
            "GNOME".to_string(),
            1u32,
            Value::new(vec![(1u32, String::new(), String::new(), String::new())]),
        )))
        .unwrap();
        assert_eq!(decode(&value), None);
        let wrong_version =
            OwnedValue::try_from(Value::from((VENDOR.to_string(), 7u32, Value::new(0u32))))
                .unwrap();
        assert_eq!(decode(&wrong_version), None);
    }

    #[test]
    fn windows_are_found_again_by_app_id_and_title() {
        let before = vec![SourceInfo::window("limen-window-3", "foot", "build")];
        let Some(Restore::Grant(_, remembered)) = decode(&encode("g", &before)) else {
            panic!()
        };
        let now = vec![
            SourceInfo::output("DP-1"),
            SourceInfo::window("limen-window-9", "foot", "other"),
            SourceInfo::window("limen-window-8", "foot", "build"),
        ];
        assert_eq!(
            resolve(&remembered, &now, any()).unwrap()[0].id,
            "limen-window-8"
        );
        // Title changed: the app id is enough.
        let now = vec![SourceInfo::window("limen-window-9", "foot", "other")];
        assert_eq!(
            resolve(&remembered, &now, any()).unwrap()[0].id,
            "limen-window-9"
        );
    }

    #[test]
    fn a_missing_source_restores_nothing() {
        let before = vec![SourceInfo::output("HDMI-A-1"), SourceInfo::output("DP-1")];
        let Some(Restore::Grant(_, remembered)) = decode(&encode("g", &before)) else {
            panic!()
        };
        let now = vec![SourceInfo::output("DP-1")];
        assert_eq!(resolve(&remembered, &now, any()), None);
        // Two remembered but only one allowed now.
        let now = before.clone();
        let single = Selection {
            multiple: false,
            ..any()
        };
        assert_eq!(resolve(&remembered, &now, single), None);
        // A type no longer asked for.
        let monitors = Selection {
            types: types::WINDOW,
            multiple: true,
        };
        assert_eq!(resolve(&remembered, &now, monitors), None);
        assert_eq!(resolve(&remembered, &now, any()).unwrap().len(), 2);
    }
}
