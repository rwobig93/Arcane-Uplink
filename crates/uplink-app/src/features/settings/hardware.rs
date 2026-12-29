//! Resources-pillar settings: the Overview disk choice and per-interface link speed overrides.
//!
//! The disk choice is a UI preference; the overrides are saved through the agent. `SetSettings`
//! replaces the whole settings object, so a save changes one entry of the agent's current value.

use std::collections::HashMap;

use iced::widget::{column, container, row, text, text_input};
use iced::{Alignment, Element, Length, Task};
use uplink_proto::resources::{DiskStats, InterfaceStats, LinkSpeedSource, ResourceSettings};

use super::client::{Failure, HardwareView, SettingsClient};
use super::form::{error_line, hint, panel, Save};
use super::validation::{
    bps_to_mbps_text, format_mbps_number, validate_override_mbps, BPS_PER_MBPS,
};
use crate::kit::badge::{Badge, Tone};
use crate::kit::dropdown::dropdown;
use crate::kit::form::action_button;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::{ButtonKind, Palette};

const SAVE_FAILED: &str = "Could not save the adapter speed";

type Loaded = Result<Box<(HardwareView, ResourceSettings)>, Failure>;

#[derive(Debug, Clone)]
pub enum Message {
    Load,
    Loaded(Loaded),
    Disk(Option<String>),
    Edit(String, String),
    Apply(String),
    Clear(String),
    Saved(String, Result<ResourceSettings, Failure>),
}

#[derive(Debug, Default)]
pub struct State {
    hardware: Option<HardwareView>,
    settings: Option<ResourceSettings>,
    unavailable: Option<String>,
    loading: bool,
    edits: HashMap<String, String>,
    /// The interface whose save is in flight; saves are serialised because each replaces the
    /// whole settings object.
    saving: Option<String>,
    results: HashMap<String, Save>,
}

/// One entry of the Overview disk dropdown; `mount` `None` is the system disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskChoice {
    pub mount: Option<String>,
    label: String,
}

impl std::fmt::Display for DiskChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

impl DiskChoice {
    fn system() -> Self {
        Self {
            mount: None,
            label: "System disk (default)".into(),
        }
    }

    fn of(disk: &DiskStats) -> Option<Self> {
        let mount = disk.mount_point.clone()?;
        let mut label = mount.clone();
        if !disk.name.is_empty() && disk.name != mount {
            label.push_str(&format!(" ({})", disk.name));
        }
        if disk.is_system {
            label.push_str(" - system disk");
        }
        Some(Self {
            mount: Some(mount),
            label,
        })
    }
}

/// The dropdown entries: the system default, every disk with a mount point (the stored value
/// is a mount point, so a disk without one cannot be chosen), and the stored choice itself when
/// that disk is not currently reported.
pub fn disk_choices(disks: &[DiskStats], selected: Option<&str>) -> Vec<DiskChoice> {
    let mut choices = vec![DiskChoice::system()];
    choices.extend(disks.iter().filter_map(DiskChoice::of));
    if let Some(mount) = selected {
        if !choices.iter().any(|c| c.mount.as_deref() == Some(mount)) {
            choices.push(DiskChoice {
                mount: Some(mount.to_owned()),
                label: format!("{mount} (not present)"),
            });
        }
    }
    choices
}

/// The mount point to store in place of a legacy volume-label `overview_disk`, when the stored
/// value matches no mount point but names exactly one disk that has one.
fn legacy_overview_disk_mount(disks: &[DiskStats], stored: Option<&str>) -> Option<String> {
    let stored = stored?;
    if disks
        .iter()
        .any(|disk| disk.mount_point.as_deref() == Some(stored))
    {
        return None;
    }
    let mut by_label = disks.iter().filter(|disk| disk.name == stored);
    let first = by_label.next()?;
    if by_label.next().is_some() {
        return None;
    }
    first.mount_point.clone().filter(|mount| !mount.is_empty())
}

fn format_mbps(bps: u64) -> String {
    format!("{} Mbps", format_mbps_number(bps as f64 / BPS_PER_MBPS))
}

fn source_label(source: LinkSpeedSource) -> &'static str {
    match source {
        LinkSpeedSource::Override => "your setting",
        LinkSpeedSource::Reported => "detected",
        LinkSpeedSource::Default => "default",
    }
}

impl State {
    /// A link speed is being saved or is typed and not saved.
    pub fn blocks_restart(&self) -> bool {
        self.saving.is_some() || !self.edits.is_empty()
    }

