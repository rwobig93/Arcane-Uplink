//! Pure models behind the Widgets page: mode choices, the display picker, the budget text,
//! new-widget requests and the tile editor's selection and ordering.

use std::fmt;

use iced::Color;
use serde_json::Value;
use uplink_host::widgets::manager::ModeInfo;
use uplink_host::widgets::{DisplayInfo, NewWidget, WidgetMode, WidgetView};
use uplink_proto::resources::ResourceSnapshot;

use crate::theme::Palette;
use crate::widgets::kind::{TilePicker, WidgetKind};
use crate::widgets::lib::budget::WidgetBudget;
use crate::widgets::lib::tiles::{
    available_tile_ids, is_network_tile_id, is_percent_tile_id, is_temperature_tile_id,
    resolve_chart_config, resolve_item_colors, resolve_tile_ids, ChartConfig, ChartScale,
    ItemColor, ItemColors, TempRange, TileGroup, TileSettings, GAUGE_DEFAULT_TILE_IDS,
};

/// Furthest a temperature bound can be stepped from zero, in degrees Celsius.
const TEMP_BOUND_LIMIT: f64 = 500.0;
use crate::widgets::window::to_min_size;

pub fn mode_label(mode: WidgetMode) -> &'static str {
    crate::copy::widget_mode_label(mode)
}

/// One option of a docked widget's display picker: the main display, or a named one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayChoice {
    /// The saved `monitor`; `None` follows whichever display is the main one.
    pub id: Option<String>,
    pub label: String,
}

impl fmt::Display for DisplayChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

impl DisplayChoice {
    const MAIN: &str = "Main display";

    /// "Main display", every connected display, and a saved display that is not connected
    /// (so the current choice stays visible).
    pub fn options(displays: &[DisplayInfo], saved: Option<&str>) -> Vec<DisplayChoice> {
        let mut options = vec![DisplayChoice {
            id: None,
            label: Self::MAIN.to_owned(),
        }];
        for display in displays {
            let size = format!("{} x {}", display.bounds.width, display.bounds.height);
            let detail = if display.primary {
                format!("{size}, main")
            } else {
                size
            };
            options.push(DisplayChoice {
                id: Some(display.id.clone()),
                label: format!("{} ({detail})", Self::name(&display.id)),
            });
        }
        if let Some(saved) = saved.filter(|id| !displays.iter().any(|d| d.id == *id)) {
            options.push(DisplayChoice {
                id: Some(saved.to_owned()),
                label: format!("{} (not connected)", Self::name(saved)),
            });
        }
        options
    }

    /// The option for a widget's saved display.
    pub fn selected(options: &[DisplayChoice], saved: Option<&str>) -> Option<DisplayChoice> {
        options
            .iter()
            .find(|option| option.id.as_deref() == saved)
            .cloned()
    }

    /// Windows names displays `\\.\DISPLAY2`, which reads as "Display 2". Other names (X11
    /// `HDMI-1`) are already readable.
    fn name(id: &str) -> String {
        id.strip_prefix(r"\\.\DISPLAY")
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .map_or_else(|| id.to_owned(), |n| format!("Display {n}"))
    }
}

/// What the mode picker offers: every mode listed, unavailable ones disabled with the
/// platform's reason, available ones optionally carrying a neutral note.
#[derive(Debug, Clone, Copy)]
pub struct ModeChoices<'a>(pub &'a [ModeInfo]);

impl ModeChoices<'_> {
    pub fn is_available(&self, mode: WidgetMode) -> bool {
        self.0
            .iter()
            .find(|info| info.mode == mode)
            .is_none_or(|info| info.available)
    }

    /// The option text: unavailable modes say so.
    pub fn option_label(&self, mode: WidgetMode) -> String {
        if self.is_available(mode) {
            mode_label(mode).to_owned()
        } else {
            format!("{} (unavailable)", mode_label(mode))
        }
    }

    /// Why an unavailable mode cannot be chosen, as "Mode: reason".
    pub fn reasons(&self) -> Vec<String> {
        self.0
            .iter()
            .filter(|info| !info.available)
            .filter_map(|info| {
                let reason = info.reason.as_ref()?;
                Some(format!("{}: {reason}", mode_label(info.mode)))
            })
            .collect()
    }

    /// Informational caveats of available modes, as "Mode: note". Never an error.
    pub fn notes(&self) -> Vec<String> {
        self.0
            .iter()
            .filter(|info| info.available)
            .filter_map(|info| {
                let note = info.note.as_ref()?;
                Some(format!("{}: {note}", mode_label(info.mode)))
            })
            .collect()
    }
}

