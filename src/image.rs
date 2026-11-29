//! 8-bit RGBA images: screenshots and frames read from memory.

use std::{fs::File, io::BufWriter, path::Path};

use anyhow::Context;

use crate::format::PixelFormat;

/// Rows top to bottom, no padding, sRGB-encoded, straight alpha.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    /// Decodes rows of `format` with `stride` bytes per row.
    pub fn from_rows(
        format: PixelFormat,
        data: &[u8],
        stride: usize,
        size: (u32, u32),
    ) -> anyhow::Result<Self> {
        let (w, h) = (size.0 as usize, size.1 as usize);
        anyhow::ensure!(stride >= w * 4, "stride {stride} too small for width {w}");
        anyhow::ensure!(
            h == 0 || data.len() >= stride * (h - 1) + w * 4,
            "{} bytes are too few for {w}x{h} with stride {stride}",
            data.len()
        );
        let mut pixels = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for px in data[y * stride..y * stride + w * 4].as_chunks::<4>().0 {
                pixels.extend_from_slice(&format.to_rgba(*px));
            }
        }
        Ok(Self {
            width: size.0,
            height: size.1,
            pixels,
        })
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.pixels[i],
            self.pixels[i + 1],
            self.pixels[i + 2],
            self.pixels[i + 3],
        ]
    }

    pub fn save_png(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
        self.write_png(file)
    }

    /// Writes a new file: never one that is there already (nor what a
    /// symbolic link there points to), readable by its owner only. `Ok(false)`
    /// if `path` exists.
    pub fn save_png_new(&self, path: &Path) -> anyhow::Result<bool> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        use std::os::unix::fs::OpenOptionsExt;
        let file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
            Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
        };
        self.write_png(file)?;
        Ok(true)
    }

    fn write_png(&self, file: File) -> anyhow::Result<()> {
        let mut encoder = png::Encoder::new(BufWriter::new(file), self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&self.pixels)?;
        writer.finish()?;
        Ok(())
    }

    pub fn load_png(path: &Path) -> anyhow::Result<Self> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info()?;
        let mut buf = vec![0; reader.output_buffer_size().context("image too large")?];
        let info = reader.next_frame(&mut buf)?;
        buf.truncate(info.buffer_size());
        let pixels = match info.color_type {
            png::ColorType::Rgba => buf,
            png::ColorType::Rgb => buf
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
            other => anyhow::bail!("{}: unsupported PNG colour type {other:?}", path.display()),
        };
        Ok(Self {
            width: info.width,
            height: info.height,
            pixels,
        })
    }

    /// A part of the image: `w` × `h` from (`x`, `y`), cut to the image.
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Self {
        let x = x.min(self.width);
        let y = y.min(self.height);
        let w = w.min(self.width - x);
        let h = h.min(self.height - y);
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for row in y..y + h {
            let start = ((row * self.width + x) * 4) as usize;
            pixels.extend_from_slice(&self.pixels[start..start + (w * 4) as usize]);
        }
        Self {
            width: w,
            height: h,
            pixels,
        }
    }

    /// The image made smaller to fit in `max` keeping its shape (an
    /// average of the pixels each new one covers), or as it is if it fits.
    pub fn fit_within(&self, max: (u32, u32)) -> Self {
        let scale = f64::min(
            f64::from(max.0) / f64::from(self.width.max(1)),
            f64::from(max.1) / f64::from(self.height.max(1)),
        );
        if scale >= 1.0 || self.width == 0 || self.height == 0 {
            return self.clone();
        }
        let w = ((f64::from(self.width) * scale).round() as u32).max(1);
        let h = ((f64::from(self.height) * scale).round() as u32).max(1);
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for ny in 0..h {
            let y0 = ny * self.height / h;
            let y1 = ((ny + 1) * self.height / h).max(y0 + 1);
            for nx in 0..w {
                let x0 = nx * self.width / w;
                let x1 = ((nx + 1) * self.width / w).max(x0 + 1);
                let mut sum = [0u64; 4];
                for y in y0..y1 {
                    let row = (y * self.width) as usize * 4;
                    for x in x0..x1 {
                        let i = row + x as usize * 4;
                        for c in 0..4 {
                            sum[c] += u64::from(self.pixels[i + c]);
                        }
                    }
                }
                let n = u64::from((y1 - y0) * (x1 - x0));
                for c in sum {
                    pixels.push(((c + n / 2) / n) as u8);
                }
            }
        }
        Self {
            width: w,
            height: h,
            pixels,
        }
    }

    /// Premultiplied `ARGB8888` in memory order (B, G, R, A): what `wl_shm`
    /// takes.
    pub fn to_argb8888(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len());
        for px in self.pixels.as_chunks::<4>().0 {
            let a = u16::from(px[3]);
            let pre = |c: u8| ((u16::from(c) * a + 127) / 255) as u8;
            out.extend_from_slice(&[pre(px[2]), pre(px[1]), pre(px[0]), px[3]]);
        }
        out
    }

    /// The largest difference of any channel between two images of the
    /// same size, and where it is.
    pub fn max_difference(&self, other: &Self) -> (u8, (u32, u32)) {
        assert_eq!((self.width, self.height), (other.width, other.height));
        let mut worst = (0, (0, 0));
        for (i, (a, b)) in self.pixels.iter().zip(&other.pixels).enumerate() {
            let d = a.abs_diff(*b);
            if d > worst.0 {
                let p = (i / 4) as u32;
                worst = (d, (p % self.width, p / self.width));
            }
        }
        worst
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_with_padding_decode() {
        // 2x2 BGRx with 4 bytes of padding per row.
        let data = [
            1, 2, 3, 0, 4, 5, 6, 0, 9, 9, 9, 9, //
            7, 8, 9, 0, 10, 11, 12, 0, 9, 9, 9, 9,
        ];
        let image = RgbaImage::from_rows(PixelFormat::Xrgb8888, &data, 12, (2, 2)).unwrap();
        assert_eq!(image.pixel(0, 0), [3, 2, 1, 255]);
        assert_eq!(image.pixel(1, 1), [12, 11, 10, 255]);
        assert!(RgbaImage::from_rows(PixelFormat::Xrgb8888, &data, 4, (2, 2)).is_err());
    }

    #[test]
    fn crop_fit_and_argb() {
        // 4 × 2: the left half black, the right half white.
        let mut pixels = Vec::new();
        for _ in 0..2 {
            pixels.extend_from_slice(&[0, 0, 0, 255, 0, 0, 0, 255]);
            pixels.extend_from_slice(&[255, 255, 255, 255, 255, 255, 255, 255]);
        }
        let image = RgbaImage {
            width: 4,
            height: 2,
            pixels,
        };
        let right = image.crop(2, 0, 9, 9);
        assert_eq!((right.width, right.height), (2, 2));
        assert_eq!(right.pixel(0, 1), [255, 255, 255, 255]);
        let small = image.fit_within((2, 2));
        assert_eq!((small.width, small.height), (2, 1));
        assert_eq!(small.pixel(0, 0), [0, 0, 0, 255]);
        assert_eq!(small.pixel(1, 0), [255, 255, 255, 255]);
        let half = image.fit_within((1, 10));
        assert_eq!((half.width, half.height), (1, 1));
        assert_eq!(half.pixel(0, 0)[0], 128);
        assert_eq!(image.fit_within((100, 100)), image);
        let half_alpha = RgbaImage {
            width: 1,
            height: 1,
            pixels: vec![255, 0, 100, 128],
        };
        assert_eq!(half_alpha.to_argb8888(), vec![50, 0, 128, 128]);
    }

    #[test]
    fn png_round_trip() {
        let dir = std::env::temp_dir().join(format!("victi-portal-png-{}", std::process::id()));
        let path = dir.join("a.png");
        let image = RgbaImage {
            width: 2,
            height: 1,
            pixels: vec![255, 0, 0, 255, 0, 0, 255, 128],
        };
        image.save_png(&path).unwrap();
        assert_eq!(RgbaImage::load_png(&path).unwrap(), image);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
