//! Asking the user: which screens or windows to share, what to take a
//! screenshot of, which colour to pick, and whether an application may do
//! something (`Access`).
//!
//! The D-Bus side asks through the [`Ui`] trait. [`Configured`] answers
//! without asking (the configured `source` of `portal.toml`, else the
//! first source; access as configured), for tests and kiosks;
//! [`scene::ScenePicker`] shows the questions as scaena scenes on an
//! overlay of limen (`overlay`), in the portal's own process.
//!
//! The dialogs' logic is pure and tested on its own: [`sources`] (the
//! source list: tabs, focus, selection, options), [`select`] (a region
//! dragged over a frozen frame, and the loupe's point), [`loupe`] (the
//! magnified pixels).

pub mod access;
pub mod look;
pub mod loupe;
pub mod select;
pub mod sources;
pub mod theme;
pub mod thumbs;

#[cfg(feature = "picker")]
pub mod overlay;
#[cfg(feature = "picker")]
pub mod scene;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::{
    backend::{Backend, BoxFuture},
    chooser::{self, Selection, SourceSpec},
    image::RgbaImage,
    source::{SourceInfo, types},
};

/// Set when the application (through the frontend) closes the request:
/// the dialog goes away and the answer is "cancelled".
#[derive(Debug, Clone, Default)]
pub struct Cancel(pub Arc<AtomicBool>);

impl Cancel {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// `SelectSources` and the sources there are, for `Start`.
#[derive(Debug, Clone)]
pub struct CastQuestion {
    pub app_id: String,
    /// The type bits the application may get (0 is monitors).
    pub types: u32,
    pub multiple: bool,
    /// What the application asked for (a `cursor_modes` bit).
    pub cursor_mode: u32,
    /// What the application asked for (`restore::persist`); 0 offers no
    /// "remember".
    pub persist_mode: u32,
    pub sources: Vec<SourceInfo>,
}

/// What the user chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CastAnswer {
    pub sources: Vec<SourceInfo>,
    /// The cursor mode to use: the asked one, or hidden if the user
    /// turned the pointer off.
    pub cursor_mode: u32,
    /// "Remember this choice": answer with restore data.
    pub remember: bool,
}

/// An interactive `Screenshot`.
#[derive(Debug, Clone)]
pub struct ShotQuestion {
    pub app_id: String,
    /// `target` of version 3: 1 screen, 2 window, 4 area; `None` lets the
    /// user choose.
    pub target: Option<u32>,
}

/// `Access.AccessDialog`.
#[derive(Debug, Clone, Default)]
pub struct AccessQuestion {
    pub app_id: String,
    pub title: String,
    pub subtitle: String,
    pub body: String,
    /// A symbolic icon name.
    pub icon: String,
    pub grant_label: String,
    pub deny_label: String,
    /// Boolean choices (`id`, label, initially on); other choices are
    /// answered with their initial value.
    pub toggles: Vec<(String, String, bool)>,
    /// A picture to show (the wallpaper's preview).
    pub picture: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessAnswer {
    pub granted: bool,
    /// (`id`, `"true"` / `"false"`) per toggle.
    pub toggles: Vec<(String, String)>,
}

/// The questions the portal asks the user. Each answers `Ok(None)` (or a
/// denial) when the user cancelled or the request was closed.
pub trait Ui: Send + Sync + 'static {
    /// Whether it asks a person (then it must not while the session is
    /// locked).
    fn interactive(&self) -> bool {
        true
    }

