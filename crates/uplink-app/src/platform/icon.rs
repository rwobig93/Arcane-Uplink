//! The bundled application icon, decoded once and scaled on demand for windows and the tray.

use std::sync::OnceLock;

use iced::window;

const ICON_PNG: &[u8] = include_bytes!("../../assets/icons/icon.png");

/// Edge length of the icon handed to window managers; they scale it further.
const WINDOW_ICON_SIZE: u32 = 128;

/// A straight-alpha RGBA bitmap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl IconImage {
    /// Decodes an 8-bit PNG into RGBA. `None` for anything the decoder or the pixel layout
    /// does not support.
    pub fn decode(png_bytes: &[u8]) -> Option<Self> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().ok()?;
        let mut buf = vec![0; reader.output_buffer_size()?];
        let frame = reader.next_frame(&mut buf).ok()?;
        if frame.bit_depth != png::BitDepth::Eight {
            return None;
        }
        buf.truncate(frame.buffer_size());
        let pixels = match frame.color_type {
            png::ColorType::Rgba => buf,
            png::ColorType::Rgb => buf
                .chunks_exact(3)
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
            png::ColorType::GrayscaleAlpha => buf
                .chunks_exact(2)
                .flat_map(|p| [p[0], p[0], p[0], p[1]])
                .collect(),
            png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::Indexed => return None,
        };
        Some(Self {
            width: frame.width,
            height: frame.height,
            pixels,
        })
    }

    /// Area-averaged square resize (alpha-weighted, so transparent edges do not bleed dark).
    pub fn scaled(&self, size: u32) -> Self {
        if size == 0 || self.width == 0 || self.height == 0 {
            return Self {
                width: size,
                height: size,
                pixels: vec![0; (size * size * 4) as usize],
            };
        }
        if self.width == size && self.height == size {
            return self.clone();
        }
        let mut pixels = Vec::with_capacity((size * size * 4) as usize);
        let (sx, sy) = (
            f64::from(self.width) / f64::from(size),
            f64::from(self.height) / f64::from(size),
        );
        for y in 0..size {
            for x in 0..size {
                pixels.extend_from_slice(&self.average(
                    f64::from(x) * sx,
                    f64::from(y) * sy,
                    sx,
                    sy,
                ));
            }
        }
        Self {
            width: size,
            height: size,
            pixels,
        }
    }

    /// Mean colour of the source box starting at `(x0, y0)` with extent `(w, h)`.
    fn average(&self, x0: f64, y0: f64, w: f64, h: f64) -> [u8; 4] {
        let (x1, y1) = (x0 + w, y0 + h);
        let mut sum = [0.0f64; 3];
        let (mut alpha, mut weight) = (0.0f64, 0.0f64);
        let last_x = self.width as usize - 1;
        let last_y = self.height as usize - 1;
        for py in (y0.floor() as usize)..=((y1.ceil() as usize).saturating_sub(1)).min(last_y) {
            let wy = (y1.min(py as f64 + 1.0) - y0.max(py as f64)).max(0.0);
            for px in (x0.floor() as usize)..=((x1.ceil() as usize).saturating_sub(1)).min(last_x) {
                let wx = (x1.min(px as f64 + 1.0) - x0.max(px as f64)).max(0.0);
                let cover = wx * wy;
                let i = (py * self.width as usize + px) * 4;
                let a = f64::from(self.pixels[i + 3]) / 255.0;
                for (c, s) in sum.iter_mut().enumerate() {
                    *s += f64::from(self.pixels[i + c]) * a * cover;
                }
                alpha += a * cover;
                weight += cover;
            }
        }
        if weight <= 0.0 || alpha <= 0.0 {
            return [0; 4];
        }
        let channel = |v: f64| (v / alpha).round().clamp(0.0, 255.0) as u8;
        [
            channel(sum[0]),
            channel(sum[1]),
            channel(sum[2]),
            (alpha / weight * 255.0).round().clamp(0.0, 255.0) as u8,
        ]
    }
}

static DECODED: OnceLock<Option<IconImage>> = OnceLock::new();

/// The bundled icon at full resolution, `None` when the embedded bytes do not decode.
pub fn bundled() -> Option<&'static IconImage> {
    DECODED.get_or_init(|| IconImage::decode(ICON_PNG)).as_ref()
}

/// The bundled icon scaled to `size` x `size`.
pub fn scaled(size: u32) -> Option<IconImage> {
    bundled().map(|icon| icon.scaled(size))
}

/// Icon for `window::Settings.icon`; `None` leaves the platform default in place.
pub fn window_icon() -> Option<window::Icon> {
    let icon = scaled(WINDOW_ICON_SIZE)?;
    window::icon::from_rgba(icon.pixels, icon.width, icon.height).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_asset_decodes() {
        let icon = bundled().expect("embedded icon decodes");
        assert_eq!(icon.pixels.len() as u32, icon.width * icon.height * 4);
        assert!(icon.pixels.chunks_exact(4).any(|p| p[3] > 0));
    }

    #[test]
    fn scaling_produces_the_requested_square() {
        for size in [16, 20, 24, 32, 48, 128] {
            let icon = scaled(size).expect("scaled");
            assert_eq!((icon.width, icon.height), (size, size));
            assert_eq!(icon.pixels.len() as u32, size * size * 4);
        }
    }

    #[test]
    fn scaling_keeps_a_flat_colour_and_alpha() {
        let flat = IconImage {
            width: 4,
            height: 4,
            pixels: [10, 20, 30, 255].repeat(16),
        };
        assert_eq!(flat.scaled(2).pixels, [10, 20, 30, 255].repeat(4));
    }

    #[test]
    fn transparent_pixels_do_not_darken_neighbours() {
        let mut pixels = [0, 0, 0, 0].repeat(4);
        pixels[..4].copy_from_slice(&[200, 100, 50, 255]);
        let img = IconImage {
            width: 2,
            height: 2,
            pixels,
        };
        assert_eq!(img.scaled(1).pixels, [200, 100, 50, 64]);
    }

    #[test]
    fn garbage_does_not_decode() {
        assert!(IconImage::decode(b"not a png").is_none());
    }

    #[test]
    fn window_icon_is_available() {
        assert!(window_icon().is_some());
    }
}
