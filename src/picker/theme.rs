//! `victi.toml`'s appearance as the facts the shell's scenes read
//! (`victi-shell/lib/theme.scn`): the same values, under the same names and
//! in the same form as the shell's supervisor sends them
//! (`victi-shell/supervisor/src/facts.rs`, `theme_lines`), so a dialog of
//! the portal looks like the rest of the shell in dark, light and high
//! contrast. The appearance is the one the Settings portal serves.

use victi_config::{Appearance, Scheme};

/// One theme value for a scene.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Fact(String, String),
    Text(String, String),
}

/// The theme facts for `a`.
pub fn lines(a: &Appearance) -> Vec<Line> {
    let scheme = match a.scheme {
        Scheme::Dark => "dark",
        Scheme::Light => "light",
    };
    let channel = |v: u8| format!("{:.4}", f64::from(v) / 255.0);
    let fact = |n: &str, v: String| Line::Fact(n.to_string(), v);
    vec![
        fact("scheme", scheme.to_string()),
        fact("accent_r", channel(a.accent.r)),
        fact("accent_g", channel(a.accent.g)),
        fact("accent_b", channel(a.accent.b)),
        fact("font_size", a.font_size.to_string()),
        fact("reduced_motion", a.reduced_motion.to_string()),
        fact("high_contrast", a.high_contrast.to_string()),
        Line::Text(
            "font".into(),
            a.font.chars().filter(|c| !c.is_control()).collect(),
        ),
    ]
}

/// The accent as sRGB bytes (the loupe's rim).
pub fn accent(a: &Appearance) -> [u8; 3] {
    [a.accent.r, a.accent.g, a.accent.b]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shell_s_lines_for_the_default_appearance() {
        let got: Vec<String> = lines(&Appearance::default())
            .into_iter()
            .map(|l| match l {
                Line::Fact(n, v) => format!("fact {n} {v}"),
                Line::Text(n, v) => format!("text {n} {v}"),
            })
            .collect();
        // What victi-shell's supervisor sends (its `default_appearance_lines`).
        assert_eq!(
            got,
            [
                "fact scheme dark",
                "fact accent_r 0.3569",
                "fact accent_g 0.5529",
                "fact accent_b 0.9373",
                "fact font_size 11",
                "fact reduced_motion false",
                "fact high_contrast false",
                "text font Inter",
            ]
        );
    }

    /// Every name sent is one the shell's theme declares, when the shell's
    /// sources are next to this checkout.
    #[test]
    fn the_names_are_the_shell_theme_s() {
        let theme =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../victi-shell/lib/theme.scn");
        let Ok(text) = std::fs::read_to_string(&theme) else {
            eprintln!("skipping: no {}", theme.display());
            return;
        };
        for line in lines(&Appearance::default()) {
            let (kind, name) = match &line {
                Line::Fact(n, _) => ("fact", n),
                Line::Text(n, _) => ("text", n),
            };
            assert!(
                text.contains(&format!("{kind} {name} "))
                    || text.contains(&format!("{kind} {name}:")),
                "lib/theme.scn has no {kind} {name}"
            );
        }
    }
}
