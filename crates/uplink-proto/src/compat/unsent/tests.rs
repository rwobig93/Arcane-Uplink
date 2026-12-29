use super::*;
use crate::alerts::{ChannelConfig, ChannelKind, ChannelView, Comparison, Rule, RuleKind, SmtpTls};
use crate::events::{EntityExclusion, EventSettings, ExcludedMode};
use crate::handshake::PROTOCOL_VERSION;
use crate::reachability::{CheckKind, ServiceCheck, Target, TargetState, TargetStatus};

fn peer() -> PeerCompat {
    PeerCompat::new(PROTOCOL_VERSION)
}

/// `value` with every switch flipped and every number raised, so that no
/// field is at its default.
fn nudge(node: &mut Node) {
    match node {
        Node::Bool(value) => *value = !*value,
        Node::Int(value) => *value += 1,
        Node::Seq(items) => items.iter_mut().for_each(nudge),
        Node::Map(entries) => entries
            .iter_mut()
            .filter(|(key, _)| !is_named(key, SCHEMA_VERSION))
            .for_each(|(_, value)| nudge(value)),
        _ => {}
    }
}

fn nudged<C: PillarCommand>(command: &C) -> C {
    let mut body: Node = FrameCodec::decode(&FrameCodec::encode(command).unwrap()).unwrap();
    nudge(&mut body);
    FrameCodec::decode(&FrameCodec::encode(&body).unwrap()).unwrap()
}

/// Every name used as a struct field anywhere in `node`.
fn field_names(node: &Node, names: &mut Vec<&'static str>) {
    match node {
        Node::Seq(items) | Node::Tuple(items) => {
            items.iter().for_each(|item| field_names(item, names));
        }
        Node::Map(entries) => entries
            .iter()
            .for_each(|(_, value)| field_names(value, names)),
        Node::Struct { fields, .. } => {
            for (name, value) in fields {
                names.push(name);
                field_names(value, names);
            }
        }
        Node::Variant(_, content) => field_names(content, names),
        _ => {}
    }
}

/// Removes the struct field `name` everywhere. A map may use the same name as
/// a key, so `typed` tells the two apart.
fn remove(node: &mut Node, typed: &Node, name: &str) {
    match (node, typed) {
        (Node::Seq(items), Node::Seq(typed) | Node::Tuple(typed)) => items
            .iter_mut()
            .zip(typed)
            .for_each(|(item, typed)| remove(item, typed, name)),
        (Node::Map(entries), Node::Map(typed)) => entries
            .iter_mut()
            .zip(typed)
            .for_each(|((_, value), (_, typed))| remove(value, typed, name)),
        (Node::Map(entries), Node::Struct { fields, .. }) => {
            entries.retain(|(key, _)| !is_named(key, name));
            for (field, typed) in fields {
                if let Some(value) = get_mut(entries, field) {
                    remove(value, typed, name);
                }
            }
        }
        (Node::Map(entries), Node::Variant(variant, content)) => {
            if let Some(value) = get_mut(entries, variant) {
                remove(value, content, name);
            }
        }
        _ => {}
    }
}

/// `command` from an app that does not know `unknown`.
fn without<C: PillarCommand>(command: &C, unknown: &str) -> Request {
    let mut request = Request::from_command(command).unwrap();
    let mut body: Node = FrameCodec::decode(&request.body).unwrap();
    remove(&mut body, &Node::of(command).unwrap(), unknown);
    request.body = FrameCodec::encode(&body).unwrap();
    if let Some(names) = &mut request.defaulted {
        names.retain(|name| name != unknown);
    }
    request
}

/// What the agent runs for `request` when `reply` is the stored value.
fn completed<C: PillarCommand>(peer: PeerCompat, request: &Request, reply: &C::Response) -> C {
    let body = peer
        .missing_settings(request)
        .and_then(|missing| missing.completed(&FrameCodec::encode(reply).unwrap()));
    FrameCodec::decode(body.as_deref().unwrap_or(&request.body)).unwrap()
}

