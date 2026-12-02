//! Editable palette roles and the groups the editor lists them under.

use iced::Color;

use crate::theme::Palette;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Base,
    Raised,
    Panel,
    Border,
    BorderStrong,
    Text,
    TextSecondary,
    TextMuted,
    TextInverse,
    Accent,
    Accent2,
    Success,
    Warning,
    Danger,
    Info,
    Glow,
    Glow2,
    FocusRing,
}

impl Role {
    /// Key of the role inside a theme file's `palette` object.
    pub fn key(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Raised => "raised",
            Self::Panel => "panel",
            Self::Border => "border",
            Self::BorderStrong => "border_strong",
            Self::Text => "text",
            Self::TextSecondary => "text_secondary",
            Self::TextMuted => "text_muted",
            Self::TextInverse => "text_inverse",
            Self::Accent => "accent",
            Self::Accent2 => "accent2",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Danger => "danger",
            Self::Info => "info",
            Self::Glow => "glow",
            Self::Glow2 => "glow2",
            Self::FocusRing => "focus_ring",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Base => "Base",
            Self::Raised => "Raised",
            Self::Panel => "Panel",
            Self::Border => "Border",
            Self::BorderStrong => "Strong border",
            Self::Text => "Text",
            Self::TextSecondary => "Secondary text",
            Self::TextMuted => "Dimmed text",
            Self::TextInverse => "Text on accent",
            Self::Accent => "Accent",
            Self::Accent2 => "Second accent",
            Self::Success => "Success",
            Self::Warning => "Warning",
            Self::Danger => "Danger",
            Self::Info => "Info",
            Self::Glow => "Glow",
            Self::Glow2 => "Second glow",
            Self::FocusRing => "Keyboard focus outline",
        }
    }

    pub fn get(self, palette: &Palette) -> Color {
        match self {
            Self::Base => palette.base,
            Self::Raised => palette.raised,
            Self::Panel => palette.panel,
            Self::Border => palette.border,
            Self::BorderStrong => palette.border_strong,
            Self::Text => palette.text,
            Self::TextSecondary => palette.text_secondary,
            Self::TextMuted => palette.text_muted,
            Self::TextInverse => palette.text_inverse,
            Self::Accent => palette.accent,
            Self::Accent2 => palette.accent2,
            Self::Success => palette.success,
            Self::Warning => palette.warning,
            Self::Danger => palette.danger,
            Self::Info => palette.info,
            Self::Glow => palette.glow,
            Self::Glow2 => palette.glow2,
            Self::FocusRing => palette.focus_ring,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleGroup {
    pub label: &'static str,
    pub roles: &'static [Role],
}

pub const GROUPS: &[RoleGroup] = &[
    RoleGroup {
        label: "Background",
        roles: &[Role::Base, Role::Raised, Role::Panel],
    },
    RoleGroup {
        label: "Border",
        roles: &[Role::Border, Role::BorderStrong],
    },
    RoleGroup {
        label: "Text",
        roles: &[
            Role::Text,
            Role::TextSecondary,
            Role::TextMuted,
            Role::TextInverse,
        ],
    },
    RoleGroup {
        label: "Accent",
        roles: &[Role::Accent, Role::Accent2],
    },
    RoleGroup {
        label: "Status",
        roles: &[Role::Success, Role::Warning, Role::Danger, Role::Info],
    },
    RoleGroup {
        label: "Glow",
        roles: &[Role::Glow, Role::Glow2],
    },
    RoleGroup {
        label: "Focus",
        roles: &[Role::FocusRing],
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::color::to_hex;

    #[test]
    fn every_role_key_is_a_palette_field() {
        let palette = Palette::default();
        let value = serde_json::to_value(palette).unwrap();
        let object = value.as_object().unwrap();
        let roles: Vec<Role> = GROUPS
            .iter()
            .flat_map(|g| g.roles.iter().copied())
            .collect();
        assert_eq!(roles.len(), object.len());
        for role in roles {
            let hex = object[role.key()].as_str().unwrap();
            assert_eq!(hex, to_hex(role.get(&palette)));
        }
    }
}
