//! What the Settings portal answers, and how it follows `victi-config`.
//!
//! The mapping is plain data ([`table`]): `victi.toml`'s `[appearance]` and
//! `limen.toml`'s `[cursor]` in, namespaces with keys and typed values out.
//! [`Store`] holds the two files' last good values, recomputes the table when
//! one changes and hands the differences to whoever emits `SettingChanged`.
//!
//! Answered, with the namespace each key is read in by toolkits:
//!
//! | Namespace | Key | Type | From |
//! |---|---|---|---|
//! | `org.freedesktop.appearance` | `color-scheme` | `u` | `scheme`: dark 1, light 2 |
//! | | `accent-color` | `(ddd)` | `accent`, sRGB 0 to 1 |
//! | | `contrast` | `u` | `high_contrast`: 1, else 0 |
//! | | `reduced-motion` | `u` | `reduced_motion`: 1, else 0 |
//! | `org.gnome.desktop.interface` | `color-scheme` | `s` | `scheme`: `prefer-dark`, `prefer-light` |
//! | | `font-name` | `s` | `font` and `font_size`, "Inter 11" |
//! | | `enable-animations` | `b` | not `reduced_motion` |
//! | | `cursor-theme`, `cursor-size` | `s`, `i` | `limen.toml` `[cursor]` |
//! | `org.gnome.desktop.a11y.interface` | `high-contrast` | `b` | `high_contrast` |
//!
//! Not answered, because the configuration has nothing true to say: a GTK
//! theme name, an icon theme, `text-scaling-factor` (`font_size` is an
//! absolute size, already in `font-name`, so the factor stays at its
//! default of 1) and GNOME's named accent colours.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

use futures_channel::mpsc::UnboundedSender;
use victi_config::{
    Appearance, ConfigEvent, CursorConfig, LimenConfig, Scheme, SharedConfig, WatchHandle,
};
use zbus::zvariant::{OwnedValue, StructureBuilder, Value};

pub const APPEARANCE: &str = "org.freedesktop.appearance";
pub const INTERFACE: &str = "org.gnome.desktop.interface";
pub const A11Y: &str = "org.gnome.desktop.a11y.interface";

/// One value, typed as the portal sends it.
#[derive(Debug, Clone, PartialEq)]
pub enum Setting {
    U32(u32),
    I32(i32),
    Bool(bool),
    Str(String),
    /// `(ddd)`: sRGB, 0 to 1.
    Rgb(f64, f64, f64),
}

impl Setting {
    /// The value inside the `v` of an answer.
    pub fn to_value(&self) -> OwnedValue {
        let value = match self {
            Setting::U32(v) => Value::from(*v),
            Setting::I32(v) => Value::from(*v),
            Setting::Bool(v) => Value::from(*v),
            Setting::Str(v) => Value::from(v.as_str()),
            Setting::Rgb(r, g, b) => Value::Structure(
                StructureBuilder::new()
                    .add_field(*r)
                    .add_field(*g)
                    .add_field(*b)
                    .build()
                    .expect("three fields"),
            ),
        };
        OwnedValue::try_from(value).expect("a value without file descriptors")
    }
}

/// Namespace, then key.
pub type Table = BTreeMap<&'static str, BTreeMap<&'static str, Setting>>;

fn size_text(size: f64) -> String {
    if size.fract() == 0.0 {
        format!("{}", size as i64)
    } else {
        format!("{size}")
    }
}

/// Every answer for this appearance and cursor.
pub fn table(appearance: &Appearance, cursor: &CursorConfig) -> Table {
    let flag = |on: bool| Setting::U32(u32::from(on));
    let channel = |v: u8| f64::from(v) / 255.0;
    let (scheme_portal, scheme_gnome) = match appearance.scheme {
        Scheme::Dark => (1, "prefer-dark"),
        Scheme::Light => (2, "prefer-light"),
    };
    let mut t = Table::new();
    t.insert(
        APPEARANCE,
        BTreeMap::from([
            ("color-scheme", Setting::U32(scheme_portal)),
            (
                "accent-color",
                Setting::Rgb(
                    channel(appearance.accent.r),
                    channel(appearance.accent.g),
                    channel(appearance.accent.b),
                ),
            ),
            ("contrast", flag(appearance.high_contrast)),
            ("reduced-motion", flag(appearance.reduced_motion)),
        ]),
    );
    t.insert(
        INTERFACE,
        BTreeMap::from([
            ("color-scheme", Setting::Str(scheme_gnome.to_owned())),
            (
                "font-name",
                Setting::Str(format!(
                    "{} {}",
                    appearance.font,
                    size_text(appearance.font_size)
                )),
            ),
            (
                "enable-animations",
                Setting::Bool(!appearance.reduced_motion),
            ),
            ("cursor-theme", Setting::Str(cursor.theme.clone())),
            (
                "cursor-size",
                Setting::I32(i32::try_from(cursor.size).unwrap_or(24)),
            ),
        ]),
    );
    t.insert(
        A11Y,
        BTreeMap::from([("high-contrast", Setting::Bool(appearance.high_contrast))]),
    );
    t
}

