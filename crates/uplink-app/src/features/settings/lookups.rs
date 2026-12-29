//! Web lookups panel: the sites opened by IP lookups, host lookups and web searches.

use iced::widget::{column, row};
use iced::{Alignment, Element};
use uplink_core::{LookupKind, ProviderChoice, TemplateError, UrlTemplate};

use super::form::{error_line, field, hint, panel, text_field};
use crate::kit::form::{action_button, chip};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::ButtonKind;

#[derive(Debug, Clone)]
pub enum Message {
    UseCustom(LookupKind),
    UseDefault(LookupKind),
    Input(LookupKind, String),
    Apply(LookupKind),
}

/// An unsaved edit of one provider row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupDraft {
    pub custom: bool,
    pub text: String,
}

impl LookupDraft {
    pub fn from_choice(choice: &ProviderChoice) -> Self {
        match choice {
            ProviderChoice::Default => Self {
                custom: false,
                text: String::new(),
            },
            ProviderChoice::Custom { template } => Self {
                custom: true,
                text: template.clone(),
            },
        }
    }

    /// The choice this draft would save, or why the template is refused.
    pub fn choice(&self) -> Result<ProviderChoice, TemplateError> {
        if !self.custom {
            return Ok(ProviderChoice::Default);
        }
        UrlTemplate::parse(&self.text).map(|template| ProviderChoice::Custom {
            template: template.as_str().to_owned(),
        })
    }
}

#[derive(Debug, Default)]
pub struct State {
    ip: Option<LookupDraft>,
    host: Option<LookupDraft>,
    search: Option<LookupDraft>,
}

impl State {
    /// A provider address is typed and not saved.
    pub fn blocks_restart(&self) -> bool {
        self.ip.is_some() || self.host.is_some() || self.search.is_some()
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) {
        match message {
            Message::UseCustom(kind) => {
                let mut draft = self.draft(kind, ctx);
                draft.custom = true;
                if draft.text.is_empty() {
                    draft.text = kind.default_template().to_owned();
                }
                *self.slot(kind) = Some(draft);
            }
            Message::UseDefault(kind) => {
                *self.slot(kind) = None;
                ctx.update_config(|c| {
                    *c.lookup_providers.choice_mut(kind) = ProviderChoice::Default
                });
            }
            Message::Input(kind, text) => {
                let mut draft = self.draft(kind, ctx);
                draft.custom = true;
                draft.text = text;
                *self.slot(kind) = Some(draft);
            }
            Message::Apply(kind) => {
                let Ok(choice) = self.draft(kind, ctx).choice() else {
                    return;
                };
                *self.slot(kind) = None;
                ctx.update_config(|c| *c.lookup_providers.choice_mut(kind) = choice);
            }
        }
    }

    fn slot(&mut self, kind: LookupKind) -> &mut Option<LookupDraft> {
        match kind {
            LookupKind::Ip => &mut self.ip,
            LookupKind::Host => &mut self.host,
            LookupKind::Search => &mut self.search,
        }
    }

    fn pending(&self, kind: LookupKind) -> Option<&LookupDraft> {
        match kind {
            LookupKind::Ip => self.ip.as_ref(),
            LookupKind::Host => self.host.as_ref(),
            LookupKind::Search => self.search.as_ref(),
        }
    }

