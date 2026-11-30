//! victi-portal, the VictiDE backend for xdg-desktop-portal: screen casts
//! through PipeWire and screenshots from limen over the standard
//! `ext-image-copy-capture-v1` protocol, and the theme (`Settings`) from
//! the shared settings of `victi-config`. See `docs/architecture.md`.

pub mod alloc;
pub mod backend;
pub mod capture;
pub mod chooser;
pub mod config;
pub mod dbus;
pub mod format;
pub mod grants;
pub mod image;
pub mod inhibit;
pub mod lock;
pub mod negotiate;
pub mod pacing;
pub mod picker;
pub mod pods;
pub mod restore;
pub mod settings;
pub mod source;
pub mod stream;