/// The wording of the resource budget panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetText {
    pub summary: String,
    pub per_widget: String,
    /// Only once a widget is open: the shared feed starts with the first one.
    pub shared_feed: Option<String>,
}

impl BudgetText {
    pub fn new(open_widgets: usize) -> Self {
        let estimate = WidgetBudget::estimate(i64::try_from(open_widgets).unwrap_or(i64::MAX));
        let noun = if open_widgets == 1 {
            "widget"
        } else {
            "widgets"
        };
        Self {
            summary: format!(
                "{open_widgets} open {noun}: estimated up to {} MB memory and {}% of one CPU core",
                estimate.memory_mb, estimate.cpu_pct
            ),
            per_widget: format!(
                "Each additional widget is its own window, budgeted at {} MB and {}% of one \
                 core at a {}s update, separate from the main window",
                WidgetBudget::MEMORY_MB_PER_WIDGET,
                WidgetBudget::CPU_PCT_OF_ONE_CORE_PER_WIDGET,
                WidgetBudget::UPDATE_INTERVAL_MS / 1_000
            ),
            shared_feed: (open_widgets > 0).then(|| {
                "Opening the first widget also starts a shared live-data feed - a one-time \
                 cost, not repeated per widget and not included in the estimate above"
                    .to_owned()
            }),
        }
    }
}

/// The request that adds a widget of `kind` at its default size and settings.
pub fn new_widget(kind: WidgetKind, mode: WidgetMode) -> NewWidget {
    let size = kind.default_size();
    NewWidget {
        kind: kind.id().to_owned(),
        mode,
        width: f64::from(size.width),
        height: f64::from(size.height),
        min_size: Some(to_min_size(kind.min_size())),
        settings: kind.default_settings(),
    }
}

/// The list label of the widget at `index`: its custom name, else "Kind N".
pub fn widget_label(widget: &WidgetView, index: usize) -> String {
    match &widget.name {
        Some(name) => name.clone(),
        None => default_label(widget, index),
    }
}

/// The label a widget shows while it has no custom name.
pub fn default_label(widget: &WidgetView, index: usize) -> String {
    match WidgetKind::from_id(&widget.kind) {
        Some(kind) => format!("{} {}", kind.label(), index + 1),
        None => format!("Unknown type \"{}\"", widget.kind),
    }
}

/// The tile set a kind starts with and whether it also gets one I/O tile per drive.
fn tile_defaults(kind: WidgetKind) -> Option<(&'static [&'static str], bool)> {
    match kind.strip() {
        Some(spec) => Some((spec.defaults, spec.include_disks)),
        None if kind == WidgetKind::Gauges => Some((&GAUGE_DEFAULT_TILE_IDS, false)),
        None => None,
    }
}

/// One tile-based widget's tile picker: the selected order, what can still be added and the
/// chart scale. Every edit returns through [`TileEditor::settings`] in the persisted shape.
#[derive(Debug, Clone, PartialEq)]
pub struct TileEditor {
    pub picker: TilePicker,
    pub selected: Vec<String>,
    pub addable: Vec<String>,
    pub chart_scale: Option<ChartScale>,
    pub temp_range: TempRange,
    pub colors: ItemColors,
    /// Every interface a pill is offered for: the reported ones, then saved ones no longer
    /// reported so the saved choice stays visible.
    pub interfaces: Vec<String>,
    /// How many leading `interfaces` came from a live snapshot; `None` without one, when the
    /// list is only the saved choice and cannot tell which adapters exist.
    reported: Option<usize>,
    /// The interfaces the aggregate network tiles sum; `None` is every interface.
    pub network_interfaces: Option<Vec<String>>,
    /// Network graphs run from zero to the link maximum instead of scaling automatically.
    pub network_absolute: bool,
}