    fn choose_sources(
        &self,
        question: CastQuestion,
        cancel: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<CastAnswer>>>;

    fn screenshot(
        &self,
        question: ShotQuestion,
        cancel: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<RgbaImage>>>;

    /// The colour, sRGB 0 to 1.
    fn pick_color(
        &self,
        app_id: String,
        cancel: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<[f64; 3]>>>;

    fn access(
        &self,
        question: AccessQuestion,
        cancel: Cancel,
    ) -> BoxFuture<anyhow::Result<AccessAnswer>>;
}

/// The answer for `question` from configured specs (the `source` of
/// `portal.toml`), else the first source of an allowed type, as before
/// there was a picker.
pub fn configured_choice(
    question: &CastQuestion,
    specs: &[SourceSpec],
) -> anyhow::Result<CastAnswer> {
    let selection = Selection {
        types: question.types,
        multiple: question.multiple,
    };
    let sources = chooser::choose(&question.sources, selection, specs)?;
    Ok(CastAnswer {
        sources,
        cursor_mode: question.cursor_mode,
        remember: question.persist_mode != 0,
    })
}

/// Answers without asking: the configured sources (else the first one),
/// the configured output for screenshots, the pixel under the pointer, and
/// the configured access answer.
pub struct Configured {
    pub backend: Arc<dyn Backend>,
    pub specs: Vec<SourceSpec>,
    /// `Access`: grant without asking.
    pub grant_access: bool,
}

impl Configured {
    pub fn new(backend: Arc<dyn Backend>, source: Option<&str>, grant_access: bool) -> Self {
        let specs = source
            .and_then(|s| {
                chooser::parse_specs(s)
                    .map_err(|e| tracing::warn!("ignoring the configured source: {e}"))
                    .ok()
            })
            .unwrap_or_default();
        Self {
            backend,
            specs,
            grant_access,
        }
    }

    /// The output a screenshot or a colour comes from.
    pub async fn output(backend: &dyn Backend, specs: &[SourceSpec]) -> anyhow::Result<SourceInfo> {
        let sources = backend.sources().await?;
        let selection = Selection {
            types: types::MONITOR,
            multiple: false,
        };
        Ok(chooser::choose(&sources, selection, specs)?.remove(0))
    }

    /// The pixel under the pointer on the configured output.
    pub async fn pointer_colour(
        backend: &dyn Backend,
        specs: &[SourceSpec],
    ) -> anyhow::Result<[f64; 3]> {
        let output = Self::output(backend, specs).await?;
        let (x, y) = backend
            .pointer_position(output.clone())
            .await
            .ok_or_else(|| anyhow::anyhow!("the pointer is not over {}", output.describe()))?;
        let image = backend.screenshot(output).await?;
        anyhow::ensure!(
            x >= 0 && y >= 0 && (x as u32) < image.width && (y as u32) < image.height,
            "the pointer ({x}, {y}) is outside the image"
        );
        Ok(srgb(image.pixel(x as u32, y as u32)))
    }
}

/// A pixel's colour as the portal answers it.
pub fn srgb([r, g, b, _]: [u8; 4]) -> [f64; 3] {
    [
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
    ]
}

impl Ui for Configured {
    fn interactive(&self) -> bool {
        false
    }

    fn choose_sources(
        &self,
        question: CastQuestion,
        _cancel: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<CastAnswer>>> {
        let answer = configured_choice(&question, &self.specs).map(Some);
        Box::pin(async move { answer })
    }

    fn screenshot(
        &self,
        _question: ShotQuestion,
        _cancel: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<RgbaImage>>> {
        let backend = Arc::clone(&self.backend);
        let specs = self.specs.clone();
        Box::pin(async move {
            let output = Self::output(&*backend, &specs).await?;
            Ok(Some(backend.screenshot(output).await?))
        })
    }

    fn pick_color(
        &self,
        _app_id: String,
        _cancel: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<[f64; 3]>>> {
        let backend = Arc::clone(&self.backend);
        let specs = self.specs.clone();
        Box::pin(async move { Ok(Some(Self::pointer_colour(&*backend, &specs).await?)) })
    }

    fn access(
        &self,
        question: AccessQuestion,
        _cancel: Cancel,
    ) -> BoxFuture<anyhow::Result<AccessAnswer>> {
        let granted = self.grant_access;
        tracing::info!(
            app_id = question.app_id,
            title = question.title,
            granted,
            "Access answered as configured"
        );
        let toggles = question
            .toggles
            .iter()
            .map(|(id, _, on)| (id.clone(), on.to_string()))
            .collect();
        Box::pin(async move { Ok(AccessAnswer { granted, toggles }) })
    }
}

/// No dialog can be shown (the scenes are missing, or the portal is built
/// without them): every question that needs the user is refused, so
/// nothing is shared without being asked.
pub struct Unavailable(pub String);

impl Unavailable {
    fn refuse<T: Send + 'static>(&self) -> BoxFuture<anyhow::Result<T>> {
        let reason = self.0.clone();
        Box::pin(async move { Err(anyhow::anyhow!("cannot ask the user: {reason}")) })
    }
}

impl Ui for Unavailable {
    fn interactive(&self) -> bool {
        false
    }

    fn choose_sources(
        &self,
        _: CastQuestion,
        _: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<CastAnswer>>> {
        self.refuse()
    }
    fn screenshot(
        &self,
        _: ShotQuestion,
        _: Cancel,
    ) -> BoxFuture<anyhow::Result<Option<RgbaImage>>> {
        self.refuse()
    }
    fn pick_color(&self, _: String, _: Cancel) -> BoxFuture<anyhow::Result<Option<[f64; 3]>>> {
        self.refuse()
    }
    fn access(&self, _: AccessQuestion, _: Cancel) -> BoxFuture<anyhow::Result<AccessAnswer>> {
        self.refuse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::cursor_modes;

    #[test]
    fn the_configured_choice_is_the_chooser_s() {
        let question = CastQuestion {
            app_id: "org.example".into(),
            types: types::MONITOR | types::WINDOW,
            multiple: false,
            cursor_mode: cursor_modes::EMBEDDED,
            persist_mode: 2,
            sources: vec![
                SourceInfo::output("DP-1"),
                SourceInfo::window("w1", "foot", "shell"),
            ],
        };
        let specs = chooser::parse_specs("window:foot").unwrap();
        let answer = configured_choice(&question, &specs).unwrap();
        assert_eq!(answer.sources[0].id, "w1");
        assert_eq!(answer.cursor_mode, cursor_modes::EMBEDDED);
        assert!(answer.remember);
        let answer = configured_choice(&question, &[]).unwrap();
        assert_eq!(answer.sources[0].id, "DP-1");
    }

    #[test]
    fn colours_are_fractions() {
        assert_eq!(srgb([255, 0, 51, 255]), [1.0, 0.0, 0.2]);
    }
}
