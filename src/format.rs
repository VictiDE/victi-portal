//! Pixel formats: the four 8-bit RGB layouts limen offers, under their DRM,
//! `wl_shm` and SPA names.
//!
//! DRM fourcc codes name the bytes of a little-endian 32-bit word from the
//! most significant end: `XRGB8888` is the byte sequence B, G, R, X in
//! memory, which SPA calls `BGRx`.

use libspa_sys as spa_sys;

/// A DRM fourcc code from its four characters.
pub const fn fourcc(code: &[u8; 4]) -> u32 {
    (code[0] as u32) | ((code[1] as u32) << 8) | ((code[2] as u32) << 16) | ((code[3] as u32) << 24)
}

/// One of the pixel formats the portal hands out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PixelFormat {
    /// DRM `XRGB8888`, SPA `BGRx`.
    Xrgb8888,
    /// DRM `XBGR8888`, SPA `RGBx`.
    Xbgr8888,
    /// DRM `ARGB8888`, SPA `BGRA`.
    Argb8888,
    /// DRM `ABGR8888`, SPA `RGBA`.
    Abgr8888,
}

impl PixelFormat {
    /// Every format, most preferred first. Screen content is opaque, so the
    /// formats without alpha come first, and `BGRx` first of all: it is
    /// what most consumers (browsers, OBS, GStreamer) handle best.
    pub const ALL: [PixelFormat; 4] = [
        PixelFormat::Xrgb8888,
        PixelFormat::Xbgr8888,
        PixelFormat::Argb8888,
        PixelFormat::Abgr8888,
    ];

    pub const fn drm(self) -> u32 {
        match self {
            Self::Xrgb8888 => fourcc(b"XR24"),
            Self::Xbgr8888 => fourcc(b"XB24"),
            Self::Argb8888 => fourcc(b"AR24"),
            Self::Abgr8888 => fourcc(b"AB24"),
        }
    }

    pub fn from_drm(code: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.drm() == code)
    }

    /// The `wl_shm.format` value: the fourcc, except the two formats every
    /// compositor supports, which have their own small numbers.
    pub const fn wl_shm(self) -> u32 {
        match self {
            Self::Argb8888 => 0,
            Self::Xrgb8888 => 1,
            other => other.drm(),
        }
    }

    pub fn from_wl_shm(value: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.wl_shm() == value)
    }

    /// The SPA video format (`spa_video_format`).
    pub const fn spa(self) -> u32 {
        match self {
            Self::Xrgb8888 => spa_sys::SPA_VIDEO_FORMAT_BGRx,
            Self::Xbgr8888 => spa_sys::SPA_VIDEO_FORMAT_RGBx,
            Self::Argb8888 => spa_sys::SPA_VIDEO_FORMAT_BGRA,
            Self::Abgr8888 => spa_sys::SPA_VIDEO_FORMAT_RGBA,
        }
    }

    pub fn from_spa(value: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.spa() == value)
    }

    pub const fn bytes_per_pixel(self) -> u32 {
        4
    }

    pub const fn has_alpha(self) -> bool {
        matches!(self, Self::Argb8888 | Self::Abgr8888)
    }

    /// One pixel as stored in memory, as straight RGBA. The formats without
    /// alpha read as opaque.
    pub fn to_rgba(self, px: [u8; 4]) -> [u8; 4] {
        match self {
            Self::Xrgb8888 => [px[2], px[1], px[0], 255],
            Self::Argb8888 => [px[2], px[1], px[0], px[3]],
            Self::Xbgr8888 => [px[0], px[1], px[2], 255],
            Self::Abgr8888 => [px[0], px[1], px[2], px[3]],
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Xrgb8888 => "XRGB8888",
            Self::Xbgr8888 => "XBGR8888",
            Self::Argb8888 => "ARGB8888",
            Self::Abgr8888 => "ABGR8888",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for f in PixelFormat::ALL {
            assert_eq!(PixelFormat::from_drm(f.drm()), Some(f));
            assert_eq!(PixelFormat::from_wl_shm(f.wl_shm()), Some(f));
            assert_eq!(PixelFormat::from_spa(f.spa()), Some(f));
        }
        assert_eq!(PixelFormat::Xrgb8888.drm(), 0x3432_5258);
        assert_eq!(PixelFormat::Xrgb8888.wl_shm(), 1);
        assert_eq!(PixelFormat::Argb8888.wl_shm(), 0);
    }

    #[test]
    fn pixels_decode_in_memory_order() {
        let bgrx = [1, 2, 3, 0];
        assert_eq!(PixelFormat::Xrgb8888.to_rgba(bgrx), [3, 2, 1, 255]);
        assert_eq!(PixelFormat::Abgr8888.to_rgba([1, 2, 3, 4]), [1, 2, 3, 4]);
    }
}
