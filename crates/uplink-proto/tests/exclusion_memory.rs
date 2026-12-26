//! The exclusion budget measured against real allocations. Kept in its own
//! test binary, since the counting allocator sees every thread.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use uplink_proto::events::{
    field, EntityExclusion, EventField, EventKind, EventSettings, ExclusionKey, ExclusionMatcher,
    MAX_EXCLUSION_COMPILED_BYTES,
};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is forwarded to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size(), Ordering::SeqCst);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::SeqCst);
        System.dealloc(ptr, layout);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn the_worst_accepted_patterns_stay_under_the_budget_after_searching() {
    // Large programs, and ones that fill the search caches.
    let shapes = [
        "a{3000}b",
        "(?i)a{1500}",
        "(?:a|b)*a(?:a|b){1000}",
        r"\w{2}",
    ];
    let kind = EventKind::AgentVersionChanged;
    let subject = ExclusionKey::of(
        &kind,
        None,
        &[EventField::new(field::VERSION, "ab".repeat(2000))],
        None,
    )
    .expect("a subject");

    for shape in shapes {
        let mut settings = EventSettings::default();
        for index in 0..256 {
            let entry = EntityExclusion::new(format!("k{index}"), "K", None)
                .with_pattern(format!("{shape}z{index}"));
            settings = settings.with_exclusion(&kind, entry);
        }
        let before = LIVE.load(Ordering::SeqCst);
        let (matcher, _) = ExclusionMatcher::compile(&settings);
        assert!(!matcher.excludes(&kind, &subject));
        let held = LIVE.load(Ordering::SeqCst).saturating_sub(before);
        println!("{shape}: {held} bytes");
        assert!(held <= MAX_EXCLUSION_COMPILED_BYTES, "{shape}: {held}");
    }
}
