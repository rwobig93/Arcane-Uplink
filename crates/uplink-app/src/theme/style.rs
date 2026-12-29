//! Widget style closures derived from a [`Palette`]. Each method returns an owned closure so a
//! view can hand the palette's current (possibly mid-fade) value straight to a widget.

use std::sync::atomic::{AtomicU32, Ordering};

use iced::border::Radius;
use iced::widget::{
    button, container, pick_list, progress_bar, scrollable, slider, text_input, toggler,
};
use iced::{overlay, Background, Border, Color, Shadow, Theme, Vector};

use super::color::{lerp_color, with_alpha};
use super::palette::Palette;
use crate::platform::renderer::{Backend, RendererInfo};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Ghost,
    Danger,
    /// Borderless text-only button (sortable headers, inline links, tree toggles).
    Text,
}

/// Named alphas shared by card, inset, tinted and row chrome.
pub mod alpha {
    /// Inset blocks: the base colour laid over a card.
    pub const INSET_FILL: f32 = 0.55;
    /// Accent edge of a button, text field or dropdown at rest; keeps 3:1 against every
    /// built-in theme's surfaces.
    pub const CONTROL_EDGE: f32 = 0.75;
    /// Inset border strength relative to the palette border.
    pub const INSET_BORDER: f32 = 0.5;
    /// Tinted block fill.
    pub const TINT_FILL: f32 = 0.1;
    /// Tinted block border.
    pub const TINT_BORDER: f32 = 0.45;
    /// Row fill while hovered.
    pub const ROW_HOVER: f32 = 0.08;
    /// Row fill while selected.
    pub const ROW_SELECTED: f32 = 0.14;
    /// Row fill while pressed.
    pub const ROW_PRESSED: f32 = 0.2;
    /// Row border while selected.
    pub const ROW_SELECTED_BORDER: f32 = 0.6;
    /// Row border while hovered.
    pub const ROW_HOVER_BORDER: f32 = 0.3;
    /// Idle fill of a bordered list row: the base colour laid over the page.
    pub const LIST_FILL: f32 = 0.3;
    /// Fill of odd table rows: the raised colour laid over the page.
    pub const TABLE_STRIPE: f32 = 0.5;
    /// Share of the text colour mixed into the raised colour for the table header.
    pub const TABLE_HEADER_MIX: f32 = 0.06;
    /// Fill strength of the flash on a freshly arrived row at full highlight.
    pub const ROW_FLASH: f32 = 0.3;
    /// Map ocean wash over the card.
    pub const MAP_OCEAN: f32 = 0.05;
    /// Map country outline strength.
    pub const MAP_OUTLINE: f32 = 0.7;
    /// Map route arc strength at both ends.
    pub const MAP_ARC: f32 = 0.85;
    /// Map tooltip background strength.
    pub const MAP_TOOLTIP: f32 = 0.96;
    /// Map marker fill at full reveal.
    pub const MAP_MARKER: f32 = 0.85;
    /// Map marker edge at full reveal.
    pub const MAP_MARKER_EDGE: f32 = 0.9;
    /// Ring around the home marker.
    pub const MAP_HOME_RING: f32 = 0.55;
    /// Time scrubber heat band at the lowest non-zero level.
    pub const HEAT_BAND_MIN: f32 = 0.1;
    /// Time scrubber heat band at the highest level.
    pub const HEAT_BAND_MAX: f32 = 0.6;
}

fn border(color: Color, width: f32, radius: f32) -> Border {
    Border {
        color,
        width,
        radius: radius.into(),
    }
}

/// Share of every requested glow alpha that is drawn, so all callers stay soft in one place.
const GLOW_ALPHA_SCALE: f32 = 0.55;
/// Share of every requested glow blur radius that is drawn.
const GLOW_BLUR_SCALE: f32 = 0.75;
/// Effect strength applied to focus rings at minimum, so keyboard focus stays visible at 0.
const FOCUS_MIN_INTENSITY: f32 = 0.6;
/// Upper bound matching the Effect strength slider.
const MAX_INTENSITY: f32 = 2.0;