    /// The edit in progress, or the saved choice when nothing is being edited.
    fn draft(&self, kind: LookupKind, ctx: &AppCtx) -> LookupDraft {
        self.pending(kind)
            .cloned()
            .unwrap_or_else(|| LookupDraft::from_choice(ctx.ui.lookup_providers.choice(kind)))
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let providers = &ctx.config.lookup_providers;
        let mut body = column![hint(
            "The address or text is sent to the chosen site only when you click a lookup. Nothing \
             is sent in the background.",
            p,
        )]
        .spacing(12);
        for (kind, title) in [
            (LookupKind::Ip, "IP address lookup"),
            (LookupKind::Host, "Host name lookup"),
            (LookupKind::Search, "Web search"),
        ] {
            let saved = providers.choice(kind);
            let draft = self
                .pending(kind)
                .cloned()
                .unwrap_or_else(|| LookupDraft::from_choice(saved));
            let choices = row![
                chip(
                    p,
                    format!("{} (default)", kind.default_label()),
                    !draft.custom,
                    Message::UseDefault(kind),
                ),
                chip(p, "Custom URL", draft.custom, Message::UseCustom(kind)),
            ]
            .spacing(8);
            let mut section = column![field(title, choices, p)].spacing(6);
            if draft.custom {
                let check = draft.choice();
                let apply = match (&check, self.pending(kind)) {
                    (Ok(_), Some(_)) => Some(Message::Apply(kind)),
                    _ => None,
                };
                let input = match kind {
                    LookupKind::Ip => |text| Message::Input(LookupKind::Ip, text),
                    LookupKind::Host => |text| Message::Input(LookupKind::Host, text),
                    LookupKind::Search => |text| Message::Input(LookupKind::Search, text),
                };
                section = section.push(
                    row![
                        text_field(kind.default_template(), &draft.text, Some(input), 420, p),
                        action_button(p, "Save", ButtonKind::Primary, apply),
                        action_button(
                            p,
                            "Use default",
                            ButtonKind::Ghost,
                            Some(Message::UseDefault(kind)),
                        ),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
                section = section.push(hint(
                    "Use https and put {query} where the address or search text goes",
                    p,
                ));
                if let Err(error) = check {
                    section = section.push(error_line(error.to_string(), p));
                }
            }
            body = body.push(section);
        }
        panel("Web lookups", body, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::settings::testing::ctx;
    use uplink_host::shell_actions::UrlBuilder;

    fn custom(text: &str) -> LookupDraft {
        LookupDraft {
            custom: true,
            text: text.into(),
        }
    }

    #[test]
    fn a_valid_template_is_accepted() {
        assert_eq!(
            custom("https://s.example/?q={query}").choice(),
            Ok(ProviderChoice::Custom {
                template: "https://s.example/?q={query}".into()
            })
        );
    }

    #[test]
    fn bad_templates_are_rejected_with_a_message() {
        let long = format!("https://a.org/{}{{query}}", "x".repeat(600));
        for bad in [
            "http://a.org/{query}",
            "https://a.org/",
            "https://a.org/{query}{query}",
            "https://{query}.a.org/",
            "https://u:p@a.org/{query}",
            "https://a.org/{query} x",
            long.as_str(),
        ] {
            let error = custom(bad).choice().unwrap_err();
            assert!(!error.to_string().is_empty(), "{bad}");
        }
    }

    #[test]
    fn saving_a_custom_template_feeds_the_builder() {
        let (rt, mut ctx) = ctx();
        let _guard = rt.enter();
        let mut state = State::default();
        state.update(Message::UseCustom(LookupKind::Search), &mut ctx);
        state.update(
            Message::Input(LookupKind::Search, "https://s.example/f?q={query}".into()),
            &mut ctx,
        );
        state.update(Message::Apply(LookupKind::Search), &mut ctx);
        let link = UrlBuilder::new(&ctx.ui.lookup_providers)
            .web_search("a&b #c \u{e9}")
            .unwrap();
        assert_eq!(
            link.url.as_str(),
            "https://s.example/f?q=a%26b%20%23c%20%C3%A9"
        );
        let link = ctx.url_builder().web_search("x").unwrap();
        assert_eq!(link.label, "s.example");

        state.update(Message::UseDefault(LookupKind::Search), &mut ctx);
        assert_eq!(ctx.ui.lookup_providers.search, ProviderChoice::Default);
    }

    #[test]
    fn an_invalid_draft_is_not_saved() {
        let (rt, mut ctx) = ctx();
        let _guard = rt.enter();
        let mut state = State::default();
        state.update(
            Message::Input(LookupKind::Ip, "http://nope/{query}".into()),
            &mut ctx,
        );
        state.update(Message::Apply(LookupKind::Ip), &mut ctx);
        assert_eq!(ctx.ui.lookup_providers.ip, ProviderChoice::Default);
    }
}