/// Removes each field in turn from `command`: the stored value, which is
/// `command` too, must come back for every field that may be absent.
fn keeps_every_unknown_field<C>(command: &C, reply: &C::Response) -> usize
where
    C: PillarCommand + PartialEq + std::fmt::Debug,
{
    let same = Request::from_command(command).unwrap();
    assert!(
        peer().missing_settings(&same).is_none(),
        "an app of this release says everything: {command:?}"
    );
    let mut names = Vec::new();
    field_names(&Node::of(command).unwrap(), &mut names);
    names.retain(|name| *name != SCHEMA_VERSION);
    names.sort_unstable();
    names.dedup();
    let mut kept = 0;
    for name in names {
        let request = without(command, name);
        // A field that every release sends cannot be absent.
        if FrameCodec::decode::<C>(&request.body).is_err() {
            continue;
        }
        assert_eq!(&completed::<C>(peer(), &request, reply), command, "{name}");
        kept += 1;
    }
    kept
}

fn mail(id: &str, host: &str, allow_private_networks: bool) -> ChannelConfig {
    ChannelConfig {
        id: id.into(),
        name: "Mail".into(),
        enabled: true,
        kind: ChannelKind::Smtp {
            host: host.into(),
            port: 587,
            tls: SmtpTls::StartTls,
            username: None,
            username_set: true,
            from: "a@example.com".into(),
            to: vec!["b@example.com".into()],
            allow_private_networks,
        },
    }
}

fn channels(stored: &[ChannelConfig]) -> alerts::Response {
    alerts::Response::Channels(
        stored
            .iter()
            .map(|config| ChannelView {
                config: config.clone(),
                secret_set: true,
                problem: None,
            })
            .collect(),
    )
}

fn upsert(channel: ChannelConfig) -> alerts::Command {
    alerts::Command::Configure(alerts::ConfigureCommand::UpsertChannel(channel))
}

fn set_events(settings: &EventSettings) -> events::Command {
    events::Command::Configure(events::ConfigureCommand::SetSettings(settings.clone()))
}

fn excluding(entries: &[(&str, Option<&str>)]) -> EventSettings {
    entries
        .iter()
        .fold(EventSettings::default(), |settings, (key, pattern)| {
            let entry = EntityExclusion {
                key: (*key).into(),
                label: (*key).into(),
                detail: None,
                pattern: pattern.map(Into::into),
            };
            settings.with_exclusion(&EventKind::NetworkFirstSeen, entry)
        })
}

macro_rules! check_single_settings {
    ($pillar:ident, $settings:expr) => {{
        let command = nudged(&$pillar::Command::Configure(
            $pillar::ConfigureCommand::SetSettings($settings),
        ));
        let $pillar::Command::Configure($pillar::ConfigureCommand::SetSettings(stored)) =
            command.clone()
        else {
            unreachable!()
        };
        let reply = $pillar::Response::Settings(stored);
        assert!(keeps_every_unknown_field(&command, &reply) > 0);
    }};
}

