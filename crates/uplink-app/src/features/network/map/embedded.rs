//! The endpoint map for use outside the Network screen: always the whole world, scaled to
//! whatever space it gets, with no pan, zoom or tooltip.

use iced::Element;
use uplink_proto::network::FlowStat;

use super::model::MapModel;
use super::view::{MapCaches, MapCanvas, MapColors};
use crate::config::HomeLocation;
use crate::motion::FramePace;
use crate::theme::Palette;

#[derive(Debug)]
pub struct EmbeddedMap {
    caches: MapCaches,
    model: MapModel,
}

impl Default for EmbeddedMap {
    fn default() -> Self {
        Self {
            caches: MapCaches::default(),
            model: MapModel::build(&[], None),
        }
    }
}

impl EmbeddedMap {
    /// Plots `flows` the way the Network screen's map does; `home` anchors the arcs.
    pub fn set(&mut self, flows: &[FlowStat], home: Option<HomeLocation>) {
        self.model = MapModel::build(flows, home);
    }

    /// Whether any endpoint or region is plotted.
    pub fn has_markers(&self) -> bool {
        !self.model.markers.is_empty()
    }

    /// `pace` sets the redraw interval while arcs grow in.
    pub fn view<'a, M: 'a>(
        &'a self,
        palette: &Palette,
        reduced_motion: bool,
        pace: Option<FramePace>,
    ) -> Element<'a, M> {
        MapCanvas::embedded(
            &self.caches,
            &self.model,
            MapColors::from_palette(palette),
            reduced_motion,
            pace,
        )
        .view()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use uplink_proto::network::RemoteEndpoint;

    use super::super::endpoints::tests::{flow, geo, remote};
    use super::*;

    /// A flow to `ip` geolocated at `lat`, `lon`.
    pub(crate) fn located_flow(ip: &str, lat: f64, lon: f64) -> FlowStat {
        flow(RemoteEndpoint {
            ip: ip.parse().expect("ip"),
            geo: geo(Some(lat), Some(lon), Some("SE")),
            ..remote()
        })
    }

    #[test]
    fn plots_the_same_model_as_the_page_map() {
        let flows = vec![
            located_flow("1.1.1.1", 59.0, 18.0),
            located_flow("8.8.8.8", 37.0, -122.0),
        ];
        let home = Some(HomeLocation {
            lat: 40.0,
            lon: -74.0,
        });
        let mut map = EmbeddedMap::default();
        assert!(!map.has_markers());
        map.set(&flows, home);
        assert!(map.has_markers());
        assert_eq!(map.model, MapModel::build(&flows, home));
        assert_eq!(map.model.arcs.len(), 2);

        map.set(&flows, None);
        assert!(map.model.arcs.is_empty(), "no home, no arcs");
        map.set(&[], home);
        assert!(!map.has_markers());
    }
}
