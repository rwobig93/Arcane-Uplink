//! The "Likely cause" section of the reliability dialog: headline, explanation, numbered steps,
//! a confidence badge and the button that searches the web for the cause.

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length};
use uplink_host::shell_actions::{LookupLink, UrlBuilder};

use super::lib::likely_cause::{Confidence, LikelyCause};
use super::Message;
use crate::kit::badge::{Badge, Tone};
use crate::kit::focus_button::focus_button;
use crate::kit::panel::Section;
use crate::kit::tooltip::Tooltip;
use crate::theme::{ButtonKind, Palette};

impl Confidence {
    fn tone(self) -> Tone {
        match self {
            Self::High => Tone::Success,
            Self::Medium => Tone::Warning,
            Self::Low => Tone::Neutral,
        }
    }
}

/// A likely cause with the web search it offers.
pub struct CauseSection<'a> {
    cause: &'a LikelyCause,
    search: Result<LookupLink, String>,
}

impl<'a> CauseSection<'a> {
    pub fn new(cause: &'a LikelyCause, urls: &UrlBuilder) -> Self {
        Self {
            cause,
            search: urls
                .web_search(&cause.search.query())
                .map_err(|error| error.to_string()),
        }
    }

    /// The text under the button: what the search sends to the provider.
    pub fn query(&self) -> String {
        self.cause.search.query()
    }

    pub fn view<'b>(&self, p: Palette) -> Element<'b, Message> {
        let cause = self.cause;
        let mut steps = column![].spacing(2);
        for (index, step) in cause.steps.iter().enumerate() {
            steps = steps.push(
                row![
                    text(format!("{}.", index + 1))
                        .size(13)
                        .color(p.text_muted)
                        .width(20),
                    text(step.clone()).size(13).color(p.text),
                ]
                .spacing(4),
            );
        }
        let mut body = column![
            row![
                Badge::new(cause.confidence.label())
                    .tone(cause.confidence.tone())
                    .view(p),
                text(cause.headline.clone()).size(14).color(p.text),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            text(cause.explanation.clone()).size(13).color(p.text),
            steps,
        ]
        .spacing(8);
        body = body.push(row![space().width(Length::Fill), self.search_button(p)]);
        Section::new("Likely cause", body).view(p)
    }

    fn search_button<'b>(&self, p: Palette) -> Element<'b, Message> {
        let (label, tip) = match &self.search {
            Ok(link) => (
                format!("Search the web ({})", link.label),
                format!("Searches for: {}", self.query()),
            ),
            Err(reason) => ("Search the web".to_owned(), reason.clone()),
        };
        let button = focus_button(p, text(label).size(13))
            .padding([5, 12])
            .style(p.button(ButtonKind::Ghost))
            .on_press_maybe(self.search.is_ok().then_some(Message::SearchWeb));
        Tooltip::new(button, tip).view(p)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::features::installs::lib::fixtures::reliability;
    use uplink_core::LookupProviders;

    fn crash() -> uplink_proto::installs::ReliabilityEvent {
        let mut crash = reliability(0);
        crash.exe_path = Some(r"C:\Users\someone\AppData\Local\Widget\widget.exe".into());
        crash.details = BTreeMap::from([
            ("Exception code".into(), "0xc0000005".into()),
            ("Faulting module".into(), "ntdll.dll".into()),
            ("Fault offset".into(), "00007ffb1720948a".into()),
            ("Process id".into(), "0x95c".into()),
        ]);
        crash
    }

    #[test]
    fn the_search_url_is_the_encoded_query_and_leaks_nothing_local() {
        let cause = LikelyCause::for_event(&crash()).expect("a cause");
        let urls = UrlBuilder::new(&LookupProviders::default());
        let section = CauseSection::new(&cause, &urls);
        let link = section.search.clone().expect("a link");
        assert_eq!(link.label, "DuckDuckGo");
        assert_eq!(
            link.url.as_str(),
            "https://duckduckgo.com/?q=%22Widget%22%20%220xC0000005%22%20%22ntdll.dll%22%20STATUS_ACCESS_VIOLATION"
        );
        for leak in ["\\", "someone", "95c", "7ffb"] {
            assert!(!link.url.as_str().contains(leak), "{leak}");
        }
        let _ = section.view(Palette::default());
    }
}