#[test]
fn every_settings_type_keeps_what_the_app_does_not_know() {
    check_single_settings!(installs, installs::InstallsSettings::default());
    check_single_settings!(network, network::NetworkSettings::default());
    check_single_settings!(resources, resources::ResourceSettings::default());
    check_single_settings!(updates, updates::UpdateSettings::default());
    check_single_settings!(
        events,
        EventSettings {
            excluded_mode: ExcludedMode::Ignore,
            ..excluding(&[("a", Some("^a")), ("b", None)])
        }
    );

    use agent::{Command, ConfigureCommand as Set, Response};
    let api = Command::Configure(Set::SetLocalApi(agent::LocalApiConfig {
        enabled: true,
        port: 2000,
    }));
    let reply = Response::LocalApi(agent::LocalApiView {
        config: agent::LocalApiConfig {
            enabled: true,
            port: 2000,
        },
        token_set: true,
        listening: true,
        problem: None,
    });
    assert!(keeps_every_unknown_field(&api, &reply) > 0);
    let storage = nudged(&Command::Configure(Set::SetStorage(
        agent::StorageSettings::default(),
    )));
    let Command::Configure(Set::SetStorage(stored)) = storage else {
        unreachable!()
    };
    assert!(keeps_every_unknown_field(&storage, &Response::Storage(stored)) > 0);

    let config = agent::ProxyConfig {
        mode: agent::ProxyMode::Manual,
        address: "http://proxy.example.com:3128".into(),
        bypass: vec!["example.net".into()],
    };
    let proxy = Command::Configure(Set::SetProxy(agent::ProxyChange {
        config: config.clone(),
        login: agent::ProxyLoginChange::Keep,
    }));
    let reply = Response::Proxy(agent::ProxyView {
        config,
        ..agent::ProxyView::default()
    });
    assert!(keeps_every_unknown_field(&proxy, &reply) > 0);

    let hours = alerts::QuietHours {
        enabled: true,
        start_minute_of_day: 60,
        end_minute_of_day: 120,
    };
    let quiet = alerts::Command::Configure(alerts::ConfigureCommand::SetQuietHours(hours));
    assert!(keeps_every_unknown_field(&quiet, &alerts::Response::QuietHours(hours)) > 0);
    let channel = mail("mail", "mail.lan", true);
    let reply = channels(&[mail("other", "x", false), channel.clone()]);
    assert!(keeps_every_unknown_field(&upsert(channel), &reply) > 0);
    // The fields of a rule are all required, so none can be absent yet.
    let rule = Rule {
        id: "cpu".into(),
        name: "CPU".into(),
        enabled: true,
        severity: alerts::Severity::Warning,
        kind: RuleKind::MetricThreshold {
            series: "cpu".into(),
            comparison: Comparison::Above,
            threshold: 90.0,
            hysteresis: 5.0,
            for_ms: 1000,
        },
        channels: vec!["mail".into()],
        cooldown_secs: 60,
    };
    let command = alerts::Command::Configure(alerts::ConfigureCommand::UpsertRule(rule.clone()));
    keeps_every_unknown_field(&command, &alerts::Response::Rules(vec![rule]));

    let target = Target {
        check: Some(ServiceCheck {
            kind: CheckKind::TcpPort { port: 443 },
            conditions: vec!["[CONNECTED] == true".into()],
            allow_private_networks: true,
            allow_plaintext_http: true,
            url_set: true,
        }),
        ..Target::new("home", "example.com")
    };
    let command = reachability::Command::Configure(reachability::ConfigureCommand::UpsertTarget(
        target.clone(),
    ));
    let reply = reachability::Response::Targets(vec![TargetStatus {
        target,
        state: TargetState::Up,
        consecutive_failures: 0,
        last_run: None,
    }]);
    assert!(keeps_every_unknown_field(&command, &reply) > 0);
}

#[test]
fn what_the_app_says_wins_over_the_stored_value() {
    // Named as left out at its default, so it was switched off.
    let off = Request::from_command(&upsert(mail("mail", "mail.lan", false))).unwrap();
    assert_eq!(
        off.defaulted.as_deref(),
        Some(&["allow_private_networks".to_string()][..])
    );
    let stored = channels(&[mail("mail", "mail.lan", true)]);
    assert!(peer().missing_settings(&off).is_none());
    assert_eq!(
        completed::<alerts::Command>(peer(), &off, &stored),
        upsert(mail("mail", "mail.lan", false))
    );

    // The other edits of an app that does not know the field are kept.
    let moved = without(
        &upsert(mail("mail", "relay.lan", false)),
        "allow_private_networks",
    );
    assert_eq!(
        completed::<alerts::Command>(peer(), &moved, &stored),
        upsert(mail("mail", "relay.lan", true))
    );
}

#[test]
fn a_new_item_and_another_variant_take_nothing_from_the_stored_one() {
    let stored = channels(&[mail("mail", "mail.lan", true)]);
    let new = without(&upsert(mail("new", "x", false)), "allow_private_networks");
    assert_eq!(
        completed::<alerts::Command>(peer(), &new, &stored),
        upsert(mail("new", "x", false))
    );

    let discord = ChannelConfig {
        kind: ChannelKind::Discord,
        ..mail("mail", "", false)
    };
    let changed = without(&upsert(discord.clone()), "allow_private_networks");
    assert_eq!(
        completed::<alerts::Command>(peer(), &changed, &stored),
        upsert(discord)
    );
}