/// Whether a `ReadAll` filter selects `namespace`: an empty filter selects
/// everything, a trailing `*` is a prefix, anything else must be equal.
pub fn matches(filter: &str, namespace: &str) -> bool {
    match filter.strip_suffix('*') {
        Some(prefix) => namespace.starts_with(prefix),
        None => filter.is_empty() || filter == namespace,
    }
}

/// The answer to `ReadAll(filters)`; no filter selects everything.
pub fn read_all(table: &Table, filters: &[String]) -> BTreeMap<String, BTreeMap<String, Setting>> {
    table
        .iter()
        .filter(|(ns, _)| filters.is_empty() || filters.iter().any(|f| matches(f, ns)))
        .map(|(ns, keys)| {
            (
                (*ns).to_owned(),
                keys.iter()
                    .map(|(k, v)| ((*k).to_owned(), v.clone()))
                    .collect(),
            )
        })
        .collect()
}

/// One changed value, for `SettingChanged`.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub namespace: &'static str,
    pub key: &'static str,
    pub value: Setting,
}

/// What differs between two tables (new keys count as changed).
pub fn changes(old: &Table, new: &Table) -> Vec<Change> {
    let mut out = Vec::new();
    for (namespace, keys) in new {
        for (key, value) in keys {
            if old.get(namespace).and_then(|k| k.get(key)) != Some(value) {
                out.push(Change {
                    namespace,
                    key,
                    value: value.clone(),
                });
            }
        }
    }
    out
}

struct State {
    appearance: Appearance,
    cursor: CursorConfig,
    table: Table,
}

/// The last good settings and the table made from them.
pub struct Store {
    state: Mutex<State>,
    changed: UnboundedSender<Change>,
}

impl Store {
    pub fn new(
        shared: &SharedConfig,
        limen: &LimenConfig,
        changed: UnboundedSender<Change>,
    ) -> Self {
        let (appearance, cursor) = (shared.appearance.clone(), limen.cursor.clone());
        let table = table(&appearance, &cursor);
        Store {
            state: Mutex::new(State {
                appearance,
                cursor,
                table,
            }),
            changed,
        }
    }

    pub fn table(&self) -> Table {
        self.state.lock().unwrap().table.clone()
    }

    pub fn read(&self, namespace: &str, key: &str) -> Option<Setting> {
        self.state
            .lock()
            .unwrap()
            .table
            .get(namespace)?
            .get(key)
            .cloned()
    }

    pub fn set_shared(&self, shared: &SharedConfig) {
        self.apply(|s| s.appearance = shared.appearance.clone());
    }

    pub fn set_limen(&self, limen: &LimenConfig) {
        self.apply(|s| s.cursor = limen.cursor.clone());
    }

    fn apply(&self, set: impl FnOnce(&mut State)) {
        let mut state = self.state.lock().unwrap();
        set(&mut state);
        let new = table(&state.appearance, &state.cursor);
        let changed = changes(&state.table, &new);
        state.table = new;
        drop(state);
        for change in changed {
            let _ = self.changed.unbounded_send(change);
        }
    }
}

/// The directory of the shared settings: the option, else `VICTI_CONFIG_DIR`,
/// else `victi-config`'s own (`$XDG_CONFIG_HOME/victi`, `~/.config/victi`).
pub fn config_dir(option: Option<&Path>, env: Option<std::ffi::OsString>) -> Option<PathBuf> {
    option
        .map(Path::to_path_buf)
        .or_else(|| env.filter(|v| !v.is_empty()).map(PathBuf::from))
        .or_else(victi_config::config_dir)
}

/// Reads `T` from `dir`; an invalid or unreadable file is a warning and the
/// defaults, so the portal still answers.
fn load<T: victi_config::ConfigFile>(dir: &Path) -> T {
    victi_config::load_dir::<T>(dir).unwrap_or_else(|e| {
        tracing::warn!("{e}; using the defaults");
        T::default()
    })
}

