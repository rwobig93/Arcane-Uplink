//! Agent-rendered incident reports: the command naming one incident, and the file it saves to.
//!
//! The document is built by the agent from its own stored observations, so a shared report
//! always matches what the agent recorded; the app supplies the incident's identity and the
//! format, never its content.

use iced::Color;
use uplink_core::reports::{Rgb, MAX_THEME_NAME};
use uplink_proto::reachability::{
    Command, IncidentReportDoc, ReadCommand, ReportFormat, ReportPalette, ReportTheme,
    ReportThemeMode,
};

use super::incident_events::EventKey;
use crate::theme::palette::Palette;

/// The formats the incident log offers, in the order it renders them.
pub const REPORT_FORMATS: [ReportFormat; 2] = [ReportFormat::Html, ReportFormat::Pdf];

pub fn report_format_label(format: ReportFormat) -> &'static str {
    match format {
        ReportFormat::Html => "HTML",
        ReportFormat::Pdf => "PDF",
    }
}

/// The report command for one incident, named by the same (target, kind, timestamp) triple the
/// incident log keys its rows by, rendered in `theme`.
pub fn report_command(key: &EventKey, format: ReportFormat, theme: ReportTheme) -> Command {
    Command::Read(ReadCommand::IncidentReport {
        target_id: key.target_id.clone(),
        kind: key.kind,
        ts_unix_ms: key.ts_unix_ms,
        format,
        theme: Some(Box::new(theme)),
    })
}

/// The active theme as the report renderer takes it: one opaque `#rrggbb` per role. Translucent
/// roles (the glass borders) are composited over the base, and the base itself over black; the
/// light or dark mode follows the base.
pub fn report_theme(name: &str, palette: &Palette) -> ReportTheme {
    let base = composite(palette.base, Rgb::BLACK);
    let hex = |color: Color| composite(color, base).hex();
    let mode = if base.contrast_ratio(Rgb::WHITE) >= base.contrast_ratio(Rgb::BLACK) {
        ReportThemeMode::Dark
    } else {
        ReportThemeMode::Light
    };
    ReportTheme {
        name: name.chars().take(MAX_THEME_NAME).collect(),
        mode,
        colors: ReportPalette {
            base: base.hex(),
            panel: hex(palette.panel),
            border: hex(palette.border),
            text: hex(palette.text),
            text_muted: hex(palette.text_muted),
            accent: hex(palette.accent),
            accent2: hex(palette.accent2),
            success: hex(palette.success),
            warning: hex(palette.warning),
            danger: hex(palette.danger),
            info: hex(palette.info),
        },
    }
}

/// `color` painted over an opaque `under`.
fn composite(color: Color, under: Rgb) -> Rgb {
    let [r, g, b, a] = color.into_rgba8();
    let alpha = u32::from(a);
    let blend = |top: u8, bottom: u8| {
        ((u32::from(top) * alpha + u32::from(bottom) * (255 - alpha) + 127) / 255) as u8
    };
    Rgb(blend(r, under.0), blend(g, under.1), blend(b, under.2))
}

/// What the save dialog writes: the agent's file name (the agent sanitises it; the app never
/// builds one from a target id) and the document bytes exactly as received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportFile {
    pub file_name: String,
    pub filter_label: &'static str,
    pub extension: &'static str,
    pub bytes: Vec<u8>,
}

