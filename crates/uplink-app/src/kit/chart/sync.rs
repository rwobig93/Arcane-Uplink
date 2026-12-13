use uplink_proto::query::UnixMs;

/// Identifies one chart within a [`HoverSync`] group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChartId(pub u32);

/// Shares one hover time between neighbouring charts. A screen owns one, routes every chart's
/// `on_hover` through [`Self::update`] and gives each chart [`Self::guide_for`] through
/// [`ChartState::set_guide`](super::ChartState::set_guide).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HoverSync {
    hover: Option<(ChartId, UnixMs)>,
}

impl HoverSync {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records `ts` as the hover of `source`; `None` is the source leaving. Returns `true` when
    /// the shared time changed. A leave from a chart that does not hold the hover is ignored, so
    /// a slower "left A" cannot clear what B has already taken over.
    pub fn update(&mut self, source: ChartId, ts: Option<UnixMs>) -> bool {
        let next = match ts {
            Some(ts) => Some((source, ts)),
            None if self.hover.is_some_and(|(held, _)| held == source) => None,
            None => return false,
        };
        let changed = next != self.hover;
        self.hover = next;
        changed
    }

    /// The shared time for `chart`; `None` for the chart that owns the hover, which draws its
    /// own cursor.
    pub fn guide_for(&self, chart: ChartId) -> Option<UnixMs> {
        self.hover
            .filter(|(source, _)| *source != chart)
            .map(|(_, ts)| ts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: ChartId = ChartId(1);
    const B: ChartId = ChartId(2);
    const C: ChartId = ChartId(3);

    #[test]
    fn the_source_gets_no_guide_and_the_others_do() {
        let mut sync = HoverSync::new();
        assert!(sync.update(A, Some(500)));
        assert_eq!(sync.guide_for(A), None);
        assert_eq!(sync.guide_for(B), Some(500));
        assert_eq!(sync.guide_for(C), Some(500));
    }

    #[test]
    fn leaving_clears_every_guide() {
        let mut sync = HoverSync::new();
        sync.update(A, Some(500));
        assert!(sync.update(A, None));
        assert_eq!(sync.guide_for(B), None);
        assert_eq!(sync.guide_for(C), None);
    }

    #[test]
    fn a_repeated_update_reports_no_change() {
        let mut sync = HoverSync::new();
        assert!(sync.update(A, Some(500)));
        assert!(!sync.update(A, Some(500)));
        assert!(sync.update(A, Some(600)));
        assert!(sync.update(A, None));
        assert!(!sync.update(A, None));
    }

    #[test]
    fn a_stale_leave_does_not_clear_the_new_owner() {
        let mut sync = HoverSync::new();
        sync.update(A, Some(500));
        sync.update(B, Some(700));
        assert!(!sync.update(A, None));
        assert_eq!(sync.guide_for(A), Some(700));
    }
}