/// Active theme's Effect strength as `f32` bits; every glow is multiplied by it.
static GLOW_INTENSITY: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// Records the active theme's Effect strength for all glows drawn afterwards.
pub fn set_glow_intensity(intensity: f32) {
    let value = if intensity.is_finite() {
        intensity.clamp(0.0, MAX_INTENSITY)
    } else {
        1.0
    };
    GLOW_INTENSITY.store(value.to_bits(), Ordering::Relaxed);
}

/// Active theme's Effect strength, 0 to 2.
pub fn glow_intensity() -> f32 {
    f32::from_bits(GLOW_INTENSITY.load(Ordering::Relaxed))
}

/// Blurred glow shadow, or no shadow on the software renderer. tiny-skia damage tracking only
/// diffs quad bounds, so the blur outside a quad that moves or disappears is never repainted
/// and leaves ghost halos. Alpha is scaled by the active Effect strength.
pub fn glow_shadow(color: Color, alpha: f32, blur_radius: f32) -> Shadow {
    glow_shadow_with(color, alpha, blur_radius, glow_intensity())
}

/// [`glow_shadow`] with an explicit Effect strength, for callers that carry their own.
pub fn glow_shadow_with(color: Color, alpha: f32, blur_radius: f32, intensity: f32) -> Shadow {
    glow_shadow_for(
        RendererInfo::current().backend,
        color,
        alpha * intensity.clamp(0.0, MAX_INTENSITY),
        blur_radius,
    )
}

fn glow_shadow_for(backend: Backend, color: Color, alpha: f32, blur_radius: f32) -> Shadow {
    match backend {
        Backend::TinySkia => Shadow::default(),
        Backend::Wgpu { .. } => Shadow {
            color: with_alpha(color, (alpha * GLOW_ALPHA_SCALE).min(1.0)),
            offset: Vector::ZERO,
            blur_radius: blur_radius * GLOW_BLUR_SCALE,
        },
    }
}

fn glow(color: Color, strength: f32) -> Shadow {
    glow_shadow(color, strength, 16.0)
}

