//! General preferences: motion and effects, and the time zone, applied live.

use std::fmt;
use std::sync::OnceLock;

use iced::widget::{column, pick_list};
use iced::Element;

use super::form::{choices, hint, panel, setting_row};
use crate::config::{EffectsTier, ReducedMotion};
use crate::format::time::{ClockStyle, TimeZoneSetting};
use crate::shell::ctx::{AppCtx, ViewCtx};

/// One entry of the time zone list; `id` is `None` for the system zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneChoice {
    id: Option<String>,
    label: String,
}

impl fmt::Display for ZoneChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

/// "System default" first, then every IANA zone; built once because the list is long.
fn zone_choices() -> &'static [ZoneChoice] {
    static CHOICES: OnceLock<Vec<ZoneChoice>> = OnceLock::new();
    CHOICES.get_or_init(|| {
        let system = ZoneChoice {
            id: None,
            label: format!("System default ({})", TimeZoneSetting::system_id()),
        };
        let zones = TimeZoneSetting::available()
            .into_iter()
            .map(|id| ZoneChoice {
                label: id.clone(),
                id: Some(id),
            });
        std::iter::once(system).chain(zones).collect()
    })
}

#[derive(Debug, Clone)]
pub enum Message {
    ReducedMotion(ReducedMotion),
    EffectsTier(EffectsTier),
    TimeZone(Option<String>),
    ClockStyle(ClockStyle),
}

pub fn update(message: Message, ctx: &mut AppCtx) {
    match message {
        Message::ReducedMotion(value) => ctx.update_config(|c| c.reduced_motion = value),
        Message::EffectsTier(value) => ctx.update_config(|c| c.effects_tier = value),
        Message::TimeZone(id) => match TimeZoneSetting::apply(id.as_deref()) {
            Ok(()) => ctx.update_config(|c| c.time_zone = id),
            Err(error) => tracing::warn!("{error}"),
        },
        Message::ClockStyle(style) => {
            ClockStyle::apply(style);
            ctx.update_config(|c| c.time_format = style);
        }
    }
}

pub fn view<'a>(ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let motion = choices(
        &[
            (ReducedMotion::Auto, "Match system"),
            (ReducedMotion::Reduce, "Off"),
            (ReducedMotion::Full, "On"),
        ],
        ctx.config.reduced_motion,
        Message::ReducedMotion,
        p,
    );
    let effects = choices(
        &[
            (EffectsTier::Auto, "Automatic"),
            (EffectsTier::Off, "Off"),
            (EffectsTier::Low, "Low"),
            (EffectsTier::High, "High"),
        ],
        ctx.config.effects_tier,
        Message::EffectsTier,
        p,
    );
    let motion_panel = panel(
        "Motion and effects",
        column![
            setting_row(
                "Animations",
                "Match system follows your operating system's reduce-motion setting. Off replaces animations with instant changes.",
                motion,
                p,
            ),
            setting_row(
                "Background effects",
                "Animated backgrounds such as rain or grids. Automatic picks a level that suits your graphics hardware. Lower it if the app feels slow.",
                effects,
                p,
            ),
        ]
        .spacing(16),
        p,
    );
    let clock = choices(
        &[(ClockStyle::H24, "24-hour"), (ClockStyle::H12, "12-hour")],
        ctx.config.time_format,
        Message::ClockStyle,
        p,
    );
    let zones = zone_choices();
    let selected = zones.iter().find(|c| c.id == ctx.config.time_zone).cloned();
    let picker = pick_list(zones, selected, |c: ZoneChoice| Message::TimeZone(c.id))
        .text_size(13)
        .padding([6, 10])
        .style(p.pick_list())
        .menu_style(p.menu());
    let zone_panel = panel(
        "Time zone",
        column![
            picker,
            setting_row("Clock", "Show times as 14:05 or 2:05 PM.", clock, p),
            hint(
                "Every time in the app is shown in this zone and clock. Exports stay in UTC. Quiet hours keep using this computer's own time zone.",
                p,
            ),
        ]
        .spacing(8),
        p,
    );
    column![motion_panel, zone_panel].spacing(16).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::settings::testing::ctx;

    #[test]
    fn reduced_motion_writes_its_field() {
        let (_rt, mut ctx) = ctx();
        update(Message::ReducedMotion(ReducedMotion::Reduce), &mut ctx);
        assert_eq!(ctx.ui.reduced_motion, ReducedMotion::Reduce);
        assert_eq!(ctx.config.get().reduced_motion, ReducedMotion::Reduce);
    }

    #[test]
    fn time_zone_writes_its_field_and_applies_it() {
        let (_rt, mut ctx) = ctx();
        update(Message::TimeZone(Some("Europe/Berlin".into())), &mut ctx);
        assert_eq!(ctx.ui.time_zone.as_deref(), Some("Europe/Berlin"));
        assert_eq!(crate::format::time::LocalOffset::label(), "Europe/Berlin");
        update(Message::TimeZone(None), &mut ctx);
        assert_eq!(ctx.ui.time_zone, None);
        assert_eq!(crate::format::time::LocalOffset::label(), "System");
    }

    #[test]
    fn unknown_time_zone_leaves_config_unchanged() {
        let (_rt, mut ctx) = ctx();
        update(
            Message::TimeZone(Some("Mars/Olympus_Mons".into())),
            &mut ctx,
        );
        assert_eq!(ctx.ui.time_zone, None);
    }

    #[test]
    fn clock_style_writes_its_field_and_applies_it() {
        let (_rt, mut ctx) = ctx();
        update(Message::ClockStyle(ClockStyle::H12), &mut ctx);
        assert_eq!(ctx.ui.time_format, ClockStyle::H12);
        assert_eq!(ClockStyle::current(), ClockStyle::H12);
    }

    #[test]
    fn effects_tier_writes_its_field() {
        let (_rt, mut ctx) = ctx();
        update(Message::EffectsTier(EffectsTier::High), &mut ctx);
        assert_eq!(ctx.ui.effects_tier, EffectsTier::High);
    }
}