#[test]
fn removed_entries_stay_removed_and_the_others_keep_their_fields() {
    let stored = excluding(&[("a", Some("^a")), ("b", Some("^b")), ("c", None)]);
    let kept = excluding(&[("b", Some("^b")), ("c", None)]);
    let request = without(&set_events(&kept), "pattern");
    let reply = events::Response::Settings(stored.clone());
    assert_eq!(
        completed::<events::Command>(peer(), &request, &reply),
        set_events(&kept)
    );

    // All of them removed: the map is left out, which every release does.
    let none = without(&set_events(&EventSettings::default()), "pattern");
    assert_eq!(
        completed::<events::Command>(peer(), &none, &reply),
        set_events(&EventSettings::default())
    );

    // A kind that lost its setting does not get it back.
    let mut fewer = stored.clone();
    fewer.kinds.remove(&EventKind::InstallAdded);
    let request = without(&set_events(&fewer), "network_throughput");
    assert_eq!(
        completed::<events::Command>(peer(), &request, &reply),
        set_events(&fewer)
    );
}

/// Releases without the list of left-out fields: what they know is fixed.
#[test]
fn released_apps_are_judged_by_the_fields_they_know() {
    let stored = EventSettings {
        excluded_mode: ExcludedMode::Ignore,
        ..excluding(&[("a", None)])
    };
    let reply = events::Response::Settings(stored.clone());
    let mut request = Request::from_command(&set_events(&EventSettings::default())).unwrap();
    request.defaulted = None;

    // Version 3 has had the mode since 1.3, so it was set back to its default.
    assert_eq!(
        completed::<events::Command>(peer(), &request, &reply),
        set_events(&EventSettings::default())
    );

    // Version 2 never had it, but does know the exclusions it removed.
    let previous = PeerCompat::new(PREVIOUS_PROTOCOL_VERSION);
    assert_eq!(
        completed::<events::Command>(previous, &request, &reply),
        set_events(&EventSettings {
            excluded_mode: ExcludedMode::Ignore,
            ..EventSettings::default()
        })
    );
}

#[test]
fn a_missing_settings_version_is_not_filled_in() {
    let request = without(&set_events(&EventSettings::default()), SCHEMA_VERSION);
    assert!(peer().missing_settings(&request).is_none());
}

/// The privileged watch command replaces parts of the event settings and
/// keeps the parts it does not name.
#[test]
fn a_watch_change_is_completed_only_inside_the_parts_it_names() {
    let kind = EventKind::SystemFileChanged;
    let entry = EntityExclusion {
        key: "k".into(),
        label: "k".into(),
        detail: None,
        pattern: Some("^k".into()),
    };
    let stored = EventSettings::default().with_exclusion(&kind, entry);
    let guard = WatchGuard {
        system_file_exclusions: Some(stored.exclusions_for(&kind).clone()),
        ..WatchGuard::default()
    };
    let command = events::Command::Configure(events::ConfigureCommand::SetWatchPaths(guard));
    let request = without(&command, "pattern");
    let reply = events::Response::Settings(stored);
    assert_eq!(
        completed::<events::Command>(peer(), &request, &reply),
        command
    );
}

#[test]
fn only_commands_that_replace_settings_are_completed() {
    for command in [
        alerts::Command::Read(alerts::ReadCommand::Channels),
        alerts::Command::Configure(alerts::ConfigureCommand::TestChannel {
            channel_id: "mail".into(),
        }),
    ] {
        let request = Request::from_command(&command).unwrap();
        assert_eq!(request.defaulted, None);
        assert!(peer().missing_settings(&request).is_none());
    }
    let garbage = Request {
        tier: PermissionTier::Configure,
        pillar: alerts::PILLAR.into(),
        body: vec![0xC1],
        defaulted: None,
    };
    assert!(peer().missing_settings(&garbage).is_none());
}
