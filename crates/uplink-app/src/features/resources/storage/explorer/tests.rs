use std::path::Path;
use std::sync::Arc;

use uplink_osops::scan::model::units_from_str;
use uplink_osops::scan::{
    BuildLimits, DirFlags, FileFlags, NodeRef, ScanReport, ScanTreeBuilder, SizeMode,
};

use super::*;
use crate::features::resources::storage::model::ReadyScan;

/// /data/{Google/Chrome/Cache (3 GiB file), media/(movie.mkv), locked (unreadable)}
fn scan() -> ReadyScan {
    let mut builder = ScanTreeBuilder::new(BuildLimits::default());
    let root = builder.add_root(Path::new("/data"), "v");
    let google = builder.add_dir(root, &units_from_str("Google"), DirFlags::empty());
    let chrome = builder.add_dir(google, &units_from_str("Chrome"), DirFlags::empty());
    let cache = builder.add_dir(chrome, &units_from_str("Cache"), DirFlags::empty());
    builder.add_file(
        cache,
        &units_from_str("f_0"),
        3 << 30,
        3 << 30,
        FileFlags::empty(),
    );
    let media = builder.add_dir(root, &units_from_str("media"), DirFlags::empty());
    builder.add_file(
        media,
        &units_from_str("movie.mkv"),
        8 << 20,
        8 << 20,
        FileFlags::empty(),
    );
    builder.add_dir(root, &units_from_str("locked"), DirFlags::UNREADABLE);
    ReadyScan::new(Arc::new(builder.finish()), ScanReport::default(), 0)
}

fn source<'a>(scan: &'a ReadyScan, measure_allowed: bool) -> Source<'a> {
    Source {
        volume: "v",
        scan,
        mode: SizeMode::Allocated,
        unaccounted: None,
        measure_allowed,
        windows: false,
    }
}

fn names(explorer: &Explorer) -> Vec<&str> {
    explorer
        .rows()
        .iter()
        .map(|row| row.name.as_str())
        .collect()
}

fn run_search(explorer: &mut Explorer, scan: &ReadyScan, query: &str) {
    let event = explorer.update(Message::Search(query.into()));
    let Event::Debounce(generation) = event else {
        panic!("{event:?}");
    };
    let Event::Search {
        generation,
        version,
        request,
    } = explorer.update(Message::SearchDue(generation))
    else {
        panic!("search");
    };
    let outcome = search::run(&scan.tree, None, &request);
    explorer.update(Message::Searched {
        generation,
        version,
        outcome: Arc::new(outcome),
    });
    explorer.refresh(&source(scan, true));
}

#[test]
fn the_first_view_opens_the_root_and_the_largest_path() {
    let scan = scan();
    let mut explorer = Explorer::new(View::Folders);
    explorer.refresh(&source(&scan, true));
    assert_eq!(
        names(&explorer),
        ["/data", "Google", "Chrome", "Cache", "media", "locked"]
    );
}

#[test]
fn collapsing_and_opening_a_folder_changes_its_rows() {
    let scan = scan();
    let mut explorer = Explorer::new(View::Folders);
    explorer.refresh(&source(&scan, true));
    let google = explorer
        .rows()
        .iter()
        .position(|row| row.name == "Google")
        .unwrap();
    explorer.update(Message::Table(TableMessage::Toggle(google)));
    explorer.refresh(&source(&scan, true));
    assert_eq!(names(&explorer), ["/data", "Google", "media", "locked"]);
}

#[test]
fn entering_a_folder_makes_it_the_focus() {
    let scan = scan();
    let mut explorer = Explorer::new(View::Folders);
    explorer.refresh(&source(&scan, true));
    let media_row = explorer
        .rows()
        .iter()
        .position(|row| row.name == "Google")
        .unwrap();
    explorer.update(Message::Table(TableMessage::Activate(media_row)));
    explorer.refresh(&source(&scan, true));
    assert!(explorer.focus().is_some());
    assert_eq!(names(&explorer)[0], "Chrome");
}

#[test]
fn the_measure_button_follows_the_plan() {
    let scan = scan();
    let mut explorer = Explorer::new(View::Folders);
    explorer.refresh(&source(&scan, true));
    let locked = |explorer: &Explorer| {
        explorer
            .rows()
            .iter()
            .find(|row| row.name == "locked")
            .map(|row| row.can_measure)
    };
    assert_eq!(locked(&explorer), Some(true));
    explorer.touch();
    explorer.refresh(&source(&scan, false));
    assert_eq!(locked(&explorer), Some(false));
}

