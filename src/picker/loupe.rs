//! The loupe of `PickColor`: the pixels round a point of a frozen frame,
//! each drawn as a square cell, in a round lens with a rim, the middle
//! cell outlined. Drawn here, pixel for pixel, rather than by the scene:
//! a picture made bigger by the card is smoothed, and a colour picker must
//! show the pixels as they are.
//!
//! The result is premultiplied `ARGB8888` in memory order (B, G, R, A), the
//! `wl_shm` format every compositor takes.

use crate::image::RgbaImage;

/// How the loupe looks; sizes in buffer pixels.
#[derive(Debug, Clone, Copy)]
pub struct Style {
    /// Pixels across (odd, so one is in the middle).
    pub cells: u32,
    /// Size of one cell.
    pub cell: u32,
    /// Width of the rim.
    pub rim: u32,
    /// The rim's colour (straight RGB).
    pub rim_colour: [u8; 3],
}

impl Style {
    /// The loupe's side in buffer pixels at `scale`.
    pub fn at_scale(scale: f64, rim_colour: [u8; 3]) -> Self {
        let s = scale.max(1.0);
        Self {
            cells: 15,
            cell: (9.0 * s).round() as u32,
            rim: (3.0 * s).round().max(2.0) as u32,
            rim_colour,
        }
    }

    pub fn side(&self) -> u32 {
        self.cells * self.cell + 2 * self.rim
    }
}

/// Whether a colour is light (text on it should be dark).
pub fn is_light([r, g, b]: [u8; 3]) -> bool {
    let l = 0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b);
    l > 140.0
}

/// `#rrggbb`.
pub fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Draws the loupe round `(cx, cy)` of `image`. Pixels past the image's
/// edge are drawn as a dark checker, so the edge shows.
pub fn render(image: &RgbaImage, (cx, cy): (u32, u32), style: Style) -> Vec<u8> {
    let side = style.side();
    let half = (style.cells / 2) as i64;
    let mut out = vec![0u8; (side * side * 4) as usize];
    let centre = f64::from(side) / 2.0;
    let outer = centre;
    let inner = centre - f64::from(style.rim);
    let middle_cell = style.cells / 2;
    for y in 0..side {
        for x in 0..side {
            let dx = f64::from(x) + 0.5 - centre;
            let dy = f64::from(y) + 0.5 - centre;
            let d = (dx * dx + dy * dy).sqrt();
            // Coverage of the lens as a whole, and of its inside.
            let cover = (outer - d + 0.5).clamp(0.0, 1.0);
            if cover <= 0.0 {
                continue;
            }
            let inside = (inner - d + 0.5).clamp(0.0, 1.0);
            let lx = x as i64 - i64::from(style.rim);
            let ly = y as i64 - i64::from(style.rim);
            let cell_px = |v: i64| v.div_euclid(i64::from(style.cell));
            let (col, row) = (cell_px(lx), cell_px(ly));
            let px = i64::from(cx) - half + col;
            let py = i64::from(cy) - half + row;
            let mut rgb = if px >= 0
                && py >= 0
                && px < i64::from(image.width)
                && py < i64::from(image.height)
            {
                let p = image.pixel(px as u32, py as u32);
                [p[0], p[1], p[2]]
            } else if (col + row) % 2 == 0 {
                [40, 40, 40]
            } else {
                [64, 64, 64]
            };
            // A faint grid between the cells.
            let ix = lx.rem_euclid(i64::from(style.cell));
            let iy = ly.rem_euclid(i64::from(style.cell));
            if style.cell >= 6 && (ix == 0 || iy == 0) {
                rgb = mix(
                    rgb,
                    if is_light(rgb) {
                        [0, 0, 0]
                    } else {
                        [255, 255, 255]
                    },
                    0.12,
                );
            }
            // The middle cell, outlined in what stands out on it.
            if col == i64::from(middle_cell) && row == i64::from(middle_cell) {
                let w = (style.cell / 6).max(1) as i64;
                let c = i64::from(style.cell);
                if ix < w || iy < w || ix >= c - w || iy >= c - w {
                    let p = centre_colour(image, cx, cy);
                    rgb = if is_light(p) {
                        [0, 0, 0]
                    } else {
                        [255, 255, 255]
                    };
                }
            }
            let rgb = mix(style.rim_colour, rgb, inside);
            let a = cover;
            let i = ((y * side + x) * 4) as usize;
            out[i] = (f64::from(rgb[2]) * a).round() as u8;
            out[i + 1] = (f64::from(rgb[1]) * a).round() as u8;
            out[i + 2] = (f64::from(rgb[0]) * a).round() as u8;
            out[i + 3] = (255.0 * a).round() as u8;
        }
    }
    out
}

fn centre_colour(image: &RgbaImage, x: u32, y: u32) -> [u8; 3] {
    let p = image.pixel(x.min(image.width - 1), y.min(image.height - 1));
    [p[0], p[1], p[2]]
}

fn mix(a: [u8; 3], b: [u8; 3], t: f64) -> [u8; 3] {
    let m = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
    [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2])]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> RgbaImage {
        // 4 × 4: each pixel's red is its x, green its y, times 60.
        let mut pixels = Vec::new();
        for y in 0..4u8 {
            for x in 0..4u8 {
                pixels.extend_from_slice(&[x * 60, y * 60, 200, 255]);
            }
        }
        RgbaImage {
            width: 4,
            height: 4,
            pixels,
        }
    }

    fn at(out: &[u8], side: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * side + x) * 4) as usize;
        [out[i + 2], out[i + 1], out[i], out[i + 3]]
    }

    #[test]
    fn cells_show_the_pixels_round_the_point() {
        let style = Style {
            cells: 5,
            cell: 10,
            rim: 2,
            rim_colour: [91, 141, 239],
        };
        let side = style.side();
        assert_eq!(side, 54);
        let out = render(&image(), (2, 1), style);
        // The middle of the middle cell is pixel (2, 1).
        let mid = 2 + 2 * 10 + 5;
        assert_eq!(at(&out, side, mid, mid), [120, 60, 200, 255]);
        // One cell to the right is pixel (3, 1).
        assert_eq!(at(&out, side, mid + 10, mid), [180, 60, 200, 255]);
        // The middle cell's outline: white on this dark-ish pixel.
        assert_eq!(at(&out, side, 2 + 2 * 10, mid), [255, 255, 255, 255]);
        // The corners are outside the lens.
        assert_eq!(at(&out, side, 0, 0)[3], 0);
        // The rim, at the top middle.
        assert_eq!(at(&out, side, side / 2, 1), [91, 141, 239, 255]);
        // Past the image's edge: the checker (the top row of cells is
        // pixel row -1).
        let p = at(&out, side, mid, 2 + 5);
        assert!(p[0] == p[1] && p[1] == p[2] && p[0] < 70, "{p:?}");
    }

    #[test]
    fn hex_and_lightness() {
        assert_eq!(hex([255, 0, 51]), "#ff0033");
        assert!(is_light([240, 240, 240]));
        assert!(!is_light([20, 30, 40]));
    }
}