impl Palette {
    pub fn panel(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: Some(Background::Color(self.raised)),
            border: border(self.border, 1.0, 10.0),
            shadow: glow(self.glow, 0.14),
            snap: false,
        }
    }

    /// Raised card: the standard page block.
    pub fn card(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: Some(Background::Color(self.raised)),
            border: border(self.border, 1.0, 10.0),
            shadow: glow(self.glow, 0.14),
            snap: false,
        }
    }

    /// Recessed block nested inside a card.
    pub fn inset(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: Some(Background::Color(with_alpha(self.base, alpha::INSET_FILL))),
            border: border(
                with_alpha(self.border, self.border.a * alpha::INSET_BORDER),
                1.0,
                8.0,
            ),
            shadow: Shadow::default(),
            snap: false,
        }
    }

    /// Block washed in `color` (status banners, callouts).
    pub fn tinted(self, color: Color) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: Some(Background::Color(with_alpha(color, alpha::TINT_FILL))),
            border: border(with_alpha(color, alpha::TINT_BORDER), 1.0, 8.0),
            shadow: Shadow::default(),
            snap: false,
        }
    }

    /// Full-width list row or tile button; `selected` marks the current choice.
    pub fn row_button(self, selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
        move |_, status| {
            let (fill, edge) = match status {
                button::Status::Pressed => (alpha::ROW_PRESSED, alpha::ROW_SELECTED_BORDER),
                button::Status::Hovered if selected => {
                    (alpha::ROW_SELECTED, alpha::ROW_SELECTED_BORDER)
                }
                button::Status::Hovered => (alpha::ROW_HOVER, alpha::ROW_HOVER_BORDER),
                _ if selected => (alpha::ROW_SELECTED, alpha::ROW_SELECTED_BORDER),
                _ => (0.0, 0.0),
            };
            let disabled = status == button::Status::Disabled;
            button::Style {
                background: Some(Background::Color(with_alpha(self.accent, fill))),
                text_color: if disabled {
                    with_alpha(self.text, 0.4)
                } else {
                    self.text
                },
                border: border(with_alpha(self.accent, edge), 1.0, 8.0),
                shadow: Shadow::default(),
                snap: false,
            }
        }
    }

    /// Bordered list row: a thin border and a faint fill at rest, accent washes on hover and
    /// when selected. Kit lists build on it; use [`Palette::row_button`] for borderless rows.
    pub fn list_row(self, selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
        move |_, status| {
            let (background, edge) = match status {
                button::Status::Pressed => (
                    with_alpha(self.accent, alpha::ROW_PRESSED),
                    with_alpha(self.accent, alpha::ROW_SELECTED_BORDER),
                ),
                button::Status::Hovered if selected => (
                    with_alpha(self.accent, alpha::ROW_SELECTED),
                    with_alpha(self.accent, alpha::ROW_SELECTED_BORDER),
                ),
                button::Status::Hovered => (
                    with_alpha(self.accent, alpha::ROW_HOVER),
                    with_alpha(self.accent, alpha::ROW_HOVER_BORDER),
                ),
                _ if selected => (
                    with_alpha(self.accent, alpha::ROW_SELECTED),
                    with_alpha(self.accent, alpha::ROW_SELECTED_BORDER),
                ),
                _ => (with_alpha(self.base, alpha::LIST_FILL), self.border),
            };
            let disabled = status == button::Status::Disabled;
            button::Style {
                background: Some(Background::Color(background)),
                text_color: if disabled {
                    with_alpha(self.text, 0.4)
                } else {
                    self.text
                },
                border: border(edge, 1.0, 8.0),
                shadow: Shadow::default(),
                snap: false,
            }
        }
    }

    /// Resting surface of a bordered list row that is not itself a button, matching the idle look
    /// of [`Palette::list_row`].
    pub fn list_surface(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: Some(Background::Color(with_alpha(self.base, alpha::LIST_FILL))),
            border: border(self.border, 1.0, 8.0),
            shadow: Shadow::default(),
            snap: false,
        }
    }

    /// Outer frame of a table: one thin border around header and body.
    pub fn table_frame(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: None,
            border: border(self.border, 1.0, 8.0),
            shadow: Shadow::default(),
            snap: false,
        }
    }

    /// Fill of odd table rows.
    pub fn table_stripe(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            background: Some(Background::Color(with_alpha(
                self.raised,
                alpha::TABLE_STRIPE,
            ))),
            ..Default::default()
        }
    }

    /// Table header background, stronger than the stripe.
    pub fn table_header(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            background: Some(Background::Color(lerp_color(
                self.raised,
                self.text,
                alpha::TABLE_HEADER_MIX,
            ))),
            ..Default::default()
        }
    }

    /// One-pixel rule that separates a pager footer from the table or list above it.
    pub fn pager_divider(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            background: Some(Background::Color(self.border)),
            ..Default::default()
        }
    }

    /// Borderless secondary-text button that lights up on hover (modal close, disclosure header).
    pub fn text_hover_button(self) -> impl Fn(&Theme, button::Status) -> button::Style {
        move |_, status| {
            let lit = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: None,
                text_color: match status {
                    _ if lit => self.text,
                    button::Status::Disabled => with_alpha(self.text_secondary, 0.4),
                    _ => self.text_secondary,
                },
                border: Border::default(),
                shadow: Shadow::default(),
                snap: false,
            }
        }
    }

    pub fn sidebar(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: Some(Background::Color(self.raised)),
            border: border(with_alpha(self.border, self.border.a * 0.55), 1.0, 0.0),
            ..Default::default()
        }
    }

    /// Rounded, slightly translucent backdrop for borderless windows.
    pub fn shell(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: Some(Background::Color(with_alpha(self.base, 0.94))),
            border: border(self.border_strong, 1.0, 14.0),
            shadow: Shadow::default(),
            snap: false,
        }
    }

    pub fn modal(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: Some(Background::Color(self.panel)),
            border: border(self.danger, 1.5, 10.0),
            shadow: glow(self.danger, 0.35),
            snap: false,
        }
    }

    pub fn scrim(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            background: Some(Background::Color(with_alpha(self.base, 0.78))),
            border: Border {
                radius: Radius::default()
                    .bottom_left(self.scrim_radius)
                    .bottom_right(self.scrim_radius),
                ..Border::default()
            },
            ..Default::default()
        }
    }

    pub fn tooltip(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: Some(Background::Color(self.panel)),
            border: border(self.border_strong, 1.0, 6.0),
            shadow: glow(self.glow, 0.2),
            snap: false,
        }
    }

    /// Flat filled block, used for indicators and swatches.
    pub fn fill(self, color: Color, radius: f32) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            background: Some(Background::Color(color)),
            border: border(Color::TRANSPARENT, 0.0, radius),
            shadow: glow(color, 0.35),
            ..Default::default()
        }
    }

    /// Outline drawn around a keyboard-focused control.
    pub fn focus_ring(self, radius: f32) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            border: border(self.focus_ring, 2.0, radius),
            shadow: glow_shadow_with(
                self.focus_ring,
                0.45,
                16.0,
                glow_intensity().max(FOCUS_MIN_INTENSITY),
            ),
            ..Default::default()
        }
    }

    pub fn button(self, kind: ButtonKind) -> impl Fn(&Theme, button::Status) -> button::Style {
        move |_, status| {
            if kind == ButtonKind::Text {
                return self.text_button(status);
            }
            let (base, fg, edge) = match kind {
                ButtonKind::Primary => (self.accent, self.text_inverse, self.accent),
                ButtonKind::Ghost | ButtonKind::Text => (
                    self.control(),
                    self.text,
                    with_alpha(self.accent, alpha::CONTROL_EDGE),
                ),
                ButtonKind::Danger => (with_alpha(self.danger, 0.12), self.danger, self.danger),
            };
            let (bg, edge, shadow) = match status {
                button::Status::Active => (base, edge, Shadow::default()),
                button::Status::Hovered => (
                    match kind {
                        ButtonKind::Primary => self.primary_hover(),
                        _ => with_alpha(edge, 0.2),
                    },
                    edge,
                    glow(edge, 0.4),
                ),
                button::Status::Pressed => (with_alpha(edge, 0.45), edge, Shadow::default()),
                button::Status::Disabled => (
                    with_alpha(base, 0.3),
                    with_alpha(edge, 0.25),
                    Shadow::default(),
                ),
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: if status == button::Status::Disabled && kind == ButtonKind::Primary {
                    // A selected choice that cannot be changed right now still has to be read.
                    self.text
                } else if status == button::Status::Disabled {
                    with_alpha(fg, 0.4)
                } else if kind == ButtonKind::Primary && status == button::Status::Hovered {
                    self.text_inverse
                } else {
                    fg
                },
                border: border(edge, 1.0, 8.0),
                shadow,
                snap: false,
            }
        }
    }

    /// Hover fill for accent-filled controls: the accent brightened toward the text colour so the
    /// hue stays the theme's own.
    fn primary_hover(self) -> Color {
        lerp_color(self.accent, self.text, 0.2)
    }

    fn text_button(self, status: button::Status) -> button::Style {
        button::Style {
            background: None,
            text_color: match status {
                button::Status::Hovered | button::Status::Pressed => self.accent,
                button::Status::Active => self.text,
                button::Status::Disabled => with_alpha(self.text, 0.4),
            },
            border: Border::default(),
            shadow: Shadow::default(),
            snap: false,
        }
    }

    /// Colour swatch button, ringed and glowing when active.
    pub fn swatch(
        self,
        color: Color,
        active: bool,
    ) -> impl Fn(&Theme, button::Status) -> button::Style {
        move |_, status| {
            let hovered = status == button::Status::Hovered;
            let strength = if active {
                0.55
            } else if hovered {
                0.35
            } else {
                0.0
            };
            button::Style {
                background: Some(Background::Color(color)),
                text_color: self.text_inverse,
                border: border(
                    if active {
                        self.text
                    } else {
                        with_alpha(color, 0.0)
                    },
                    2.0,
                    6.0,
                ),
                shadow: glow(color, strength),
                snap: false,
            }
        }
    }

    /// Highlight block that slides behind the selected nav or tab entry.
    pub fn selection(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            background: Some(Background::Color(with_alpha(self.accent, 0.16))),
            border: border(with_alpha(self.accent, 0.85), 1.0, 8.0),
            shadow: glow(self.accent, 0.3),
            ..Default::default()
        }
    }

    /// Nav/tab entry text button; the hover tint comes from the button status.
    pub fn nav_item(self) -> impl Fn(&Theme, button::Status) -> button::Style {
        move |_, status| {
            let amount = if matches!(status, button::Status::Hovered | button::Status::Pressed) {
                1.0
            } else {
                0.0
            };
            button::Style {
                background: Some(Background::Color(with_alpha(self.accent, 0.12 * amount))),
                text_color: self.text,
                border: border(with_alpha(self.accent, 0.5 * amount), 1.0, 8.0),
                shadow: Shadow::default(),
                snap: false,
            }
        }
    }

    pub fn text_input(self) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
        move |_, status| {
            let edge = match status {
                text_input::Status::Active => with_alpha(self.accent, alpha::CONTROL_EDGE),
                text_input::Status::Hovered => self.accent,
                text_input::Status::Focused { .. } => self.focus_ring,
                text_input::Status::Disabled => with_alpha(self.text_secondary, 0.3),
            };
            // The wider edge keeps focus apart from a resting edge of a similar strength.
            let width = if matches!(status, text_input::Status::Focused { .. }) {
                2.0
            } else {
                1.0
            };
            text_input::Style {
                background: Background::Color(self.control()),
                border: border(edge, width, 6.0),
                icon: self.text_secondary,
                placeholder: with_alpha(self.text_secondary, 0.7),
                value: self.text,
                selection: with_alpha(self.accent, 0.4),
            }
        }
    }

    pub fn toggler(self) -> impl Fn(&Theme, toggler::Status) -> toggler::Style {
        move |_, status| {
            let on = matches!(
                status,
                toggler::Status::Active { is_toggled: true }
                    | toggler::Status::Hovered { is_toggled: true }
            );
            let hovered = matches!(status, toggler::Status::Hovered { .. });
            let track = if on {
                with_alpha(self.accent, 0.35)
            } else {
                self.panel
            };
            toggler::Style {
                background: Background::Color(track),
                background_border_width: 1.0,
                background_border_color: if on { self.accent } else { self.text_secondary },
                foreground: Background::Color(if on { self.accent } else { self.text_secondary }),
                foreground_border_width: 0.0,
                foreground_border_color: Color::TRANSPARENT,
                text_color: Some(self.text),
                border_radius: None,
                padding_ratio: if hovered { 0.1 } else { 0.2 },
            }
        }
    }

    pub fn slider(self) -> impl Fn(&Theme, slider::Status) -> slider::Style {
        move |_, status| {
            let radius = match status {
                slider::Status::Active => 7.0,
                slider::Status::Hovered => 9.0,
                slider::Status::Dragged => 10.0,
            };
            slider::Style {
                rail: slider::Rail {
                    backgrounds: (
                        Background::Color(self.accent),
                        Background::Color(with_alpha(self.text_secondary, 0.35)),
                    ),
                    width: 4.0,
                    border: border(Color::TRANSPARENT, 0.0, 2.0),
                },
                handle: slider::Handle {
                    shape: slider::HandleShape::Circle { radius },
                    background: Background::Color(self.text),
                    border_width: 2.0,
                    border_color: self.accent,
                },
            }
        }
    }

    /// Accent wash for a 0-100 level in a heat band; zero is clear.
    pub fn heat_band(self, pct: f32) -> Color {
        let t = if pct.is_finite() {
            (pct / 100.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        if t <= 0.0 {
            return Color::TRANSPARENT;
        }
        with_alpha(
            self.accent,
            alpha::HEAT_BAND_MIN + (alpha::HEAT_BAND_MAX - alpha::HEAT_BAND_MIN) * t,
        )
    }

    /// Slider that shows only a thin vertical cursor, for layering over a chart.
    pub fn scrubber_slider(self) -> impl Fn(&Theme, slider::Status) -> slider::Style {
        move |_, status| {
            let width = match status {
                slider::Status::Active => 3,
                slider::Status::Hovered | slider::Status::Dragged => 4,
            };
            slider::Style {
                rail: slider::Rail {
                    backgrounds: (
                        Background::Color(Color::TRANSPARENT),
                        Background::Color(Color::TRANSPARENT),
                    ),
                    width: 4.0,
                    border: border(Color::TRANSPARENT, 0.0, 0.0),
                },
                handle: slider::Handle {
                    shape: slider::HandleShape::Rectangle {
                        width,
                        border_radius: 1.5.into(),
                    },
                    background: Background::Color(self.text),
                    border_width: 0.0,
                    border_color: Color::TRANSPARENT,
                },
            }
        }
    }

    pub fn progress(self, color: Color) -> impl Fn(&Theme) -> progress_bar::Style {
        move |_| progress_bar::Style {
            background: Background::Color(with_alpha(self.text_secondary, 0.2)),
            bar: Background::Color(color),
            border: border(Color::TRANSPARENT, 0.0, 3.0),
        }
    }

    pub fn pick_list(self) -> impl Fn(&Theme, pick_list::Status) -> pick_list::Style {
        move |_, status| {
            let edge = match status {
                pick_list::Status::Active => with_alpha(self.accent, alpha::CONTROL_EDGE),
                _ => self.accent,
            };
            pick_list::Style {
                text_color: self.text,
                placeholder_color: self.text_secondary,
                handle_color: self.accent,
                background: Background::Color(self.control()),
                border: border(edge, 1.0, 6.0),
            }
        }
    }

    pub fn menu(self) -> impl Fn(&Theme) -> overlay::menu::Style {
        move |_| overlay::menu::Style {
            background: Background::Color(self.panel),
            border: border(self.accent, 1.0, 6.0),
            text_color: self.text,
            selected_text_color: self.text_inverse,
            selected_background: Background::Color(self.accent),
            shadow: glow(self.accent, 0.3),
        }
    }

    pub fn scrollable(self) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
        move |_, status| {
            let (hovered, dragged) = match status {
                scrollable::Status::Active { .. } => (false, false),
                scrollable::Status::Hovered { .. } => (true, false),
                scrollable::Status::Dragged { .. } => (true, true),
            };
            let thumb = if dragged {
                self.accent
            } else if hovered {
                with_alpha(self.accent, 0.7)
            } else {
                with_alpha(self.text_secondary, 0.4)
            };
            let rail = scrollable::Rail {
                background: Some(Background::Color(with_alpha(
                    self.control(),
                    self.control_alpha * 0.4,
                ))),
                border: border(Color::TRANSPARENT, 0.0, 4.0),
                scroller: scrollable::Scroller {
                    background: Background::Color(thumb),
                    border: border(Color::TRANSPARENT, 0.0, 4.0),
                },
            };
            scrollable::Style {
                container: container::Style::default(),
                vertical_rail: rail,
                horizontal_rail: rail,
                gap: None,
                auto_scroll: scrollable::AutoScroll {
                    background: Background::Color(self.panel),
                    border: border(self.border_strong, 1.0, 12.0),
                    shadow: Shadow::default(),
                    icon: self.text,
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::glass::{composite, contrast_ratio};
    use crate::theme::registry::ThemeRegistry;

    const TEXT_MIN: f32 = 4.5;
    const EDGE_MIN: f32 = 3.0;

    fn builtin() -> Vec<(String, Palette)> {
        ThemeRegistry::builtin()
            .all()
            .map(|spec| (spec.id.clone(), spec.palette))
            .collect()
    }

    fn surfaces(p: Palette) -> [Color; 3] {
        [p.base, p.raised, p.panel]
    }

    fn fill_of(background: Option<Background>) -> Color {
        match background {
            Some(Background::Color(color)) => color,
            other => panic!("flat fill expected, not {other:?}"),
        }
    }

    #[test]
    fn text_reads_on_every_surface_of_every_theme() {
        for (id, p) in builtin() {
            for surface in surfaces(p) {
                for color in [p.text, p.text_secondary, p.text_muted] {
                    let ratio = contrast_ratio(color, surface);
                    assert!(ratio >= TEXT_MIN, "{id}: {ratio}");
                }
            }
        }
    }

    #[test]
    fn control_edges_stand_out_in_every_theme() {
        let theme = Theme::Dark;
        for (id, p) in builtin() {
            let ghost = p.button(ButtonKind::Ghost)(&theme, button::Status::Active);
            let field = p.text_input()(&theme, text_input::Status::Active);
            let list = p.pick_list()(&theme, pick_list::Status::Active);
            let edges = [
                ("button", ghost.border.color),
                ("text field", field.border.color),
                ("dropdown", list.border.color),
            ];
            for surface in surfaces(p) {
                let fill = composite(p.control(), surface);
                for (name, edge) in edges {
                    let drawn = composite(edge, fill);
                    for beside in [surface, fill] {
                        let ratio = contrast_ratio(drawn, beside);
                        assert!(ratio >= EDGE_MIN, "{id} {name}: {ratio}");
                    }
                }
            }
            let focused = p.text_input()(&theme, text_input::Status::Focused { is_hovered: false });
            assert!(focused.border.width > field.border.width, "{id}");
            assert_ne!(focused.border.color, field.border.color, "{id}");
        }
    }

    #[test]
    fn the_selected_choice_reads_and_stands_out_in_every_theme() {
        let theme = Theme::Dark;
        for (id, p) in builtin() {
            let style = |status| p.button(ButtonKind::Primary)(&theme, status);
            for surface in surfaces(p) {
                for status in [
                    button::Status::Active,
                    button::Status::Hovered,
                    button::Status::Disabled,
                ] {
                    let drawn = style(status);
                    let fill = composite(fill_of(drawn.background), surface);
                    let ratio = contrast_ratio(composite(drawn.text_color, fill), fill);
                    assert!(ratio >= TEXT_MIN, "{id} {status:?} text: {ratio}");
                }
                let edge = composite(style(button::Status::Active).border.color, surface);
                let ratio = contrast_ratio(edge, surface);
                assert!(ratio >= EDGE_MIN, "{id} edge: {ratio}");
            }
        }
    }

    #[test]
    fn glow_is_dropped_on_software_renderer_only() {
        let c = Color::from_rgb(0.2, 0.8, 0.9);
        let soft = glow_shadow_for(Backend::TinySkia, c, 0.5, 16.0);
        assert_eq!(soft, Shadow::default());
        let gpu = glow_shadow_for(Backend::Wgpu { low_power: false }, c, 0.5, 16.0);
        assert!((gpu.blur_radius - 16.0 * GLOW_BLUR_SCALE).abs() < 1e-6);
        assert!((gpu.color.a - 0.5 * GLOW_ALPHA_SCALE).abs() < 1e-6);
    }

    #[test]
    fn intensity_is_clamped_and_scales_alpha() {
        set_glow_intensity(9.0);
        assert_eq!(glow_intensity(), MAX_INTENSITY);
        set_glow_intensity(f32::NAN);
        assert_eq!(glow_intensity(), 1.0);
        set_glow_intensity(1.0);
    }

    #[test]
    fn focus_ring_keeps_a_minimum_at_zero_strength() {
        let c = Color::from_rgb(0.2, 0.8, 0.9);
        let wgpu = Backend::Wgpu { low_power: false };
        let at = |i: f32| glow_shadow_for(wgpu, c, 0.45 * i, 16.0).color.a;
        assert_eq!(at(0.0), 0.0);
        assert!(at(FOCUS_MIN_INTENSITY) > 0.1);
        assert!(at(2.0) > at(1.0));
    }

    #[test]
    fn primary_button_text_contrasts_with_accent() {
        let p = Palette::default();
        let style = p.button(ButtonKind::Primary)(&Theme::Dark, button::Status::Active);
        assert_eq!(style.text_color, p.text_inverse);
        assert_eq!(style.background, Some(Background::Color(p.accent)));
    }

    #[test]
    fn primary_hover_is_brightened_accent_not_accent2() {
        use crate::theme::glass::contrast_ratio;
        use crate::theme::registry::ThemeRegistry;

        let registry = ThemeRegistry::builtin();
        let mut seen = 0;
        for spec in registry.all() {
            let p = spec.palette;
            let style = p.button(ButtonKind::Primary)(&Theme::Dark, button::Status::Hovered);
            let Some(Background::Color(bg)) = style.background else {
                panic!("{}: hover has no colour background", spec.id);
            };
            assert_ne!(bg, p.accent2, "{}: hover uses accent2", spec.id);
            assert_eq!(bg, lerp_color(p.accent, p.text, 0.2), "{}", spec.id);
            let ratio = contrast_ratio(p.text_inverse, bg);
            assert!(ratio >= 4.5, "{}: hover contrast {ratio:.2}", spec.id);
            seen += 1;
        }
        assert!(seen >= 6);
    }

    fn bg(style: &container::Style) -> Color {
        match style.background {
            Some(Background::Color(c)) => c,
            _ => panic!("no colour background"),
        }
    }

    #[test]
    fn card_and_inset_derive_from_raised_and_base() {
        let p = Palette::default();
        assert_eq!(bg(&p.card()(&Theme::Dark)), p.raised);
        let inset = bg(&p.inset()(&Theme::Dark));
        assert_eq!(inset, with_alpha(p.base, alpha::INSET_FILL));
        let tint = bg(&p.tinted(p.danger)(&Theme::Dark));
        assert_eq!(tint, with_alpha(p.danger, alpha::TINT_FILL));
    }

    #[test]
    fn map_and_flash_alphas_are_pinned() {
        assert_eq!(alpha::ROW_FLASH, 0.3);
        assert_eq!(alpha::MAP_OCEAN, 0.05);
        assert_eq!(alpha::MAP_OUTLINE, 0.7);
        assert_eq!(alpha::MAP_ARC, 0.85);
        assert_eq!(alpha::MAP_TOOLTIP, 0.96);
        assert_eq!(alpha::MAP_MARKER, 0.85);
        assert_eq!(alpha::MAP_MARKER_EDGE, 0.9);
        assert_eq!(alpha::MAP_HOME_RING, 0.55);
    }

    #[test]
    fn row_button_states_differ() {
        let p = Palette::default();
        let t = Theme::Dark;
        let idle = p.row_button(false)(&t, button::Status::Active);
        let hover = p.row_button(false)(&t, button::Status::Hovered);
        let sel = p.row_button(true)(&t, button::Status::Active);
        assert_ne!(idle.background, sel.background);
        assert_ne!(idle.background, hover.background);
        assert_ne!(idle.border.color, sel.border.color);
    }

    #[test]
    fn list_row_states_differ() {
        let p = Palette::default();
        let t = Theme::Dark;
        let idle = p.list_row(false)(&t, button::Status::Active);
        let hover = p.list_row(false)(&t, button::Status::Hovered);
        let sel = p.list_row(true)(&t, button::Status::Active);
        assert_ne!(idle.background, hover.background);
        assert_ne!(idle.background, sel.background);
        assert_ne!(hover.background, sel.background);
        assert_ne!(idle.border.color, hover.border.color);
        assert_ne!(idle.border.color, sel.border.color);
        assert!(idle.border.color.a > 0.0 && idle.border.width > 0.0);
        let surface = p.list_surface()(&t);
        assert_eq!(surface.background, idle.background);
        assert_eq!(surface.border.color, idle.border.color);
    }

    #[test]
    fn table_stripe_and_header_differ_from_base_selection_and_hover() {
        use crate::theme::registry::ThemeRegistry;

        let registry = ThemeRegistry::builtin();
        let t = Theme::Dark;
        let mut seen = 0;
        for spec in registry.all() {
            let p = spec.palette;
            let stripe = bg(&p.table_stripe()(&t));
            let header = bg(&p.table_header()(&t));
            let selected = bg(&p.selection()(&t));
            let hover = match p.list_row(false)(&t, button::Status::Hovered).background {
                Some(Background::Color(c)) => c,
                _ => panic!("{}: hover has no colour background", spec.id),
            };
            let fills = [p.base, stripe, header, selected, hover];
            for (i, a) in fills.iter().enumerate() {
                for b in &fills[i + 1..] {
                    assert_ne!(a, b, "{}: table fills collide", spec.id);
                }
            }
            let frame = p.table_frame()(&t).border;
            assert!(frame.color.a > 0.0 && frame.width > 0.0, "{}", spec.id);
            seen += 1;
        }
        assert!(seen >= 6);
    }

    #[test]
    fn nav_item_tints_on_hover() {
        let p = Palette::default();
        let idle = p.nav_item()(&Theme::Dark, button::Status::Active);
        let hover = p.nav_item()(&Theme::Dark, button::Status::Hovered);
        assert_ne!(idle.background, hover.background);
        assert_ne!(idle.border.color, hover.border.color);
    }

    #[test]
    fn text_hover_button_lights_on_hover() {
        let p = Palette::default();
        let idle = p.text_hover_button()(&Theme::Dark, button::Status::Active);
        let hover = p.text_hover_button()(&Theme::Dark, button::Status::Hovered);
        assert_ne!(idle.text_color, hover.text_color);
    }

    #[test]
    fn focused_input_uses_the_focus_ring() {
        let p = Palette::default();
        let style = p.text_input()(
            &Theme::Dark,
            text_input::Status::Focused { is_hovered: false },
        );
        assert_eq!(style.border.color, p.focus_ring);
    }
}