    #[cfg(test)]
    pub(super) fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn load(&mut self, client: &SettingsClient) -> Task<Message> {
        self.loading = true;
        let client = client.clone();
        Task::perform(
            async move {
                let hardware = client.clone().hardware().await?;
                let settings = client.resource_settings().await?;
                Ok(Box::new((hardware, settings)))
            },
            Message::Loaded,
        )
    }

    pub fn update(
        &mut self,
        message: Message,
        ctx: &mut AppCtx,
        client: &SettingsClient,
    ) -> Task<Message> {
        match message {
            Message::Load => return self.load(client),
            Message::Loaded(result) => {
                self.loading = false;
                match result {
                    Ok(loaded) => {
                        let (hardware, settings) = *loaded;
                        if let Some(mount) = legacy_overview_disk_mount(
                            &hardware.disks,
                            ctx.ui.overview_disk.as_deref(),
                        ) {
                            ctx.update_config(|c| c.overview_disk = Some(mount));
                        }
                        self.hardware = Some(hardware);
                        self.settings = Some(settings);
                        self.unavailable = None;
                    }
                    Err(failure) if failure.is_unavailable() => {
                        self.unavailable = Some(failure.message());
                    }
                    Err(failure) => {
                        tracing::warn!(error = %failure.message(), "resources settings did not load");
                    }
                }
            }
            Message::Disk(mount) => ctx.update_config(|c| c.overview_disk = mount),
            Message::Edit(name, text) => {
                self.results.remove(&name);
                self.edits.insert(name, text);
            }
            Message::Apply(name) => match validate_override_mbps(&self.input_text(&name)) {
                Ok(bps) => return self.save(&name, Some(bps), client),
                Err(error) => {
                    self.results.insert(name, Save::Failed(error));
                }
            },
            Message::Clear(name) => return self.save(&name, None, client),
            Message::Saved(name, result) => {
                self.saving = None;
                self.results
                    .entry(name.clone())
                    .or_default()
                    .finish(SAVE_FAILED, &result, ctx);
                if let Ok(saved) = result {
                    self.settings = Some(saved);
                    self.edits.remove(&name);
                    // The effective speed shown beside the override comes from a fresh snapshot.
                    return self.load(client);
                }
            }
        }
        Task::none()
    }

    fn save(&mut self, name: &str, bps: Option<u64>, client: &SettingsClient) -> Task<Message> {
        if self.saving.is_some() {
            return Task::none();
        }
        let Some(mut settings) = self.settings.clone() else {
            return Task::none();
        };
        match bps {
            Some(bps) => settings.link_speed_overrides.insert(name.to_owned(), bps),
            None => settings.link_speed_overrides.remove(name),
        };
        if let Err(error) = settings.validate() {
            self.results.insert(name.to_owned(), Save::Failed(error));
            return Task::none();
        }
        self.saving = Some(name.to_owned());
        self.results.insert(name.to_owned(), Save::Pending);
        let owned = name.to_owned();
        Task::perform(
            client.clone().save_resource_settings(settings),
            move |result| Message::Saved(owned.clone(), result),
        )
    }

    /// The override field: the user's edit, else the agent's saved override, else empty.
    fn input_text(&self, name: &str) -> String {
        self.edits.get(name).cloned().unwrap_or_else(|| {
            self.settings
                .as_ref()
                .and_then(|s| s.link_speed_override(name))
                .map(bps_to_mbps_text)
                .unwrap_or_default()
        })
    }

