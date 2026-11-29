//! Remembered choices ("remember this choice"), kept by victi-portal so
//! that the user can take them back and so that they survive the portal's
//! restart.
//!
//! xdg-desktop-portal keeps the restore token and the `restore_data`
//! behind it; ours (version 2) names a grant here, `("victi", 2, (s id,
//! a(usss) sources))`. A token is honoured only while its grant exists: one
//! forgotten (`org.victi.portal.Captures1.Forget`, the shell's "stop
//! remembering") is not restored, and the picker asks again. Grants of
//! `persist_mode` 2 are written to `$XDG_STATE_HOME/victi/portal/grants.toml`
//! (`~/.local/state/...`); those of mode 1 ("while the application runs")
//! live in memory only.

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

use crate::{restore::Remembered, source::SourceKind};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// The portal's type bit: 1 monitor, 2 window.
    pub kind: u32,
    pub id: String,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub title: String,
}

impl Source {
    pub fn of(s: &crate::source::SourceInfo) -> Self {
        Self {
            kind: s.kind.type_bit(),
            id: s.id.clone(),
            app_id: s.app_id.clone(),
            title: s.title.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub id: String,
    pub app_id: String,
    pub sources: Vec<Source>,
    /// When it was made and last used (seconds since 1970).
    pub created: u64,
    pub used: u64,
    /// Written to the file (`persist_mode` 2).
    #[serde(skip)]
    pub persistent: bool,
}

impl Grant {
    pub fn remembered(&self) -> Vec<Remembered> {
        self.sources
            .iter()
            .filter_map(|s| {
                Some(Remembered {
                    kind: SourceKind::from_type_bit(s.kind)?,
                    id: s.id.clone(),
                    app_id: s.app_id.clone(),
                    title: s.title.clone(),
                })
            })
            .collect()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default, rename = "grant")]
    grants: Vec<Grant>,
}

/// The grants, and where they are kept.
pub struct Grants {
    path: Option<PathBuf>,
    grants: Mutex<Vec<Grant>>,
}

/// `$XDG_STATE_HOME/victi/portal`, else `~/.local/state/victi/portal`.
pub fn state_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("victi/portal"))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A new id: 16 random bytes in hex.
fn new_id() -> String {
    let mut bytes = [0u8; 16];
    if rustix::rand::getrandom(&mut bytes, rustix::rand::GetRandomFlags::empty()).is_err() {
        // Unique enough without the kernel's randomness: time and a count.
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        bytes[..8].copy_from_slice(&(t as u64).to_le_bytes());
        bytes[8..].copy_from_slice(&N.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Grants {
    /// The grants in `dir/grants.toml` (none if it is missing or broken,
    /// said once); `None` keeps them in memory only.
    pub fn open(dir: Option<&Path>) -> Self {
        let path = dir.map(|d| d.join("grants.toml"));
        let grants = match &path {
            Some(p) if p.exists() => match std::fs::read_to_string(p)
                .map_err(|e| e.to_string())
                .and_then(|t| toml::from_str::<File>(&t).map_err(|e| e.to_string()))
            {
                Ok(f) => f
                    .grants
                    .into_iter()
                    .map(|g| Grant {
                        persistent: true,
                        ..g
                    })
                    .collect(),
                Err(e) => {
                    tracing::warn!("{}: {e}; no choice is remembered", p.display());
                    Vec::new()
                }
            },
            _ => Vec::new(),
        };
        Self {
            path,
            grants: Mutex::new(grants),
        }
    }

    fn save(&self, grants: &[Grant]) {
        let Some(path) = &self.path else { return };
        let file = File {
            grants: grants.iter().filter(|g| g.persistent).cloned().collect(),
        };
        let write = || -> anyhow::Result<()> {
            let dir = path.parent().expect("a file in a folder");
            std::fs::create_dir_all(dir)?;
            let tmp = path.with_extension("toml.tmp");
            std::fs::write(&tmp, toml::to_string(&file)?)?;
            std::fs::rename(&tmp, path)?;
            Ok(())
        };
        if let Err(e) = write() {
            tracing::warn!("writing {}: {e:#}", path.display());
        }
    }

    /// Remembers `sources` for `app_id`; the new grant's id.
    pub fn add(&self, app_id: &str, sources: Vec<Source>, persistent: bool) -> String {
        let id = new_id();
        let t = now();
        let mut grants = self.grants.lock().unwrap();
        grants.push(Grant {
            id: id.clone(),
            app_id: app_id.to_string(),
            sources,
            created: t,
            used: t,
            persistent,
        });
        self.save(&grants);
        id
    }

    /// The grant `id` of `app_id`, marked as used now.
    pub fn take(&self, id: &str, app_id: &str) -> Option<Grant> {
        let mut grants = self.grants.lock().unwrap();
        let g = grants
            .iter_mut()
            .find(|g| g.id == id && g.app_id == app_id)?;
        g.used = now();
        let found = g.clone();
        if found.persistent {
            self.save(&grants);
        }
        Some(found)
    }

    /// Forgets the grants of `app_id` (all of them for ""); how many.
    pub fn forget(&self, app_id: &str) -> usize {
        let mut grants = self.grants.lock().unwrap();
        let before = grants.len();
        grants.retain(|g| !app_id.is_empty() && g.app_id != app_id);
        let n = before - grants.len();
        if n > 0 {
            self.save(&grants);
        }
        n
    }

    pub fn list(&self) -> Vec<Grant> {
        self.grants.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("victi-portal-grants-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn screen() -> Vec<Source> {
        vec![Source {
            kind: 1,
            id: "DP-1".into(),
            app_id: String::new(),
            title: String::new(),
        }]
    }

    #[test]
    fn persistent_grants_survive_a_new_store() {
        let d = dir("survive");
        let id = {
            let g = Grants::open(Some(&d));
            let id = g.add("org.example.A", screen(), true);
            let _transient = g.add("org.example.A", screen(), false);
            assert_eq!(g.list().len(), 2);
            id
        };
        let g = Grants::open(Some(&d));
        assert_eq!(g.list().len(), 1, "only the persistent one was written");
        let found = g.take(&id, "org.example.A").unwrap();
        assert_eq!(found.remembered()[0].id, "DP-1");
        // Another application cannot use it.
        assert!(g.take(&id, "org.example.B").is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn forgetting_takes_them_back() {
        let d = dir("forget");
        let g = Grants::open(Some(&d));
        let a = g.add("org.example.A", screen(), true);
        let b = g.add("org.example.B", screen(), true);
        assert_eq!(g.forget("org.example.A"), 1);
        assert!(g.take(&a, "org.example.A").is_none());
        assert!(g.take(&b, "org.example.B").is_some());
        assert_eq!(g.forget(""), 1);
        assert!(Grants::open(Some(&d)).list().is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_broken_file_is_no_grants() {
        let d = dir("broken");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("grants.toml"), "grant = 3").unwrap();
        assert!(Grants::open(Some(&d)).list().is_empty());
        assert_ne!(new_id(), new_id());
        assert_eq!(new_id().len(), 32);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