impl TileEditor {
    /// `None` for kinds without a tile picker, so the page shows no editor for them.
    pub fn new(
        kind: WidgetKind,
        settings: &Value,
        snapshot: Option<&ResourceSnapshot>,
    ) -> Option<Self> {
        let picker = kind.capabilities().tile_picker?;
        let (defaults, include_disks) = tile_defaults(kind)?;
        let selected = resolve_tile_ids(defaults, settings, snapshot, include_disks);
        let addable = available_tile_ids(snapshot)
            .into_iter()
            .filter(|id| !picker.percent_tiles_only || is_percent_tile_id(id))
            .filter(|id| !selected.contains(id))
            .collect();
        let config = resolve_chart_config(settings);
        let saved = TileSettings::parse(settings).and_then(|s| s.network_interfaces);
        let mut interfaces: Vec<String> = snapshot
            .map(|s| s.interfaces.iter().map(|i| i.name.clone()).collect())
            .unwrap_or_default();
        let reported = snapshot.map(|_| interfaces.len());
        for name in saved.iter().flatten() {
            if !interfaces.contains(name) {
                interfaces.push(name.clone());
            }
        }
        Some(Self {
            picker,
            selected,
            addable,
            chart_scale: config.scale,
            temp_range: config.temp_range,
            colors: resolve_item_colors(settings),
            interfaces,
            reported,
            network_interfaces: saved,
            network_absolute: config.network_absolute,
        })
    }

    /// What the sparklines of this widget are drawn with.
    pub fn chart_config(&self) -> ChartConfig {
        ChartConfig {
            scale: self.chart_scale,
            temp_range: self.temp_range,
            network_absolute: self.network_absolute,
        }
    }

    /// Whether any selected tile reads network traffic, so the interface pills and the network
    /// scale apply.
    pub fn has_network_tile(&self) -> bool {
        self.selected.iter().any(|id| is_network_tile_id(id))
    }

    /// Whether `name` feeds the aggregate network tiles.
    pub fn interface_on(&self, name: &str) -> bool {
        self.network_interfaces
            .as_ref()
            .is_none_or(|names| names.iter().any(|n| n == name))
    }

    /// Whether the pill of `name` may be switched off: the last one on stays on.
    pub fn can_turn_off_interface(&self, name: &str) -> bool {
        !self.interface_on(name)
            || self
                .interfaces
                .iter()
                .filter(|n| self.interface_on(n))
                .count()
                > 1
    }

    /// Switches an interface pill; turning off the last one on changes nothing. Having every
    /// pill on is stored as no selection, so later interfaces join automatically.
    pub fn toggle_interface(&mut self, name: &str) {
        if !self.interfaces.iter().any(|n| n == name) {
            return;
        }
        let on = self.interface_on(name);
        if on && !self.can_turn_off_interface(name) {
            return;
        }
        let next: Vec<String> = self
            .interfaces
            .iter()
            .filter(|n| (n.as_str() == name) != self.interface_on(n))
            .cloned()
            .collect();
        let every_reported_on = self
            .reported
            .is_some_and(|count| self.interfaces[..count].iter().all(|n| next.contains(n)));
        self.network_interfaces = (!every_reported_on).then_some(next);
    }

    pub fn set_network_absolute(&mut self, absolute: bool) {
        self.network_absolute = absolute;
    }

    /// Whether any selected tile reads degrees, so the temperature range applies.
    pub fn has_temperature_tile(&self) -> bool {
        self.selected.iter().any(|id| is_temperature_tile_id(id))
    }

    /// Moves the lower (`upper == false`) or upper temperature bound by `delta` degrees; a
    /// move that would leave the range empty or reversed changes nothing.
    pub fn step_temp_bound(&mut self, upper: bool, delta: f64) {
        let (min, max) = if upper {
            (self.temp_range.min, self.temp_range.max + delta)
        } else {
            (self.temp_range.min + delta, self.temp_range.max)
        };
        if min < max && min.abs() <= TEMP_BOUND_LIMIT && max.abs() <= TEMP_BOUND_LIMIT {
            self.temp_range = TempRange::new(min, max);
        }
    }

    /// Adds `id` at the end, or removes it when already selected.
    pub fn toggle(&mut self, id: &str) {
        match self.selected.iter().position(|selected| selected == id) {
            Some(index) => {
                self.selected.remove(index);
            }
            None => self.selected.push(id.to_owned()),
        }
    }