/// Loads both files, and follows them: the store changes and a [`Change`]
/// goes out whenever one of them becomes a different valid value. An invalid
/// file keeps the last good value. The handles stop watching when dropped.
pub fn start(
    dir: &Path,
    changed: UnboundedSender<Change>,
) -> (std::sync::Arc<Store>, Vec<WatchHandle>) {
    let store = std::sync::Arc::new(Store::new(
        &load::<SharedConfig>(dir),
        &load::<LimenConfig>(dir),
        changed,
    ));
    let mut handles = Vec::new();
    {
        let store = std::sync::Arc::clone(&store);
        match victi_config::watch::<SharedConfig>(dir, move |event| match event {
            ConfigEvent::Updated(c) => store.set_shared(&c),
            ConfigEvent::Failed(e) => tracing::warn!("{e}; keeping the last settings"),
        }) {
            Ok(h) => handles.push(h),
            Err(e) => tracing::warn!("not watching {}: {e}", dir.display()),
        }
    }
    {
        let store = std::sync::Arc::clone(&store);
        match victi_config::watch::<LimenConfig>(dir, move |event| match event {
            ConfigEvent::Updated(c) => store.set_limen(&c),
            ConfigEvent::Failed(e) => tracing::warn!("{e}; keeping the last settings"),
        }) {
            Ok(h) => handles.push(h),
            Err(e) => tracing::warn!("not watching {}: {e}", dir.display()),
        }
    }
    (store, handles)
}

#[cfg(test)]
mod tests {
    use super::*;
    use victi_config::Color;

    fn appearance(f: impl FnOnce(&mut Appearance)) -> Appearance {
        let mut a = Appearance::default();
        f(&mut a);
        a
    }

