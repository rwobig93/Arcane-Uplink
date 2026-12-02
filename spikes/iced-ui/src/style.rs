//! Style closures derived from a [`NeonPalette`]. Each returns an owned closure so a view can
//! pass the palette's current (possibly mid-transition) value straight to a widget.

use iced::widget::{button, container, pick_list, progress_bar, slider, text_input, toggler};
use iced::{overlay, Background, Border, Color, Shadow, Theme, Vector};

use crate::palette::{with_alpha, NeonPalette};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Ghost,
    Danger,
}

fn border(color: Color, width: f32, radius: f32) -> Border {
    Border {
        color,
        width,
        radius: radius.into(),
    }
}

fn glow(color: Color, strength: f32) -> Shadow {
    Shadow {
        color: with_alpha(color, strength),
        offset: Vector::ZERO,
        blur_radius: 16.0,
    }
}

impl NeonPalette {
    pub fn panel(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: Some(Background::Color(self.raised)),
            border: border(with_alpha(self.accent, 0.45), 1.0, 10.0),
            shadow: glow(self.accent, 0.14),
            snap: false,
        }
    }

    pub fn sidebar(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: Some(Background::Color(self.raised)),
            border: border(with_alpha(self.accent, 0.25), 1.0, 0.0),
            ..Default::default()
        }
    }

    /// Rounded, slightly translucent backdrop for the borderless widget window.
    pub fn shell(self) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            text_color: Some(self.text),
            background: Some(Background::Color(with_alpha(self.base, 0.94))),
            border: border(with_alpha(self.accent, 0.7), 1.0, 14.0),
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
            ..Default::default()
        }
    }

    /// Flat filled block, used for the sliding nav indicator and swatches.
    pub fn fill(self, color: Color, radius: f32) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            background: Some(Background::Color(color)),
            border: border(Color::TRANSPARENT, 0.0, radius),
            shadow: glow(color, 0.5),
            ..Default::default()
        }
    }

    pub fn button(self, kind: ButtonKind) -> impl Fn(&Theme, button::Status) -> button::Style {
        move |_, status| {
            let (base, fg, edge) = match kind {
                ButtonKind::Primary => (self.accent, self.base, self.accent),
                ButtonKind::Ghost => (Color::TRANSPARENT, self.text, with_alpha(self.accent, 0.5)),
                ButtonKind::Danger => (with_alpha(self.danger, 0.12), self.danger, self.danger),
            };
            let (bg, edge, shadow) = match status {
                button::Status::Active => (base, edge, Shadow::default()),
                button::Status::Hovered => (
                    match kind {
                        ButtonKind::Primary => self.accent2,
                        _ => with_alpha(edge, 0.2),
                    },
                    edge,
                    glow(edge, 0.55),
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
                text_color: if status == button::Status::Disabled {
                    with_alpha(fg, 0.4)
                } else if kind == ButtonKind::Primary && status == button::Status::Hovered {
                    self.base
                } else {
                    fg
                },
                border: border(edge, 1.0, 8.0),
                shadow,
                snap: false,
            }
        }
    }

    /// Theme switcher swatch: filled with the preset colour, ringed when active.
    pub fn swatch(
        self,
        color: Color,
        active: bool,
    ) -> impl Fn(&Theme, button::Status) -> button::Style {
        move |_, status| {
            let hovered = status == button::Status::Hovered;
            button::Style {
                background: Some(Background::Color(color)),
                text_color: self.base,
                border: border(
                    if active {
                        self.text
                    } else {
                        with_alpha(color, 0.0)
                    },
                    2.0,
                    6.0,
                ),
                shadow: glow(
                    color,
                    if active {
                        0.8
                    } else if hovered {
                        0.5
                    } else {
                        0.0
                    },
                ),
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

    /// Sidebar/tab entry text button; the highlight itself is drawn by the animated indicator.
    pub fn nav_item(self, hover: f32) -> impl Fn(&Theme, button::Status) -> button::Style {
        move |_, _| button::Style {
            background: Some(Background::Color(with_alpha(self.accent, 0.12 * hover))),
            text_color: self.text,
            border: border(with_alpha(self.accent, 0.5 * hover), 1.0, 8.0),
            shadow: Shadow::default(),
            snap: false,
        }
    }

    pub fn text_input(self) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
        move |_, status| {
            let edge = match status {
                text_input::Status::Active => with_alpha(self.accent, 0.4),
                text_input::Status::Hovered => with_alpha(self.accent, 0.75),
                text_input::Status::Focused { .. } => self.accent,
                text_input::Status::Disabled => with_alpha(self.text_dim, 0.3),
            };
            text_input::Style {
                background: Background::Color(self.base),
                border: border(edge, 1.0, 6.0),
                icon: self.text_dim,
                placeholder: with_alpha(self.text_dim, 0.7),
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
                background_border_color: if on { self.accent } else { self.text_dim },
                foreground: Background::Color(if on { self.accent } else { self.text_dim }),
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
                        Background::Color(with_alpha(self.text_dim, 0.35)),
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

    pub fn progress(self, color: Color) -> impl Fn(&Theme) -> progress_bar::Style {
        move |_| progress_bar::Style {
            background: Background::Color(with_alpha(self.text_dim, 0.2)),
            bar: Background::Color(color),
            border: border(Color::TRANSPARENT, 0.0, 3.0),
        }
    }

    pub fn pick_list(self) -> impl Fn(&Theme, pick_list::Status) -> pick_list::Style {
        move |_, status| {
            let edge = match status {
                pick_list::Status::Active => with_alpha(self.accent, 0.4),
                _ => self.accent,
            };
            pick_list::Style {
                text_color: self.text,
                placeholder_color: self.text_dim,
                handle_color: self.accent,
                background: Background::Color(self.base),
                border: border(edge, 1.0, 6.0),
            }
        }
    }

    pub fn menu(self) -> impl Fn(&Theme) -> overlay::menu::Style {
        move |_| overlay::menu::Style {
            background: Background::Color(self.panel),
            border: border(self.accent, 1.0, 6.0),
            text_color: self.text,
            selected_text_color: self.base,
            selected_background: Background::Color(self.accent),
            shadow: glow(self.accent, 0.3),
        }
    }
}
