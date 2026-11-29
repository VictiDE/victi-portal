//! What can be captured: outputs and windows, as limen lists them.

/// The portal's source type bits (`types` in `SelectSources`,
/// `source_type` in a stream, `AvailableSourceTypes`).
pub mod types {
    pub const MONITOR: u32 = 1;
    pub const WINDOW: u32 = 2;
    pub const VIRTUAL: u32 = 4;
}

/// The portal's cursor mode bits.
pub mod cursor_modes {
    pub const HIDDEN: u32 = 1;
    pub const EMBEDDED: u32 = 2;
    pub const METADATA: u32 = 4;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    /// An output (`wl_output`), captured through
    /// `ext_output_image_capture_source_manager_v1`.
    Output,
    /// A toplevel of `ext-foreign-toplevel-list-v1`, captured through
    /// `ext_foreign_toplevel_image_capture_source_manager_v1`.
    Window,
}

impl SourceKind {
    /// The portal's type bit.
    pub fn type_bit(self) -> u32 {
        match self {
            Self::Output => types::MONITOR,
            Self::Window => types::WINDOW,
        }
    }

    pub fn from_type_bit(bit: u32) -> Option<Self> {
        match bit {
            types::MONITOR => Some(Self::Output),
            types::WINDOW => Some(Self::Window),
            _ => None,
        }
    }
}

/// One capturable thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    pub kind: SourceKind,
    /// Outputs: the output's name (`wl_output.name`, e.g. `HDMI-A-1`).
    /// Windows: the toplevel's `identifier` from
    /// `ext-foreign-toplevel-list-v1`, stable while the window lives.
    pub id: String,
    /// Windows only.
    pub app_id: String,
    /// Windows only.
    pub title: String,
    /// Where the output is in the compositor's space, if known.
    pub position: Option<(i32, i32)>,
    /// The output's mode size in pixels, if known.
    pub size: Option<(i32, i32)>,
}

impl SourceInfo {
    pub fn output(name: &str) -> Self {
        Self {
            kind: SourceKind::Output,
            id: name.to_string(),
            app_id: String::new(),
            title: String::new(),
            position: None,
            size: None,
        }
    }

    pub fn window(identifier: &str, app_id: &str, title: &str) -> Self {
        Self {
            kind: SourceKind::Window,
            id: identifier.to_string(),
            app_id: app_id.to_string(),
            title: title.to_string(),
            position: None,
            size: None,
        }
    }

    /// For logs.
    pub fn describe(&self) -> String {
        match self.kind {
            SourceKind::Output => format!("output {}", self.id),
            SourceKind::Window => format!("window {} ({:?})", self.app_id, self.title),
        }
    }
}