    fn get<'a>(t: &'a Table, ns: &str, key: &str) -> &'a Setting {
        t.get(ns)
            .and_then(|k| k.get(key))
            .unwrap_or_else(|| panic!("{ns} {key}"))
    }

    #[test]
    fn colour_scheme_in_both_namespaces() {
        let cursor = CursorConfig::default();
        let dark = table(&appearance(|a| a.scheme = Scheme::Dark), &cursor);
        assert_eq!(get(&dark, APPEARANCE, "color-scheme"), &Setting::U32(1));
        assert_eq!(
            get(&dark, INTERFACE, "color-scheme"),
            &Setting::Str("prefer-dark".into())
        );
        let light = table(&appearance(|a| a.scheme = Scheme::Light), &cursor);
        assert_eq!(get(&light, APPEARANCE, "color-scheme"), &Setting::U32(2));
        assert_eq!(
            get(&light, INTERFACE, "color-scheme"),
            &Setting::Str("prefer-light".into())
        );
    }

    #[test]
    fn accent_is_srgb_in_zero_to_one() {
        let t = table(
            &appearance(|a| a.accent = Color::rgb(255, 0, 51)),
            &CursorConfig::default(),
        );
        assert_eq!(
            get(&t, APPEARANCE, "accent-color"),
            &Setting::Rgb(1.0, 0.0, 0.2)
        );
    }

    #[test]
    fn contrast_and_motion() {
        let cursor = CursorConfig::default();
        let normal = table(&Appearance::default(), &cursor);
        assert_eq!(get(&normal, APPEARANCE, "contrast"), &Setting::U32(0));
        assert_eq!(get(&normal, APPEARANCE, "reduced-motion"), &Setting::U32(0));
        assert_eq!(
            get(&normal, INTERFACE, "enable-animations"),
            &Setting::Bool(true)
        );
        assert_eq!(get(&normal, A11Y, "high-contrast"), &Setting::Bool(false));
        let strong = table(
            &appearance(|a| {
                a.high_contrast = true;
                a.reduced_motion = true;
            }),
            &cursor,
        );
        assert_eq!(get(&strong, APPEARANCE, "contrast"), &Setting::U32(1));
        assert_eq!(get(&strong, APPEARANCE, "reduced-motion"), &Setting::U32(1));
        assert_eq!(
            get(&strong, INTERFACE, "enable-animations"),
            &Setting::Bool(false)
        );
        assert_eq!(get(&strong, A11Y, "high-contrast"), &Setting::Bool(true));
    }

    #[test]
    fn font_and_cursor() {
        let cursor = CursorConfig {
            theme: "Bibata".into(),
            size: 32,
        };
        let t = table(&Appearance::default(), &cursor);
        assert_eq!(
            get(&t, INTERFACE, "font-name"),
            &Setting::Str("Inter 11".into())
        );
        assert_eq!(
            get(&t, INTERFACE, "cursor-theme"),
            &Setting::Str("Bibata".into())
        );
        assert_eq!(get(&t, INTERFACE, "cursor-size"), &Setting::I32(32));
        let t = table(&appearance(|a| a.font_size = 12.5), &cursor);
        assert_eq!(
            get(&t, INTERFACE, "font-name"),
            &Setting::Str("Inter 12.5".into())
        );
    }

    #[test]
    fn only_truthful_keys() {
        let t = table(&Appearance::default(), &CursorConfig::default());
        for key in [
            "gtk-theme",
            "icon-theme",
            "text-scaling-factor",
            "accent-color",
        ] {
            assert!(!t[INTERFACE].contains_key(key), "{key}");
        }
    }

    #[test]
    fn filters() {
        assert!(matches("", "org.freedesktop.appearance"));
        assert!(matches(
            "org.freedesktop.appearance",
            "org.freedesktop.appearance"
        ));
        assert!(!matches("org.freedesktop", "org.freedesktop.appearance"));
        assert!(matches("org.freedesktop.*", "org.freedesktop.appearance"));
        assert!(matches("org.gnome.*", INTERFACE));
        assert!(!matches("org.gnome.*", APPEARANCE));
        assert!(matches("*", APPEARANCE));
        let t = table(&Appearance::default(), &CursorConfig::default());
        assert_eq!(read_all(&t, &[]).len(), 3);
        assert_eq!(read_all(&t, &["".into()]).len(), 3);
        let some = read_all(&t, &["org.freedesktop.*".into(), "nothing.here".into()]);
        assert_eq!(some.keys().collect::<Vec<_>>(), [APPEARANCE]);
        assert_eq!(some[APPEARANCE].len(), 4);
        assert!(read_all(&t, &["org.example".into()]).is_empty());
    }

    #[test]
    fn changes_are_what_differs() {
        let cursor = CursorConfig::default();
        let a = table(&Appearance::default(), &cursor);
        assert!(changes(&a, &a).is_empty());
        let b = table(&appearance(|x| x.scheme = Scheme::Light), &cursor);
        let got: Vec<_> = changes(&a, &b)
            .into_iter()
            .map(|c| (c.namespace, c.key))
            .collect();
        assert_eq!(
            got,
            [(APPEARANCE, "color-scheme"), (INTERFACE, "color-scheme")]
        );
    }

    #[test]
    fn the_store_sends_only_real_changes() {
        let (tx, mut rx) = futures_channel::mpsc::unbounded();
        let store = Store::new(&SharedConfig::default(), &LimenConfig::default(), tx);
        store.set_shared(&SharedConfig::default());
        assert!(rx.try_recv().is_err(), "nothing changed");
        let mut shared = SharedConfig::default();
        shared.appearance.reduced_motion = true;
        store.set_shared(&shared);
        let mut keys = Vec::new();
        while let Ok(c) = rx.try_recv() {
            keys.push((c.namespace, c.key));
        }
        assert_eq!(
            keys,
            [
                (APPEARANCE, "reduced-motion"),
                (INTERFACE, "enable-animations")
            ]
        );
        assert_eq!(
            store.read(APPEARANCE, "reduced-motion"),
            Some(Setting::U32(1))
        );
        assert_eq!(store.read(APPEARANCE, "nope"), None);
        let mut limen = LimenConfig::default();
        limen.cursor.size = 48;
        store.set_limen(&limen);
        assert_eq!(rx.try_recv().unwrap().key, "cursor-size");
    }

    #[test]
    fn config_dir_order() {
        let dir = Some(Path::new("/opt/c"));
        assert_eq!(
            config_dir(dir, Some("/env".into())),
            Some(PathBuf::from("/opt/c"))
        );
        assert_eq!(
            config_dir(None, Some("/env".into())),
            Some(PathBuf::from("/env"))
        );
        assert_eq!(
            config_dir(None, Some("".into())),
            victi_config::config_dir()
        );
    }

    #[test]
    fn the_accent_is_a_three_field_structure() {
        let v = Setting::Rgb(0.1, 0.2, 0.3).to_value();
        assert_eq!(v.value_signature().to_string(), "(ddd)");
        assert_eq!(
            Setting::Bool(true).to_value().value_signature().to_string(),
            "b"
        );
        assert_eq!(
            Setting::I32(1).to_value().value_signature().to_string(),
            "i"
        );
    }
}
