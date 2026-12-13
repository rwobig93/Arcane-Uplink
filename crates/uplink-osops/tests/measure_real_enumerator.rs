//! `measure` with the real platform enumerator on a scratch tree under
//! `<repo>/temp/osops-tests/`.
#![allow(clippy::unwrap_used)]

mod common;

use uplink_osops::scan::{measure, CancelToken, MeasureCaps};

#[test]
fn measure_finds_the_files_and_top_files_of_a_small_tree() {
    let tree = common::scratch("measure-real").join("tree");
    common::write(&tree.join("sub").join("a.bin"), 64 * 1024);
    common::write(&tree.join("b.txt"), 5);

    let measured = measure(&tree, 2, 5, MeasureCaps::default(), &CancelToken::new()).unwrap();

    assert_eq!(measured.root.files, 2, "{measured:?}");
    assert!(measured.root.logical >= 64 * 1024, "{measured:?}");
    assert!(measured.root.alloc >= 64 * 1024, "{measured:?}");
    assert_eq!(measured.top_files.len(), 2, "{measured:?}");
    assert_eq!(measured.top_files[0].logical, 64 * 1024);
}
