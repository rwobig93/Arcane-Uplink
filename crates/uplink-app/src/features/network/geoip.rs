//! The GeoIP database hint on the Remote servers tab: what it says for each database state and
//! which controls it offers.

use uplink_proto::agent::GeoIpView;
use uplink_proto::network::GeoIpStatus;

use super::client::{is_unimplemented, Failure};
use super::Message;

pub const NO_DATABASE: &str = "no database";
pub const NO_DATABASE_TOOLTIP: &str =
    "The GeoIP database is not installed, so this address cannot be looked up.";

/// Whether the connected service can download the GeoIP database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Support {
    Unknown,
    Yes,
    No,
}

/// What the screen knows about the agent's GeoIP download setting.
#[derive(Debug, Clone)]
pub struct GeoIp {
    support: Support,
    download_enabled: bool,
    /// State from the last reply; the capabilities stream wins once it has reported.
    status: Option<GeoIpStatus>,
    /// A refresh or setting change is in flight.
    busy: bool,
}

impl Default for GeoIp {
    fn default() -> Self {
        Self {
            support: Support::Unknown,
            download_enabled: true,
            status: None,
            busy: false,
        }
    }
}

/// The hint and its controls, ready to render.
#[derive(Debug, Clone)]
pub struct Hint {
    pub headline: &'static str,
    pub detail: String,
    pub controls: Option<Controls>,
}

#[derive(Debug, Clone)]
pub struct Controls {
    /// `None` while a download runs or a request is in flight.
    pub refresh: Option<Message>,
    pub refresh_label: &'static str,
    pub automatic: bool,
    pub toggle: fn(bool) -> Message,
}

/// The state in which public addresses cannot be looked up for lack of a database.
pub fn database_missing(status: Option<&GeoIpStatus>) -> bool {
    matches!(
        status,
        Some(GeoIpStatus::Missing | GeoIpStatus::UpdateFailed(_))
    )
}

impl GeoIp {
    pub fn needs_load(&self) -> bool {
        self.support == Support::Unknown
    }

    pub fn begin(&mut self) {
        self.busy = true;
    }

    /// Takes the reply to the initial read.
    pub fn loaded(&mut self, result: Result<GeoIpView, Failure>) {
        match result {
            Ok(view) => self.accept(view),
            Err(failure) if is_unimplemented(&failure) => self.support = Support::No,
            Err(_) => {}
        }
    }

    /// Takes the reply to a setting change or refresh; the failure to show, if any.
    pub fn settled(&mut self, result: Result<GeoIpView, Failure>) -> Option<Failure> {
        self.busy = false;
        match result {
            Ok(view) => {
                self.accept(view);
                None
            }
            Err(failure) if is_unimplemented(&failure) => {
                self.support = Support::No;
                None
            }
            Err(failure) => Some(failure),
        }
    }

    fn accept(&mut self, view: GeoIpView) {
        self.support = Support::Yes;
        self.download_enabled = view.download_enabled;
        self.status = Some(view.status);
    }

    pub fn reported_status(&self) -> Option<&GeoIpStatus> {
        self.status.as_ref()
    }

