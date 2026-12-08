//! The Hacker, Tron, Bubblegum and Haze builtins resolve, read well on black and name real scenes.

use uplink_app::effects::SceneRegistry;
use uplink_app::theme::{Palette, ThemeRegistry};

const THEMES: [(&str, &str); 5] = [
    ("dragonfire", "embers"),
    ("hacker", "code_rain"),
    ("tron", "grid"),
    ("bubblegum", "bubbles"),
    ("haze", "bokeh"),
];

fn luminance(c: iced::Color) -> f32 {
    let lin = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

fn contrast(a: iced::Color, b: iced::Color) -> f32 {
    let (hi, lo) = {
        let (la, lb) = (luminance(a), luminance(b));
        if la > lb {
            (la, lb)
        } else {
            (lb, la)
        }
    };
    (hi + 0.05) / (lo + 0.05)
}

fn palette(id: &str) -> Palette {
    ThemeRegistry::builtin().get(id).palette
}

#[test]
fn themes_resolve_to_their_own_palette_and_scene() {
    let registry = ThemeRegistry::builtin();
    let scenes = SceneRegistry::builtin();
    let glass = registry.get("glass").palette;
    for (id, scene) in THEMES {
        let spec = registry.get(id);
        assert_eq!(spec.id, id);
        assert_ne!(spec.palette, glass, "{id} still inherits glass colours");
        assert_eq!(spec.effects.scene.0, scene);
        assert!(scenes.contains(scene), "{id}: scene {scene} not registered");
    }
}

#[test]
fn text_reads_on_every_surface() {
    for (id, _) in THEMES {
        let p = palette(id);
        for (name, bg) in [("base", p.base), ("raised", p.raised), ("panel", p.panel)] {
            assert!(contrast(p.text, bg) >= 7.0, "{id} text on {name}");
            assert!(
                contrast(p.text_secondary, bg) >= 4.5,
                "{id} secondary on {name}"
            );
            assert!(contrast(p.text_muted, bg) >= 4.5, "{id} muted on {name}");
            assert!(contrast(p.accent, bg) >= 4.5, "{id} accent on {name}");
        }
        assert!(contrast(p.text_inverse, p.accent) >= 4.5, "{id} inverse");
    }
}

#[test]
fn backgrounds_are_deep_black() {
    for (id, _) in THEMES {
        let p = palette(id);
        for bg in [p.base, p.raised, p.panel] {
            assert!(luminance(bg) < 0.02, "{id} background too light");
        }
    }
}
