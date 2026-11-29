//! Which sources a screen cast gets.
//!
//! There is no dialog yet: the picker is to be a `scaena` scene drawn by
//! the shell (see `docs/architecture.md`). Until then the choice comes from
//! a configured list of source specifications (`VICTI_PORTAL_SOURCE` or
//! `source` in `~/.config/victi/portal.toml`), and without one the first
//! output is shared. The request's `types` and `multiple` are honoured:
//! a spec of a type the application did not ask for is skipped, and only
//! one source is taken unless `multiple` is set.
//!
//! Spec syntax, comma-separated:
//!
//! - `output` — the first output; `output:NAME` — the output named `NAME`;
//! - `window` — the first window; `window:APP_ID` — the first window with
//!   that app id.

use crate::source::{SourceInfo, SourceKind, types};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceSpec {
    Output(Option<String>),
    Window(Option<String>),
}

impl SourceSpec {
    fn kind(&self) -> SourceKind {
        match self {
            Self::Output(_) => SourceKind::Output,
            Self::Window(_) => SourceKind::Window,
        }
    }

    fn matches(&self, source: &SourceInfo) -> bool {
        if source.kind != self.kind() {
            return false;
        }
        match self {
            Self::Output(name) => name.as_deref().is_none_or(|n| n == source.id),
            Self::Window(app_id) => app_id.as_deref().is_none_or(|a| a == source.app_id),
        }
    }
}

/// Parses a comma-separated list of specs.
pub fn parse_specs(text: &str) -> Result<Vec<SourceSpec>, String> {
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|spec| {
            let (kind, arg) = match spec.split_once(':') {
                Some((k, a)) => (k, Some(a.to_string()).filter(|a| !a.is_empty())),
                None => (spec, None),
            };
            match kind {
                "output" | "monitor" => Ok(SourceSpec::Output(arg)),
                "window" => Ok(SourceSpec::Window(arg)),
                other => Err(format!(
                    "unknown source kind {other:?} in {spec:?} (expected output or window)"
                )),
            }
        })
        .collect()
}

/// What the application asked for in `SelectSources`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    /// Source type bits; 0 means monitors (the portal's default).
    pub types: u32,
    pub multiple: bool,
}

impl Selection {
    pub fn allows(&self, kind: SourceKind) -> bool {
        let types = if self.types == 0 {
            types::MONITOR
        } else {
            self.types
        };
        types & kind.type_bit() != 0
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ChooseError {
    #[error("no source of the requested types exists")]
    NothingToShare,
}

/// Chooses the sources for `selection` among `sources`.
pub fn choose(
    sources: &[SourceInfo],
    selection: Selection,
    specs: &[SourceSpec],
) -> Result<Vec<SourceInfo>, ChooseError> {
    let mut chosen: Vec<SourceInfo> = Vec::new();
    for spec in specs {
        if !selection.allows(spec.kind()) {
            continue;
        }
        if let Some(source) = sources
            .iter()
            .find(|s| spec.matches(s) && !chosen.contains(s))
        {
            chosen.push(source.clone());
            if !selection.multiple {
                break;
            }
        }
    }
    if chosen.is_empty() {
        let default = [SourceKind::Output, SourceKind::Window]
            .into_iter()
            .filter(|k| selection.allows(*k))
            .find_map(|k| sources.iter().find(|s| s.kind == k));
        chosen.extend(default.cloned());
    }
    if chosen.is_empty() {
        Err(ChooseError::NothingToShare)
    } else {
        Ok(chosen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources() -> Vec<SourceInfo> {
        vec![
            SourceInfo::output("DP-1"),
            SourceInfo::output("HDMI-A-1"),
            SourceInfo::window("w1", "foot", "shell"),
            SourceInfo::window("w2", "firefox", "news"),
        ]
    }

    const ONE_MONITOR: Selection = Selection {
        types: types::MONITOR,
        multiple: false,
    };

    #[test]
    fn specs_parse() {
        assert_eq!(
            parse_specs("output:HDMI-A-1, window:foot,output,window").unwrap(),
            vec![
                SourceSpec::Output(Some("HDMI-A-1".into())),
                SourceSpec::Window(Some("foot".into())),
                SourceSpec::Output(None),
                SourceSpec::Window(None),
            ]
        );
        assert_eq!(parse_specs("").unwrap(), vec![]);
        assert!(parse_specs("screen:1").is_err());
    }

    #[test]
    fn default_is_the_first_output() {
        let chosen = choose(&sources(), ONE_MONITOR, &[]).unwrap();
        assert_eq!(chosen, vec![SourceInfo::output("DP-1")]);
        // types = 0 means monitors.
        let none = Selection {
            types: 0,
            multiple: false,
        };
        assert_eq!(choose(&sources(), none, &[]).unwrap()[0].id, "DP-1");
    }

    #[test]
    fn a_spec_picks_its_source() {
        let specs = parse_specs("output:HDMI-A-1").unwrap();
        assert_eq!(
            choose(&sources(), ONE_MONITOR, &specs).unwrap()[0].id,
            "HDMI-A-1"
        );
        let windows = Selection {
            types: types::WINDOW,
            multiple: false,
        };
        let specs = parse_specs("window:firefox").unwrap();
        assert_eq!(choose(&sources(), windows, &specs).unwrap()[0].id, "w2");
    }

    #[test]
    fn types_are_honoured() {
        // A window spec while only monitors are allowed falls back to the
        // first monitor.
        let specs = parse_specs("window:foot").unwrap();
        assert_eq!(
            choose(&sources(), ONE_MONITOR, &specs).unwrap()[0].id,
            "DP-1"
        );
        // Windows only, no spec: the first window.
        let windows = Selection {
            types: types::WINDOW,
            multiple: false,
        };
        assert_eq!(choose(&sources(), windows, &[]).unwrap()[0].id, "w1");
        // Windows only and none exist.
        let outputs_only = vec![SourceInfo::output("DP-1")];
        assert_eq!(
            choose(&outputs_only, windows, &[]),
            Err(ChooseError::NothingToShare)
        );
    }

    #[test]
    fn multiple_takes_every_matching_spec_once() {
        let specs = parse_specs("output:HDMI-A-1,window:foot,output:HDMI-A-1,output").unwrap();
        let any = Selection {
            types: types::MONITOR | types::WINDOW,
            multiple: true,
        };
        let ids: Vec<String> = choose(&sources(), any, &specs)
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, vec!["HDMI-A-1", "w1", "DP-1"]);
        let one = Selection {
            multiple: false,
            ..any
        };
        assert_eq!(choose(&sources(), one, &specs).unwrap().len(), 1);
    }

    #[test]
    fn a_spec_for_a_missing_source_falls_back() {
        let specs = parse_specs("output:VGA-1").unwrap();
        assert_eq!(
            choose(&sources(), ONE_MONITOR, &specs).unwrap()[0].id,
            "DP-1"
        );
    }
}
