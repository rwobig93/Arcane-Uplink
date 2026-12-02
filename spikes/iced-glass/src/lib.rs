//! Shared helpers for the glass, chrome and probe spike binaries.

use std::sync::Mutex;

use iced::window::raw_window_handle::HasWindowHandle;
use iced::Color;

/// Deep-black neon palette subset used by the spike panels.
pub mod colors {
    use iced::Color;

    pub const BASE: Color = Color::from_rgb(0.020, 0.027, 0.039);
    pub const PANEL: Color = Color::from_rgb(0.071, 0.094, 0.129);
    pub const TEXT: Color = Color::from_rgb(0.949, 0.965, 1.0);
    pub const TEXT_DIM: Color = Color::from_rgb(0.663, 0.706, 0.784);
    pub const ACCENT: Color = Color::from_rgb(0.247, 0.816, 1.0);
}

pub fn with_alpha(color: Color, alpha: f32) -> Color {
    Color { a: alpha, ..color }
}

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Captures renderer log lines (adapter, surface alpha modes) so they can be shown and printed.
pub struct LogCapture;

impl LogCapture {
    pub fn install() {
        static LOGGER: LogCapture = LogCapture;
        if log::set_logger(&LOGGER).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
    }

    pub fn lines() -> Vec<String> {
        LINES.lock().map(|l| l.clone()).unwrap_or_default()
    }

    /// Lines mentioning the composite alpha mode wgpu selected or offered.
    pub fn alpha_lines() -> Vec<String> {
        Self::lines()
            .into_iter()
            .filter(|l| l.to_lowercase().contains("alpha"))
            .collect()
    }

    /// True when the selected adapter reported `device_type: Cpu` (WARP, llvmpipe, SwiftShader).
    pub fn adapter_is_cpu() -> bool {
        let lines = Self::lines().join("\n");
        lines.contains("Selected:") && lines.contains("device_type: Cpu")
    }

    /// True when the surface offers a composite alpha mode other than Opaque. The selected mode
    /// is reported as `Auto`, so the offered list is the reliable signal. None when no wgpu
    /// surface was created (tiny-skia).
    pub fn alpha_non_opaque() -> Option<bool> {
        Self::lines()
            .into_iter()
            .find(|l| l.contains("Available alpha modes"))
            .map(|l| {
                ["PreMultiplied", "PostMultiplied", "Inherit"]
                    .iter()
                    .any(|m| l.contains(m))
            })
    }
}

impl log::Log for LogCapture {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Warn || metadata.target().starts_with("iced_")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let line = format!("[{} {}] {}", record.level(), record.target(), record.args());
            eprintln!("{line}");
            if let Ok(mut lines) = LINES.lock() {
                lines.push(line);
            }
        }
    }

    fn flush(&self) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Material {
    Mica,
    Acrylic,
    Blur,
}

impl Material {
    pub const ALL: [Material; 3] = [Material::Mica, Material::Acrylic, Material::Blur];

    pub fn label(self) -> &'static str {
        match self {
            Material::Mica => "Mica",
            Material::Acrylic => "Acrylic",
            Material::Blur => "Blur",
        }
    }

    /// Applies the material to the window and describes the call result.
    pub fn apply(self, window: impl HasWindowHandle) -> String {
        let tint = Some((5, 7, 10, 160));
        let result = match self {
            Material::Mica => window_vibrancy::apply_mica(&window, Some(true)),
            Material::Acrylic => window_vibrancy::apply_acrylic(&window, tint),
            Material::Blur => window_vibrancy::apply_blur(&window, tint),
        };
        match result {
            Ok(()) => format!("{}: Ok", self.label()),
            Err(e) => format!("{}: Err({e})", self.label()),
        }
    }

    pub fn clear(self, window: impl HasWindowHandle) -> String {
        let result = match self {
            Material::Mica => window_vibrancy::clear_mica(&window),
            Material::Acrylic => window_vibrancy::clear_acrylic(&window),
            Material::Blur => window_vibrancy::clear_blur(&window),
        };
        match result {
            Ok(()) => format!("clear {}: Ok", self.label()),
            Err(e) => format!("clear {}: Err({e})", self.label()),
        }
    }
}

/// Applies each material in turn, clearing it afterwards, and returns the call results.
pub fn apply_all(window: impl HasWindowHandle + Copy) -> Vec<String> {
    let mut out = Vec::new();
    for material in Material::ALL {
        out.push(material.apply(window));
        out.push(material.clear(window));
    }
    out
}