impl From<IncidentReportDoc> for ReportFile {
    fn from(doc: IncidentReportDoc) -> Self {
        Self {
            file_name: doc.file_name,
            filter_label: report_format_label(doc.format),
            extension: doc.format.extension(),
            bytes: doc.bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_proto::reachability::ReachabilityEventKind;

    use super::*;

    const TS: i64 = 1_700_000_000_000;

    fn key() -> EventKey {
        EventKey {
            kind: ReachabilityEventKind::EndpointDown,
            target_id: "t-1".into(),
            ts_unix_ms: TS,
        }
    }

    #[test]
    fn offers_both_formats_html_first() {
        assert_eq!(REPORT_FORMATS, [ReportFormat::Html, ReportFormat::Pdf]);
    }

    fn glass() -> ReportTheme {
        report_theme("Glass", &Palette::default())
    }

    #[test]
    fn asks_the_agent_for_the_incident_named_by_the_row_in_the_requested_format() {
        let command =
            serde_json::to_value(report_command(&key(), ReportFormat::Pdf, glass())).unwrap();
        assert_eq!(
            command,
            json!({
                "Read": {
                    "IncidentReport": {
                        "target_id": "t-1",
                        "kind": "EndpointDown",
                        "ts_unix_ms": TS,
                        "format": "Pdf",
                        "theme": serde_json::to_value(glass()).unwrap(),
                    }
                }
            })
        );
    }

    #[test]
    fn the_command_carries_the_active_palette_as_opaque_hex() {
        let theme = glass();
        assert_eq!(theme.name, "Glass");
        assert_eq!(theme.mode, ReportThemeMode::Dark);
        // The agent's built-in default is the same glass theme, translucent border included.
        let expected = uplink_core::reports::ReportPalette::GLASS;
        let colors = &theme.colors;
        for (role, sent) in [
            ("base", &colors.base),
            ("panel", &colors.panel),
            ("border", &colors.border),
            ("text", &colors.text),
            ("text_muted", &colors.text_muted),
            ("accent", &colors.accent),
            ("accent2", &colors.accent2),
            ("success", &colors.success),
            ("warning", &colors.warning),
            ("danger", &colors.danger),
            ("info", &colors.info),
        ] {
            let wanted = expected
                .roles()
                .iter()
                .find(|(name, _)| *name == role)
                .map(|(_, color)| color.hex())
                .unwrap();
            assert_eq!(*sent, wanted, "{role}");
        }
        // A light base reads as a light theme.
        let light = Palette {
            base: Color::WHITE,
            ..Palette::default()
        };
        assert_eq!(report_theme("Light", &light).mode, ReportThemeMode::Light);
        assert_eq!(
            report_theme(&"n".repeat(100), &light).name.chars().count(),
            MAX_THEME_NAME
        );
    }

    /// Every built-in theme yields a theme the agent accepts, and its print colours reach text
    /// contrast on white paper.
    #[test]
    fn every_builtin_theme_is_accepted_and_prints_with_readable_accents() {
        use uplink_core::reports::{PaletteInput, ReportTheme as CoreTheme, ThemeMode};

        let registry = crate::theme::registry::ThemeRegistry::builtin();
        let mut count = 0;
        for spec in registry.all() {
            count += 1;
            let theme = report_theme(&spec.name, &spec.palette);
            let colors = &theme.colors;
            let palette = PaletteInput {
                base: &colors.base,
                panel: &colors.panel,
                border: &colors.border,
                text: &colors.text,
                text_muted: &colors.text_muted,
                accent: &colors.accent,
                accent2: &colors.accent2,
                success: &colors.success,
                warning: &colors.warning,
                danger: &colors.danger,
                info: &colors.info,
            }
            .parse()
            .unwrap_or_else(|err| panic!("{}: {err}", spec.id));
            let core = CoreTheme::new(&theme.name, ThemeMode::Dark, palette)
                .unwrap_or_else(|err| panic!("{}: {err}", spec.id));
            let print = core.print_safe();
            for color in print.colors().accents() {
                assert!(
                    color.contrast_ratio(Rgb::WHITE) >= uplink_core::reports::MIN_TEXT_CONTRAST,
                    "{}: {color:?}",
                    spec.id
                );
            }
        }
        assert_eq!(count, 7, "every built-in theme is checked");
    }

    #[test]
    fn saves_under_the_agent_file_name_with_the_bytes_unaltered() {
        // A PDF's first bytes plus two above 0x7F, which a text round trip would re-encode.
        let bytes = vec![0x25, 0x50, 0x44, 0x46, 0x80, 0xff];
        let file = ReportFile::from(IncidentReportDoc {
            format: ReportFormat::Pdf,
            file_name: "incident-t-1-EndpointDown-1700000000000.pdf".into(),
            media_type: "application/pdf".into(),
            bytes: bytes.clone(),
        });
        assert_eq!(
            file.file_name,
            "incident-t-1-EndpointDown-1700000000000.pdf"
        );
        assert_eq!(file.extension, "pdf");
        assert_eq!(file.bytes, bytes);
    }
}