#[test]
fn searching_shows_matches_with_dimmed_ancestors_and_escape_clears() {
    let scan = scan();
    let mut explorer = Explorer::new(View::Folders);
    explorer.refresh(&source(&scan, true));
    run_search(&mut explorer, &scan, "cache chrome");
    assert_eq!(names(&explorer), ["/data", "Google", "Chrome", "Cache"]);
    let dimmed: Vec<bool> = explorer.rows().iter().map(|row| row.marks.dimmed).collect();
    assert_eq!(dimmed, [true, true, true, false]);

    assert!(explorer.clear_filters().is_some());
    explorer.refresh(&source(&scan, true));
    assert!(explorer.rows().iter().any(|row| row.name == "media"));
    assert!(!explorer.has_filters());
}

#[test]
fn an_answer_for_an_older_tree_is_ignored() {
    let scan = scan();
    let mut explorer = Explorer::new(View::Folders);
    explorer.refresh(&source(&scan, true));
    let Event::Debounce(generation) = explorer.update(Message::Search("media".into())) else {
        panic!("debounce");
    };
    let Event::Search {
        generation,
        version,
        request,
    } = explorer.update(Message::SearchDue(generation))
    else {
        panic!("search");
    };
    explorer.tree_changed(&scan.tree);
    let outcome = search::run(&scan.tree, None, &request);
    explorer.update(Message::Searched {
        generation,
        version,
        outcome: Arc::new(outcome),
    });
    assert!(explorer.outcome.is_none());
}

#[test]
fn a_delete_updates_sizes_without_a_rescan() {
    let mut scan = scan();
    let mut explorer = Explorer::new(View::Folders);
    explorer.refresh(&source(&scan, true));
    let before = explorer.rows()[0].size;
    let NodeRef::Dir(chrome) = edit::locate(&scan.tree, "/data/Google/Chrome", false).unwrap()
    else {
        panic!("dir")
    };
    Arc::make_mut(&mut scan.tree).subtract(NodeRef::Dir(chrome));
    scan.refresh_summary();
    explorer.tree_changed(&scan.tree);
    explorer.refresh(&source(&scan, true));
    assert_eq!(names(&explorer), ["/data", "media", "Google", "locked"]);
    assert_eq!(explorer.rows()[0].size, before - (3 << 30));
}

#[test]
fn a_measured_folder_is_flagged_and_stays_out_of_the_unreadable_count() {
    let mut scan = scan();
    let mut explorer = Explorer::new(View::Folders);
    explorer.refresh(&source(&scan, true));
    let NodeRef::Dir(locked) = edit::locate(&scan.tree, "/data/locked", false).unwrap() else {
        panic!("dir")
    };
    let measured = uplink_proto::actions::MeasuredTree {
        root: uplink_proto::actions::MeasuredNode {
            name: "locked".into(),
            path: "/data/locked".into(),
            bytes: 4096,
            files: 2,
            children: vec![],
        },
        top_files: vec![],
        unreadable: 0,
        truncated: false,
    };
    let merged = measure::tree_of(&measured, "v", SizeMode::Allocated);
    Arc::make_mut(&mut scan.tree)
        .replace_subtree(locked, merged)
        .unwrap();
    scan.refresh_summary();
    explorer.tree_changed(&scan.tree);
    explorer.mark_measured(locked);
    explorer.refresh(&source(&scan, true));
    let row = explorer.rows().iter().find(|r| r.name == "locked").unwrap();
    assert!(row.marks.measured && !row.marks.unreadable && !row.can_measure);
    assert_eq!(scan.unreadable, 0);
}

#[test]
fn switching_views_keeps_the_scan_and_the_file_view_lists_the_largest_file_first() {
    let scan = scan();
    let mut explorer = Explorer::new(View::Folders);
    explorer.refresh(&source(&scan, true));
    explorer.update(Message::View(View::Files));
    explorer.refresh(&source(&scan, true));
    assert_eq!(names(&explorer), ["f_0", "movie.mkv"]);
    explorer.update(Message::View(View::Types));
    explorer.refresh(&source(&scan, true));
    assert!(names(&explorer).contains(&".mkv"));
}

#[test]
fn showing_the_files_of_one_type_filters_the_file_view() {
    let scan = scan();
    let mut explorer = Explorer::new(View::Folders);
    explorer.refresh(&source(&scan, true));
    let Event::Search {
        generation,
        version,
        request,
    } = explorer.show_files_of_type("mkv".into())
    else {
        panic!("search");
    };
    assert_eq!(explorer.view_kind(), View::Files);
    let outcome = search::run(&scan.tree, None, &request);
    explorer.update(Message::Searched {
        generation,
        version,
        outcome: Arc::new(outcome),
    });
    explorer.refresh(&source(&scan, true));
    assert_eq!(names(&explorer), ["movie.mkv"]);
}

#[test]
fn views_round_trip_through_their_slug() {
    for view in View::ALL {
        assert_eq!(View::from_slug(view.slug()), Some(view));
    }
    assert_eq!(View::from_slug("nope"), None);
}