    /// Moves `id` to `target`; out-of-range targets and unknown ids change nothing.
    pub fn move_to(&mut self, id: &str, target: usize) {
        let Some(index) = self.selected.iter().position(|selected| selected == id) else {
            return;
        };
        if target >= self.selected.len() || target == index {
            return;
        }
        let item = self.selected.remove(index);
        self.selected.insert(target, item);
    }

    /// Moves `id` one step up (`-1`) or down (`1`); the ends stay put.
    pub fn move_by(&mut self, id: &str, delta: isize) {
        let Some(index) = self.selected.iter().position(|selected| selected == id) else {
            return;
        };
        if let Some(target) = index.checked_add_signed(delta) {
            self.move_to(id, target);
        }
    }

    pub fn set_chart_scale(&mut self, scale: ChartScale) {
        self.chart_scale = Some(scale);
    }

    /// The colour chosen for `id`, if any.
    pub fn color_for(&self, id: &str) -> Option<Color> {
        self.colors.get(id).map(|color| color.color())
    }

    /// What `id` is drawn with: its chosen colour, else its group colour.
    pub fn effective_color(&self, id: &str, palette: &Palette) -> Color {
        self.color_for(id).unwrap_or_else(|| {
            TileGroup::of(id).map_or(palette.text_muted, |group| group.tone().color(palette))
        })
    }

    /// Chooses a colour for a selected item; `None` returns it to its group colour.
    pub fn set_color(&mut self, id: &str, color: Option<Color>) {
        if !self.selected.iter().any(|selected| selected == id) {
            return;
        }
        match color {
            Some(color) => {
                self.colors.insert(id.to_owned(), ItemColor::new(color));
            }
            None => {
                self.colors.remove(id);
            }
        }
    }

