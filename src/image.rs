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
