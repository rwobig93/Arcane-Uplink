//! What the allocation grid shows: one slice per memory category, coloured from the palette.

use iced::Color;
use uplink_proto::resources::MemoryCategory;

use super::model::Model;
use crate::kit::chart::RoleColors;
use crate::kit::memory_grid::Slice;
use crate::theme::color::with_alpha;
use crate::theme::Palette;

/// Order of the legend and of the squares, from the machine's own memory outwards.
pub(crate) const ORDER: [MemoryCategory; 7] = [
    MemoryCategory::Kernel,
    MemoryCategory::System,
    MemoryCategory::Services,
    MemoryCategory::Apps,
    MemoryCategory::SharedUnaccounted,
    MemoryCategory::CacheStandby,
    MemoryCategory::Free,
];

/// Categories made of named processes; the others are single slices of the breakdown.
const PROCESS_CATEGORIES: [MemoryCategory; 3] = [
    MemoryCategory::Apps,
    MemoryCategory::Services,
    MemoryCategory::System,
];

const CONTRIBUTORS: usize = 3;

pub fn color_of(category: MemoryCategory) -> fn(&Palette) -> Color {
    match category {
        MemoryCategory::Kernel => |p| RoleColors::of(p).danger,
        MemoryCategory::System => |p| RoleColors::of(p).warning,
        MemoryCategory::Services => |p| RoleColors::of(p).info,
        MemoryCategory::Apps => |p| RoleColors::of(p).accent,
        MemoryCategory::SharedUnaccounted => |p| RoleColors::of(p).accent2,
        MemoryCategory::CacheStandby => |p| RoleColors::of(p).success,
        MemoryCategory::Free => |p| with_alpha(p.text_muted, 0.4),
    }
}

/// The seven category slices with their process counts and largest members from the table rows.
pub fn slices(model: &Model) -> Vec<Slice> {
    ORDER
        .iter()
        .map(|&category| {
            let rows = || model.rows.iter().filter(|row| row.category == category);
            let counts: Vec<u32> = rows().filter_map(|row| row.processes).collect();
            let processes = (!counts.is_empty()).then(|| counts.iter().sum());
            let mut top: Vec<(String, u64)> = if PROCESS_CATEGORIES.contains(&category) {
                rows().map(|row| (row.name.clone(), row.bytes)).collect()
            } else {
                Vec::new()
            };
            top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            top.truncate(CONTRIBUTORS);
            Slice::new(
                category.label(),
                model.allocation.get(category),
                color_of(category),
            )
            .processes(processes)
            .top(top)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use iced::Size;
    use uplink_proto::resources::{MemoryBreakdown, ProcessStats};

    use super::super::model::{build, tests::process};
    use super::*;
    use crate::kit::memory_grid::{well_color, Layout};
    use crate::theme::glass::{composite, contrast_ratio};
    use crate::theme::registry::ThemeRegistry;

    fn app(pid: u32, name: &str, bytes: u64) -> ProcessStats {
        process(pid, name, bytes)
    }

    #[test]
    fn the_slices_follow_the_category_order_and_cover_the_total() {
        let breakdown = MemoryBreakdown {
            total: 100_000,
            free: Some(50_000),
            ..MemoryBreakdown::default()
        };
        let model = build(&[app(11, "a.exe", 1000)], &breakdown);
        let slices = slices(&model);
        let labels: Vec<_> = slices.iter().map(|s| s.label.as_str()).collect();
        let expected: Vec<_> = ORDER.iter().map(|c| c.label()).collect();
        assert_eq!(labels, expected);
        assert_eq!(slices.iter().map(|s| s.bytes).sum::<u64>(), 100_000);
    }

    #[test]
    fn app_slices_name_their_three_largest_rows_and_count_processes() {
        let breakdown = MemoryBreakdown {
            total: 1_000_000,
            free: Some(100_000),
            ..MemoryBreakdown::default()
        };
        let processes = [
            app(11, "small.exe", 100),
            app(12, "big.exe", 5000),
            app(13, "mid.exe", 1000),
            app(14, "tiny.exe", 10),
            app(15, "huge.exe", 9000),
        ];
        let model = build(&processes, &breakdown);
        let slices = slices(&model);
        let apps = slices.iter().find(|s| s.label == "Apps").unwrap();
        assert_eq!(apps.processes, Some(5));
        let names: Vec<_> = apps.top.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["huge.exe", "big.exe", "mid.exe"]);
        assert!(apps.top[0].1 >= apps.top[1].1);

        let free = slices.iter().find(|s| s.label == "Free").unwrap();
        assert_eq!(free.processes, None);
        assert!(free.top.is_empty());
    }

    #[test]
    fn edge_squares_show_in_every_builtin_theme_and_free_is_faintest() {
        let layout = Layout::fit(Size::new(900.0, 150.0));
        let edge = layout.falloff(layout.len() - 1);
        for theme in ThemeRegistry::builtin().all() {
            let p = theme.palette;
            let base = with_alpha(p.base, 1.0);
            let faded = |color: Color| with_alpha(color, color.a * edge);
            let well = composite(faded(well_color(&p)), base);
            let ratios: Vec<f32> = ORDER
                .iter()
                .map(|&c| contrast_ratio(composite(faded(color_of(c)(&p)), well), base))
                .collect();
            let free = ratios[ORDER.len() - 1];
            assert!(free >= 1.5, "{}: {ratios:?}", theme.id);
            assert!(
                ratios[..ORDER.len() - 1].iter().all(|&r| r > free),
                "{}: {ratios:?}",
                theme.id
            );
        }
    }

    #[test]
    fn each_category_has_its_own_colour() {
        let palette = Palette::default();
        let colors: Vec<_> = ORDER.iter().map(|&c| color_of(c)(&palette)).collect();
        for (i, a) in colors.iter().enumerate() {
            assert!(colors[i + 1..].iter().all(|b| a != b), "{colors:?}");
        }
    }
}