    /// The settings to persist. Colours of items no longer selected are dropped.
    pub fn settings(&self) -> Value {
        TileSettings {
            tiles: Some(self.selected.clone()),
            chart_scale: self.chart_scale,
            temp_range: self.temp_range,
            colors: self
                .colors
                .iter()
                .filter(|(id, _)| self.selected.contains(id))
                .map(|(id, color)| (id.clone(), *color))
                .collect(),
            network_interfaces: self.network_interfaces.clone(),
            network_absolute: self.network_absolute,
        }
        .to_value()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::widgets::lib::example_snapshot::example_snapshot;
    use crate::widgets::lib::tiles::resolve_network_selection;

    fn info(
        mode: WidgetMode,
        available: bool,
        reason: Option<&str>,
        note: Option<&str>,
    ) -> ModeInfo {
        ModeInfo {
            mode,
            available,
            reason: reason.map(str::to_owned),
            note: note.map(str::to_owned),
        }
    }

    fn all_available() -> Vec<ModeInfo> {
        WidgetMode::ALL
            .iter()
            .map(|&mode| info(mode, true, None, None))
            .collect()
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn an_unavailable_mode_is_marked_and_explained() {
        let mut modes = all_available();
        modes[2] = info(
            WidgetMode::OnDesktop,
            false,
            Some("not supported here"),
            None,
        );
        let choices = ModeChoices(&modes);
        assert!(!choices.is_available(WidgetMode::OnDesktop));
        assert_eq!(
            choices.option_label(WidgetMode::OnDesktop),
            "On desktop (unavailable)"
        );
        assert_eq!(choices.reasons(), ["On desktop: not supported here"]);
        assert!(choices.notes().is_empty());
    }

    #[test]
    fn a_noted_mode_stays_available_and_is_not_an_error() {
        let mut modes = all_available();
        modes[2] = info(
            WidgetMode::OnDesktop,
            true,
            None,
            Some("behaves like a normal window here"),
        );
        let choices = ModeChoices(&modes);
        assert!(choices.is_available(WidgetMode::OnDesktop));
        assert_eq!(choices.option_label(WidgetMode::OnDesktop), "On desktop");
        assert!(choices.reasons().is_empty());
        assert_eq!(
            choices.notes(),
            ["On desktop: behaves like a normal window here"]
        );
    }

    #[test]
    fn the_display_picker_lists_main_then_each_display_and_a_missing_saved_one() {
        use uplink_host::widgets::desktop::DisplayRect;

        let displays = vec![
            DisplayInfo {
                id: r"\\.\DISPLAY1".into(),
                primary: true,
                bounds: DisplayRect {
                    x: 0,
                    y: 0,
                    width: 2560,
                    height: 1440,
                },
            },
            DisplayInfo {
                id: "HDMI-1".into(),
                primary: false,
                bounds: DisplayRect {
                    x: 2560,
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
            },
        ];
        let labels = |saved| {
            DisplayChoice::options(&displays, saved)
                .into_iter()
                .map(|c| c.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(None),
            [
                "Main display",
                "Display 1 (2560 x 1440, main)",
                "HDMI-1 (1920 x 1080)"
            ]
        );
        assert_eq!(
            labels(Some(r"\\.\DISPLAY3")).last().unwrap(),
            "Display 3 (not connected)"
        );
        let options = DisplayChoice::options(&displays, Some("HDMI-1"));
        assert_eq!(
            DisplayChoice::selected(&options, Some("HDMI-1"))
                .unwrap()
                .label,
            "HDMI-1 (1920 x 1080)"
        );
        assert_eq!(
            DisplayChoice::selected(&options, None).unwrap().label,
            "Main display"
        );
    }

    #[test]
    fn plain_modes_add_no_text() {
        let modes = all_available();
        let choices = ModeChoices(&modes);
        assert!(choices.reasons().is_empty() && choices.notes().is_empty());
    }

    #[test]
    fn no_open_widget_mentions_no_shared_feed() {
        let text = BudgetText::new(0);
        assert!(text.summary.starts_with("0 open widgets:"));
        assert_eq!(text.shared_feed, None);
    }

    #[test]
    fn the_first_open_widget_notes_the_one_time_feed_cost() {
        let text = BudgetText::new(1);
        assert!(text.summary.starts_with("1 open widget:"));
        assert!(text
            .shared_feed
            .unwrap()
            .contains("shared live-data feed - a one-time cost"));
    }

    #[test]
    fn the_budget_scales_with_the_open_count() {
        assert_eq!(
            BudgetText::new(3).summary,
            "3 open widgets: estimated up to 240 MB memory and 3% of one CPU core"
        );
        assert!(BudgetText::new(2)
            .per_widget
            .contains("80 MB and 1% of one core at a 1s update"));
    }

    #[test]
    fn a_new_widget_uses_the_kinds_size_minimum_and_settings() {
        for kind in WidgetKind::ALL {
            let request = new_widget(kind, WidgetMode::AlwaysOnTop);
            assert_eq!(request.kind, kind.id());
            assert_eq!(request.width, f64::from(kind.default_size().width));
            assert_eq!(request.min_size, Some(to_min_size(kind.min_size())));
            assert_eq!(request.settings, kind.default_settings());
        }
    }

    #[test]
    fn a_kind_without_a_tile_picker_has_no_editor() {
        assert!(TileEditor::new(WidgetKind::PerCore, &Value::Null, None).is_none());
        for kind in [
            WidgetKind::Full,
            WidgetKind::CompactHorizontal,
            WidgetKind::CompactVertical,
            WidgetKind::Gauges,
        ] {
            assert!(TileEditor::new(kind, &kind.default_settings(), None).is_some());
        }
    }

    #[test]
    fn the_editor_takes_its_affordances_from_the_capability_table() {
        let gauges = TileEditor::new(WidgetKind::Gauges, &json!({ "tiles": null }), None).unwrap();
        assert_eq!(
            gauges.picker,
            WidgetKind::Gauges.capabilities().tile_picker.unwrap()
        );
        assert_eq!(gauges.selected, ids(&["cpu-load", "memory", "gpu-load"]));
        assert!(gauges.addable.iter().all(|id| is_percent_tile_id(id)));
        assert!(!gauges.addable.contains(&"cpu-temp".to_owned()));

        let full = TileEditor::new(
            WidgetKind::CompactHorizontal,
            &json!({ "tiles": null }),
            None,
        )
        .unwrap();
        assert!(full.addable.contains(&"cpu-temp".to_owned()));
    }

    #[test]
    fn drives_are_offered_once_the_feed_reports_them() {
        let snapshot = example_snapshot();
        let editor = TileEditor::new(
            WidgetKind::CompactHorizontal,
            &json!({ "tiles": null }),
            Some(&snapshot),
        )
        .unwrap();
        assert!(editor.addable.contains(&"disk-busy:C:".to_owned()));
        assert!(editor.addable.contains(&"disk:C:".to_owned()));
    }

    fn editor(tiles: &[&str]) -> TileEditor {
        TileEditor::new(WidgetKind::Full, &json!({ "tiles": tiles }), None).unwrap()
    }

    #[test]
    fn moving_by_keyboard_reorders_and_stops_at_the_ends() {
        let mut editor = editor(&["cpu-load", "memory", "network-in"]);
        editor.move_by("memory", -1);
        assert_eq!(editor.selected, ids(&["memory", "cpu-load", "network-in"]));
        editor.move_by("memory", -1);
        assert_eq!(editor.selected, ids(&["memory", "cpu-load", "network-in"]));
        editor.move_by("cpu-load", 1);
        editor.move_by("cpu-load", 1);
        assert_eq!(editor.selected, ids(&["memory", "network-in", "cpu-load"]));
        editor.move_by("missing", 1);
        assert_eq!(editor.selected, ids(&["memory", "network-in", "cpu-load"]));
    }

    #[test]
    fn dragging_to_a_row_takes_its_place() {
        let mut editor = editor(&["a", "b", "c", "d"]);
        editor.move_to("a", 2);
        assert_eq!(editor.selected, ids(&["b", "c", "a", "d"]));
        editor.move_to("d", 0);
        assert_eq!(editor.selected, ids(&["d", "b", "c", "a"]));
        editor.move_to("b", 9);
        assert_eq!(editor.selected, ids(&["d", "b", "c", "a"]));
    }

    #[test]
    fn toggling_adds_at_the_end_or_removes() {
        let mut editor = editor(&["cpu-load"]);
        editor.toggle("memory");
        assert_eq!(editor.selected, ids(&["cpu-load", "memory"]));
        editor.toggle("cpu-load");
        assert_eq!(editor.selected, ids(&["memory"]));
    }

    #[test]
    fn settings_keep_the_persisted_shape() {
        let mut editor = editor(&["cpu-load", "memory"]);
        assert_eq!(
            editor.settings(),
            json!({ "tiles": ["cpu-load", "memory"] })
        );
        editor.set_chart_scale(ChartScale::Dynamic);
        editor.move_by("memory", -1);
        assert_eq!(
            editor.settings(),
            json!({ "tiles": ["memory", "cpu-load"], "chartScale": "dynamic" })
        );
        let reread = TileEditor::new(WidgetKind::Full, &editor.settings(), None).unwrap();
        assert_eq!(reread.chart_scale, Some(ChartScale::Dynamic));
        assert_eq!(reread.selected, editor.selected);
    }

    fn reread(editor: &TileEditor) -> TileEditor {
        TileEditor::new(WidgetKind::Full, &editor.settings(), None).unwrap()
    }

    #[test]
    fn an_item_color_persists_and_reset_returns_to_the_group_color() {
        let p = Palette::default();
        let orange = Color::from_rgb8(255, 136, 0);
        let mut editor = editor(&["cpu-load", "memory"]);
        assert_eq!(editor.effective_color("memory", &p), p.accent2);
        editor.set_color("memory", Some(orange));
        assert_eq!(
            editor.settings(),
            json!({ "tiles": ["cpu-load", "memory"], "colors": { "memory": "#ff8800" } })
        );
        let reread = reread(&editor);
        assert_eq!(reread, editor);
        assert_eq!(reread.effective_color("memory", &p), orange);
        assert_eq!(reread.effective_color("cpu-load", &p), p.accent);

        editor.set_color("memory", None);
        assert_eq!(editor.color_for("memory"), None);
        assert_eq!(editor.effective_color("memory", &p), p.accent2);
        assert_eq!(editor.settings().get("colors"), None);

        editor.set_color("network-in", Some(orange));
        assert!(editor.colors.is_empty());
    }

    #[test]
    fn item_colors_survive_reordering_toggles_and_a_scale_change() {
        let teal = Color::from_rgb8(0, 128, 128);
        let mut editor = editor(&["cpu-load", "memory", "network-in"]);
        editor.set_color("memory", Some(teal));
        editor = reread(&editor);
        editor.move_by("memory", -1);
        editor = reread(&editor);
        editor.toggle("gpu-load");
        editor = reread(&editor);
        editor.toggle("cpu-load");
        editor = reread(&editor);
        editor.set_chart_scale(ChartScale::Dynamic);
        editor = reread(&editor);
        editor.step_temp_bound(true, -10.0);
        editor = reread(&editor);
        assert_eq!(editor.selected, ids(&["memory", "network-in", "gpu-load"]));
        assert_eq!(editor.color_for("memory"), Some(teal));
    }

    #[test]
    fn removing_an_item_drops_its_color() {
        let mut editor = editor(&["cpu-load", "memory"]);
        editor.set_color("cpu-load", Some(Color::from_rgb8(1, 2, 3)));
        editor.set_color("memory", Some(Color::from_rgb8(4, 5, 6)));
        editor.toggle("cpu-load");
        assert_eq!(editor.settings()["colors"], json!({ "memory": "#040506" }));
        let mut editor = reread(&editor);
        editor.toggle("cpu-load");
        assert_eq!(editor.color_for("cpu-load"), None);
    }

    #[test]
    fn stepping_a_temperature_bound_persists_and_never_crosses() {
        let mut editor = editor(&["gpu-temp"]);
        assert!(editor.has_temperature_tile());
        editor.step_temp_bound(false, 20.0);
        editor.step_temp_bound(true, -10.0);
        assert_eq!(
            editor.settings(),
            json!({ "tiles": ["gpu-temp"], "tempMin": 20.0, "tempMax": 90.0 })
        );
        let reread = TileEditor::new(WidgetKind::Full, &editor.settings(), None).unwrap();
        assert_eq!(reread.temp_range, TempRange::new(20.0, 90.0));
        editor.step_temp_bound(false, 100.0);
        assert_eq!(editor.temp_range, TempRange::new(20.0, 90.0));
        editor.step_temp_bound(true, -100.0);
        assert_eq!(editor.temp_range, TempRange::new(20.0, 90.0));
    }

    fn network_editor(settings: &Value) -> TileEditor {
        let mut snapshot = example_snapshot();
        snapshot.interfaces = ["Ethernet", "Wi-Fi", "VPN"]
            .map(|name| crate::widgets::lib::fixtures::interface(name, None, None))
            .to_vec();
        TileEditor::new(WidgetKind::Full, settings, Some(&snapshot)).unwrap()
    }

    #[test]
    fn every_interface_is_offered_as_an_in_and_out_tile_and_a_pill() {
        let editor = network_editor(&json!({ "tiles": ["cpu-load", "network-in"] }));
        assert_eq!(editor.interfaces, ids(&["Ethernet", "Wi-Fi", "VPN"]));
        assert!(editor.has_network_tile());
        assert!(editor.addable.contains(&"network-in@Wi-Fi".to_owned()));
        assert!(editor.addable.contains(&"network-out@VPN".to_owned()));
        assert!(!network_editor(&json!({ "tiles": ["cpu-load"] })).has_network_tile());
        assert!(network_editor(&json!({ "tiles": ["network-out@VPN"] })).has_network_tile());
    }

    #[test]
    fn pills_start_on_and_the_last_one_cannot_be_turned_off() {
        let mut editor = network_editor(&json!({ "tiles": ["network-in"] }));
        assert!(editor.interfaces.iter().all(|n| editor.interface_on(n)));
        editor.toggle_interface("Ethernet");
        editor.toggle_interface("VPN");
        assert_eq!(editor.network_interfaces, Some(ids(&["Wi-Fi"])));
        assert!(!editor.can_turn_off_interface("Wi-Fi"));
        editor.toggle_interface("Wi-Fi");
        assert_eq!(editor.network_interfaces, Some(ids(&["Wi-Fi"])));
        assert!(editor.can_turn_off_interface("Ethernet"));
        editor.toggle_interface("missing");
        assert_eq!(editor.network_interfaces, Some(ids(&["Wi-Fi"])));
    }

    #[test]
    fn turning_every_pill_back_on_stores_no_selection() {
        let mut editor = network_editor(&json!({ "tiles": ["network-in"] }));
        editor.toggle_interface("VPN");
        assert_eq!(editor.network_interfaces, Some(ids(&["Ethernet", "Wi-Fi"])));
        editor.toggle_interface("VPN");
        assert_eq!(editor.network_interfaces, None);
        assert_eq!(editor.settings(), json!({ "tiles": ["network-in"] }));
    }

    #[test]
    fn without_a_snapshot_the_saved_selection_is_never_widened_to_all() {
        let settings = json!({
            "tiles": ["network-in"], "networkInterfaces": ["A", "B"]
        });
        let mut editor = TileEditor::new(WidgetKind::Full, &settings, None).unwrap();
        assert_eq!(editor.interfaces, ids(&["A", "B"]));
        editor.toggle_interface("A");
        assert_eq!(editor.network_interfaces, Some(ids(&["B"])));
        editor.toggle_interface("A");
        assert_eq!(editor.network_interfaces, Some(ids(&["A", "B"])));
    }

    #[test]
    fn network_choices_round_trip_through_the_settings() {
        let mut editor = network_editor(&json!({ "tiles": ["network-in@Ethernet"] }));
        editor.toggle_interface("Wi-Fi");
        editor.set_network_absolute(true);
        assert_eq!(
            editor.settings(),
            json!({
                "tiles": ["network-in@Ethernet"],
                "networkInterfaces": ["Ethernet", "VPN"],
                "networkAbsolute": true
            })
        );
        let reread = network_editor(&editor.settings());
        assert_eq!(reread, editor);
        assert!(reread.chart_config().network_absolute);
        let selection = resolve_network_selection(&editor.settings());
        assert!(!selection.includes("Wi-Fi"));
        assert!(selection.includes("VPN"));
    }

    #[test]
    fn a_saved_interface_that_is_gone_keeps_its_pill() {
        let editor = network_editor(&json!({
            "tiles": ["network-in"], "networkInterfaces": ["Old dock"]
        }));
        assert_eq!(
            editor.interfaces,
            ids(&["Ethernet", "Wi-Fi", "VPN", "Old dock"])
        );
        assert!(editor.interface_on("Old dock") && !editor.interface_on("Ethernet"));
    }
}

/// What the Widgets page shows for the XWayland opt-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XWaylandOffer {
    /// The session is Wayland, the only place the choice matters.
    pub visible: bool,
    /// An X display is reachable, so turning it on can work.
    pub available: bool,
    pub enabled: bool,
    /// The saved choice differs from how this run started.
    pub restart_needed: bool,
}

impl XWaylandOffer {
    pub fn new(wayland: bool, display: bool, running_on_xwayland: bool, enabled: bool) -> Self {
        Self {
            visible: wayland,
            available: display,
            enabled,
            restart_needed: wayland && enabled != running_on_xwayland,
        }
    }

    /// The offer for this session; hidden everywhere but a Linux Wayland session.
    pub fn current(enabled: bool) -> Self {
        #[cfg(target_os = "linux")]
        {
            use uplink_host::widgets::desktop_linux as session;
            Self::new(
                session::wayland_session(),
                session::xwayland_available(),
                session::xwayland_forced(),
                enabled,
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::new(false, false, false, enabled)
        }
    }

    /// Whether the switch can be changed: turning it off always works.
    pub fn can_toggle(&self) -> bool {
        self.available || self.enabled
    }
}

#[cfg(test)]
mod xwayland_tests {
    use super::*;

    #[test]
    fn hidden_outside_wayland() {
        assert!(!XWaylandOffer::new(false, true, false, false).visible);
    }

    #[test]
    fn a_changed_choice_asks_for_a_restart() {
        assert!(XWaylandOffer::new(true, true, false, true).restart_needed);
        assert!(XWaylandOffer::new(true, true, true, false).restart_needed);
        assert!(!XWaylandOffer::new(true, true, true, true).restart_needed);
        assert!(!XWaylandOffer::new(true, true, false, false).restart_needed);
    }

    #[test]
    fn without_a_display_it_can_only_be_turned_off() {
        assert!(!XWaylandOffer::new(true, false, false, false).can_toggle());
        assert!(XWaylandOffer::new(true, false, false, true).can_toggle());
    }
}
