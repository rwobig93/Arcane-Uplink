//! General tab: motion and effects preferences, applied live.

use iced::widget::column;
use iced::Element;

use super::form::{choices, panel, setting_row};
use crate::config::{EffectsTier, ReducedMotion};
use crate::shell::ctx::{AppCtx, ViewCtx};

#[derive(Debug, Clone)]
pub enum Message {
    ReducedMotion(ReducedMotion),
    EffectsTier(EffectsTier),
}

pub fn update(message: Message, ctx: &mut AppCtx) {
    match message {
        Message::ReducedMotion(value) => ctx.update_config(|c| c.reduced_motion = value),
        Message::EffectsTier(value) => ctx.update_config(|c| c.effects_tier = value),
    }
}

pub fn view<'a>(ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let motion = choices(
        &[
            (ReducedMotion::Auto, "Auto"),
            (ReducedMotion::Reduce, "Reduce"),
            (ReducedMotion::Full, "Full"),
        ],
        ctx.config.reduced_motion,
        Message::ReducedMotion,
        p,
    );
    let effects = choices(
        &[
            (EffectsTier::Auto, "Auto"),
            (EffectsTier::Off, "Off"),
            (EffectsTier::Low, "Low"),
            (EffectsTier::High, "High"),
        ],
        ctx.config.effects_tier,
        Message::EffectsTier,
        p,
    );
    panel(
        "Display",
        column![
            setting_row(
                "Reduced motion",
                "Auto follows the operating system. Reduce replaces animations with instant changes; Full always animates.",
                motion,
                p,
            ),
            setting_row(
                "Effects",
                "Background effects such as rain or grids. Auto picks a level that suits the renderer.",
                effects,
                p,
            ),
        ]
        .spacing(16),
        p,
    )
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
    fn effects_tier_writes_its_field() {
        let (_rt, mut ctx) = ctx();
        update(Message::EffectsTier(EffectsTier::High), &mut ctx);
        assert_eq!(ctx.ui.effects_tier, EffectsTier::High);
    }
}