    pub fn hint(&self, status: Option<&GeoIpStatus>) -> Option<Hint> {
        let status = status?;
        let (headline, reason) = match status {
            GeoIpStatus::Missing => ("GeoIP database not installed", None),
            GeoIpStatus::UpdateFailed(reason) => ("GeoIP database not installed", Some(reason)),
            GeoIpStatus::Updating if self.support != Support::No => {
                ("GeoIP database downloading", None)
            }
            _ => return None,
        };
        let mut detail =
            "Country and Network owner are unavailable until it is installed.".to_owned();
        let controls = match self.support {
            Support::No => {
                detail.push_str(" This service version cannot download it.");
                None
            }
            Support::Unknown => None,
            Support::Yes => {
                detail.push_str(" Downloads come from DB-IP over HTTPS.");
                let updating = matches!(status, GeoIpStatus::Updating);
                Some(Controls {
                    refresh: (!updating && !self.busy).then_some(Message::GeoipRefresh),
                    refresh_label: if updating {
                        "Downloading..."
                    } else {
                        "Download now"
                    },
                    automatic: self.download_enabled,
                    toggle: Message::GeoipDownload,
                })
            }
        };
        if let Some(reason) = reason.filter(|r| !r.trim().is_empty()) {
            detail.push_str(&format!(" The last download failed: {reason}"));
        }
        Some(Hint {
            headline,
            detail,
            controls,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn supported() -> GeoIp {
        let mut geoip = GeoIp::default();
        geoip.loaded(Ok(GeoIpView::default()));
        geoip
    }

    fn present() -> GeoIpStatus {
        GeoIpStatus::Present {
            city_age_secs: Some(1),
            asn_age_secs: Some(1),
            city_present: true,
            asn_present: true,
        }
    }

    #[test]
    fn a_missing_database_offers_the_download_button() {
        let hint = supported().hint(Some(&GeoIpStatus::Missing)).unwrap();
        let controls = hint.controls.unwrap();
        assert!(matches!(controls.refresh, Some(Message::GeoipRefresh)));
        assert_eq!(controls.refresh_label, "Download now");
        assert!(controls.automatic);
        assert!(hint.detail.contains("DB-IP"));
    }

    #[test]
    fn the_button_is_off_while_updating_or_in_flight() {
        let hint = supported().hint(Some(&GeoIpStatus::Updating)).unwrap();
        let controls = hint.controls.unwrap();
        assert!(controls.refresh.is_none());
        assert_eq!(controls.refresh_label, "Downloading...");

        let mut busy = supported();
        busy.begin();
        let hint = busy.hint(Some(&GeoIpStatus::Missing)).unwrap();
        assert!(hint.controls.unwrap().refresh.is_none());
    }

    #[test]
    fn the_switch_sends_the_new_value() {
        let hint = supported().hint(Some(&GeoIpStatus::Missing)).unwrap();
        let toggle = hint.controls.unwrap().toggle;
        assert!(matches!(toggle(false), Message::GeoipDownload(false)));
        assert!(matches!(toggle(true), Message::GeoipDownload(true)));
    }

    #[test]
    fn a_failed_download_names_the_reason() {
        let hint = supported()
            .hint(Some(&GeoIpStatus::UpdateFailed("http 503".into())))
            .unwrap();
        assert!(hint.detail.contains("http 503"));
    }

    #[test]
    fn an_installed_database_shows_no_hint() {
        assert!(supported().hint(Some(&present())).is_none());
        assert!(supported().hint(None).is_none());
    }

    #[test]
    fn an_old_service_gets_a_hint_without_controls_and_no_toast() {
        let unimplemented = Failure::Rejected {
            code: "Unimplemented".into(),
            message: "no".into(),
        };
        let mut geoip = GeoIp::default();
        assert!(geoip.settled(Err(unimplemented)).is_none());
        let hint = geoip.hint(Some(&GeoIpStatus::Missing)).unwrap();
        assert!(hint.controls.is_none());
        assert!(hint.detail.contains("cannot download"));
        assert!(geoip.hint(Some(&GeoIpStatus::Updating)).is_none());
    }

    #[test]
    fn another_failure_is_returned_for_a_toast() {
        let mut geoip = supported();
        geoip.begin();
        assert_eq!(
            geoip.settled(Err(Failure::NotConnected)),
            Some(Failure::NotConnected)
        );
        assert!(!geoip.busy);
    }

    #[test]
    fn only_missing_and_failed_count_as_no_database() {
        assert!(database_missing(Some(&GeoIpStatus::Missing)));
        assert!(database_missing(Some(&GeoIpStatus::UpdateFailed(
            "x".into()
        ))));
        assert!(!database_missing(Some(&present())));
        assert!(!database_missing(Some(&GeoIpStatus::Updating)));
        assert!(!database_missing(None));
    }
}
