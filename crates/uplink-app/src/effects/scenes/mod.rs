//! Builtin theme scenes. Each file owns one scene; the ids registered here
//! must match `theme::spec::KNOWN_SCENES`.

pub mod aurora;
pub mod bokeh;
pub mod bubbles;
pub mod code_rain;
pub mod embers;
pub mod grid;
pub mod rune_glyphs;
pub mod runes;

use super::scene::SceneRegistry;

pub fn register_builtin(registry: &mut SceneRegistry) {
    registry.register_default::<aurora::Aurora>();
    registry.register_default::<bokeh::Bokeh>();
    registry.register_default::<code_rain::CodeRain>();
    registry.register_default::<grid::Grid>();
    registry.register_default::<bubbles::Bubbles>();
    registry.register_default::<runes::Runes>();
    registry.register_default::<embers::Embers>();
}