    pub fn view_disk<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let mut body = column![hint(
            "Choose which disk the Overview page measures for disk activity and disk space. Default: your system disk.",
            p,
        )]
        .spacing(10);
        if self.unavailable.is_some() || (self.hardware.is_none() && !self.loading) {
            body = body.push(hint(crate::copy::NOT_CONNECTED, p));
        } else {
            let disks = self.hardware.as_ref().map_or(&[][..], |h| &h.disks[..]);
            let selected = ctx.config.overview_disk.as_deref();
            let options = disk_choices(disks, selected);
            let current = options
                .iter()
                .find(|c| c.mount.as_deref() == selected)
                .cloned();
            body = body.push(
                dropdown(p, options, current, |choice: DiskChoice| {
                    Message::Disk(choice.mount)
                })
                .text_size(13)
                .padding([6, 10]),
            );
        }
        panel("Disk shown on Overview", body, p)
    }

    pub fn view_link_speed<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let mut body = column![hint(
            "Used to work out how busy each network connection is. Enter a speed if the detected \
             one is wrong. Clear it to go back to the detected speed (or 1 Gbps if none was detected).",
            p,
        )]
        .spacing(10);
        match (&self.hardware, &self.settings) {
            _ if self.unavailable.is_some() => {
                body = body.push(hint(crate::copy::NOT_CONNECTED, p));
            }
            (Some(hardware), Some(_)) if hardware.interfaces.is_empty() => {
                body = body.push(hint("No network adapters found.", p));
            }
            (Some(hardware), Some(_)) => {
                body = body.push(header_row(p));
                for iface in &hardware.interfaces {
                    body = body.push(self.interface_row(iface, p));
                }
            }
            _ => body = body.push(hint("Loading...", p)),
        }
        panel("Network adapter speed", body, p)
    }

    fn interface_row<'a>(&'a self, iface: &'a InterfaceStats, p: Palette) -> Element<'a, Message> {
        let name = iface.name.clone();
        let value = self.input_text(&name);
        let check = validate_override_mbps(&value);
        let has_override = self
            .settings
            .as_ref()
            .is_some_and(|s| s.link_speed_override(&name).is_some());
        let busy = self.saving.is_some();
        let result = self.results.get(&name);

        let mut title = row![text(iface.name.as_str()).size(13).color(p.text)]
            .spacing(6)
            .align_y(Alignment::Center);
        if iface.is_primary {
            title = title.push(Badge::new("Primary").tone(Tone::Info).view(p));
        }
        let reported = iface
            .link_speed_bps
            .map_or_else(|| "not detected".to_owned(), format_mbps);
        let effective = iface.effective_link_speed.map_or_else(
            || "unknown".to_owned(),
            |speed| {
                format!(
                    "{} ({})",
                    format_mbps(speed.bps),
                    source_label(speed.source)
                )
            },
        );

        let input = text_input("Mbps", &value)
            .size(13)
            .padding([6, 10])
            .width(110)
            .style(p.text_input())
            .on_input({
                let name = name.clone();
                move |text| Message::Edit(name.clone(), text)
            });
        let mut controls = row![
            input,
            action_button(
                p,
                if result == Some(&Save::Pending) {
                    "Saving..."
                } else {
                    "Save"
                },
                ButtonKind::Primary,
                (check.is_ok() && !busy).then(|| Message::Apply(name.clone())),
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        if has_override {
            controls = controls.push(action_button(
                p,
                "Clear",
                ButtonKind::Ghost,
                (!busy).then(|| Message::Clear(name.clone())),
            ));
        }

        let mut cell = column![controls].spacing(4);
        if let (Err(error), false) = (&check, value.trim().is_empty()) {
            cell = cell.push(error_line(error.clone(), p));
        }
        if let Some(result) = result {
            cell = cell.push(result.view("Saved", p));
        }

        row![
            container(title).width(Length::FillPortion(3)),
            text(reported)
                .size(13)
                .color(p.text)
                .width(Length::FillPortion(2)),
            container(cell).width(Length::FillPortion(5)),
            text(effective)
                .size(13)
                .color(p.text)
                .width(Length::FillPortion(3)),
        ]
        .spacing(10)
        .align_y(Alignment::Start)
        .into()
    }
}

fn header_row<'a>(p: Palette) -> Element<'a, Message> {
    let head = |label: &'static str, portion: u16| {
        text(label)
            .size(12)
            .color(p.text_secondary)
            .width(Length::FillPortion(portion))
    };
    row![
        head("Adapter", 3),
        head("Detected", 2),
        head("Your setting (Mbps)", 5),
        head("Used", 3),
    ]
    .spacing(10)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::settings::testing::ctx;

    fn disk(name: &str, mount: Option<&str>, is_system: bool) -> DiskStats {
        DiskStats {
            name: name.into(),
            mount_point: mount.map(str::to_owned),
            total_bytes: 0,
            used_bytes: 0,
            read_bps: None,
            write_bps: None,
            smart: None,
            busy_pct: None,
            is_system,
        }
    }

    #[test]
    fn disk_choices_list_default_first_and_skip_unmounted_disks() {
        let disks = [
            disk("C:", Some("C:\\"), true),
            disk("raw", None, false),
            disk("D:", Some("D:"), false),
        ];
        let labels: Vec<_> = disk_choices(&disks, None)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            labels,
            ["System disk (default)", "C:\\ (C:) - system disk", "D:"]
        );
    }

    #[test]
    fn a_legacy_label_is_rewritten_to_its_mount_point() {
        let disks = [
            disk("Data", Some("D:\\"), false),
            disk("Twin", Some("E:\\"), false),
            disk("Twin", Some("F:\\"), false),
        ];
        assert_eq!(
            legacy_overview_disk_mount(&disks, Some("Data")).as_deref(),
            Some("D:\\")
        );
        assert_eq!(legacy_overview_disk_mount(&disks, Some("D:\\")), None);
        assert_eq!(legacy_overview_disk_mount(&disks, Some("Twin")), None);
        assert_eq!(legacy_overview_disk_mount(&disks, None), None);
    }

    #[test]
    fn a_stored_disk_that_is_gone_stays_selectable() {
        let choices = disk_choices(&[], Some("E:\\"));
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[1].to_string(), "E:\\ (not present)");
    }

    #[test]
    fn choosing_a_disk_writes_the_overview_disk() {
        let (rt, mut ctx) = ctx();
        let _guard = rt.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let mut state = State::default();
        let _ = state.update(Message::Disk(Some("D:".into())), &mut ctx, &client);
        assert_eq!(ctx.ui.overview_disk.as_deref(), Some("D:"));
        let _ = state.update(Message::Disk(None), &mut ctx, &client);
        assert_eq!(ctx.ui.overview_disk, None);
    }

    #[test]
    fn invalid_override_text_is_rejected_without_a_save() {
        let (rt, mut ctx) = ctx();
        let _guard = rt.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let mut state = State {
            settings: Some(ResourceSettings::default()),
            ..State::default()
        };
        let _ = state.update(Message::Edit("eth0".into(), "-4".into()), &mut ctx, &client);
        let _ = state.update(Message::Apply("eth0".into()), &mut ctx, &client);
        assert!(state.saving.is_none());
        assert!(matches!(state.results.get("eth0"), Some(Save::Failed(_))));
    }

    #[test]
    fn a_valid_override_starts_a_save() {
        let (rt, mut ctx) = ctx();
        let _guard = rt.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let mut state = State {
            settings: Some(ResourceSettings::default()),
            ..State::default()
        };
        let _ = state.update(
            Message::Edit("eth0".into(), "2.5".into()),
            &mut ctx,
            &client,
        );
        let _ = state.update(Message::Apply("eth0".into()), &mut ctx, &client);
        assert_eq!(state.saving.as_deref(), Some("eth0"));
        assert_eq!(state.results.get("eth0"), Some(&Save::Pending));
        // A second save waits for the first.
        let _ = state.update(Message::Clear("wifi0".into()), &mut ctx, &client);
        assert_eq!(state.saving.as_deref(), Some("eth0"));
    }

    #[test]
    fn saved_override_round_trips_into_the_field() {
        let (rt, mut ctx) = ctx();
        let _guard = rt.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let mut state = State {
            settings: Some(ResourceSettings::default()),
            saving: Some("eth0".into()),
            ..State::default()
        };
        let mut saved = ResourceSettings::default();
        saved.link_speed_overrides.insert("eth0".into(), 2_500_000);
        state.edits.insert("eth0".into(), "2.5".into());
        let _ = state.update(Message::Saved("eth0".into(), Ok(saved)), &mut ctx, &client);
        assert_eq!(state.saving, None);
        assert_eq!(state.input_text("eth0"), "2.5");
        assert_eq!(state.results.get("eth0"), Some(&Save::Done));
    }

    #[test]
    fn rejected_save_toasts_the_agent_message_and_goes_idle() {
        let (rt, mut ctx) = ctx();
        let _guard = rt.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let mut state = State {
            saving: Some("eth0".into()),
            ..State::default()
        };
        let failure = Failure::rejected("BadRequest", "override for 'eth0' must be 1-5 bits/s");
        let _ = state.update(
            Message::Saved("eth0".into(), Err(failure)),
            &mut ctx,
            &client,
        );
        assert_eq!(state.results.get("eth0"), Some(&Save::Idle));
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title.as_deref(), Some(SAVE_FAILED));
        assert_eq!(toasts[0].message, "override for 'eth0' must be 1-5 bits/s");
    }

    #[test]
    fn a_denied_save_offers_elevation_when_the_process_can_request_it() {
        let (rt, mut ctx) = ctx();
        ctx.can_request_elevation = true;
        let _guard = rt.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let mut state = State {
            saving: Some("eth0".into()),
            ..State::default()
        };
        let _ = state.update(
            Message::Saved("eth0".into(), Err(Failure::Denied)),
            &mut ctx,
            &client,
        );
        assert_eq!(state.results.get("eth0"), Some(&Save::Idle));
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert!(toasts[0].action.is_some());
    }
}
