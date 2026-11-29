//! victi-portal, the VictiDE backend for xdg-desktop-portal: screen casts
//! through PipeWire and screenshots, from limen over the standard
//! `ext-image-copy-capture-v1` protocol. See `docs/architecture.md`.

pub mod alloc;
pub mod backend;
pub mod capture;
pub mod chooser;
pub mod config;
pub mod dbus;
pub mod format;
pub mod image;
pub mod negotiate;
pub mod pods;
pub mod restore;
pub mod source;
pub mod stream;
